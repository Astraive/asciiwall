//! Source-independent frame context and engine boundary vocabulary.
//!
//! A [`FrameContext`] carries only already-authorized data: monotonic time, a fixed simulation
//! step, a seed, the settings generation, and an approved input/window snapshot. Nothing here
//! queries the operating system or reads files; adapters construct the context and the engine
//! consumes it. Source capabilities and platform capabilities are separate types on purpose.

use crate::Generation;
use crate::events::{DesktopPoint, MissingReason, MonotonicInstant, Observation, WindowSnapshot};

/// Maximum number of window observations a single context may carry.
pub const MAX_WINDOW_SNAPSHOTS: usize = 256;

/// A rejected context construction request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextError {
    /// The fixed simulation step must be nonzero.
    ZeroStep,
    /// More than [`MAX_WINDOW_SNAPSHOTS`] window observations were supplied.
    TooManyWindows,
    /// The next monotonic instant would overflow the nanosecond counter.
    TimeOverflow,
}

impl core::fmt::Display for ContextError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::ZeroStep => "fixed simulation step must be nonzero",
            Self::TooManyWindows => "too many window observations in one frame context",
            Self::TimeOverflow => "monotonic time overflow while advancing a frame",
        })
    }
}

impl core::error::Error for ContextError {}

/// Fixed simulation step in nanoseconds; never zero.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FixedStep(u64);

impl FixedStep {
    /// Creates a step, rejecting zero.
    pub const fn from_nanos(nanos: u64) -> Result<Self, ContextError> {
        if nanos == 0 {
            Err(ContextError::ZeroStep)
        } else {
            Ok(Self(nanos))
        }
    }

    /// Returns the step length in nanoseconds.
    #[must_use]
    pub const fn nanos(self) -> u64 {
        self.0
    }
}

/// Approved input and window signals for one frame.
///
/// Every signal is an [`Observation`], so unavailable data keeps its reason and is never
/// fabricated as an origin point or an empty window list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputSnapshot<'a> {
    /// Global pointer position, if the host is permitted to report it.
    pub pointer: Observation<DesktopPoint>,
    /// Privacy-minimal window observations, if the host is permitted to report them.
    pub windows: Observation<&'a [WindowSnapshot]>,
}

impl InputSnapshot<'_> {
    /// A snapshot in which no signal is available, e.g. for offscreen export or static targets.
    #[must_use]
    pub const fn unavailable(reason: MissingReason) -> InputSnapshot<'static> {
        InputSnapshot {
            pointer: Observation::missing(reason),
            windows: Observation::missing(reason),
        }
    }
}

/// Everything the engine may depend on while producing one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameContext<'a> {
    time: MonotonicInstant,
    step: FixedStep,
    seed: u64,
    settings_generation: Generation,
    input: InputSnapshot<'a>,
}

impl<'a> FrameContext<'a> {
    /// Creates a context, validating the bounded window list.
    pub fn new(
        time: MonotonicInstant,
        step: FixedStep,
        seed: u64,
        settings_generation: Generation,
        input: InputSnapshot<'a>,
    ) -> Result<Self, ContextError> {
        if let Some(windows) = input.windows.value()
            && windows.len() > MAX_WINDOW_SNAPSHOTS
        {
            return Err(ContextError::TooManyWindows);
        }
        Ok(Self {
            time,
            step,
            seed,
            settings_generation,
            input,
        })
    }

    /// Returns the receiving-process monotonic time of this frame.
    #[must_use]
    pub const fn time(&self) -> MonotonicInstant {
        self.time
    }

    /// Returns the fixed simulation step.
    #[must_use]
    pub const fn step(&self) -> FixedStep {
        self.step
    }

    /// Returns the deterministic seed.
    #[must_use]
    pub const fn seed(&self) -> u64 {
        self.seed
    }

    /// Returns the settings generation this frame was produced for.
    #[must_use]
    pub const fn settings_generation(&self) -> Generation {
        self.settings_generation
    }

    /// Returns the approved input/window snapshot.
    #[must_use]
    pub const fn input(&self) -> &InputSnapshot<'a> {
        &self.input
    }

    /// Returns whether work captured at `captured` is still valid for this frame's settings.
    #[must_use]
    pub const fn is_current(&self, captured: Generation) -> bool {
        captured.is_current(self.settings_generation)
    }

    /// Returns the context for the following frame: time advances by exactly one fixed step and
    /// the supplied input snapshot replaces the old one; seed and settings generation persist.
    pub fn advance(&self, input: InputSnapshot<'a>) -> Result<Self, ContextError> {
        let nanos = self
            .time
            .nanos()
            .checked_add(self.step.nanos())
            .ok_or(ContextError::TimeOverflow)?;
        Self::new(
            MonotonicInstant::new(self.time.epoch(), nanos),
            self.step,
            self.seed,
            self.settings_generation,
            input,
        )
    }
}

/// Availability of one capability, with a reason when it is absent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Availability {
    /// The capability is present.
    Available,
    /// The capability is absent for the stated reason.
    Unavailable(MissingReason),
}

impl Availability {
    /// Returns whether the capability is present.
    #[must_use]
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }
}

/// What a content source can do. Independent of the host it runs on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceCapabilities {
    /// The source can seek to arbitrary timestamps.
    pub seek: Availability,
    /// The source can re-fit its character grid.
    pub regrid: Availability,
    /// The source reacts to pointer input.
    pub pointer_reactive: Availability,
    /// The source needs window geometry (e.g. a window-collision node).
    pub window_reactive: Availability,
}

