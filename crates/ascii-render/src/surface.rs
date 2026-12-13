//! Borrowed host targets, actionable presentation results, conservative surface capability
//! selection and event-driven surface/device recovery.

/// Why the host should retry only after an external condition changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoverableReason {
    /// The surface must be reconfigured by its owner.
    SurfaceOutdated,
    /// The surface must be recreated or reconfigured by its owner.
    SurfaceLost,
    /// Acquisition timed out; pace a subsequent retry.
    SurfaceTimeout,
    /// The host reported loss of the device; construct a renderer for the replacement.
    DeviceLost,
}

/// An intentional no-work result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkippedReason {
    /// The host's surface is minimized or has no drawable pixels.
    ZeroSized,
    /// The same scene is still valid in the same target generation.
    Unchanged,
}

/// Submission result; this is not a compositor-completion or visibility notification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentOutcome {
    /// Commands were submitted; a native surface frame was also handed to `present`.
    /// A suboptimal surface should be reconfigured by its host.
    Presented { suboptimal: bool },
    /// No upload, draw, submission, or acquisition was performed.
    Skipped(SkippedReason),
    /// Host intervention or a paced retry is needed; no new frame was presented.
    Recoverable(RecoverableReason),
}

pub(crate) enum TargetKind<'a> {
    Surface(&'a wgpu::Surface<'a>),
    Texture(&'a wgpu::Texture),
}

/// A borrowed, host-owned surface or texture and its content generation.
///
/// `identity` must distinguish every target used with one renderer, including replacement
/// objects. Increment `revision` whenever the existing pixels may no longer be valid, including
/// expose/damage, external writes, surface reconfiguration and resize. Both values must not be
/// reused while they might identify a different target/content. The host must configure surface
/// size/format for the renderer's device, and use the same device for a texture. The renderer
/// never configures, creates, or retains either target. The supplied surface status is a snapshot:
/// reconstruct the target with the latest host signal on every presentation.
pub struct RenderTarget<'a> {
    pub(crate) kind: TargetKind<'a>,
    pub(crate) identity: u64,
    pub(crate) revision: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) surface_status: Option<RecoverableReason>,
    pub(crate) preserve_glyph_aspect: bool,
}

impl<'a> RenderTarget<'a> {
    /// Borrows an already configured surface. Zero dimensions represent a minimized surface.
    /// Supply a host-reported surface issue even when the scene is unchanged; pass `None` only
    /// when the host has no issue to report. Acquisition errors are reported on redraws.
    #[must_use]
    pub fn surface(
        surface: &'a wgpu::Surface<'a>,
        identity: u64,
        revision: u64,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        surface_status: Option<RecoverableReason>,
    ) -> Self {
        Self {
            kind: TargetKind::Surface(surface),
            identity,
            revision,
            width,
            height,
            format,
            surface_status,
            preserve_glyph_aspect: false,
        }
    }

    /// Borrows a host-created single-sample 2D render-attachment texture.
    #[must_use]
    pub fn texture(texture: &'a wgpu::Texture, identity: u64, revision: u64) -> Self {
        Self {
            kind: TargetKind::Texture(texture),
            identity,
            revision,
            width: texture.width(),
            height: texture.height(),
            format: texture.format(),
            surface_status: None,
            preserve_glyph_aspect: false,
        }
    }

    /// Fits glyph masks uniformly inside each cell while keeping the grid and backgrounds full-size.
    #[must_use]
    pub fn with_preserved_glyph_aspect(mut self) -> Self {
        self.preserve_glyph_aspect = true;
        self
    }

