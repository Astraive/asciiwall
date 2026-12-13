//! Presentation routes, refresh-independent redraw pacing, and the bounded shell bridge (RND-005).
//!
//! Every route consumes the same validated [`AsciiFrame`] produced by the shared engine
//! semantics in [`crate::preview`]. The wgpu presenter draws it into a host-owned surface or
//! texture, the static CPU rasterizer draws it into owned pixels, and [`FrameBridge`] copies it
//! (as a compact glyph grid or as an offscreen RGBA8 frame) into a bounded queue for a
//! shell-owned host. No route claims zero-copy texture sharing or a native surface it was not
//! given; native transport and the shell host itself remain platform-owned.

use std::collections::VecDeque;
use std::fmt;

use ascii_core::{AsciiFrame, Error as CoreError, MalformedReason};

/// Hard upper bound on a negotiated bridge queue depth.
pub const MAX_BRIDGE_QUEUE_DEPTH: u8 = 4;
/// Hard upper bound on a single negotiated bridge payload, independent of host requests.
pub const MAX_BRIDGE_PAYLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Bytes in one compact glyph-grid record: glyph, packed foreground, packed background, flags.
pub const GLYPH_GRID_RECORD_BYTES: u64 = 16;
/// Highest accepted presentation rate. A higher rate cannot express an ambient scene budget.
pub const MAX_FRAME_RATE_HZ: u32 = 240;

const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// A rational presentation-rate cap in frames per second.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FrameRate {
    numerator: u32,
    denominator: u32,
}

impl FrameRate {
    /// Validates a positive rate no higher than [`MAX_FRAME_RATE_HZ`].
    pub fn new(numerator: u32, denominator: u32) -> Result<Self, CoreError> {
        if numerator == 0
            || denominator == 0
            || u64::from(numerator) > u64::from(denominator) * u64::from(MAX_FRAME_RATE_HZ)
        {
            return Err(CoreError::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            numerator,
            denominator,
        })
    }

    /// Returns a whole-number rate, for example `FrameRate::hz(20)`.
    pub fn hz(rate: u32) -> Result<Self, CoreError> {
        Self::new(rate, 1)
    }

    #[must_use]
    pub const fn numerator(self) -> u32 {
        self.numerator
    }

    #[must_use]
    pub const fn denominator(self) -> u32 {
        self.denominator
    }

    /// Frame period in nanoseconds, rounded up so the rate is never exceeded.
    #[must_use]
    pub fn period_ns(self) -> u64 {
        let numerator = NANOS_PER_SECOND * u128::from(self.denominator);
        let period = numerator.div_ceil(u128::from(self.numerator));
        // A rate of at least 1/u32::MAX Hz has a period below u64::MAX nanoseconds.
        u64::try_from(period).unwrap_or(u64::MAX)
    }

    /// Returns the lower of two rates.
    #[must_use]
    pub fn min(self, other: Self) -> Self {
        if u64::from(self.numerator) * u64::from(other.denominator)
            <= u64::from(other.numerator) * u64::from(self.denominator)
        {
            self
        } else {
            other
        }
    }
}

/// A host-supplied monotonic clock reading in nanoseconds; never wall-clock time.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MonotonicInstant(u64);

impl MonotonicInstant {
    #[must_use]
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }

    #[must_use]
    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    fn saturating_add(self, nanos: u64) -> Self {
        Self(self.0.saturating_add(nanos))
    }
}

/// Which presenter delivers the shared visual contract to a host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresenterRoute {
    /// The wgpu presenter draws into a host-owned native surface or texture.
    NativeSurface,
    /// A shell-owned host consumes bounded copies through [`FrameBridge`].
    ShellBridge(BridgeTransport),
    /// No usable GPU route: the static CPU rasterizer produces one still image.
    ///
    /// This is an explicit static wallpaper/preview-only mode, not animated software rendering.
    StaticCpuFallback,
}

impl PresenterRoute {
    /// Whether the route may schedule animation deadlines. Static fallback never does.
    #[must_use]
    pub const fn supports_animation(self) -> bool {
        !matches!(self, Self::StaticCpuFallback)
    }
}

/// Why the scheduler asks for a redraw.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedrawReason {
    /// Content, settings or target damage was reported.
    Invalidated,
    /// An animated scene reached its monotonic frame deadline.
    Deadline,
}