impl SourceCapabilities {
    /// A baked source: nothing is adjustable and nothing is observed.
    pub const BAKED: Self = Self {
        seek: Availability::Unavailable(MissingReason::Unsupported),
        regrid: Availability::Unavailable(MissingReason::Unsupported),
        pointer_reactive: Availability::Unavailable(MissingReason::Unsupported),
        window_reactive: Availability::Unavailable(MissingReason::Unsupported),
    };
}

/// What a host platform can provide. Independent of the source being rendered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlatformCapabilities {
    /// Global pointer observation.
    pub pointer: Availability,
    /// Window geometry observation.
    pub windows: Availability,
    /// Output topology change notification.
    pub topology: Availability,
    /// Power policy notification.
    pub power: Availability,
}

impl PlatformCapabilities {
    /// A host that has not reported anything yet; nothing is assumed available.
    pub const NONE: Self = Self {
        pointer: Availability::Unavailable(MissingReason::NotObserved),
        windows: Availability::Unavailable(MissingReason::NotObserved),
        topology: Availability::Unavailable(MissingReason::NotObserved),
        power: Availability::Unavailable(MissingReason::NotObserved),
    };
}

/// Opaque identity for a non-package resource (a decoded source, atlas, or surface).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ResourceId(u64);

impl ResourceId {
    /// Creates an ID from a caller-owned counter. It is never a native handle.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the counter value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Opaque identity for one running wallpaper session.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SessionId(u64);

impl SessionId {
    /// Creates an ID from a caller-owned counter. It is never a process or native handle.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the counter value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Where a frame is presented. Conversion, timing, and settings are identical for every target.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PresentationTarget {
    /// A native desktop wallpaper surface.
    NativeWallpaper,
    /// An in-application preview.
    Preview,
    /// Offscreen export.
    Offscreen,
    /// A static fallback image.
    StaticFallback,
}

/// Who owns the final presentation step.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PresenterKind {
    /// The shared wgpu presenter (the default).
    SharedWgpu,
    /// A host-native presenter owned by a desktop shell (for example Plasma or GNOME). It
    /// consumes the same shared conversion, timing, and settings output.
    ShellNative,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{DesktopRect, MonotonicEpoch, WindowId};

    fn step() -> FixedStep {
        FixedStep::from_nanos(16_666_667).unwrap()
    }

    fn ctx(input: InputSnapshot<'_>) -> Result<FrameContext<'_>, ContextError> {
        FrameContext::new(
            MonotonicInstant::new(MonotonicEpoch::new(1), 100),
            step(),
            7,
            Generation::from_value(3),
            input,
        )
    }

    #[test]
    fn zero_step_is_rejected() {
        std::assert_eq!(FixedStep::from_nanos(0), Err(ContextError::ZeroStep));
    }

    #[test]
    fn advance_moves_one_step_and_keeps_seed_and_generation() {
        let first = ctx(InputSnapshot::unavailable(MissingReason::Unsupported)).unwrap();
        let next = first
            .advance(InputSnapshot::unavailable(MissingReason::Unsupported))
            .unwrap();
        std::assert_eq!(next.time().nanos(), 100 + 16_666_667);
        std::assert_eq!(next.seed(), 7);
        std::assert_eq!(next.settings_generation(), Generation::from_value(3));
    }

    #[test]
    fn advance_rejects_overflow() {
        let last = FrameContext::new(
            MonotonicInstant::new(MonotonicEpoch::new(0), u64::MAX),
            step(),
            0,
            Generation::INITIAL,
            InputSnapshot::unavailable(MissingReason::NotObserved),
        )
        .unwrap();
        std::assert_eq!(
            last.advance(InputSnapshot::unavailable(MissingReason::NotObserved)),
            Err(ContextError::TimeOverflow)
        );
    }

    #[test]
    fn window_list_is_bounded() {
        let rect = DesktopRect::new(0.0, 0.0, 1.0, 1.0).unwrap();
        let window = WindowSnapshot {
            window: Observation::known(WindowId::new(1)),
            bounds: Observation::known(rect),
        };
        let many = std::vec![window; MAX_WINDOW_SNAPSHOTS + 1];
        let input = InputSnapshot {
            pointer: Observation::missing(MissingReason::Redacted),
            windows: Observation::known(many.as_slice()),
        };
        std::assert_eq!(ctx(input), Err(ContextError::TooManyWindows));
        let ok = InputSnapshot {
            pointer: Observation::missing(MissingReason::Redacted),
            windows: Observation::known(&many[..MAX_WINDOW_SNAPSHOTS]),
        };
        std::assert!(ctx(ok).is_ok());
    }

    #[test]
    fn unavailable_signals_keep_their_reason() {
        let context = ctx(InputSnapshot::unavailable(MissingReason::PermissionDenied)).unwrap();
        std::assert!(context.input().pointer.value().is_none());
        std::assert_eq!(
            context.input().windows.reason(),
            Some(MissingReason::PermissionDenied)
        );
    }

    #[test]
    fn stale_generation_is_not_current() {
        let context = ctx(InputSnapshot::unavailable(MissingReason::Unsupported)).unwrap();
        std::assert!(context.is_current(Generation::from_value(3)));
        std::assert!(!context.is_current(Generation::from_value(2)));
    }

    #[test]
    fn source_and_platform_capabilities_are_distinct_and_default_unavailable() {
        std::assert!(!SourceCapabilities::BAKED.regrid.is_available());
        std::assert!(!PlatformCapabilities::NONE.pointer.is_available());
    }
}