    pub(crate) fn key(&self) -> TargetKey {
        TargetKey {
            identity: self.identity,
            revision: self.revision,
            width: self.width,
            height: self.height,
            format: self.format,
            surface: matches!(&self.kind, TargetKind::Surface(_)),
            preserve_glyph_aspect: self.preserve_glyph_aspect,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TargetKey {
    identity: u64,
    revision: u64,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    surface: bool,
    preserve_glyph_aspect: bool,
}

// Host reports take precedence over a static-scene cache hit.
pub(crate) fn cached_outcome(
    unchanged: bool,
    surface_status: Option<RecoverableReason>,
    last: &mut Option<(TargetKey, ascii_core::GridSize)>,
) -> Option<PresentOutcome> {
    if let Some(reason) = surface_status {
        *last = None;
        Some(PresentOutcome::Recoverable(reason))
    } else if unchanged {
        Some(PresentOutcome::Skipped(SkippedReason::Unchanged))
    } else {
        None
    }
}

pub(crate) fn surface_error(error: wgpu::SurfaceError) -> Result<PresentOutcome, crate::Error> {
    let reason = match error {
        wgpu::SurfaceError::Timeout => RecoverableReason::SurfaceTimeout,
        wgpu::SurfaceError::Outdated => RecoverableReason::SurfaceOutdated,
        wgpu::SurfaceError::Lost => RecoverableReason::SurfaceLost,
        wgpu::SurfaceError::OutOfMemory => return Err(crate::Error::OutOfMemory),
    };
    Ok(PresentOutcome::Recoverable(reason))
}

/// Target formats the presenter can draw into; the selection never assumes other formats work.
const PRESENTER_FORMATS: [wgpu::TextureFormat; 2] = [
    wgpu::TextureFormat::Rgba8UnormSrgb,
    wgpu::TextureFormat::Bgra8UnormSrgb,
];

/// Compositing alpha requested by the host for its native surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlphaPreference {
    /// Opaque output. Only `Opaque` or, failing that, window-system `Inherit` is accepted.
    Opaque,
    /// Premultiplied transparency. It is never substituted by another alpha mode.
    PreMultiplied,
}

/// An explicit surface or adapter capability gap; no backend parity is assumed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilityError {
    /// The surface reports no formats, present modes or alpha modes for this adapter.
    IncompatibleSurface,
    /// Neither `Rgba8UnormSrgb` nor `Bgra8UnormSrgb` is offered.
    NoSupportedFormat,
    /// `Fifo` is not offered. Other present modes are never force-enabled.
    NoSupportedPresentMode,
    /// The requested compositing alpha mode is not offered.
    UnsupportedAlphaMode(AlphaPreference),
    /// The surface does not allow render-attachment usage.
    MissingRenderAttachment,
    /// The adapter is below the presenter's downlevel baseline for the named limit.
    AdapterLimit(&'static str),
    /// The requested extent exceeds the device's 2D texture-dimension limit.
    ExtentTooLarge { width: u32, height: u32, max: u32 },
}

impl std::fmt::Display for CapabilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompatibleSurface => f.write_str(
                "the surface is incompatible with the selected GPU adapter; select another adapter or use the static-wallpaper/preview-only fallback",
            ),
            Self::NoSupportedFormat => f.write_str(
                "the surface offers neither Rgba8UnormSrgb nor Bgra8UnormSrgb; the presenter cannot target it",
            ),
            Self::NoSupportedPresentMode => f.write_str(
                "the surface does not offer Fifo presentation; other present modes are not force-enabled",
            ),
            Self::UnsupportedAlphaMode(alpha) => {
                write!(f, "the surface does not offer {alpha:?} compositing alpha")
            }
            Self::MissingRenderAttachment => {
                f.write_str("the surface does not allow render-attachment usage")
            }
            Self::AdapterLimit(limit) => write!(
                f,
                "the GPU adapter is below the presenter baseline for `{limit}`; update the graphics driver or select another adapter"
            ),
            Self::ExtentTooLarge { width, height, max } => write!(
                f,
                "surface extent {width}x{height} exceeds the device 2D texture limit {max}"
            ),
        }
    }
}
impl std::error::Error for CapabilityError {}