/// What the host should do after a scheduler poll.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedrawDecision {
    /// Advance/render one frame now.
    Redraw(RedrawReason),
    /// Sleep (timer, event wait or present feedback) until this deadline; never spin.
    WaitUntil(MonotonicInstant),
    /// Nothing is scheduled: sleep until the next invalidation.
    Idle,
}

/// The scheduler's monotonic clock went backwards.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockReversed;

impl fmt::Display for ClockReversed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("monotonic presentation clock moved backwards")
    }
}

impl std::error::Error for ClockReversed {}

/// Optional compositor/present-pacing feedback. Used only to align deadlines to refresh phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentFeedback {
    /// Monotonic time at which the host observed the previous frame's presentation.
    pub presented_at: MonotonicInstant,
    /// Display refresh interval reported by the host, if known.
    pub refresh_interval_ns: Option<u64>,
}

/// Scheduler accounting for pacing evidence.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SchedulerStats {
    /// Redraws issued because an animated scene reached a deadline.
    pub deadline_redraws: u64,
    /// Redraws issued for invalidations.
    pub invalidation_redraws: u64,
    /// Host refresh callbacks observed, whether or not they produced a redraw.
    pub refresh_callbacks: u64,
    /// Refresh callbacks that produced no redraw.
    pub refresh_callbacks_without_redraw: u64,
    /// Deadlines missed by a full period and skipped rather than replayed in a burst.
    pub skipped_deadlines: u64,
}

impl SchedulerStats {
    /// Total redraws issued.
    #[must_use]
    pub const fn redraws(self) -> u64 {
        self.deadline_redraws + self.invalidation_redraws
    }
}

/// Requests redraws only on monotonic deadlines or invalidations, never per display refresh.
///
/// The host calls [`RedrawScheduler::poll`] when its timer fires or an event arrives (a display
/// refresh callback may also call [`RedrawScheduler::on_display_refresh`]), and sleeps until
/// [`RedrawScheduler::next_wakeup`]. `None` means a static scene with nothing pending: the host
/// should block on events, not poll.
#[derive(Clone, Copy, Debug)]
pub struct RedrawScheduler {
    period_ns: u64,
    animating: bool,
    invalidated: bool,
    /// Unaligned deadline grid, advanced by exactly one period per deadline redraw.
    ideal_deadline: Option<MonotonicInstant>,
    /// When the host must wake: the ideal deadline rounded up to the refresh phase, if known.
    next_deadline: Option<MonotonicInstant>,
    last_now: Option<MonotonicInstant>,
    refresh_phase: Option<(MonotonicInstant, u64)>,
    stats: SchedulerStats,
}

impl RedrawScheduler {
    /// Creates a scheduler whose first poll redraws once to establish the initial frame.
    ///
    /// `animating` is ignored (treated as static) for routes that cannot animate.
    #[must_use]
    pub fn new(rate: FrameRate, route: PresenterRoute, animating: bool) -> Self {
        Self {
            period_ns: rate.period_ns(),
            animating: animating && route.supports_animation(),
            invalidated: true,
            ideal_deadline: None,
            next_deadline: None,
            last_now: None,
            refresh_phase: None,
            stats: SchedulerStats::default(),
        }
    }

    /// The enforced minimum interval between deadline redraws.
    #[must_use]
    pub const fn period_ns(&self) -> u64 {
        self.period_ns
    }

    #[must_use]
    pub const fn is_animating(&self) -> bool {
        self.animating
    }

    #[must_use]
    pub const fn stats(&self) -> SchedulerStats {
        self.stats
    }

    /// Requests one redraw for changed content, settings, or target damage.
    pub fn invalidate(&mut self) {
        self.invalidated = true;
    }

    /// Starts or stops deadline scheduling. Stopping drops any pending deadline.
    pub fn set_animating(&mut self, animating: bool, route: PresenterRoute) {
        self.animating = animating && route.supports_animation();
        if !self.animating {
            self.ideal_deadline = None;
            self.next_deadline = None;
        }
    }

    /// Records present feedback where the host supports it. Wake-ups are then rounded up to the
    /// reported refresh phase. The unaligned deadline grid still advances by exactly one period
    /// per redraw, so alignment never raises the redraw rate above the cap and never accumulates
    /// drift that would lower it (20 FPS on a 144 Hz display stays 20 FPS, not 18).
    pub fn on_present_feedback(&mut self, feedback: PresentFeedback) {
        self.refresh_phase = feedback
            .refresh_interval_ns
            .filter(|interval| *interval > 0)
            .map(|interval| (feedback.presented_at, interval));
    }

    /// Next time the host must wake, or `None` when only an invalidation can cause work.
    #[must_use]
    pub fn next_wakeup(&self) -> Option<MonotonicInstant> {
        if self.invalidated {
            return Some(self.last_now.unwrap_or(MonotonicInstant(0)));
        }
        if self.animating {
            return self.next_deadline.or(self.last_now);
        }
        None
    }

    /// Handles a display refresh callback. Refresh alone never schedules a redraw.
    pub fn on_display_refresh(
        &mut self,
        now: MonotonicInstant,
    ) -> Result<RedrawDecision, ClockReversed> {
        let decision = self.poll(now)?;
        self.stats.refresh_callbacks += 1;
        if !matches!(decision, RedrawDecision::Redraw(_)) {
            self.stats.refresh_callbacks_without_redraw += 1;
        }
        Ok(decision)
    }

    /// Decides whether to redraw now. Missed deadlines are skipped, not replayed in a burst.
    pub fn poll(&mut self, now: MonotonicInstant) -> Result<RedrawDecision, ClockReversed> {
        if self.last_now.is_some_and(|last| now < last) {
            return Err(ClockReversed);
        }
        self.last_now = Some(now);
        if self.invalidated {
            self.invalidated = false;
            self.stats.invalidation_redraws += 1;
            if self.animating {
                let ideal = now.saturating_add(self.period_ns);
                self.ideal_deadline = Some(ideal);
                self.next_deadline = Some(self.align(ideal));
            }
            return Ok(RedrawDecision::Redraw(RedrawReason::Invalidated));
        }
        if !self.animating {
            return Ok(RedrawDecision::Idle);
        }
        let deadline = *self.next_deadline.get_or_insert(now);
        if now < deadline {
            return Ok(RedrawDecision::WaitUntil(deadline));
        }
        let ideal = self.ideal_deadline.unwrap_or(deadline);
        let mut next = ideal.saturating_add(self.period_ns);
        if next <= now {
            let late = now.0 - ideal.0;
            self.stats.skipped_deadlines += late / self.period_ns;
            next = now.saturating_add(self.period_ns);
        }
        self.ideal_deadline = Some(next);
        self.next_deadline = Some(self.align(next));
        self.stats.deadline_redraws += 1;
        Ok(RedrawDecision::Redraw(RedrawReason::Deadline))
    }

    fn align(&self, deadline: MonotonicInstant) -> MonotonicInstant {
        let Some((phase, interval)) = self.refresh_phase else {
            return deadline;
        };
        if deadline <= phase {
            return phase;
        }
        let offset = deadline.0 - phase.0;
        let steps = offset.div_ceil(interval);
        phase.saturating_add(steps.saturating_mul(interval))
    }
}

/// Payload layout exchanged with a shell-owned host.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BridgeTransport {
    /// Row-major 16-byte little-endian records: glyph, packed RGBA foreground, packed RGBA
    /// background, flags. The host renders them with the same immutable glyph table.
    GlyphGrid,
    /// Tight row-major RGBA8 pixels (sRGB, premultiplied alpha) of an offscreen frame.
    OffscreenRgba8,
}

/// Optional visual features a frame relies on. Unsupported features are reported, not faked.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct BridgeEffects(u8);