/// A conservative surface configuration drawn only from reported surface capabilities.
///
/// The first presenter-compatible format in the surface's preference order is used with `Fifo`
/// presentation, which is the only mode chosen: low-latency or tearing modes are never
/// force-enabled. Hosts still create, configure and own the surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SurfaceSelection {
    format: wgpu::TextureFormat,
    present_mode: wgpu::PresentMode,
    alpha_mode: wgpu::CompositeAlphaMode,
    max_dimension: u32,
}

impl SurfaceSelection {
    /// Selects supported defaults or returns the first explicit capability gap.
    pub fn select(
        capabilities: &wgpu::SurfaceCapabilities,
        device_limits: &wgpu::Limits,
        alpha: AlphaPreference,
    ) -> Result<Self, CapabilityError> {
        if capabilities.formats.is_empty()
            || capabilities.present_modes.is_empty()
            || capabilities.alpha_modes.is_empty()
        {
            return Err(CapabilityError::IncompatibleSurface);
        }
        if !capabilities
            .usages
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            return Err(CapabilityError::MissingRenderAttachment);
        }
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(|format| PRESENTER_FORMATS.contains(format))
            .ok_or(CapabilityError::NoSupportedFormat)?;
        if !capabilities
            .present_modes
            .contains(&wgpu::PresentMode::Fifo)
        {
            return Err(CapabilityError::NoSupportedPresentMode);
        }
        let candidates: &[wgpu::CompositeAlphaMode] = match alpha {
            AlphaPreference::Opaque => &[
                wgpu::CompositeAlphaMode::Opaque,
                wgpu::CompositeAlphaMode::Inherit,
            ],
            AlphaPreference::PreMultiplied => &[wgpu::CompositeAlphaMode::PreMultiplied],
        };
        let alpha_mode = candidates
            .iter()
            .copied()
            .find(|mode| capabilities.alpha_modes.contains(mode))
            .ok_or(CapabilityError::UnsupportedAlphaMode(alpha))?;
        Ok(Self {
            format,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode,
            max_dimension: device_limits.max_texture_dimension_2d,
        })
    }

    /// Selected presenter-compatible sRGB format.
    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Selected present mode (always `Fifo`).
    #[must_use]
    pub const fn present_mode(&self) -> wgpu::PresentMode {
        self.present_mode
    }

    /// Selected compositing alpha mode.
    #[must_use]
    pub const fn alpha_mode(&self) -> wgpu::CompositeAlphaMode {
        self.alpha_mode
    }

    /// Builds the configuration for one extent. Zero extents return `Ok(None)`: a minimized
    /// surface must not be configured, and no drawable resources are requested for it.
    pub fn configuration(
        &self,
        width: u32,
        height: u32,
    ) -> Result<Option<wgpu::SurfaceConfiguration>, CapabilityError> {
        if width == 0 || height == 0 {
            return Ok(None);
        }
        if width > self.max_dimension || height > self.max_dimension {
            return Err(CapabilityError::ExtentTooLarge {
                width,
                height,
                max: self.max_dimension,
            });
        }
        Ok(Some(wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: self.format,
            width,
            height,
            present_mode: self.present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: self.alpha_mode,
            view_formats: Vec::new(),
        }))
    }
}

/// Returns the device limits the presenter requests: wgpu downlevel defaults, with the 2D texture
/// dimension raised to the adapter's own limit. Adapters below the baseline are rejected by name;
/// the presenter needs no optional device features.
pub fn required_device_limits(
    adapter_limits: &wgpu::Limits,
) -> Result<wgpu::Limits, CapabilityError> {
    let mut required = wgpu::Limits::downlevel_defaults();
    let mut failed = None;
    required.check_limits_with_fail_fn(adapter_limits, false, |name, _, _| {
        failed.get_or_insert(name);
    });
    if let Some(name) = failed {
        return Err(CapabilityError::AdapterLimit(name));
    }
    required.max_texture_dimension_2d = adapter_limits.max_texture_dimension_2d;
    Ok(required)
}