impl BridgeEffects {
    pub const NONE: Self = Self(0);
    /// Non-opaque pixels that need compositor alpha.
    pub const TRANSPARENCY: Self = Self(1);
    /// Uniformly fitted, centered glyph masks.
    pub const GLYPH_ASPECT_FIT: Self = Self(1 << 1);
    /// Filtered atlas sampling for fractional scale.
    pub const LINEAR_SAMPLING: Self = Self(1 << 2);
    /// Repeated animated frames rather than one still frame.
    pub const ANIMATION: Self = Self(1 << 3);

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Limits a shell host advertises for its bridge. The engine clamps them to its own caps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BridgeCapabilities {
    pub transport: BridgeTransport,
    /// Largest accepted width: grid columns for `GlyphGrid`, pixels for `OffscreenRgba8`.
    pub max_width: u32,
    /// Largest accepted height: grid rows or pixels.
    pub max_height: u32,
    /// Largest accepted payload in bytes.
    pub max_payload_bytes: u64,
    /// Pending frames retained before the oldest is superseded.
    pub max_queue_depth: u8,
    /// Features the host can reproduce.
    pub supported_effects: BridgeEffects,
}

/// Why a bridge could not be negotiated or a frame was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeError {
    /// The host reported no frame/glyph bridge; there is no native surface to fall back to here.
    Unsupported,
    /// The host advertised a zero limit.
    InvalidCapabilities,
    /// The frame's dimensions or payload exceed the negotiated limits. Nothing was copied.
    Oversized {
        width: u32,
        height: u32,
        payload_bytes: u64,
    },
    /// The frame's generation is not newer than the last accepted one. Nothing was copied.
    Stale { generation: u64, latest: u64 },
    /// The frame does not use the negotiated transport.
    TransportMismatch,
    /// The supplied pixels do not match the declared dimensions.
    Malformed,
    /// Checked size arithmetic failed.
    SizeOverflow,
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("host has no shell frame/glyph bridge"),
            Self::InvalidCapabilities => f.write_str("bridge capabilities contain a zero limit"),
            Self::Oversized {
                width,
                height,
                payload_bytes,
            } => write!(
                f,
                "bridge frame {width}x{height} ({payload_bytes} bytes) exceeds negotiated limits"
            ),
            Self::Stale { generation, latest } => write!(
                f,
                "bridge frame generation {generation} is not newer than {latest}"
            ),
            Self::TransportMismatch => f.write_str("frame does not use the negotiated transport"),
            Self::Malformed => f.write_str("bridge pixels do not match declared dimensions"),
            Self::SizeOverflow => f.write_str("bridge size arithmetic overflowed"),
        }
    }
}

impl std::error::Error for BridgeError {}

/// One queued bridge frame owned by the bridge until the host takes it.
#[derive(Debug, Eq, PartialEq)]
pub struct BridgeFrame {
    generation: u64,
    transport: BridgeTransport,
    width: u32,
    height: u32,
    glyph_table_id: Option<[u8; 32]>,
    payload: Vec<u8>,
}

impl BridgeFrame {
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub const fn transport(&self) -> BridgeTransport {
        self.transport
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The immutable glyph table a `GlyphGrid` payload indexes.
    #[must_use]
    pub const fn glyph_table_id(&self) -> Option<[u8; 32]> {
        self.glyph_table_id
    }

    #[must_use]
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

/// Result of an accepted submission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubmitReport {
    /// Bytes copied into bridge-owned storage for this frame.
    pub copied_bytes: u64,
    /// Older pending frames dropped to keep the queue bounded.
    pub superseded: u32,
    /// Requested features the host cannot reproduce; the frame is still delivered without them.
    pub unsupported_effects: BridgeEffects,
}

/// Bounded queue/copy accounting for bridge evidence.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BridgeStats {
    pub accepted: u64,
    pub rejected_oversized: u64,
    pub rejected_stale: u64,
    pub rejected_other: u64,
    pub superseded: u64,
    pub delivered: u64,
    /// One CPU copy per accepted frame; this bridge never shares textures without copying.
    pub copies: u64,
    pub copied_bytes: u64,
    pub peak_queue_depth: u8,
    /// Largest observed bridge-owned buffer capacity in bytes (queued plus recycled).
    pub peak_buffer_bytes: u64,
    /// Frames delivered with at least one unsupported effect.
    pub degraded_frames: u64,
}

impl BridgeStats {
    /// Always `false`: the bridge copies into bounded buffers and never claims zero-copy sharing.
    #[must_use]
    pub const fn zero_copy(&self) -> bool {
        false
    }
}

/// Bounded copy bridge from the engine to a shell-owned QML/GJS-style host.
///
/// Validation happens before any copy or allocation. The queue holds at most the negotiated
/// depth; when full, the oldest pending frame is superseded and its buffer recycled. At most
/// `depth + 1` buffers, each no larger than the negotiated payload cap, are ever retained.
#[derive(Debug)]
pub struct FrameBridge {
    capabilities: BridgeCapabilities,
    queue: VecDeque<BridgeFrame>,
    free: Vec<Vec<u8>>,
    latest_generation: Option<u64>,
    stats: BridgeStats,
}

impl FrameBridge {
    /// Negotiates a bridge. `None` (no shell bridge capability) reports `Unsupported`.
    pub fn negotiate(host: Option<BridgeCapabilities>) -> Result<Self, BridgeError> {
        let mut capabilities = host.ok_or(BridgeError::Unsupported)?;
        if capabilities.max_width == 0
            || capabilities.max_height == 0
            || capabilities.max_payload_bytes == 0
            || capabilities.max_queue_depth == 0
        {
            return Err(BridgeError::InvalidCapabilities);
        }
        capabilities.max_payload_bytes =
            capabilities.max_payload_bytes.min(MAX_BRIDGE_PAYLOAD_BYTES);
        capabilities.max_queue_depth = capabilities.max_queue_depth.min(MAX_BRIDGE_QUEUE_DEPTH);
        Ok(Self {
            capabilities,
            queue: VecDeque::with_capacity(usize::from(capabilities.max_queue_depth)),
            free: Vec::new(),
            latest_generation: None,
            stats: BridgeStats::default(),
        })
    }