/// The device and surface generation a frame was issued for.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Generation {
    device: u64,
    surface: u64,
}

impl Generation {
    /// Device generation; it advances on every replacement device.
    #[must_use]
    pub const fn device(self) -> u64 {
        self.device
    }

    /// Surface generation; it advances on every configuration, recreation and device change.
    #[must_use]
    pub const fn surface(self) -> u64 {
        self.surface
    }
}

/// Non-animated mode used when GPU presentation is unavailable. The host maps it to its own
/// presentation capability; animated CPU software rendering is never implied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FallbackMode {
    /// Apply a static wallpaper through the host's static path.
    StaticWallpaper,
    /// Show only an application preview; no desktop placement is claimed.
    PreviewOnly,
}

/// Why animated GPU presentation is unavailable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GpuUnavailable {
    /// No compatible adapter was found.
    NoAdapter,
    /// The adapter did not create a device.
    DeviceRequestFailed,
    /// The adapter or surface lacks a required capability.
    Unsupported(CapabilityError),
    /// Device recreation failed the policy's bounded number of times.
    RecoveryExhausted { attempts: u32 },
}

impl std::fmt::Display for GpuUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAdapter => f.write_str(
                "no compatible GPU adapter is available, so animated wallpaper rendering is disabled; install or enable a graphics driver and retry GPU rendering, or keep the static-wallpaper/preview-only fallback",
            ),
            Self::DeviceRequestFailed => f.write_str(
                "the GPU adapter could not create a device; update or restart the graphics driver and retry GPU rendering",
            ),
            Self::Unsupported(error) => write!(f, "{error}"),
            Self::RecoveryExhausted { attempts } => write!(
                f,
                "GPU device recovery failed {attempts} times and animated rendering is stopped; retry after a driver or adapter change"
            ),
        }
    }
}
impl std::error::Error for GpuUnavailable {}

/// A host-observed topology change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Migration {
    /// The surface moved to another monitor on the same adapter; reconfigure it.
    Monitor,
    /// The surface moved to another physical adapter; replace the device and its resources.
    Adapter,
}

/// What the host should do next. Every action waits for a host event or scheduled deadline:
/// none of them asks the host to poll or spin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryAction {
    /// Present the current assignment, tagged with this generation, at the host's next deadline.
    Render(Generation),
    /// Do nothing until the host reports a resize, restore, migration or retry.
    Wait,
    /// Reconfigure the existing live surface, then call [`SurfaceRecovery::surface_configured`].
    ReconfigureSurface { width: u32, height: u32 },
    /// Create a replacement surface and configure it, then call
    /// [`SurfaceRecovery::surface_configured`]. The lost surface must not be reused.
    RecreateSurface { width: u32, height: u32 },
    /// Drop the old renderer, atlas cache and device resources, request a replacement device,
    /// configure the surface for it and report [`SurfaceRecovery::device_recreated`] or
    /// [`SurfaceRecovery::device_failed`].
    RecreateDevice,
    /// Animated GPU presentation is unavailable; present through the non-animated mode.
    Fallback(FallbackMode),
    /// The host requested shutdown.
    Stopped,
}

/// The most recent recovery-relevant transition, exposed for host diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryEvent {
    /// A current-generation presentation succeeded.
    Presented(Generation),
    /// The target has no drawable pixels; work stops until a non-zero resize.
    Minimized,
    /// A current-generation presentation needs host action.
    RecoveryRequired(RecoverableReason),
    /// A live surface was reconfigured; this is the new generation.
    SurfaceReconfigured(Generation),
    /// A replacement surface was configured; this is the new generation.
    SurfaceRecreated(Generation),
    /// A replacement device and surface are ready; this is the new generation.
    DeviceRecreated(Generation),
    /// A result from a retired generation was rejected.
    StaleRejected(Generation),
    /// A device recreation attempt failed and will be retried at the host's next action.
    DeviceFailed {
        attempts: u32,
        error: GpuUnavailable,
    },
    /// Animated GPU presentation stopped; the host must use the fallback mode.
    Fallback {
        mode: FallbackMode,
        error: GpuUnavailable,
    },
    /// The host stopped presentation.
    Stopped,
}