    /// The effective (engine-clamped) capabilities.
    #[must_use]
    pub const fn capabilities(&self) -> BridgeCapabilities {
        self.capabilities
    }

    #[must_use]
    pub const fn stats(&self) -> BridgeStats {
        self.stats
    }

    #[must_use]
    pub fn queue_depth(&self) -> usize {
        self.queue.len()
    }

    /// Submits a validated frame as a compact glyph grid; generation comes from frame metadata.
    pub fn submit_glyph_grid(
        &mut self,
        frame: &AsciiFrame,
        effects: BridgeEffects,
    ) -> Result<SubmitReport, BridgeError> {
        let size = frame.size();
        let payload_bytes = size
            .cell_count()
            .checked_mul(GLYPH_GRID_RECORD_BYTES)
            .ok_or(BridgeError::SizeOverflow)?;
        self.preflight(
            BridgeTransport::GlyphGrid,
            size.columns(),
            size.rows(),
            payload_bytes,
            frame.generation(),
        )?;
        let mut buffer = self.take_buffer(payload_bytes)?;
        for cell in frame.cells() {
            buffer.extend_from_slice(&cell.glyph().to_le_bytes());
            buffer.extend_from_slice(&cell.fg_srgba8());
            buffer.extend_from_slice(&cell.bg_srgba8());
            buffer.extend_from_slice(&0_u32.to_le_bytes());
        }
        Ok(self.enqueue(
            BridgeFrame {
                generation: frame.generation(),
                transport: BridgeTransport::GlyphGrid,
                width: size.columns(),
                height: size.rows(),
                glyph_table_id: Some(*frame.glyph_table_id().as_bytes()),
                payload: buffer,
            },
            effects,
        ))
    }

    /// Submits tight RGBA8 offscreen pixels, for example from the static CPU rasterizer.
    pub fn submit_rgba8(
        &mut self,
        width: u32,
        height: u32,
        generation: u64,
        pixels: &[u8],
        effects: BridgeEffects,
    ) -> Result<SubmitReport, BridgeError> {
        let payload_bytes = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(BridgeError::SizeOverflow)?;
        self.preflight(
            BridgeTransport::OffscreenRgba8,
            width,
            height,
            payload_bytes,
            generation,
        )?;
        if width == 0 || height == 0 || u64::try_from(pixels.len()).ok() != Some(payload_bytes) {
            self.stats.rejected_other += 1;
            return Err(BridgeError::Malformed);
        }
        let mut buffer = self.take_buffer(payload_bytes)?;
        buffer.extend_from_slice(pixels);
        Ok(self.enqueue(
            BridgeFrame {
                generation,
                transport: BridgeTransport::OffscreenRgba8,
                width,
                height,
                glyph_table_id: None,
                payload: buffer,
            },
            effects,
        ))
    }

    /// Host side: takes the oldest pending frame.
    pub fn take_next(&mut self) -> Option<BridgeFrame> {
        let frame = self.queue.pop_front()?;
        self.stats.delivered += 1;
        Some(frame)
    }

    /// Host side: returns a consumed frame's buffer for reuse. Excess buffers are dropped.
    pub fn recycle(&mut self, frame: BridgeFrame) {
        self.recycle_buffer(frame.payload);
    }

    fn preflight(
        &mut self,
        transport: BridgeTransport,
        width: u32,
        height: u32,
        payload_bytes: u64,
        generation: u64,
    ) -> Result<(), BridgeError> {
        if transport != self.capabilities.transport {
            self.stats.rejected_other += 1;
            return Err(BridgeError::TransportMismatch);
        }
        if width > self.capabilities.max_width
            || height > self.capabilities.max_height
            || payload_bytes > self.capabilities.max_payload_bytes
            || usize::try_from(payload_bytes).is_err()
        {
            self.stats.rejected_oversized += 1;
            return Err(BridgeError::Oversized {
                width,
                height,
                payload_bytes,
            });
        }
        if let Some(latest) = self.latest_generation
            && generation <= latest
        {
            self.stats.rejected_stale += 1;
            return Err(BridgeError::Stale { generation, latest });
        }
        Ok(())
    }