/// Cumulative recovery counters for diagnostics and evidence.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RecoveryStats {
    pub presented: u64,
    pub reconfigurations: u64,
    pub surface_recreations: u64,
    pub device_recreations: u64,
    pub device_failures: u64,
    pub stale_rejections: u64,
}

/// Bounds automatic device recovery and selects the non-animated fallback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryPolicy {
    max_device_attempts: u32,
    fallback: FallbackMode,
}

impl RecoveryPolicy {
    /// Creates a policy; at least one device recreation attempt is always allowed.
    #[must_use]
    pub const fn new(max_device_attempts: u32, fallback: FallbackMode) -> Self {
        Self {
            max_device_attempts: if max_device_attempts == 0 {
                1
            } else {
                max_device_attempts
            },
            fallback,
        }
    }

    /// Maximum consecutive failed device recreations before falling back.
    #[must_use]
    pub const fn max_device_attempts(self) -> u32 {
        self.max_device_attempts
    }

    /// Mode used when GPU presentation is unavailable.
    #[must_use]
    pub const fn fallback(self) -> FallbackMode {
        self.fallback
    }
}

impl Default for RecoveryPolicy {
    /// Three device attempts, then preview-only (which needs no static-wallpaper consent).
    fn default() -> Self {
        Self::new(3, FallbackMode::PreviewOnly)
    }
}

// Ordered by precedence: a device replacement subsumes surface work.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Pending {
    None,
    Reconfigure,
    RecreateSurface,
    RecreateDevice,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Active,
    Fallback(FallbackMode, GpuUnavailable),
    Stopped,
}

/// Event-driven surface/device recovery state for one host target.
///
/// Resize, minimize, lost/outdated surfaces, device loss and monitor/adapter migration are
/// separate paths. Frames are tagged with a [`Generation`]; results and completions from a retired
/// generation are rejected, so a host never presents into or reuses a retired surface, renderer or
/// atlas. A zero-sized target yields [`RecoveryAction::Wait`] without requesting reconfiguration,
/// device work or rendering, and device recreation is bounded by [`RecoveryPolicy`].
#[derive(Clone, Debug)]
pub struct SurfaceRecovery {
    policy: RecoveryPolicy,
    generation: Generation,
    size: (u32, u32),
    configured: (u32, u32),
    pending: Pending,
    phase: Phase,
    attempts: u32,
    last_event: Option<RecoveryEvent>,
    stats: RecoveryStats,
}

impl SurfaceRecovery {
    /// Starts at generation 1/1 for a live device and a surface the host configured at
    /// `width`×`height`. Zero dimensions mean the surface is minimized and not configured.
    #[must_use]
    pub fn new(width: u32, height: u32, policy: RecoveryPolicy) -> Self {
        let configured = if width == 0 || height == 0 {
            (0, 0)
        } else {
            (width, height)
        };
        Self {
            policy,
            generation: Generation {
                device: 1,
                surface: 1,
            },
            size: (width, height),
            configured,
            pending: Pending::None,
            phase: Phase::Active,
            attempts: 0,
            last_event: None,
            stats: RecoveryStats::default(),
        }
    }

    /// Starts in explicit fallback because no adapter or device could be obtained. The host stays
    /// stoppable and can leave fallback only through [`Self::retry_gpu`].
    #[must_use]
    pub fn unavailable(error: GpuUnavailable, policy: RecoveryPolicy) -> Self {
        let mut recovery = Self::new(0, 0, policy);
        recovery.enter_fallback(error);
        recovery
    }

    /// Current generation; frames issued for any other generation are stale.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    /// Whether `generation` may still present or complete.
    #[must_use]
    pub fn is_current(&self, generation: Generation) -> bool {
        self.phase == Phase::Active && generation == self.generation
    }