    fn take_buffer(&mut self, payload_bytes: u64) -> Result<Vec<u8>, BridgeError> {
        let bytes = usize::try_from(payload_bytes).map_err(|_| BridgeError::SizeOverflow)?;
        let mut buffer = self.free.pop().unwrap_or_default();
        buffer.clear();
        buffer.reserve_exact(bytes);
        Ok(buffer)
    }

    fn recycle_buffer(&mut self, mut buffer: Vec<u8>) {
        if self.free.is_empty() {
            buffer.clear();
            self.free.push(buffer);
        }
    }

    fn enqueue(&mut self, frame: BridgeFrame, effects: BridgeEffects) -> SubmitReport {
        let copied_bytes = frame.payload.len() as u64;
        let mut superseded = 0;
        while self.queue.len() >= usize::from(self.capabilities.max_queue_depth) {
            if let Some(old) = self.queue.pop_front() {
                superseded += 1;
                self.recycle_buffer(old.payload);
            }
        }
        self.latest_generation = Some(frame.generation);
        self.queue.push_back(frame);
        let unsupported_effects = effects.difference(self.capabilities.supported_effects);
        let stats = &mut self.stats;
        stats.accepted += 1;
        stats.copies += 1;
        stats.copied_bytes += copied_bytes;
        stats.superseded += u64::from(superseded);
        if !unsupported_effects.is_empty() {
            stats.degraded_frames += 1;
        }
        stats.peak_queue_depth = stats
            .peak_queue_depth
            .max(u8::try_from(self.queue.len()).unwrap_or(u8::MAX));
        let retained = self
            .queue
            .iter()
            .map(|frame| frame.payload.capacity() as u64)
            .chain(self.free.iter().map(|buffer| buffer.capacity() as u64))
            .sum::<u64>();
        stats.peak_buffer_bytes = stats.peak_buffer_bytes.max(retained);
        SubmitReport {
            copied_bytes,
            superseded,
            unsupported_effects,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rate_period_rounds_up_and_rejects_invalid_rates() {
        assert_eq!(FrameRate::hz(20).unwrap().period_ns(), 50_000_000);
        assert_eq!(
            FrameRate::new(30_000, 1_001).unwrap().period_ns(),
            33_366_667
        );
        assert!(FrameRate::hz(0).is_err());
        assert!(FrameRate::new(1, 0).is_err());
        assert!(FrameRate::hz(MAX_FRAME_RATE_HZ + 1).is_err());
        let slow = FrameRate::hz(20).unwrap();
        assert_eq!(slow.min(FrameRate::hz(60).unwrap()), slow);
    }

    #[test]
    fn present_feedback_aligns_deadlines_without_shortening_the_period() {
        let mut scheduler = RedrawScheduler::new(
            FrameRate::hz(20).unwrap(),
            PresenterRoute::NativeSurface,
            true,
        );
        let start = MonotonicInstant::from_nanos(1_000);
        assert_eq!(
            scheduler.poll(start),
            Ok(RedrawDecision::Redraw(RedrawReason::Invalidated))
        );
        scheduler.on_present_feedback(PresentFeedback {
            presented_at: MonotonicInstant::from_nanos(2_000),
            refresh_interval_ns: Some(6_944_444),
        });
        let RedrawDecision::WaitUntil(first) = scheduler.poll(start).unwrap() else {
            panic!("animated scene waits for its first deadline");
        };
        assert_eq!(first.as_nanos(), 50_001_000);
        let RedrawDecision::Redraw(RedrawReason::Deadline) = scheduler.poll(first).unwrap() else {
            panic!("deadline redraws");
        };
        let next = scheduler.next_wakeup().unwrap();
        assert!(next.as_nanos() - first.as_nanos() >= scheduler.period_ns());
        assert_eq!((next.as_nanos() - 2_000) % 6_944_444, 0);
    }

    #[test]
    fn clock_reversal_is_rejected() {
        let mut scheduler = RedrawScheduler::new(
            FrameRate::hz(20).unwrap(),
            PresenterRoute::NativeSurface,
            false,
        );
        scheduler.poll(MonotonicInstant::from_nanos(10)).unwrap();
        assert_eq!(
            scheduler.poll(MonotonicInstant::from_nanos(9)),
            Err(ClockReversed)
        );
    }
}