    /// Cumulative counters.
    #[must_use]
    pub const fn stats(&self) -> RecoveryStats {
        self.stats
    }

    /// Most recent transition, for host diagnostics and status reporting.
    #[must_use]
    pub const fn last_event(&self) -> Option<RecoveryEvent> {
        self.last_event
    }

    /// Fallback mode and its actionable cause while GPU presentation is unavailable.
    #[must_use]
    pub const fn fallback(&self) -> Option<(FallbackMode, GpuUnavailable)> {
        match self.phase {
            Phase::Fallback(mode, error) => Some((mode, error)),
            Phase::Active | Phase::Stopped => None,
        }
    }

    /// Returns the next host action. Calling this repeatedly never changes state.
    #[must_use]
    pub fn next_action(&self) -> RecoveryAction {
        match self.phase {
            Phase::Stopped => return RecoveryAction::Stopped,
            Phase::Fallback(mode, _) => return RecoveryAction::Fallback(mode),
            Phase::Active => {}
        }
        let (width, height) = self.size;
        if width == 0 || height == 0 {
            return RecoveryAction::Wait;
        }
        match self.pending {
            Pending::RecreateDevice => RecoveryAction::RecreateDevice,
            Pending::RecreateSurface => RecoveryAction::RecreateSurface { width, height },
            Pending::Reconfigure => RecoveryAction::ReconfigureSurface { width, height },
            Pending::None => RecoveryAction::Render(self.generation),
        }
    }

    /// Records the host's latest drawable size. A zero dimension minimizes; a non-zero size that
    /// differs from the configured surface requires reconfiguration.
    pub fn resize(&mut self, width: u32, height: u32) {
        if self.phase == Phase::Stopped {
            return;
        }
        self.size = (width, height);
        if width == 0 || height == 0 {
            self.last_event = Some(RecoveryEvent::Minimized);
        } else if self.size != self.configured {
            self.escalate(Pending::Reconfigure);
        }
    }

    /// Records a presentation result for the generation it was issued with. Returns `false`, and
    /// changes nothing else, for a stale generation or while not active.
    pub fn observe(&mut self, generation: Generation, outcome: PresentOutcome) -> bool {
        if !self.is_current(generation) {
            if self.phase != Phase::Stopped {
                self.reject_stale(generation);
            }
            return false;
        }
        match outcome {
            PresentOutcome::Presented { suboptimal } => {
                self.stats.presented += 1;
                self.last_event = Some(RecoveryEvent::Presented(generation));
                if suboptimal {
                    self.escalate(Pending::Reconfigure);
                }
            }
            PresentOutcome::Skipped(SkippedReason::ZeroSized) => {
                self.size = (0, 0);
                self.last_event = Some(RecoveryEvent::Minimized);
            }
            PresentOutcome::Skipped(SkippedReason::Unchanged) => {}
            PresentOutcome::Recoverable(reason) => {
                self.last_event = Some(RecoveryEvent::RecoveryRequired(reason));
                match reason {
                    RecoverableReason::SurfaceOutdated => self.escalate(Pending::Reconfigure),
                    RecoverableReason::SurfaceLost => self.escalate(Pending::RecreateSurface),
                    RecoverableReason::DeviceLost => self.escalate(Pending::RecreateDevice),
                    // A timeout is retried at the host's next scheduled deadline, not immediately.
                    RecoverableReason::SurfaceTimeout => {}
                }
            }
        }
        true
    }

    /// Rejects a queued completion unless it belongs to the current generation.
    pub fn accept_completion(&mut self, generation: Generation) -> bool {
        if self.is_current(generation) {
            true
        } else {
            if self.phase != Phase::Stopped {
                self.reject_stale(generation);
            }
            false
        }
    }

    /// Reports that the host configured the live surface, or a replacement surface, at
    /// `width`×`height`. Returns the new generation, or `None` when no surface work is valid now
    /// (zero size, device replacement pending, fallback or stopped).
    pub fn surface_configured(&mut self, width: u32, height: u32) -> Option<Generation> {
        if self.phase != Phase::Active
            || width == 0
            || height == 0
            || self.pending == Pending::RecreateDevice
        {
            return None;
        }
        self.generation.surface += 1;
        let event = if self.pending == Pending::RecreateSurface {
            self.stats.surface_recreations += 1;
            RecoveryEvent::SurfaceRecreated(self.generation)
        } else {
            self.stats.reconfigurations += 1;
            RecoveryEvent::SurfaceReconfigured(self.generation)
        };
        self.finish_configuration(width, height);
        self.last_event = Some(event);
        Some(self.generation)
    }

    /// Reports a ready replacement device whose renderer and atlas cache were rebuilt from
    /// semantic state, with the surface configured at `width`×`height` (zero if minimized).
    /// Returns the new generation, or `None` unless a device replacement was pending.
    pub fn device_recreated(&mut self, width: u32, height: u32) -> Option<Generation> {
        if self.phase != Phase::Active || self.pending != Pending::RecreateDevice {
            return None;
        }
        self.generation.device += 1;
        self.generation.surface += 1;
        self.attempts = 0;
        self.stats.device_recreations += 1;
        if width == 0 || height == 0 {
            self.configured = (0, 0);
            self.pending = Pending::None;
        } else {
            self.finish_configuration(width, height);
        }
        self.last_event = Some(RecoveryEvent::DeviceRecreated(self.generation));
        Some(self.generation)
    }

    /// Reports a failed device recreation. A missing adapter or capability gap falls back
    /// immediately; other failures fall back after the policy's bounded attempts.
    pub fn device_failed(&mut self, error: GpuUnavailable) -> RecoveryAction {
        if self.phase == Phase::Active {
            self.attempts = self.attempts.saturating_add(1);
            self.stats.device_failures += 1;
            self.pending = Pending::RecreateDevice;
            match error {
                GpuUnavailable::NoAdapter | GpuUnavailable::Unsupported(_) => {
                    self.enter_fallback(error);
                }
                _ if self.attempts >= self.policy.max_device_attempts => {
                    self.enter_fallback(GpuUnavailable::RecoveryExhausted {
                        attempts: self.attempts,
                    });
                }
                _ => {
                    self.last_event = Some(RecoveryEvent::DeviceFailed {
                        attempts: self.attempts,
                        error,
                    });
                }
            }
        }
        self.next_action()
    }

    /// Records a monitor or adapter migration.
    pub fn migrate(&mut self, migration: Migration) {
        if self.phase != Phase::Active {
            return;
        }
        match migration {
            Migration::Monitor => self.escalate(Pending::Reconfigure),
            Migration::Adapter => {
                if self.pending != Pending::RecreateDevice {
                    self.attempts = 0;
                }
                self.escalate(Pending::RecreateDevice);
            }
        }
    }

    /// Leaves fallback after an explicit host event (for example a driver or adapter change) and
    /// requests one fresh bounded series of device attempts.
    pub fn retry_gpu(&mut self) {
        if let Phase::Fallback(..) = self.phase {
            self.phase = Phase::Active;
            self.pending = Pending::RecreateDevice;
            self.attempts = 0;
        }
    }

    /// Stops presentation from any state; later events are ignored.
    pub fn stop(&mut self) {
        self.phase = Phase::Stopped;
        self.last_event = Some(RecoveryEvent::Stopped);
    }

    fn escalate(&mut self, pending: Pending) {
        self.pending = self.pending.max(pending);
    }

    fn finish_configuration(&mut self, width: u32, height: u32) {
        self.configured = (width, height);
        let (current_width, current_height) = self.size;
        self.pending = if current_width != 0 && current_height != 0 && self.size != self.configured
        {
            Pending::Reconfigure
        } else {
            Pending::None
        };
    }

    fn enter_fallback(&mut self, error: GpuUnavailable) {
        let mode = self.policy.fallback;
        self.phase = Phase::Fallback(mode, error);
        self.last_event = Some(RecoveryEvent::Fallback { mode, error });
    }

    fn reject_stale(&mut self, generation: Generation) {
        self.stats.stale_rejections += 1;
        self.last_event = Some(RecoveryEvent::StaleRejected(generation));
    }
}

/// The last assignment presented successfully plus at most one unconfirmed candidate.
///
/// Failed, stale or rejected candidates never replace the safe assignment, so after recovery
/// the host can redraw from it on the new generation.
#[derive(Clone, Debug)]
pub struct SafeAssignment<T> {
    safe: Option<T>,
    candidate: Option<T>,
}

impl<T> Default for SafeAssignment<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SafeAssignment<T> {
    /// Creates an empty slot.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            safe: None,
            candidate: None,
        }
    }

    /// Sets the candidate to present, returning any candidate it replaces.
    pub fn propose(&mut self, value: T) -> Option<T> {
        self.candidate.replace(value)
    }

    /// Promotes the candidate after a current-generation `Presented` outcome.
    pub fn confirm(
        &mut self,
        recovery: &SurfaceRecovery,
        generation: Generation,
        outcome: PresentOutcome,
    ) -> bool {
        if !matches!(outcome, PresentOutcome::Presented { .. }) || !recovery.is_current(generation)
        {
            return false;
        }
        if let Some(candidate) = self.candidate.take() {
            self.safe = Some(candidate);
        }
        true
    }

    /// Discards an invalid candidate; the safe assignment is untouched.
    pub fn reject(&mut self) -> Option<T> {
        self.candidate.take()
    }

    /// What to present next: the candidate if any, otherwise the safe assignment.
    #[must_use]
    pub fn current(&self) -> Option<&T> {
        self.candidate.as_ref().or(self.safe.as_ref())
    }

    /// The last successfully presented assignment.
    #[must_use]
    pub fn safe(&self) -> Option<&T> {
        self.safe.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_loss_wins_over_static_cache_and_recovery_requires_redraw() {
        let key = TargetKey {
            identity: 1,
            revision: 1,
            width: 80,
            height: 24,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            surface: true,
            preserve_glyph_aspect: false,
        };
        let record = (key, ascii_core::GridSize::new(4, 4));
        for reason in [
            RecoverableReason::SurfaceLost,
            RecoverableReason::SurfaceOutdated,
            RecoverableReason::SurfaceTimeout,
        ] {
            let mut last = Some(record);
            assert_eq!(
                cached_outcome(true, Some(reason), &mut last),
                Some(PresentOutcome::Recoverable(reason))
            );
            assert_eq!(
                last, None,
                "a reported problem invalidates the last presentation"
            );
            let unchanged = last == Some(record);
            assert_eq!(cached_outcome(unchanged, None, &mut last), None);
        }
        let mut last = Some(record);
        assert_eq!(
            cached_outcome(true, None, &mut last),
            Some(PresentOutcome::Skipped(SkippedReason::Unchanged))
        );
        assert_eq!(last, Some(record));
        assert_eq!(cached_outcome(false, None, &mut last), None);
    }

    #[test]
    fn acquisition_failures_remain_actionable() {
        assert_eq!(
            surface_error(wgpu::SurfaceError::Timeout),
            Ok(PresentOutcome::Recoverable(
                RecoverableReason::SurfaceTimeout
            ))
        );
        assert_eq!(
            surface_error(wgpu::SurfaceError::Outdated),
            Ok(PresentOutcome::Recoverable(
                RecoverableReason::SurfaceOutdated
            ))
        );
        assert_eq!(
            surface_error(wgpu::SurfaceError::Lost),
            Ok(PresentOutcome::Recoverable(RecoverableReason::SurfaceLost))
        );
        assert_eq!(
            surface_error(wgpu::SurfaceError::OutOfMemory),
            Err(crate::Error::OutOfMemory)
        );
    }
}
