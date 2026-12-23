#[allow(unsafe_code)]
mod native;

#[cfg(test)]
#[allow(
    dead_code,
    reason = "the shared font fixture also defines variants for converter tests"
)]
#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

use std::{
    marker::PhantomData,
    num::NonZeroIsize,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::ThreadId,
    time::{Duration, Instant},
};

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiFrame, Budget, CancellationToken, GlyphTableId, MonitorFallbackMatch, MonitorId,
    MonitorIdentity, validate_frame,
};
use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
};

#[cfg(test)]
use crate::SessionLockState;
use crate::{
    AdapterVersion, CapabilityAvailability, CapabilityFeature, CapabilityRecord, CapabilityScope,
    CapabilitySet, CapabilitySnapshot, Confidence, FeedEvent, Freshness, HostAdapter, HostEvent,
    HostEventBatch, HostEventQueue, HostHealth, HostIdentity, HostRestrictions, HostStateSnapshot,
    SurfaceLease, SurfaceLeaseError, SurfaceLeaseRegistry, SurfaceRetirementReason,
};
/// Maximum number of outputs the Windows host will enumerate and own.
pub const MAX_WINDOWS_HOST_DISPLAYS: usize = native::MAX_NATIVE_DISPLAYS;
const MAX_RECOVERY_ATTEMPTS: u8 = 5;
const MAX_MESSAGES_PER_POLL: usize = 256;
const SESSION_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const MAX_SESSION_OBSERVATION_AGE: Duration = Duration::from_millis(500);
const RECOVERY_BASE_DELAY: Duration = Duration::from_millis(100);
const RECOVERY_MAX_DELAY: Duration = Duration::from_millis(1_600);
const TOPOLOGY_CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// Steady-state placement inspection cadence. The check walks only the parent's children.
const HIERARCHY_CHECK_INTERVAL: Duration = Duration::from_millis(250);
/// How long an in-place repair may keep failing on an unambiguous hierarchy before rebuilding.
const REPAIR_GRACE: Duration = Duration::from_secs(3);
/// Cadence of automatic half-open recovery probes once the circuit breaker opened.
const HALF_OPEN_PROBE_INTERVAL: Duration = Duration::from_secs(2);
/// Consecutive outdated/suboptimal presents repaired by reconfiguring before rebuilding.
const MAX_IN_PLACE_RECONFIGURES: u8 = 3;

static NEXT_HOST_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MONITOR_ID: AtomicU64 = AtomicU64::new(1);

/// Physical output geometry captured from a full `EnumDisplayMonitors` enumeration.
///
/// The identity is adapter-local and changes when the OS device name disappears and is later
/// reused. Coordinates and dimensions are physical virtual-desktop pixels, not DPI-virtualized
/// window rectangles. Native monitor handles and device names are kept private by the host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayInfo {
    identity: MonitorIdentity,
    left_px: i32,
    top_px: i32,
    width_px: u32,
    height_px: u32,
}

impl DisplayInfo {
    /// Opaque local identity used for leases and stale-display rejection.
    #[must_use]
    pub const fn identity(self) -> MonitorIdentity {
        self.identity
    }

    /// Signed physical horizontal origin in virtual-desktop coordinates.
    #[must_use]
    pub const fn left_px(self) -> i32 {
        self.left_px
    }

    /// Signed physical vertical origin in virtual-desktop coordinates.
    #[must_use]
    pub const fn top_px(self) -> i32 {
        self.top_px
    }

    /// Physical width in pixels.
    #[must_use]
    pub const fn width_px(self) -> u32 {
        self.width_px
    }

    /// Physical height in pixels.
    #[must_use]
    pub const fn height_px(self) -> u32 {
        self.height_px
    }
}

/// Fixed-capacity output snapshot; it never retains an `HMONITOR` or OS device path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplaySnapshot {
    records: [Option<DisplayInfo>; MAX_WINDOWS_HOST_DISPLAYS],
    len: u8,
    revision: u64,
}

impl DisplaySnapshot {
    fn empty(revision: u64) -> Self {
        Self {
            records: [None; MAX_WINDOWS_HOST_DISPLAYS],
            len: 0,
            revision,
        }
    }

    /// Number of currently enumerated physical outputs.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether no active output was enumerated.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Monotonic topology revision, advanced after a changed full enumeration.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Iterates current output records without allocating.
    pub fn iter(&self) -> impl Iterator<Item = &DisplayInfo> {
        self.records[..usize::from(self.len)].iter().flatten()
    }
}

/// Inputs needed to build the host-owned WGPU presenter and its first valid frame.
/// Shader-visible descriptor capacity of the wallpaper device: a handful of bindings per output
/// across [`MAX_WINDOWS_HOST_DISPLAYS`] outputs, with headroom for surfaces that are rebuilt
/// before their old bind groups are released.
const WALLPAPER_MAX_NON_SAMPLER_BINDINGS: u32 = 8_192;

pub struct WindowsHostConfig {
    glyph_table: Arc<GlyphTable>,
    initial_frame: Arc<AsciiFrame>,
    budget: Budget,
    cancellation: Arc<CancellationToken>,
    placement: SurfacePlacement,
    presentation: WallpaperPresentation,
    measurement_outputs: usize,
    _not_send_or_sync: PhantomData<Rc<()>>,
}

/// How the host draws frames into its surface windows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WallpaperPresentation {
    /// A wgpu device with one swapchain per surface window.
    #[default]
    Gpu,
    /// APP-001: the CPU draws only changed cells into a per-surface DIB section that GDI copies
    /// to the window over the damaged rectangles. No GPU device, driver or swapchain is loaded:
    /// on the reference machine a Vulkan swapchain for one 1080p output alone commits 60 to
    /// 75 MB of driver memory (docs/quality/daemon-efficiency.md), more than the resident
    /// daemon's whole private-memory budget.
    Software,
}

/// Where the host places its surfaces.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SurfacePlacement {
    /// Behind the desktop icons, inside Explorer's wallpaper hierarchy.
    #[default]
    Wallpaper,
    /// APP-001 measurement harness: one cloaked top-level window per display. Frames are
    /// rendered and presented through the same renderer and swapchains, but no shell window is
    /// probed, re-parented or repaired, so a measurement never changes the real desktop.
    CloakedMeasurement,
}

impl WindowsHostConfig {
    /// Creates a host configuration. `initial_frame` is rendered while every wallpaper HWND is
    /// hidden, before any Explorer attachment can be revealed.
    #[must_use]
    pub fn new(
        glyph_table: Arc<GlyphTable>,
        initial_frame: Arc<AsciiFrame>,
        budget: Budget,
        cancellation: Arc<CancellationToken>,
    ) -> Self {
        Self {
            glyph_table,
            initial_frame,
            budget,
            cancellation,
            placement: SurfacePlacement::Wallpaper,
            presentation: WallpaperPresentation::Gpu,
            measurement_outputs: 0,
            _not_send_or_sync: PhantomData,
        }
    }

    /// Selects where surfaces are placed (default: the wallpaper hierarchy).
    #[must_use]
    pub const fn with_placement(mut self, placement: SurfacePlacement) -> Self {
        self.placement = placement;
        self
    }

    /// Selects how frames are drawn (default: the GPU presenter).
    #[must_use]
    pub const fn with_presentation(mut self, presentation: WallpaperPresentation) -> Self {
        self.presentation = presentation;
        self
    }

    /// APP-001 budget E6: at least `outputs` displays in a [`SurfacePlacement::CloakedMeasurement`]
    /// host. Missing ones are simulated as 1920 x 1080 outputs to the right of the real desktop,
    /// each with its own cloaked window and canvas. Ignored for the real wallpaper placement.
    #[must_use]
    pub const fn with_measurement_outputs(mut self, outputs: usize) -> Self {
        self.measurement_outputs = outputs;
        self
    }
}

/// Adapter preference of the resident wallpaper (APP-001): the integrated, display-driving GPU on
/// hybrid laptops, so an always-on wallpaper never keeps a discrete GPU awake. A desktop with only
/// a discrete GPU still selects it.
pub const WALLPAPER_POWER_PREFERENCE: wgpu::PowerPreference = wgpu::PowerPreference::LowPower;

/// The GPU instance of the resident wallpaper (APP-001): Vulkan only, the backend the wallpaper
/// has always attached with (the default instance selects it first), without also loading the
/// Direct3D 12 runtime. Measured on an integrated GPU, a Direct3D 12 device costs about three
/// times the private memory of a Vulkan one (docs/quality/daemon-efficiency.md). Only when no
/// Vulkan adapter exists does it fall back to every backend.
#[must_use]
pub fn wallpaper_gpu_instance() -> wgpu::Instance {
    let vulkan = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::default()
    });
    if vulkan.enumerate_adapters(wgpu::Backends::VULKAN).is_empty() {
        wgpu::Instance::default()
    } else {
        vulkan
    }
}

/// Explicit Windows-host failure; placement uncertainty fails closed before lease issuance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WindowsHostError {
    WrongThread,
    InvalidFrame(ascii_core::Error),
    AdapterUnavailable,
    DeviceRequestFailed,
    DeviceLost,
    SessionUnavailable,
    SecureDesktop,
    ShellUnavailable,
    ProbeRejectedHierarchy {
        status: crate::ProbeStatus,
        reason: crate::ObservationReason,
        summary: crate::HierarchySummary,
    },
    ShellTargetNotFound {
        probe_reason: Option<crate::ObservationReason>,
        probe_summary: Option<crate::HierarchySummary>,
    },
    AmbiguousHierarchy,
    HierarchyBoundExceeded,
    DisplayEnumerationFailed,
    DisplayCapacityExceeded,
    InvalidDisplayBounds,
    DisplayNotFound,
    StaleDisplay,
    AlreadyAttached,
    CapacityExhausted,
    DpiContextUnavailable,
    DpiContextMismatch,
    OwnedWindowInvalid,
    PlacementVerificationFailed,
    SurfaceCreationFailed,
    SurfaceUnsupported,
    FirstFrameNotPresented,
    RecoveryCircuitOpen,
    RecoveryUnavailable,
    RevisionExhausted,
    Win32 {
        operation: &'static str,
        code: u32,
    },
    StyleMutationFailed {
        operation: &'static str,
        code: u32,
        hwnd: usize,
        index: i32,
        is_window_before: bool,
        is_window_after: bool,
        current_pid: u32,
        current_tid: u32,
        owner_pid: u32,
        owner_tid: u32,
        observed_style: isize,
        observed_style_readable: bool,
        api_return: isize,
    },
    CreateWindowFailed {
        kind: &'static str,
        code: u32,
        parent: usize,
        style: u32,
        extended_style: u32,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        stage: u32,
    },
    Renderer(ascii_render::Error),
    Lease(SurfaceLeaseError),
}

impl std::fmt::Display for WindowsHostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongThread => {
                formatter.write_str("Windows host must run on its owning UI thread")
            }
            Self::InvalidFrame(error) => {
                write!(formatter, "invalid initial/presentation frame: {error}")
            }
            Self::AdapterUnavailable => formatter.write_str("no WGPU adapter is available"),
            Self::DeviceRequestFailed => formatter.write_str("WGPU device request failed"),
            Self::DeviceLost => formatter.write_str("WGPU device was lost; surfaces remain hidden"),
            Self::SessionUnavailable => {
                formatter.write_str("the interactive session is unavailable")
            }
            Self::SecureDesktop => formatter.write_str("the active input desktop is not Default"),
            Self::ShellUnavailable => formatter.write_str("Explorer shell is unavailable"),
            Self::ProbeRejectedHierarchy {
                status,
                reason,
                summary,
            } => write!(
                formatter,
                "read-only shell hierarchy probe rejected attach ({status:?}/{reason:?}; shell-owned views {}, Progman parents {}, WorkerW parents {}, other parents {})",
                summary.shell_owned_desktop_view_count,
                summary.desktop_views_parented_by_progman,
                summary.desktop_views_parented_by_workerw,
                summary.desktop_views_with_other_parent,
            ),
            Self::ShellTargetNotFound {
                probe_reason,
                probe_summary,
            } => {
                formatter.write_str(
                    "production shell-target discovery found no supported desktop-view parent",
                )?;
                if let (Some(reason), Some(summary)) = (probe_reason, probe_summary) {
                    write!(
                        formatter,
                        " (read-only probe {reason:?}; shell-owned views {}, Progman parents {}, WorkerW parents {}, other parents {})",
                        summary.shell_owned_desktop_view_count,
                        summary.desktop_views_parented_by_progman,
                        summary.desktop_views_parented_by_workerw,
                        summary.desktop_views_with_other_parent,
                    )?;
                }
                Ok(())
            }
            Self::AmbiguousHierarchy => {
                formatter.write_str("multiple shell desktop-view parents were found")
            }
            Self::HierarchyBoundExceeded => {
                formatter.write_str("bounded shell hierarchy discovery did not complete")
            }
            Self::DisplayEnumerationFailed => {
                formatter.write_str("full display topology enumeration failed")
            }
            Self::DisplayCapacityExceeded => {
                formatter.write_str("display count exceeds the Windows host capacity")
            }
            Self::InvalidDisplayBounds => {
                formatter.write_str("Windows returned invalid physical display bounds")
            }
            Self::DisplayNotFound => {
                formatter.write_str("display identity is not in the current topology")
            }
            Self::StaleDisplay => {
                formatter.write_str("display geometry changed; enumerate outputs again")
            }
            Self::AlreadyAttached => {
                formatter.write_str("display already has an active surface lease")
            }
            Self::CapacityExhausted => {
                formatter.write_str("Windows host surface capacity is exhausted")
            }
            Self::DpiContextUnavailable => {
                formatter.write_str("the shell DPI-awareness context could not be established")
            }
            Self::DpiContextMismatch => {
                formatter.write_str("the host and shell DPI-awareness contexts differ")
            }
            Self::OwnedWindowInvalid => {
                formatter.write_str("the owned HWND or shell parent became stale")
            }
            Self::PlacementVerificationFailed => formatter
                .write_str("hidden attachment verification failed; owned HWND was destroyed"),
            Self::SurfaceCreationFailed => {
                formatter.write_str("WGPU could not create a surface for the owned HWND")
            }
            Self::SurfaceUnsupported => formatter
                .write_str("the selected adapter has no supported sRGB/FIFO surface configuration"),
            Self::FirstFrameNotPresented => {
                formatter.write_str("the first valid frame was not submitted before attachment")
            }
            Self::RecoveryCircuitOpen => formatter.write_str(
                "bounded Explorer recovery is exhausted; call retry_recovery explicitly",
            ),
            Self::RecoveryUnavailable => formatter.write_str(
                "the Windows wallpaper host cannot recover from this fault; restart the app",
            ),
            Self::RevisionExhausted => {
                formatter.write_str("host revision space is exhausted; the adapter failed closed")
            }
            Self::Win32 { operation, code } => {
                write!(formatter, "{operation} failed with Win32 error {code}")
            }
            Self::StyleMutationFailed {
                operation,
                code,
                hwnd,
                index,
                is_window_before,
                is_window_after,
                current_pid,
                current_tid,
                owner_pid,
                owner_tid,
                observed_style,
                observed_style_readable,
                api_return,
            } => write!(
                formatter,
                "{operation} failed with Win32 error {code}; hwnd=0x{hwnd:x}, index={index}, IsWindow(before/after)={is_window_before}/{is_window_after}, current_pid/tid={current_pid}/{current_tid}, owner_pid/tid={owner_pid}/{owner_tid}, observed_style=0x{:x} (readable={observed_style_readable}), api_return=0x{:x}",
                *observed_style as usize, *api_return as usize
            ),
            Self::CreateWindowFailed {
                kind,
                code,
                parent,
                style,
                extended_style,
                left,
                top,
                width,
                height,
                stage,
            } => write!(
                formatter,
                "CreateWindowExW {kind} failed with Win32 error {code}; parent=0x{parent:x}, style=0x{style:08x}, ex_style=0x{extended_style:08x}, bounds=({left},{top},{width},{height}), WM_NCCREATE={}, WM_CREATE={}",
                stage & 1 != 0,
                stage & 2 != 0,
            ),
            Self::Renderer(error) => write!(formatter, "renderer failed: {error}"),
            Self::Lease(error) => write!(formatter, "surface lease failed: {error:?}"),
        }
    }
}

impl std::error::Error for WindowsHostError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DisplayRecord {
    native: native::NativeMonitor,
    info: DisplayInfo,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DesiredDisplay {
    device_name: [u16; 32],
    info: DisplayInfo,
}

/// The drawable behind one surface window.
enum SurfaceTarget {
    Gpu {
        surface: Option<wgpu::Surface<'static>>,
        configuration: wgpu::SurfaceConfiguration,
    },
    Software {
        surface: native::SoftwareSurface,
        canvas: ascii_render::SoftwareCanvas,
    },
}

struct HostedSurface {
    /// Declared before `window`: the drawable is released before its HWND.
    target: SurfaceTarget,
    window: native::Window,
    identity: u64,
    revision: u64,
    display: DisplayInfo,
    device_name: [u16; 32],
    shell_hierarchy: native::ShellHierarchy,
    /// Consecutive presents that needed an in-place swapchain reconfigure.
    reconfigure_streak: u8,
}

impl HostedSurface {
    /// Forgets the drawn contents so the next present redraws every pixel.
    fn invalidate_content(&mut self) {
        if let SurfaceTarget::Software { canvas, .. } = &mut self.target {
            canvas.invalidate();
        }
    }
}

impl Drop for HostedSurface {
    fn drop(&mut self) {
        // Raw WGPU surfaces must be released before their borrowed Win32 HWND is destroyed.
        if let SurfaceTarget::Gpu { surface, .. } = &mut self.target {
            surface.take();
        }
    }
}

/// The GPU presenter of a [`WallpaperPresentation::Gpu`] host.
struct GpuPresenter {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: Arc<wgpu::Device>,
    renderer: ascii_render::Renderer,
}

/// The frame drawer shared by every surface of a host.
enum Presenter {
    Gpu(Box<GpuPresenter>),
    Software {
        glyphs: Arc<ascii_render::SoftwareGlyphs>,
        budget: Budget,
    },
}

impl Presenter {
    /// Forgets cached GPU frame state, so the next present redraws (software surfaces track
    /// their own contents; see [`HostedSurface::invalidate_content`]).
    fn invalidate(&mut self) {
        if let Self::Gpu(gpu) = self {
            gpu.renderer.invalidate();
        }
    }

    /// Draws `frame` into one hosted surface and presents it.
    fn present(
        &mut self,
        frame: &AsciiFrame,
        hosted: &mut HostedSurface,
        cancellation: &CancellationToken,
    ) -> Result<ascii_render::PresentOutcome, ascii_render::Error> {
        match self {
            Self::Gpu(gpu) => gpu.renderer.present(frame, &render_target(hosted, None)),
            Self::Software { budget, .. } => {
                let SurfaceTarget::Software { surface, canvas } = &mut hosted.target else {
                    unreachable!("every surface is created by its host's presenter");
                };
                let damage =
                    canvas.render(frame, true, surface.pixels_mut(), budget, cancellation)?;
                if damage.is_empty() {
                    return Ok(ascii_render::PresentOutcome::Skipped(
                        ascii_render::SkippedReason::Unchanged,
                    ));
                }
                if surface.blit(damage).is_err() {
                    // The window no longer shows these pixels: redraw everything into a new one.
                    canvas.invalidate();
                    return Ok(ascii_render::PresentOutcome::Recoverable(
                        ascii_render::RecoverableReason::SurfaceLost,
                    ));
                }
                Ok(ascii_render::PresentOutcome::Presented { suboptimal: false })
            }
        }
    }

    /// Creates the drawable for a new surface window.
    fn create_target(
        &self,
        window: &native::Window,
        display: &DisplayInfo,
    ) -> Result<SurfaceTarget, WindowsHostError> {
        match self {
            Self::Gpu(gpu) => {
                let nonzero_hwnd = NonZeroIsize::new(window.raw_handle())
                    .ok_or(WindowsHostError::SurfaceCreationFailed)?;
                let raw_window_handle =
                    RawWindowHandle::Win32(Win32WindowHandle::new(nonzero_hwnd));
                let raw_display_handle = RawDisplayHandle::Windows(WindowsDisplayHandle::new());
                // SAFETY: `HostedSurface` owns this HWND and explicitly drops the WGPU surface
                // before the HWND. The raw handles remain valid until after surface destruction;
                // no handle escapes.
                let surface: wgpu::Surface<'static> = unsafe {
                    gpu.instance
                        .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                            raw_display_handle,
                            raw_window_handle,
                        })
                }
                .map_err(|_| WindowsHostError::SurfaceCreationFailed)?;
                let configuration = surface_configuration(&surface, &gpu.adapter, display)?;
                surface.configure(&gpu.device, &configuration);
                Ok(SurfaceTarget::Gpu {
                    surface: Some(surface),
                    configuration,
                })
            }
            Self::Software { glyphs, budget } => {
                validate_surface_extent(
                    display.width_px,
                    display.height_px,
                    ascii_render::MAX_TARGET_EXTENT,
                )?;
                let canvas = ascii_render::SoftwareCanvas::new(
                    Arc::clone(glyphs),
                    display.width_px,
                    display.height_px,
                    budget,
                )
                .map_err(|error| WindowsHostError::Renderer(error.into()))?;
                let surface =
                    native::SoftwareSurface::new(window, display.width_px, display.height_px)
                        .map_err(|_| WindowsHostError::SurfaceCreationFailed)?;
                Ok(SurfaceTarget::Software { surface, canvas })
            }
        }
    }
}

struct ActiveSurface {
    lease: SurfaceLease,
    hosted: HostedSurface,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionCheck {
    Poll,
    Present,
    Fresh,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AttachmentCheckpoint {
    BeforeHiddenFrame,
    BeforeReveal,
    AfterReveal,
    BeforePublish,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecoveryCircuit {
    Closed,
    RetryRequired,
    Terminal,
}

#[derive(Default)]
struct RecoverySchedule {
    failures: u8,
    next: Option<Instant>,
}

impl RecoverySchedule {
    fn schedule(&mut self, now: Instant, immediate: bool) {
        if immediate {
            self.next = Some(now);
        } else if self.next.is_none() {
            self.next = Some(now + recovery_delay(self.failures));
        }
    }

    fn take_due(&mut self, now: Instant) -> bool {
        if self.next.is_some_and(|next| next <= now) {
            self.next = None;
            true
        } else {
            false
        }
    }

    fn record_failure(&mut self, now: Instant) -> bool {
        self.failures += 1;
        let exhausted = self.failures >= MAX_RECOVERY_ATTEMPTS;
        self.next = (!exhausted).then(|| now + recovery_delay(self.failures));
        exhausted
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReplacementStep<L> {
    Present(L),
    Validate,
    Restore(L),
}

// No state is committed here. Every failed or stale attempt visits every original lease for
// rollback; the caller retires surfaces when a rollback cannot be confirmed.
fn replacement_sequence<L: Copy, E>(
    leases: &[L],
    mut step: impl FnMut(ReplacementStep<L>) -> Result<bool, E>,
) -> (Result<bool, E>, bool) {
    let mut result = Ok(true);
    for &lease in leases {
        result = step(ReplacementStep::Present(lease));
        if !matches!(result, Ok(true)) {
            break;
        }
    }
    if matches!(result, Ok(true)) {
        result = step(ReplacementStep::Validate);
    }
    if matches!(result, Ok(true)) {
        return (result, true);
    }
    let mut restored = true;
    for &lease in leases {
        if !matches!(step(ReplacementStep::Restore(lease)), Ok(true)) {
            restored = false;
        }
    }
    (result, restored)
}

/// Experimental Windows adapter for a bounded Explorer wallpaper-surface lifecycle.
///
/// Construction creates only a hidden controller window. Wallpaper HWNDs are created as hidden,
/// disabled, nonactivating layered children of Progman during `attach`, rendered once, then
/// positioned after DefView and before the unique WorkerW and structurally verified before reveal.
/// This structural check is not visual/manual acceptance evidence; the host remains experimental
/// until the documented Windows session gates have been exercised on a named machine.
pub struct WindowsHost {
    owner_thread: ThreadId,
    started_at: Instant,
    class: native::WindowClass,
    controller: Option<native::Window>,
    session_notifications_registered: bool,
    taskbar_created_message: u32,
    presenter: Presenter,
    device_status: ascii_render::DeviceStatus,
    current_frame: Arc<AsciiFrame>,
    cancellation: Arc<CancellationToken>,
    events: HostEventQueue,
    leases: SurfaceLeaseRegistry<MAX_WINDOWS_HOST_DISPLAYS>,
    surfaces: [Option<ActiveSurface>; MAX_WINDOWS_HOST_DISPLAYS],
    desired: [Option<DesiredDisplay>; MAX_WINDOWS_HOST_DISPLAYS],
    displays: [Option<DisplayRecord>; MAX_WINDOWS_HOST_DISPLAYS],
    display_count: usize,
    topology_available: bool,
    topology_revision: u64,
    next_surface_identity: u64,
    shell_process: Option<native::ShellProcess>,
    session_blocked: bool,
    session_notifications: native::SessionNotifications,
    last_session_check: Option<Instant>,
    last_hierarchy_check: Instant,
    hierarchy_watch: HierarchyWatch,
    last_topology_check: Instant,
    recovery_schedule: RecoverySchedule,
    recovery_circuit: RecoveryCircuit,
    last_half_open_probe: Instant,
    placement: SurfacePlacement,
    measurement_outputs: usize,
    _not_send_or_sync: PhantomData<Rc<()>>,
}

impl WindowsHost {
    /// Requests a WGPU device and creates the hidden session controller on the caller's UI thread.
    /// No wallpaper surface is created until `attach` is called.
    pub async fn new(config: WindowsHostConfig) -> Result<Self, WindowsHostError> {
        let owner_thread = std::thread::current().id();
        query_session()?;
        check_cancellation(&config.cancellation)?;
        let glyph_count = u32::try_from(config.glyph_table.glyphs().len())
            .map_err(|_| WindowsHostError::InvalidFrame(ascii_core::Error::SizeOverflow))?;
        validate_frame(
            &config.initial_frame,
            GlyphTableId::new(*config.glyph_table.fingerprint()),
            glyph_count,
            &config.budget,
            &config.cancellation,
        )
        .map_err(WindowsHostError::InvalidFrame)?;

        let instance_id =
            next_identifier(&NEXT_HOST_ID).ok_or(WindowsHostError::RevisionExhausted)?;
        let host_identity = HostIdentity::new(
            "ascii-platform.windows-explorer",
            AdapterVersion {
                major: 1,
                minor: 0,
                patch: 0,
            },
            instance_id,
        )
        .ok_or(WindowsHostError::RevisionExhausted)?;
        let leases = SurfaceLeaseRegistry::new(host_identity, HostRestrictions::empty())
            .map_err(WindowsHostError::Lease)?;
        let class =
            native::WindowClass::register(format!("AsciiWall.WindowsHost.{instance_id:016x}"))
                .map_err(map_native)?;
        let controller = class.create_controller().map_err(map_native)?;
        let device_status = ascii_render::DeviceStatus::new();
        let presenter = match config.presentation {
            WallpaperPresentation::Gpu => Presenter::Gpu(Box::new(
                Self::gpu_presenter(&config, &controller, owner_thread, &device_status).await?,
            )),
            WallpaperPresentation::Software => Presenter::Software {
                glyphs: Arc::new(
                    ascii_render::SoftwareGlyphs::new(
                        Arc::clone(&config.glyph_table),
                        &config.budget,
                        &config.cancellation,
                    )
                    .map_err(|error| WindowsHostError::Renderer(error.into()))?,
                ),
                budget: config.budget,
            },
        };
        check_cancellation(&config.cancellation)?;
        let taskbar_created_message = native::register_taskbar_created().map_err(map_native)?;
        let session_notifications = native::session_notifications();
        native::register_session_notifications(controller.hwnd()).map_err(map_native)?;

        let now = Instant::now();
        let mut host = Self {
            owner_thread,
            started_at: now,
            class,
            controller: Some(controller),
            session_notifications_registered: true,
            taskbar_created_message,
            presenter,
            device_status,
            current_frame: config.initial_frame,
            cancellation: config.cancellation,
            events: HostEventQueue::new(),
            leases,
            surfaces: std::array::from_fn(|_| None),
            desired: [None; MAX_WINDOWS_HOST_DISPLAYS],
            displays: [None; MAX_WINDOWS_HOST_DISPLAYS],
            display_count: 0,
            topology_available: false,
            topology_revision: 0,
            next_surface_identity: 1,
            shell_process: None,
            session_blocked: false,
            session_notifications,
            last_session_check: None,
            last_hierarchy_check: now,
            hierarchy_watch: HierarchyWatch::default(),
            last_topology_check: now,
            recovery_schedule: RecoverySchedule::default(),
            recovery_circuit: RecoveryCircuit::Closed,
            last_half_open_probe: now,
            placement: config.placement,
            measurement_outputs: config.measurement_outputs,
            _not_send_or_sync: PhantomData,
        };
        host.set_health(HostHealth::Starting);
        host.set_lock_capability(None);
        host.set_health(HostHealth::Degraded);
        host.check_session(SessionCheck::Fresh)?;
        host.refresh_topology(false)?;
        check_cancellation(&host.cancellation)?;
        Ok(host)
    }

    /// Requests the wgpu device of a [`WallpaperPresentation::Gpu`] host, choosing the adapter
    /// with a temporary surface on the hidden controller window.
    async fn gpu_presenter(
        config: &WindowsHostConfig,
        controller: &native::Window,
        owner_thread: ThreadId,
        device_status: &ascii_render::DeviceStatus,
    ) -> Result<GpuPresenter, WindowsHostError> {
        let instance = wallpaper_gpu_instance();
        let bootstrap_hwnd = NonZeroIsize::new(controller.raw_handle())
            .ok_or(WindowsHostError::SurfaceCreationFailed)?;
        let bootstrap_window_handle =
            RawWindowHandle::Win32(Win32WindowHandle::new(bootstrap_hwnd));
        let bootstrap_display_handle = RawDisplayHandle::Windows(WindowsDisplayHandle::new());
        // SAFETY: the hidden controller HWND remains owned by `controller` while the temporary
        // WGPU surface is alive. The surface is explicitly dropped before either handle owner.
        let bootstrap_surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: bootstrap_display_handle,
                raw_window_handle: bootstrap_window_handle,
            })
        }
        .map_err(|_| WindowsHostError::SurfaceCreationFailed)?;
        let adapter_result = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: WALLPAPER_POWER_PREFERENCE,
                force_fallback_adapter: false,
                compatible_surface: Some(&bootstrap_surface),
            })
            .await;
        check_cancellation(&config.cancellation)?;
        let adapter = adapter_result.ok_or(WindowsHostError::AdapterUnavailable)?;
        if std::thread::current().id() != owner_thread {
            return Err(WindowsHostError::WrongThread);
        }
        let mut required_limits = wgpu::Limits::downlevel_defaults();
        required_limits.max_texture_dimension_2d = adapter.limits().max_texture_dimension_2d;
        // APP-001: the Direct3D 12 backend (the fallback) sizes its one shader-visible
        // CBV/SRV/UAV heap from this limit; the default of 1,000,000 descriptors commits tens of
        // megabytes before the first frame. The wallpaper binds a few descriptors per output.
        required_limits.max_non_sampler_bindings = WALLPAPER_MAX_NON_SAMPLER_BINDINGS;
        let device_result = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    label: Some("AsciiWall Windows wallpaper host"),
                    required_features: wgpu::Features::empty(),
                    required_limits,
                },
                None,
            )
            .await;
        check_cancellation(&config.cancellation)?;
        let (device, queue) = device_result.map_err(|_| WindowsHostError::DeviceRequestFailed)?;
        drop(bootstrap_surface);
        if std::thread::current().id() != owner_thread {
            return Err(WindowsHostError::WrongThread);
        }
        let device = Arc::new(device);
        let queue = Arc::new(queue);
        let lost_status = device_status.clone();
        device.set_device_lost_callback(move |_reason, _message| lost_status.mark_lost());
        let renderer = ascii_render::Renderer::new(
            device.clone(),
            queue,
            Arc::clone(&config.glyph_table),
            config.budget,
            config.cancellation.clone(),
            device_status.clone(),
        );
        Ok(GpuPresenter {
            instance,
            adapter,
            device,
            renderer,
        })
    }

    /// Re-enumerates the complete physical topology; message dimensions are never treated as
    /// authoritative. A changed topology retires/rebuilds affected owned surfaces.
    pub fn displays(&mut self) -> Result<DisplaySnapshot, WindowsHostError> {
        self.ensure_owner_thread()?;
        self.check_session(SessionCheck::Fresh)?;
        self.refresh_topology(true)?;
        Ok(self.display_snapshot())
    }

    /// Creates and leases a rendered surface only after hidden-frame, DPI, parent, Z-order, and
    /// nonactivation checks succeed. A failure destroys only the HWND created for this attempt.
    pub fn attach(&mut self, display: &DisplayInfo) -> Result<SurfaceLease, WindowsHostError> {
        self.ensure_owner_thread()?;
        self.attach_internal(display, true)
    }

    /// Presents a current immutable frame against the exact active lease. The `Arc` is retained as
    /// the recovery frame; callers cannot leave Explorer recovery rendering an older scene.
    /// `HostAdapter::poll` must keep the session connectivity observation fresh.
    pub fn present(
        &mut self,
        lease: SurfaceLease,
        frame: Arc<AsciiFrame>,
    ) -> Result<ascii_render::PresentOutcome, WindowsHostError> {
        self.present_with_overlay(lease, frame, None)
    }

    /// Presents an optional lease-local overlay, retaining only the shared base as the recovery
    /// frame. New or recreated surfaces must not inherit another output's transient content.
    pub fn present_with_overlay(
        &mut self,
        lease: SurfaceLease,
        base: Arc<AsciiFrame>,
        overlay: Option<&AsciiFrame>,
    ) -> Result<ascii_render::PresentOutcome, WindowsHostError> {
        self.present_internal(lease, base, overlay, true)
    }

    /// Presents a replacement on every current lease before retaining it for recovery.
    ///
    /// A rejected or failed attempt retains the previous recovery frame and attempts to redraw it
    /// on every still-active lease. If rollback cannot be confirmed, affected surfaces are retired
    /// for normal host recovery. `false` means no replacement was committed. A successful return
    /// confirms native present calls, not compositor visibility or saved assignment persistence.
    pub fn present_replacement(
        &mut self,
        leases: &[SurfaceLease],
        replacement: Arc<AsciiFrame>,
    ) -> Result<bool, WindowsHostError> {
        self.ensure_owner_thread()?;
        self.check_session(SessionCheck::Present)?;
        if !self.matches_active_leases(leases) {
            return Ok(false);
        }
        let previous = Arc::clone(&self.current_frame);
        let (result, rollback_complete) = replacement_sequence(leases, |step| match step {
            ReplacementStep::Validate => {
                self.check_session(SessionCheck::Present)?;
                check_cancellation(&self.cancellation)?;
                if self.device_status.is_lost() {
                    self.fail_device();
                    return Err(WindowsHostError::DeviceLost);
                }
                Ok(self.matches_active_leases(leases))
            }
            ReplacementStep::Present(lease) | ReplacementStep::Restore(lease) => {
                if !self
                    .surfaces
                    .iter()
                    .flatten()
                    .any(|active| active.lease == lease)
                {
                    return Ok(false);
                }
                let frame = match step {
                    ReplacementStep::Present(_) => &replacement,
                    ReplacementStep::Restore(_) => &previous,
                    ReplacementStep::Validate => unreachable!(),
                };
                // A transition and its rollback require actual presents, not cache hits.
                self.invalidate_rendering();
                Ok(matches!(
                    self.present_internal(lease, Arc::clone(frame), None, false)?,
                    ascii_render::PresentOutcome::Presented { suboptimal: false }
                ))
            }
        });
        if matches!(result, Ok(true)) {
            self.current_frame = replacement;
            return Ok(true);
        }
        if !rollback_complete && !self.session_blocked && !self.device_status.is_lost() {
            self.invalidate_shell();
        }
        result
    }

    fn matches_active_leases(&self, leases: &[SurfaceLease]) -> bool {
        !leases.is_empty()
            && leases.len() == self.surfaces.iter().flatten().count()
            && leases.iter().enumerate().all(|(index, &lease)| {
                !leases[..index].contains(&lease)
                    && self.surfaces.iter().flatten().any(|active| {
                        active.lease == lease
                            && self
                                .leases
                                .validate_present(lease, active.hosted.display.identity)
                                .is_ok()
                    })
            })
    }

    fn present_internal(
        &mut self,
        lease: SurfaceLease,
        base: Arc<AsciiFrame>,
        overlay: Option<&AsciiFrame>,
        update_recovery: bool,
    ) -> Result<ascii_render::PresentOutcome, WindowsHostError> {
        self.ensure_owner_thread()?;
        self.check_session(SessionCheck::Present)?;
        if self.cancellation.is_cancelled() {
            return Err(WindowsHostError::InvalidFrame(ascii_core::Error::Cancelled));
        }
        if self.device_status.is_lost() {
            self.fail_device();
            return Err(WindowsHostError::DeviceLost);
        }
        let Some(index) = self
            .surfaces
            .iter()
            .position(|entry| entry.as_ref().is_some_and(|active| active.lease == lease))
        else {
            return Err(WindowsHostError::Lease(SurfaceLeaseError::RetiredLease));
        };
        let display_identity = self.surfaces[index]
            .as_ref()
            .ok_or(WindowsHostError::Lease(SurfaceLeaseError::RetiredLease))?
            .hosted
            .display
            .identity;
        self.leases
            .validate_present(lease, display_identity)
            .map_err(WindowsHostError::Lease)?;
        let placement = match self.surfaces[index].as_ref() {
            None => native::PresentPlacement::Lost,
            // A measurement surface has no shell parent to verify.
            Some(_) if self.placement == SurfacePlacement::CloakedMeasurement => {
                native::PresentPlacement::Verified
            }
            Some(active) => active
                .hosted
                .window
                .present_placement(&active.hosted.shell_hierarchy),
        };
        match placement {
            native::PresentPlacement::Verified => {}
            // Still a live child of the attached parent: keep drawing into it and let the next
            // poll repair the slot in place. Hiding here is what flashed the system wallpaper.
            native::PresentPlacement::Drifted => self.hierarchy_watch.force(),
            native::PresentPlacement::Lost => {
                self.invalidate_shell();
                return Err(WindowsHostError::PlacementVerificationFailed);
            }
        }
        let result = {
            let active = self.surfaces[index]
                .as_mut()
                .expect("active surface was verified above");
            self.presenter.present(
                overlay.unwrap_or(&base),
                &mut active.hosted,
                &self.cancellation,
            )
        };
        let _ = check_render_device(&result, || self.fail_device());
        let outcome = result.map_err(WindowsHostError::Renderer)?;
        if update_recovery {
            self.current_frame = base;
        }
        match outcome {
            // A lost surface must be recreated (ascii-render's own recovery contract).
            ascii_render::PresentOutcome::Recoverable(
                ascii_render::RecoverableReason::SurfaceLost,
            ) => {
                self.retire_for_recovery(index, SurfaceRetirementReason::SurfaceRecreated);
                self.invalidate_rendering();
                self.schedule_recovery(true);
            }
            // Outdated or suboptimal only needs a reconfigure of the still-valid surface.
            ascii_render::PresentOutcome::Recoverable(
                ascii_render::RecoverableReason::SurfaceOutdated,
            )
            | ascii_render::PresentOutcome::Presented { suboptimal: true } => {
                self.invalidate_rendering();
                let reconfigured = self.surfaces[index].as_mut().is_some_and(|active| {
                    let hosted = &mut active.hosted;
                    hosted.reconfigure_streak = hosted.reconfigure_streak.saturating_add(1);
                    if hosted.reconfigure_streak > MAX_IN_PLACE_RECONFIGURES {
                        return false;
                    }
                    // The HWND keeps its size, so the same configuration is valid again; the
                    // window and its last frame stay on screen while the swapchain is rebuilt.
                    if let (
                        SurfaceTarget::Gpu {
                            surface: Some(surface),
                            configuration,
                        },
                        Presenter::Gpu(gpu),
                    ) = (&hosted.target, &self.presenter)
                    {
                        surface.configure(&gpu.device, configuration);
                    }
                    true
                });
                if !reconfigured {
                    self.retire_for_recovery(index, SurfaceRetirementReason::SurfaceRecreated);
                    self.schedule_recovery(true);
                }
            }
            ascii_render::PresentOutcome::Presented { suboptimal: false } => {
                if let Some(active) = self.surfaces[index].as_mut() {
                    active.hosted.reconfigure_streak = 0;
                }
            }
            _ => {}
        }
        Ok(outcome)
    }

    /// Retires a lease before destroying its owned WGPU surface and HWND.
    pub fn detach(&mut self, lease: SurfaceLease) -> Result<(), WindowsHostError> {
        self.ensure_owner_thread()?;
        let index = self
            .surfaces
            .iter()
            .position(|entry| entry.as_ref().is_some_and(|active| active.lease == lease))
            .ok_or(WindowsHostError::Lease(SurfaceLeaseError::RetiredLease))?;
        let active = self.surfaces[index].take().expect("located active surface");
        let retired = self.leases.retire(lease).map_err(WindowsHostError::Lease)?;
        self.remove_desired(active.hosted.device_name);
        active.hosted.window.hide();
        self.queue_event(HostEvent::SurfaceRetired {
            lease: retired,
            reason: SurfaceRetirementReason::DisplayDetached,
        })?;
        drop(active);
        if self.surfaces.iter().all(Option::is_none) {
            self.shell_process = None;
        }
        Ok(())
    }

    /// Whether bounded shell recovery is exhausted and requires an explicit controller action.
    /// A terminal device/adapter fault is not eligible for retry in the existing host.
    #[must_use]
    pub fn recovery_retry_required(&self) -> bool {
        self.recovery_circuit == RecoveryCircuit::RetryRequired
    }

    /// Resets bounded Explorer and topology recovery after an explicit controller action.
    pub fn retry_recovery(&mut self) -> Result<(), WindowsHostError> {
        self.ensure_owner_thread()?;
        match self.recovery_circuit {
            RecoveryCircuit::Closed => return Ok(()),
            RecoveryCircuit::Terminal => return Err(WindowsHostError::RecoveryUnavailable),
            RecoveryCircuit::RetryRequired => {}
        }
        self.check_session(SessionCheck::Fresh)?;
        if self.recovery_circuit == RecoveryCircuit::Terminal || self.device_status.is_lost() {
            self.fail_device();
            return Err(WindowsHostError::RecoveryUnavailable);
        }
        self.set_wallpaper_capability(CapabilityAvailability::TemporarilyUnavailable)?;
        self.recovery_schedule = RecoverySchedule::default();
        self.recovery_circuit = RecoveryCircuit::Closed;
        if self.topology_available && self.desired.iter().all(Option::is_none) {
            self.set_health(HostHealth::Degraded);
        } else {
            self.schedule_recovery(true);
        }
        Ok(())
    }

    fn attach_internal(
        &mut self,
        display: &DisplayInfo,
        remember: bool,
    ) -> Result<SurfaceLease, WindowsHostError> {
        self.attach_with_checkpoints(display, remember, |host, _, _| {
            host.check_session(SessionCheck::Fresh)
        })
    }

    fn attach_with_checkpoints(
        &mut self,
        display: &DisplayInfo,
        remember: bool,
        mut checkpoint: impl FnMut(
            &mut Self,
            &native::Window,
            AttachmentCheckpoint,
        ) -> Result<(), WindowsHostError>,
    ) -> Result<SurfaceLease, WindowsHostError> {
        self.check_session(SessionCheck::Poll)?;
        if !matches!(
            self.leases.capabilities().health(),
            HostHealth::Healthy | HostHealth::Degraded
        ) {
            return Err(WindowsHostError::Lease(
                SurfaceLeaseError::HostNotPresentable,
            ));
        }
        if !self.topology_available {
            return Err(WindowsHostError::DisplayEnumerationFailed);
        }
        if self.recovery_circuit != RecoveryCircuit::Closed {
            return Err(WindowsHostError::RecoveryCircuitOpen);
        }
        if self.device_status.is_lost() {
            self.fail_device();
            return Err(WindowsHostError::DeviceLost);
        }
        if self.cancellation.is_cancelled() {
            return Err(WindowsHostError::InvalidFrame(ascii_core::Error::Cancelled));
        }
        let display_record = self
            .display_records()
            .find(|record| record.info.identity == display.identity)
            .copied()
            .ok_or(WindowsHostError::DisplayNotFound)?;
        if display_record.info != *display {
            return Err(WindowsHostError::StaleDisplay);
        }
        if self
            .surfaces
            .iter()
            .flatten()
            .any(|active| active.hosted.display.identity == display.identity)
        {
            return Err(WindowsHostError::AlreadyAttached);
        }
        let Some(slot) = self.surfaces.iter().position(Option::is_none) else {
            return Err(WindowsHostError::CapacityExhausted);
        };
        if remember
            && self.desired.iter().all(Option::is_some)
            && self
                .desired
                .iter()
                .flatten()
                .all(|desired| desired.device_name != display_record.native.device_name)
        {
            return Err(WindowsHostError::CapacityExhausted);
        }
        if self.placement == SurfacePlacement::CloakedMeasurement {
            return self.attach_measurement(display_record, slot, remember);
        }
        let report = crate::probe_host();
        let observation = report.hierarchy.observation;
        let summary = report.hierarchy.summary;
        let retained_alive = self
            .shell_process
            .as_ref()
            .map(native::ShellProcess::is_alive);
        check_attachment_shell_result(
            validate_attach_probe(observation, summary),
            retained_alive,
            || self.invalidate_shell(),
        )?;

        check_cancellation(&self.cancellation)?;
        self.check_session(SessionCheck::Fresh)?;
        let existing_owned = self.owned_windows(None);
        let target = native::discover_shell_target_for_attach(&existing_owned, &self.cancellation);
        let known_alive = discovery_process_alive(&target, || {
            self.shell_process
                .as_ref()
                .map(native::ShellProcess::is_alive)
        });
        let target = check_attachment_shell_result(
            target.map_err(|error| map_native_after_probe(error, observation, summary)),
            known_alive,
            || self.invalidate_shell(),
        )?;
        self.check_attachment_shell(&target.process, Ok(()))?;
        if self.shell_process.as_ref().is_some_and(|current| {
            current.process_id() != target.hierarchy.process_id
                || self.surfaces.iter().flatten().any(|active| {
                    !same_shell_parent(&active.hosted.shell_hierarchy, &target.hierarchy)
                })
        }) {
            self.invalidate_shell();
            return Err(WindowsHostError::ShellUnavailable);
        }
        // Explorer may have recreated its WorkerW or DefView since the last inspection while the
        // parent stayed the same: the live surfaces adopt the fresh slot instead of a rebuild.
        for active in self.surfaces.iter_mut().flatten() {
            active.hosted.shell_hierarchy = target.hierarchy;
        }
        if self.surfaces.iter().any(Option::is_some) {
            // Re-seat live surfaces in the fresh slot so the band check below sees them there.
            let owned_windows = self.owned_windows(None);
            let _ = native::repair_placement(&target.hierarchy, &owned_windows);
        }
        let window = self
            .class
            .create_surface_window(
                &target.hierarchy,
                display_record.info.left_px,
                display_record.info.top_px,
                display_record.info.width_px,
                display_record.info.height_px,
            )
            .map_err(map_native);
        let window = self.check_attachment_shell(&target.process, window)?;
        let drawable = self.presenter.create_target(&window, &display_record.info);
        let drawable = self.check_attachment_shell(&target.process, drawable)?;
        let surface_identity = self.allocate_surface_identity()?;
        let mut hosted = HostedSurface {
            target: drawable,
            window,
            identity: surface_identity,
            revision: 1,
            display: display_record.info,
            device_name: display_record.native.device_name,
            shell_hierarchy: target.hierarchy,
            reconfigure_streak: 0,
        };
        checkpoint(
            self,
            &hosted.window,
            AttachmentCheckpoint::BeforeHiddenFrame,
        )?;
        let first_outcome =
            self.presenter
                .present(&self.current_frame, &mut hosted, &self.cancellation);
        self.check_attachment_device(&hosted.window, &first_outcome)?;
        if let Err(error) = check_cancellation(&self.cancellation) {
            hosted.window.hide();
            return Err(error);
        }
        self.check_attachment_shell(&target.process, require_attachment_frame(first_outcome))?;

        let placement = hosted
            .window
            .attach_to(
                &target.hierarchy,
                display_record.info.left_px,
                display_record.info.top_px,
                display_record.info.width_px,
                display_record.info.height_px,
            )
            .and_then(|()| {
                let owned_windows = self.owned_windows(Some(&hosted.window));
                hosted
                    .window
                    .verify_hidden_placement(&target.hierarchy, &owned_windows)?;
                let revalidated = native::discover_shell_target_read_only(&owned_windows)?;
                if revalidated.hierarchy != target.hierarchy {
                    return Err(native::NativeError::PlacementVerificationFailed);
                }
                Ok(())
            });
        let known_alive = discovery_process_alive(&placement, || Some(target.process.is_alive()));
        check_attachment_shell_result(placement.map_err(map_native), known_alive, || {
            self.invalidate_shell();
        })?;
        if let Err(error) = check_cancellation(&self.cancellation) {
            hosted.window.hide();
            return Err(error);
        }
        checkpoint(self, &hosted.window, AttachmentCheckpoint::BeforeReveal)?;

        check_cancellation(&self.cancellation)?;
        self.check_attachment_shell(&target.process, Ok(()))?;
        let owned_windows = self.owned_windows(Some(&hosted.window));
        let reveal_result = hosted
            .window
            .show_no_activate(&target.hierarchy, &owned_windows);
        let session = checkpoint(self, &hosted.window, AttachmentCheckpoint::AfterReveal);
        if let Err(error) = session.and_then(|()| check_cancellation(&self.cancellation)) {
            hosted.window.hide();
            return Err(error);
        }
        if let Err(error) =
            self.check_attachment_shell(&target.process, reveal_result.map_err(map_native))
        {
            hosted.window.hide();
            return Err(error);
        }
        // The initial frame was presented while this HWND was hidden. Force a redraw now
        // that it is visible; otherwise the renderer's static-frame cache can skip it.
        self.invalidate_rendering();
        hosted.invalidate_content();
        let visible_outcome =
            self.presenter
                .present(&self.current_frame, &mut hosted, &self.cancellation);
        self.check_attachment_device(&hosted.window, &visible_outcome)?;
        let session = checkpoint(self, &hosted.window, AttachmentCheckpoint::BeforePublish);
        if let Err(error) = session.and_then(|()| check_cancellation(&self.cancellation)) {
            hosted.window.hide();
            return Err(error);
        }
        if let Err(error) =
            self.check_attachment_shell(&target.process, require_attachment_frame(visible_outcome))
        {
            hosted.window.hide();
            return Err(error);
        }
        // Do not register a provisional lease: a session loss during native window work
        // must retire the published leases only, not emit retirement for an unknown lease.
        let lease = match self.leases.attach(display_record.info.identity) {
            Ok(lease) => lease,
            Err(error) => {
                hosted.window.hide();
                return Err(WindowsHostError::Lease(error));
            }
        };
        if let Err(error) = self.set_wallpaper_capability(CapabilityAvailability::Available) {
            hosted.window.hide();
            let _ = self.leases.retire(lease);
            return Err(error);
        }
        if self.shell_process.is_none() {
            self.shell_process = Some(target.process);
        }
        self.surfaces[slot] = Some(ActiveSurface { lease, hosted });
        if remember
            && let Err(error) = self.remember_desired(DesiredDisplay {
                device_name: display_record.native.device_name,
                info: display_record.info,
            })
        {
            self.retire_for_recovery(slot, SurfaceRetirementReason::AdapterShutdown);
            return Err(error);
        }
        self.set_health(HostHealth::Healthy);
        if let Err(error) = self.queue_event(HostEvent::SurfaceAttached(lease)) {
            self.fail_device();
            return Err(error);
        }
        Ok(lease)
    }

    /// APP-001: attaches a cloaked measurement surface. It runs the same surface configuration,
    /// hidden first frame, lease and event publication as a wallpaper attach, without any shell
    /// probe or placement step.
    fn attach_measurement(
        &mut self,
        display_record: DisplayRecord,
        slot: usize,
        remember: bool,
    ) -> Result<SurfaceLease, WindowsHostError> {
        check_cancellation(&self.cancellation)?;
        let info = display_record.info;
        let window = self
            .class
            .create_measurement_window(info.left_px, info.top_px, info.width_px, info.height_px)
            .map_err(map_native)?;
        let drawable = self.presenter.create_target(&window, &info)?;
        let surface_identity = self.allocate_surface_identity()?;
        let mut hosted = HostedSurface {
            target: drawable,
            window,
            identity: surface_identity,
            revision: 1,
            display: info,
            device_name: display_record.native.device_name,
            shell_hierarchy: native::ShellHierarchy::detached(),
            reconfigure_streak: 0,
        };
        self.invalidate_rendering();
        let first = self
            .presenter
            .present(&self.current_frame, &mut hosted, &self.cancellation);
        self.check_attachment_device(&hosted.window, &first)?;
        require_attachment_frame(first)?;
        let lease = self
            .leases
            .attach(info.identity)
            .map_err(WindowsHostError::Lease)?;
        if let Err(error) = self.set_wallpaper_capability(CapabilityAvailability::Available) {
            let _ = self.leases.retire(lease);
            return Err(error);
        }
        self.surfaces[slot] = Some(ActiveSurface { lease, hosted });
        if remember
            && let Err(error) = self.remember_desired(DesiredDisplay {
                device_name: display_record.native.device_name,
                info,
            })
        {
            self.retire_for_recovery(slot, SurfaceRetirementReason::AdapterShutdown);
            return Err(error);
        }
        self.set_health(HostHealth::Healthy);
        if let Err(error) = self.queue_event(HostEvent::SurfaceAttached(lease)) {
            self.fail_device();
            return Err(error);
        }
        Ok(lease)
    }

    fn check_attachment_device(
        &mut self,
        window: &native::Window,
        outcome: &Result<ascii_render::PresentOutcome, ascii_render::Error>,
    ) -> Result<(), WindowsHostError> {
        check_render_device(outcome, || {
            window.hide();
            self.fail_device();
        })
    }

    fn check_attachment_shell<T>(
        &mut self,
        process: &native::ShellProcess,
        operation: Result<T, WindowsHostError>,
    ) -> Result<T, WindowsHostError> {
        check_attachment_shell_result(operation, Some(process.is_alive()), || {
            self.invalidate_shell();
        })
    }

    /// Forces the next present on every surface to redraw: the GPU renderer's frame cache and
    /// every software surface's drawn contents are forgotten.
    fn invalidate_rendering(&mut self) {
        self.presenter.invalidate();
        for active in self.surfaces.iter_mut().flatten() {
            active.hosted.invalidate_content();
        }
    }

    fn allocate_surface_identity(&mut self) -> Result<u64, WindowsHostError> {
        let identity = self.next_surface_identity;
        self.next_surface_identity = identity
            .checked_add(1)
            .ok_or(WindowsHostError::RevisionExhausted)?;
        Ok(identity)
    }

    fn display_records(&self) -> impl Iterator<Item = &DisplayRecord> {
        self.displays[..self.display_count].iter().flatten()
    }
    fn owned_windows<'a>(
        &'a self,
        additional: Option<&'a native::Window>,
    ) -> [Option<&'a native::Window>; MAX_WINDOWS_HOST_DISPLAYS] {
        let mut windows = [None; MAX_WINDOWS_HOST_DISPLAYS];
        let mut count = 0;
        for active in self.surfaces.iter().flatten() {
            windows[count] = Some(&active.hosted.window);
            count += 1;
        }
        if let Some(window) = additional
            && count < MAX_WINDOWS_HOST_DISPLAYS
        {
            windows[count] = Some(window);
        }
        windows
    }

    /// Captures the typed MON-001 output topology through the Windows display adapter, using each
    /// leased wallpaper HWND as per-monitor DPI and source-group evidence.
    ///
    /// The snapshot generation is the host topology revision, so any display change invalidates
    /// transforms taken from an earlier capture. Each output reuses the lease's monitor identity,
    /// so host pointer events select the matching transform without a translation table.
    ///
    /// # Errors
    /// [`WindowsHostError::DisplayNotFound`] until every active display has a leased surface;
    /// [`WindowsHostError::StaleDisplay`] when the active topology changed during capture or no
    /// longer matches the leased identities; [`WindowsHostError::DisplayCapacityExceeded`] above
    /// the adapter limit; otherwise [`WindowsHostError::DisplayEnumerationFailed`].
    pub fn output_topology(
        &self,
        mode: ascii_core::coordinates::DisplayRoutingMode,
        columns: u32,
        rows: u32,
    ) -> Result<
        ascii_core::coordinates::TopologySnapshot<{ crate::MAX_WINDOWS_OUTPUTS }>,
        WindowsHostError,
    > {
        self.ensure_owner_thread()?;
        let mut windows = [None; MAX_WINDOWS_HOST_DISPLAYS];
        let mut count = 0;
        for active in self.surfaces.iter().flatten() {
            let window = crate::WindowsSurfaceWindow::from_raw(
                active.hosted.window.raw_handle() as *mut core::ffi::c_void,
                active.hosted.display.identity(),
                columns,
                rows,
            )
            .ok_or(WindowsHostError::OwnedWindowInvalid)?;
            windows[count] = Some(window);
            count += 1;
        }
        if count == 0 || count != self.display_records().count() {
            return Err(WindowsHostError::DisplayNotFound);
        }
        let mut evidence =
            [windows[0].ok_or(WindowsHostError::DisplayNotFound)?; MAX_WINDOWS_HOST_DISPLAYS];
        for (slot, window) in evidence.iter_mut().zip(windows.iter().flatten()) {
            *slot = *window;
        }
        crate::enumerate_active_windows_topology(
            ascii_core::Generation::from_value(self.topology_revision),
            mode,
            &evidence[..count],
        )
        .map_err(map_display_error)
    }

    /// Read the last discovered display geometry without retiring or reallocating surfaces.
    /// Call [`HostAdapter::poll`] to process display changes and their lease events.
    #[must_use]
    pub fn display_snapshot(&self) -> DisplaySnapshot {
        let mut snapshot = DisplaySnapshot::empty(self.topology_revision);
        for record in self.display_records() {
            snapshot.records[usize::from(snapshot.len)] = Some(record.info);
            snapshot.len += 1;
        }
        snapshot
    }

    fn refresh_topology(&mut self, recover: bool) -> Result<bool, WindowsHostError> {
        let simulated = if self.placement == SurfacePlacement::CloakedMeasurement {
            self.measurement_outputs
        } else {
            0
        };
        self.refresh_topology_with(recover, || {
            native::enumerate_monitors().map(|monitors| monitors.with_simulated(simulated))
        })
    }

    fn refresh_topology_with(
        &mut self,
        recover: bool,
        enumerate: impl FnOnce() -> Result<native::NativeMonitorSnapshot, native::NativeError>,
    ) -> Result<bool, WindowsHostError> {
        self.ensure_owner_thread()?;
        if self.session_blocked {
            return Err(WindowsHostError::SessionUnavailable);
        }
        self.last_topology_check = Instant::now();
        let was_available = self.topology_available;
        let result = enumerate().map_err(map_native).and_then(|snapshot| {
            // A session change during enumeration must not commit a disconnected topology.
            self.check_session(SessionCheck::Fresh)?;
            self.apply_topology(&snapshot)
        });
        self.topology_available = result.is_ok();
        if recover {
            match result {
                // A transient enumeration failure (mode change, desktop switch) keeps live
                // surfaces on screen; the next successful enumeration retires real changes.
                Err(_) if !self.session_blocked && self.surfaces.iter().all(Option::is_none) => {
                    self.invalidate_shell();
                }
                Ok(changed) => {
                    let has_desired = self.desired.iter().any(Option::is_some);
                    if self.device_status.is_lost() {
                        self.fail_device();
                    } else if has_desired && (!was_available || changed) {
                        self.schedule_recovery(true);
                    } else if idle_topology_can_restore_health(
                        self.leases.capabilities().health(),
                        has_desired,
                        self.recovery_circuit != RecoveryCircuit::Closed,
                    ) {
                        self.recovery_schedule = RecoverySchedule::default();
                        self.set_health(HostHealth::Degraded);
                    }
                }
                _ => {}
            }
        }
        result
    }

    fn apply_topology(
        &mut self,
        native_snapshot: &native::NativeMonitorSnapshot,
    ) -> Result<bool, WindowsHostError> {
        let mut next = [None; MAX_WINDOWS_HOST_DISPLAYS];
        for (index, native_monitor) in native_snapshot.iter().enumerate() {
            let old = self
                .display_records()
                .find(|record| record.native.device_name == native_monitor.device_name);
            let monitor_id = if let Some(old) = old {
                old.info.identity.id()
            } else {
                next_monitor_id().ok_or(WindowsHostError::RevisionExhausted)?
            };
            let fallback = MonitorFallbackMatch::new(
                native_monitor.left,
                native_monitor.top,
                native_monitor.width,
                native_monitor.height,
            )
            .map_err(|_| WindowsHostError::InvalidDisplayBounds)?;
            let info = DisplayInfo {
                identity: MonitorIdentity::new(monitor_id, fallback),
                left_px: native_monitor.left,
                top_px: native_monitor.top,
                width_px: native_monitor.width,
                height_px: native_monitor.height,
            };
            next[index] = Some(DisplayRecord {
                native: *native_monitor,
                info,
            });
        }
        let changed = !same_topology(
            &self.displays[..self.display_count],
            &next[..native_snapshot.len],
        );
        if !changed && self.display_count == native_snapshot.len {
            return Ok(false);
        }
        self.topology_revision = self
            .topology_revision
            .checked_add(1)
            .ok_or(WindowsHostError::RevisionExhausted)?;
        let old_desired = self.desired;
        self.desired = [None; MAX_WINDOWS_HOST_DISPLAYS];
        for desired in old_desired.into_iter().flatten() {
            if let Some(current) = next[..native_snapshot.len]
                .iter()
                .flatten()
                .find(|record| record.native.device_name == desired.device_name)
            {
                let _ = self.remember_desired(DesiredDisplay {
                    device_name: desired.device_name,
                    info: current.info,
                });
            }
        }
        for index in 0..MAX_WINDOWS_HOST_DISPLAYS {
            let Some(active) = self.surfaces[index].as_ref() else {
                continue;
            };
            let reason = if next[..native_snapshot.len]
                .iter()
                .flatten()
                .any(|record| record.native.device_name == active.hosted.device_name)
            {
                SurfaceRetirementReason::SurfaceRecreated
            } else {
                SurfaceRetirementReason::DisplayDetached
            };
            self.retire_for_recovery(index, reason);
        }
        self.displays = next;
        self.display_count = native_snapshot.len;
        self.invalidate_rendering();
        Ok(true)
    }

    fn remember_desired(&mut self, desired: DesiredDisplay) -> Result<(), WindowsHostError> {
        if let Some(existing) = self.desired.iter_mut().find(|entry| {
            entry
                .as_ref()
                .is_some_and(|value| value.device_name == desired.device_name)
        }) {
            *existing = Some(desired);
            return Ok(());
        }
        let slot = self
            .desired
            .iter_mut()
            .find(|entry| entry.is_none())
            .ok_or(WindowsHostError::CapacityExhausted)?;
        *slot = Some(desired);
        Ok(())
    }

    fn remove_desired(&mut self, device_name: [u16; 32]) {
        if let Some(slot) = self.desired.iter_mut().find(|entry| {
            entry
                .as_ref()
                .is_some_and(|desired| desired.device_name == device_name)
        }) {
            *slot = None;
        }
    }

    fn retire_for_recovery(&mut self, index: usize, reason: SurfaceRetirementReason) {
        let Some(active) = self.surfaces[index].take() else {
            return;
        };
        active.hosted.window.hide();
        if let Some(event) = retire_surface_lease(&mut self.leases, active.lease, reason) {
            let _ = self.queue_event(event);
        }
        drop(active);
    }

    fn invalidate_shell(&mut self) {
        self.shell_process = None;
        for index in 0..MAX_WINDOWS_HOST_DISPLAYS {
            self.retire_for_recovery(index, SurfaceRetirementReason::HostLost);
        }
        self.invalidate_rendering();
        if self.recovery_circuit != RecoveryCircuit::Closed {
            return;
        }
        let _ = self.set_wallpaper_capability(CapabilityAvailability::TemporarilyUnavailable);
        self.set_health(HostHealth::Unavailable);
        self.schedule_recovery(false);
    }

    fn fail_device(&mut self) {
        self.recovery_schedule.next = None;
        self.recovery_circuit = RecoveryCircuit::Terminal;
        self.shell_process = None;
        for index in 0..MAX_WINDOWS_HOST_DISPLAYS {
            self.retire_for_recovery(index, SurfaceRetirementReason::AdapterShutdown);
        }
        let _ = self.set_wallpaper_capability(CapabilityAvailability::Faulted);
        self.set_health(HostHealth::Faulted);
    }
    fn open_recovery_circuit(&mut self) {
        self.recovery_schedule.next = None;
        self.recovery_circuit = RecoveryCircuit::RetryRequired;
        self.shell_process = None;
        for index in 0..MAX_WINDOWS_HOST_DISPLAYS {
            self.retire_for_recovery(index, SurfaceRetirementReason::HostLost);
        }
        let _ = self.set_wallpaper_capability(CapabilityAvailability::Faulted);
        self.set_health(HostHealth::Faulted);
    }

    fn schedule_recovery(&mut self, immediate: bool) {
        if self.session_blocked
            || self.recovery_circuit != RecoveryCircuit::Closed
            || (self.topology_available && self.desired.iter().all(Option::is_none))
        {
            return;
        }
        self.recovery_schedule.schedule(Instant::now(), immediate);
        self.set_health(HostHealth::Unavailable);
    }

    fn record_recovery_failure(&mut self) {
        if self.session_blocked || self.recovery_circuit != RecoveryCircuit::Closed {
            return;
        }
        if self.recovery_schedule.record_failure(Instant::now()) {
            self.open_recovery_circuit();
        } else {
            self.set_health(HostHealth::Unavailable);
        }
    }

    fn run_recovery_if_due(&mut self) {
        self.run_recovery_with(
            |host| host.refresh_topology(false),
            |host, display| host.attach_internal(display, false),
        );
    }

    fn run_recovery_with(
        &mut self,
        refresh_topology: impl FnOnce(&mut Self) -> Result<bool, WindowsHostError>,
        mut attach: impl FnMut(&mut Self, &DisplayInfo) -> Result<SurfaceLease, WindowsHostError>,
    ) {
        if self.session_blocked
            || self.recovery_circuit != RecoveryCircuit::Closed
            || !self.recovery_schedule.take_due(Instant::now())
        {
            return;
        }
        if self.device_status.is_lost() {
            self.fail_device();
            return;
        }
        // These phases share one attempt. Never attach using the last known snapshot after a
        // failed enumeration, and never replenish the budget on a partial recovery.
        if !self.topology_available && refresh_topology(self).is_err() {
            self.record_recovery_failure();
            return;
        }
        if self.session_blocked || self.recovery_circuit != RecoveryCircuit::Closed {
            return;
        }
        self.set_health(HostHealth::Degraded);
        let desired = self.desired;
        for output in desired.iter().flatten() {
            if self
                .surfaces
                .iter()
                .flatten()
                .any(|active| active.hosted.device_name == output.device_name)
            {
                continue;
            }
            match attach(self, &output.info) {
                Ok(_) => {}
                // Not a shell failure: wait for the interactive desktop without spending budget.
                Err(WindowsHostError::SessionUnavailable | WindowsHostError::SecureDesktop) => {
                    self.schedule_recovery(false);
                    return;
                }
                Err(_) => {
                    self.record_recovery_failure();
                    return;
                }
            }
        }
        self.recovery_schedule = RecoverySchedule::default();
        if desired.iter().any(Option::is_some) {
            self.set_health(HostHealth::Healthy);
        }
    }

    fn pump_messages(&mut self) {
        let mut remaining = MAX_MESSAGES_PER_POLL;
        let mut signals = native::NativeSignals::default();
        if let Some(controller) = &self.controller {
            controller.pump_messages(self.taskbar_created_message, &mut remaining, &mut signals);
        }
        for active in self.surfaces.iter().flatten() {
            if remaining == 0 {
                break;
            }
            active.hosted.window.pump_messages(
                self.taskbar_created_message,
                &mut remaining,
                &mut signals,
            );
        }
        let was_blocked = self.session_blocked;
        let session_ready = self.check_session(SessionCheck::Poll).is_ok();
        if signals.owned_window_destroyed {
            self.invalidate_shell();
        }
        if signals.explorer_restarted {
            // TaskbarCreated: inspect now instead of assuming a restart. A restarted Explorer
            // replaced Progman, which the inspection reports as lost and rebuilds at once; a
            // broadcast without a restart leaves the live surfaces untouched.
            self.hierarchy_watch.force();
            if self.surfaces.iter().all(Option::is_none) {
                if self.recovery_circuit == RecoveryCircuit::RetryRequired {
                    self.half_open_recovery();
                } else {
                    self.schedule_recovery(true);
                }
            }
        }
        if session_ready
            && self.recovery_circuit == RecoveryCircuit::Closed
            && (self.topology_available || self.recovery_schedule.next.is_none())
            && (was_blocked
                || signals.display_changed
                || (!self.topology_available
                    && self.last_topology_check.elapsed() >= HIERARCHY_CHECK_INTERVAL)
                || self.last_topology_check.elapsed() >= TOPOLOGY_CHECK_INTERVAL)
        {
            let _ = self.refresh_topology(true);
        }
        let shell_process_dead = self
            .shell_process
            .as_ref()
            .is_some_and(|process| !matches!(process.is_alive(), Ok(true)));
        if shell_process_dead {
            self.invalidate_shell();
        }
        let now = Instant::now();
        if self.placement == SurfacePlacement::Wallpaper
            && self.surfaces.iter().any(Option::is_some)
            && self.hierarchy_watch.due(self.last_hierarchy_check, now)
        {
            self.last_hierarchy_check = now;
            self.watch_hierarchy(now);
        }
        if half_open_probe_due(
            self.recovery_circuit,
            self.last_half_open_probe,
            now,
            session_ready,
        ) {
            self.last_half_open_probe = now;
            let attachable = {
                let owned_windows = self.owned_windows(None);
                native::shell_looks_attachable(&owned_windows)
            };
            if attachable {
                self.half_open_recovery();
            }
        }
        self.run_recovery_if_due();
    }

    /// Steady-state placement watch. Explorer recreating or re-ordering its WorkerW, a cloaked
    /// shell during Task View or a desktop switch, and foreground churn never hide a surface:
    /// drift is repaired in place, and only a destroyed parent or surface forces a rebuild.
    fn watch_hierarchy(&mut self, now: Instant) {
        self.hierarchy_watch.begin();
        let Some(previous) = self
            .surfaces
            .iter()
            .flatten()
            .next()
            .map(|active| active.hosted.shell_hierarchy)
        else {
            return;
        };
        let verdict = {
            let owned_windows = self.owned_windows(None);
            native::classify_placement(
                &previous,
                &native::inspect_placement(&previous, &owned_windows),
            )
        };
        let mut watch = std::mem::take(&mut self.hierarchy_watch);
        let action = watch.decide(verdict, now, |current| {
            let owned_windows = self.owned_windows(None);
            native::repair_placement(current, &owned_windows).is_ok()
                && native::classify_placement(
                    current,
                    &native::inspect_placement(current, &owned_windows),
                ) == native::PlacementVerdict::Intact
        });
        self.hierarchy_watch = watch;
        match action {
            HierarchyAction::Keep => {}
            HierarchyAction::Adopt(current) => {
                for active in self.surfaces.iter_mut().flatten() {
                    active.hosted.shell_hierarchy = current;
                }
            }
            HierarchyAction::Rebuild => self.invalidate_shell(),
        }
    }

    /// One automatic trial after the breaker opened: a single failure re-opens it.
    fn half_open_recovery(&mut self) {
        if self.recovery_circuit != RecoveryCircuit::RetryRequired
            || self.session_blocked
            || self.device_status.is_lost()
        {
            return;
        }
        self.recovery_circuit = RecoveryCircuit::Closed;
        self.recovery_schedule = RecoverySchedule {
            failures: MAX_RECOVERY_ATTEMPTS - 1,
            next: None,
        };
        let _ = self.set_wallpaper_capability(CapabilityAvailability::TemporarilyUnavailable);
        if self.topology_available && self.desired.iter().all(Option::is_none) {
            self.set_health(HostHealth::Degraded);
        } else {
            self.schedule_recovery(true);
        }
    }

    fn set_session_blocked(&mut self, blocked: bool) {
        if self.session_blocked == blocked {
            return;
        }
        self.session_blocked = blocked;
        if blocked {
            self.recovery_schedule.next = None;
            self.topology_available = false;
            self.invalidate_rendering();
            self.shell_process = None;
            if self.recovery_circuit == RecoveryCircuit::Closed {
                let _ =
                    self.set_wallpaper_capability(CapabilityAvailability::TemporarilyUnavailable);
                self.set_health(HostHealth::Unavailable);
            }
        }
    }

    fn observe_session_notifications(&mut self, notifications: native::SessionNotifications) {
        let previous = std::mem::replace(&mut self.session_notifications, notifications);
        if !notifications.lock_changed_since(previous) {
            return;
        }
        let observation = notifications.lock_feed(self.started_at);
        self.set_lock_capability(observation);
        if let Some(feed) = observation
            && self.queue_event(HostEvent::Feed(feed)).is_err()
        {
            self.fail_device();
        }
    }

    fn check_session(&mut self, check: SessionCheck) -> Result<(), WindowsHostError> {
        self.check_session_with(
            check,
            Instant::now,
            native::session_notifications,
            native::current_session_active,
            native::default_input_desktop,
        )
    }

    fn check_session_with(
        &mut self,
        check: SessionCheck,
        now: impl Fn() -> Instant,
        read_notifications: impl Fn() -> native::SessionNotifications,
        active: impl FnOnce() -> Result<bool, native::NativeError>,
        input_desktop: impl FnOnce() -> Result<bool, native::NativeError>,
    ) -> Result<(), WindowsHostError> {
        let started_at = now();
        let notifications = read_notifications();
        let previous = self.session_notifications;
        let plan = plan_session_check(
            check,
            self.session_blocked,
            self.last_session_check,
            started_at,
            notifications != previous,
            notifications.blocked_since(previous),
        );
        let result = match plan {
            SessionPlan::Block => {
                self.observe_session_notifications(notifications);
                self.last_session_check = None;
                self.set_session_blocked(true);
                return Err(WindowsHostError::SessionUnavailable);
            }
            SessionPlan::Refuse => return Err(WindowsHostError::SessionUnavailable),
            SessionPlan::Reuse => {
                return if self.session_blocked {
                    Err(WindowsHostError::SessionUnavailable)
                } else {
                    Ok(())
                };
            }
            // A frame never queries WTS while the last observation is fresh; the inexpensive
            // desktop check still guards each presentation.
            SessionPlan::FastPresent => input_desktop()
                .map_err(map_native)
                .and_then(require_default_input_desktop),
            SessionPlan::Observe => {
                self.observe_session_notifications(notifications);
                // Bound the age of the WTS observation conservatively, not the time elapsed
                // since the desktop check completed.
                self.last_session_check = Some(started_at);
                if notifications.lock_blocks_resume() {
                    Err(WindowsHostError::SessionUnavailable)
                } else {
                    require_active_session(active(), input_desktop)
                }
            }
        };
        // Lock, disconnect and logoff notifications are revision-counted, so one that arrived
        // during the query is still detected here.
        let after = read_notifications();
        let result = if after.blocked_since(notifications) {
            self.observe_session_notifications(after);
            self.last_session_check = None;
            Err(WindowsHostError::SessionUnavailable)
        } else {
            result
        };
        self.set_session_blocked(session_result_blocks(&result, self.session_blocked));
        result
    }

    fn ensure_owner_thread(&self) -> Result<(), WindowsHostError> {
        if std::thread::current().id() == self.owner_thread {
            Ok(())
        } else {
            Err(WindowsHostError::WrongThread)
        }
    }

    fn set_lock_capability(&mut self, observation: Option<FeedEvent>) {
        let (availability, reason, freshness, confidence) = match observation {
            Some(FeedEvent::SessionLock { observed_at_ms, .. }) => (
                CapabilityAvailability::Available,
                None,
                Freshness::observed_at(observed_at_ms, u32::MAX),
                Confidence::High,
            ),
            _ => (
                CapabilityAvailability::Unknown,
                Some(crate::CapabilityReason::NotObserved),
                Freshness::UNKNOWN,
                Confidence::Unknown,
            ),
        };
        let record = CapabilityRecord::new(
            CapabilityFeature::LockState,
            CapabilityScope::Session,
            availability,
            reason,
            freshness,
            confidence,
            CapabilitySet::empty(),
        );
        if let Ok(record) = record {
            self.replace_capability(record);
        }
    }

    fn set_wallpaper_capability(
        &mut self,
        availability: CapabilityAvailability,
    ) -> Result<(), WindowsHostError> {
        let reason = match availability {
            CapabilityAvailability::Unknown => Some(crate::CapabilityReason::NotObserved),
            CapabilityAvailability::Available => None,
            CapabilityAvailability::PermissionRequired => {
                Some(crate::CapabilityReason::PermissionRequired)
            }
            CapabilityAvailability::Denied => Some(crate::CapabilityReason::PermissionDenied),
            CapabilityAvailability::Unsupported => Some(crate::CapabilityReason::UnsupportedByHost),
            CapabilityAvailability::Unavailable => Some(crate::CapabilityReason::FeedUnavailable),
            CapabilityAvailability::TemporarilyUnavailable => {
                Some(crate::CapabilityReason::TemporaryFailure)
            }
            CapabilityAvailability::Faulted => Some(crate::CapabilityReason::AdapterFault),
        };
        let freshness = if availability == CapabilityAvailability::Available {
            Freshness::observed_at(self.elapsed_ms(), u32::MAX)
        } else {
            Freshness::UNKNOWN
        };
        let record = CapabilityRecord::new(
            CapabilityFeature::WallpaperSurface,
            CapabilityScope::Host,
            availability,
            reason,
            freshness,
            if availability == CapabilityAvailability::Available {
                Confidence::Low
            } else {
                Confidence::Unknown
            },
            CapabilitySet::empty(),
        )
        .map_err(|_| WindowsHostError::RevisionExhausted)?;
        self.replace_capability(record);
        Ok(())
    }

    fn replace_capability(&mut self, record: CapabilityRecord) {
        if let Ok(changes) = self.leases.replace_capability_record(record) {
            let revision = changes.revision();
            for change in changes.iter() {
                let _ = self
                    .events
                    .push(HostEvent::CapabilityChanged(*change), revision);
            }
        }
    }

    fn set_health(&mut self, health: HostHealth) {
        let previous = self.leases.capabilities().health();
        if previous == health {
            return;
        }
        let Ok((changes, retired)) = self.leases.update_host_health(health) else {
            return;
        };
        let revision = changes.revision();
        for change in changes.iter() {
            let _ = self
                .events
                .push(HostEvent::CapabilityChanged(*change), revision);
        }
        let _ = self.events.push(
            HostEvent::HealthChanged {
                previous,
                current: health,
                revision,
            },
            revision,
        );

        let retirement_reason = if health == HostHealth::Faulted {
            SurfaceRetirementReason::AdapterShutdown
        } else {
            SurfaceRetirementReason::SurfaceRecreated
        };
        for lease in retired.iter().copied() {
            if let Some(index) = self
                .surfaces
                .iter()
                .position(|entry| entry.as_ref().is_some_and(|active| active.lease == lease))
                && let Some(active) = self.surfaces[index].take()
            {
                active.hosted.window.hide();
                drop(active);
            }
            let _ = self.queue_event(HostEvent::SurfaceRetired {
                lease,
                reason: retirement_reason,
            });
        }
    }

    fn queue_event(&mut self, event: HostEvent) -> Result<(), WindowsHostError> {
        let revision = self
            .leases
            .advance_revision()
            .map_err(|_| WindowsHostError::RevisionExhausted)?;
        let _ = self.events.push(event, revision);
        Ok(())
    }

    fn elapsed_ms(&self) -> u64 {
        self.started_at
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64
    }
}

impl HostAdapter for WindowsHost {
    fn capabilities(&self) -> CapabilitySnapshot {
        *self.leases.capabilities()
    }

    fn reconciliation_snapshot(&self) -> HostStateSnapshot {
        let mut snapshot = HostStateSnapshot::new(*self.leases.capabilities());
        if let Some(feed) = self.session_notifications.lock_feed(self.started_at) {
            let _ = snapshot.set_feed(feed);
        }
        for active in self.surfaces.iter().flatten() {
            let _ = snapshot.set_lease(active.lease);
        }
        snapshot
    }

    fn poll(&mut self) -> HostEventBatch {
        if self.ensure_owner_thread().is_ok() {
            self.pump_messages();
        }
        self.events.drain()
    }
}

impl Drop for WindowsHost {
    fn drop(&mut self) {
        if let Some(controller) = self.controller.as_ref()
            && self.session_notifications_registered
        {
            native::unregister_session_notifications(controller.hwnd());
            self.session_notifications_registered = false;
        }
        for index in 0..MAX_WINDOWS_HOST_DISPLAYS {
            self.retire_for_recovery(index, SurfaceRetirementReason::AdapterShutdown);
        }
        self.shell_process = None;
        self.controller.take();
        // `class` unregisters after surfaces/controller have been dropped. Each surface drops its
        // `wgpu::Surface` before its owned HWND, and no shell-owned HWND is ever destroyed.
    }
}

fn surface_configuration(
    surface: &wgpu::Surface<'static>,
    adapter: &wgpu::Adapter,
    display: &DisplayInfo,
) -> Result<wgpu::SurfaceConfiguration, WindowsHostError> {
    validate_surface_extent(
        display.width_px,
        display.height_px,
        adapter.limits().max_texture_dimension_2d,
    )?;
    let capabilities = surface.get_capabilities(adapter);
    let format = if capabilities
        .formats
        .contains(&wgpu::TextureFormat::Bgra8UnormSrgb)
    {
        wgpu::TextureFormat::Bgra8UnormSrgb
    } else if capabilities
        .formats
        .contains(&wgpu::TextureFormat::Rgba8UnormSrgb)
    {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        return Err(WindowsHostError::SurfaceUnsupported);
    };
    if !capabilities
        .present_modes
        .contains(&wgpu::PresentMode::Fifo)
        || !capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::Opaque)
    {
        return Err(WindowsHostError::SurfaceUnsupported);
    }
    Ok(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        width: display.width_px,
        height: display.height_px,
        present_mode: wgpu::PresentMode::Fifo,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
        desired_maximum_frame_latency: 2,
    })
}
fn validate_surface_extent(
    width: u32,
    height: u32,
    max_texture_dimension: u32,
) -> Result<(), WindowsHostError> {
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(WindowsHostError::InvalidDisplayBounds);
    }
    if width > max_texture_dimension || height > max_texture_dimension {
        return Err(WindowsHostError::SurfaceUnsupported);
    }
    Ok(())
}

fn render_target(
    hosted: &HostedSurface,
    status: Option<ascii_render::RecoverableReason>,
) -> ascii_render::RenderTarget<'_> {
    let SurfaceTarget::Gpu {
        surface,
        configuration,
    } = &hosted.target
    else {
        unreachable!("only GPU surfaces have render targets");
    };
    ascii_render::RenderTarget::surface(
        surface.as_ref().expect("surface is alive"),
        hosted.identity,
        hosted.revision,
        configuration.width,
        configuration.height,
        configuration.format,
        status,
    )
    .with_preserved_glyph_aspect()
}

/// Maps display-adapter failures to the host's stable error vocabulary.
const fn map_display_error(error: crate::WindowsDisplayError) -> WindowsHostError {
    match error {
        crate::WindowsDisplayError::Stale
        | crate::WindowsDisplayError::TopologyChanged
        | crate::WindowsDisplayError::CountMismatch => WindowsHostError::StaleDisplay,
        crate::WindowsDisplayError::ResourceLimit => WindowsHostError::DisplayCapacityExceeded,
        crate::WindowsDisplayError::InvalidScale => WindowsHostError::DpiContextMismatch,
        crate::WindowsDisplayError::Inaccessible
        | crate::WindowsDisplayError::Unknown
        | crate::WindowsDisplayError::Invalid
        | crate::WindowsDisplayError::MissingIdentity
        | crate::WindowsDisplayError::DuplicateIdentity
        | crate::WindowsDisplayError::UnknownRotation
        | crate::WindowsDisplayError::Overflow => WindowsHostError::DisplayEnumerationFailed,
    }
}

fn same_topology(old: &[Option<DisplayRecord>], new: &[Option<DisplayRecord>]) -> bool {
    old.len() == new.len()
        && old.iter().flatten().all(|old_record| {
            new.iter().flatten().any(|new_record| {
                old_record.native.device_name == new_record.native.device_name
                    && old_record.info == new_record.info
            })
        })
}

fn next_identifier(counter: &AtomicU64) -> Option<u64> {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            (current != 0).then(|| current.checked_add(1)).flatten()
        })
        .ok()
}

fn next_monitor_id() -> Option<MonitorId> {
    let value = next_identifier(&NEXT_MONITOR_ID)?;
    let mut bytes = [0_u8; ascii_core::ID_BYTES];
    bytes[..8].copy_from_slice(&value.to_le_bytes());
    bytes[8..].copy_from_slice(b"windows!");
    MonitorId::new(bytes).ok()
}

fn retire_surface_lease(
    leases: &mut SurfaceLeaseRegistry<MAX_WINDOWS_HOST_DISPLAYS>,
    lease: SurfaceLease,
    reason: SurfaceRetirementReason,
) -> Option<HostEvent> {
    let lease = leases.retire(lease).ok()?;
    Some(HostEvent::SurfaceRetired { lease, reason })
}

fn check_render_device(
    outcome: &Result<ascii_render::PresentOutcome, ascii_render::Error>,
    fail_device: impl FnOnce(),
) -> Result<(), WindowsHostError> {
    use ascii_render::{Error, PresentOutcome, RecoverableReason};

    let error = match outcome {
        Err(Error::OutOfMemory) => WindowsHostError::Renderer(Error::OutOfMemory),
        Ok(PresentOutcome::Recoverable(RecoverableReason::DeviceLost)) => {
            WindowsHostError::DeviceLost
        }
        _ => return Ok(()),
    };
    fail_device();
    Err(error)
}

fn require_attachment_frame(
    outcome: Result<ascii_render::PresentOutcome, ascii_render::Error>,
) -> Result<(), WindowsHostError> {
    match outcome.map_err(WindowsHostError::Renderer)? {
        ascii_render::PresentOutcome::Presented { .. } => Ok(()),
        _ => Err(WindowsHostError::FirstFrameNotPresented),
    }
}

fn discovery_process_alive<T>(
    discovery: &Result<T, native::NativeError>,
    retained_alive: impl FnOnce() -> Option<Result<bool, native::NativeError>>,
) -> Option<Result<bool, native::NativeError>> {
    if matches!(discovery, Err(native::NativeError::ShellProcessExited)) {
        Some(Ok(false))
    } else {
        retained_alive()
    }
}

fn check_attachment_shell_result<T>(
    operation: Result<T, WindowsHostError>,
    process_alive: Option<Result<bool, native::NativeError>>,
    invalidate_shell: impl FnOnce(),
) -> Result<T, WindowsHostError> {
    // A failed scan or changed hierarchy does not prove that Explorer exited.
    if matches!(process_alive, Some(Ok(false))) {
        invalidate_shell();
        return match operation {
            Err(
                error @ (WindowsHostError::SecureDesktop
                | WindowsHostError::InvalidFrame(ascii_core::Error::Cancelled)),
            ) => Err(error),
            _ => Err(WindowsHostError::ShellUnavailable),
        };
    }
    let value = operation?;
    if let Some(process_alive) = process_alive {
        process_alive.map_err(map_native)?;
    }
    Ok(value)
}

// Called only after a successful topology refresh and a fresh session check. This does not
// certify Explorer placement: attach still performs its full shell and nonactivation checks.
fn idle_topology_can_restore_health(
    health: HostHealth,
    has_desired: bool,
    recovery_circuit_open: bool,
) -> bool {
    health == HostHealth::Unavailable && !has_desired && !recovery_circuit_open
}

/// Whether two hierarchies describe the same live parent, so surfaces may adopt the newer one.
fn same_shell_parent(current: &native::ShellHierarchy, next: &native::ShellHierarchy) -> bool {
    current.parent == next.parent
        && current.process_id == next.process_id
        && current.thread_id == next.thread_id
        && current.layout == next.layout
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionPlan {
    /// A lock, disconnect or logoff was recorded: retire leases and block.
    Block,
    /// A present while blocked: refuse without querying.
    Refuse,
    /// A poll inside the observation interval reuses the last result.
    Reuse,
    /// A present against a fresh observation checks only the input desktop.
    FastPresent,
    /// Query WTS and the input desktop again.
    Observe,
}

/// Plans a session check. An observation that aged out because the loop was busy (a heavy scene
/// step, a scene switch, CPU or GPU contention while apps launch or desktops switch) is simply
/// re-observed. Only a recorded lock/disconnect/logoff or a failed fresh query blocks; treating
/// age as loss used to retire every lease and flash the system wallpaper.
fn plan_session_check(
    check: SessionCheck,
    blocked: bool,
    last_observation: Option<Instant>,
    now: Instant,
    notifications_changed: bool,
    blocked_since: bool,
) -> SessionPlan {
    if blocked_since {
        return SessionPlan::Block;
    }
    let age = |limit: Duration| {
        last_observation.is_none_or(|last| now.saturating_duration_since(last) >= limit)
    };
    match check {
        SessionCheck::Present if blocked => SessionPlan::Refuse,
        SessionCheck::Present if !notifications_changed && !age(MAX_SESSION_OBSERVATION_AGE) => {
            SessionPlan::FastPresent
        }
        SessionCheck::Present | SessionCheck::Fresh => SessionPlan::Observe,
        SessionCheck::Poll if notifications_changed || age(SESSION_CHECK_INTERVAL) => {
            SessionPlan::Observe
        }
        SessionCheck::Poll => SessionPlan::Reuse,
    }
}

/// A secure desktop (UAC or a credential prompt) suspends presentation but keeps the surfaces
/// and their last frame; it neither blocks an unblocked session nor unblocks a blocked one.
fn session_result_blocks(result: &Result<(), WindowsHostError>, currently_blocked: bool) -> bool {
    match result {
        Ok(()) => false,
        Err(WindowsHostError::SecureDesktop) => currently_blocked,
        Err(_) => true,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HierarchyAction {
    Keep,
    Adopt(native::ShellHierarchy),
    Rebuild,
}

#[derive(Debug, Default)]
struct HierarchyWatch {
    forced: bool,
    repair_failing_since: Option<Instant>,
}

impl HierarchyWatch {
    /// Inspect on the next poll (a drifted present, TaskbarCreated).
    fn force(&mut self) {
        self.forced = true;
    }

    fn due(&self, last: Instant, now: Instant) -> bool {
        self.forced || now.saturating_duration_since(last) >= HIERARCHY_CHECK_INTERVAL
    }

    fn begin(&mut self) {
        self.forced = false;
    }

    fn decide(
        &mut self,
        verdict: native::PlacementVerdict,
        now: Instant,
        repair: impl FnOnce(&native::ShellHierarchy) -> bool,
    ) -> HierarchyAction {
        match verdict {
            native::PlacementVerdict::Intact | native::PlacementVerdict::Hold => {
                self.repair_failing_since = None;
                HierarchyAction::Keep
            }
            native::PlacementVerdict::Lost => {
                self.repair_failing_since = None;
                HierarchyAction::Rebuild
            }
            native::PlacementVerdict::Repair(current) => {
                if repair(&current) {
                    self.repair_failing_since = None;
                    HierarchyAction::Adopt(current)
                } else {
                    let since = *self.repair_failing_since.get_or_insert(now);
                    if now.saturating_duration_since(since) >= REPAIR_GRACE {
                        self.repair_failing_since = None;
                        HierarchyAction::Rebuild
                    } else {
                        HierarchyAction::Keep
                    }
                }
            }
        }
    }
}

fn half_open_probe_due(
    circuit: RecoveryCircuit,
    last_probe: Instant,
    now: Instant,
    session_ready: bool,
) -> bool {
    circuit == RecoveryCircuit::RetryRequired
        && session_ready
        && now.saturating_duration_since(last_probe) >= HALF_OPEN_PROBE_INTERVAL
}

fn recovery_delay(attempt: u8) -> Duration {
    let shift = u32::from(attempt.min(4));
    RECOVERY_BASE_DELAY
        .checked_mul(1_u32 << shift)
        .unwrap_or(RECOVERY_MAX_DELAY)
        .min(RECOVERY_MAX_DELAY)
}

fn validate_attach_probe(
    observation: crate::Observation,
    summary: crate::HierarchySummary,
) -> Result<(), WindowsHostError> {
    if observation.status == crate::ProbeStatus::Experimental
        && observation.reason == crate::ObservationReason::ShellHierarchyObserved
    {
        Ok(())
    } else {
        Err(WindowsHostError::ProbeRejectedHierarchy {
            status: observation.status,
            reason: observation.reason,
            summary,
        })
    }
}

fn map_native_after_probe(
    error: native::NativeError,
    observation: crate::Observation,
    summary: crate::HierarchySummary,
) -> WindowsHostError {
    if error == native::NativeError::UnsupportedHierarchy {
        WindowsHostError::ShellTargetNotFound {
            probe_reason: Some(observation.reason),
            probe_summary: Some(summary),
        }
    } else {
        map_native(error)
    }
}

fn map_native(error: native::NativeError) -> WindowsHostError {
    match error {
        native::NativeError::Win32 { operation, code } => {
            WindowsHostError::Win32 { operation, code }
        }
        native::NativeError::StyleMutationFailed {
            operation,
            code,
            hwnd,
            index,
            is_window_before,
            is_window_after,
            current_pid,
            current_tid,
            owner_pid,
            owner_tid,
            observed_style,
            observed_style_readable,
            api_return,
        } => WindowsHostError::StyleMutationFailed {
            operation,
            code,
            hwnd,
            index,
            is_window_before,
            is_window_after,
            current_pid,
            current_tid,
            owner_pid,
            owner_tid,
            observed_style,
            observed_style_readable,
            api_return,
        },
        native::NativeError::CreateWindowFailed {
            kind,
            code,
            parent,
            style,
            extended_style,
            left,
            top,
            width,
            height,
            stage,
        } => WindowsHostError::CreateWindowFailed {
            kind,
            code,
            parent,
            style,
            extended_style,
            left,
            top,
            width,
            height,
            stage,
        },
        native::NativeError::DisplayEnumerationFailed => WindowsHostError::DisplayEnumerationFailed,
        native::NativeError::DisplayCapacityExceeded => WindowsHostError::DisplayCapacityExceeded,
        native::NativeError::InvalidDisplayBounds => WindowsHostError::InvalidDisplayBounds,
        native::NativeError::ShellUnavailable | native::NativeError::ShellProcessExited => {
            WindowsHostError::ShellUnavailable
        }
        native::NativeError::UnsupportedHierarchy => WindowsHostError::ShellTargetNotFound {
            probe_reason: None,
            probe_summary: None,
        },
        native::NativeError::AmbiguousHierarchy => WindowsHostError::AmbiguousHierarchy,
        native::NativeError::HierarchyBoundExceeded => WindowsHostError::HierarchyBoundExceeded,
        native::NativeError::DpiContextUnavailable => WindowsHostError::DpiContextUnavailable,
        native::NativeError::DpiContextMismatch => WindowsHostError::DpiContextMismatch,
        native::NativeError::OwnedWindowInvalid => WindowsHostError::OwnedWindowInvalid,
        native::NativeError::PlacementVerificationFailed => {
            WindowsHostError::PlacementVerificationFailed
        }
        native::NativeError::SecureDesktop => WindowsHostError::SecureDesktop,
        native::NativeError::Cancelled => {
            WindowsHostError::InvalidFrame(ascii_core::Error::Cancelled)
        }
        native::NativeError::IdentityExhausted => WindowsHostError::RevisionExhausted,
    }
}

fn query_session() -> Result<(), WindowsHostError> {
    require_active_session(
        native::current_session_active(),
        native::default_input_desktop,
    )
}

fn require_active_session(
    active: Result<bool, native::NativeError>,
    input_desktop: impl FnOnce() -> Result<bool, native::NativeError>,
) -> Result<(), WindowsHostError> {
    if !active.map_err(map_native)? {
        return Err(WindowsHostError::SessionUnavailable);
    }
    require_default_input_desktop(input_desktop().map_err(map_native)?)
}

fn require_default_input_desktop(is_default: bool) -> Result<(), WindowsHostError> {
    if is_default {
        Ok(())
    } else {
        Err(WindowsHostError::SecureDesktop)
    }
}

fn check_cancellation(cancellation: &CancellationToken) -> Result<(), WindowsHostError> {
    if cancellation.is_cancelled() {
        Err(WindowsHostError::InvalidFrame(ascii_core::Error::Cancelled))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELL_PROBE_UNAVAILABLE: crate::Observation = crate::Observation {
        status: crate::ProbeStatus::Unavailable,
        reason: crate::ObservationReason::ShellWindowUnavailable,
        error: None,
        win32_error: None,
    };

    #[test]
    fn replacement_sequence_commits_only_after_all_presents_and_validation() {
        use ReplacementStep::{Present, Restore, Validate};

        let mut calls = Vec::new();
        let (result, restored) = replacement_sequence(&[1, 2], |step| {
            calls.push(step);
            Ok::<_, &'static str>(true)
        });
        assert_eq!(result, Ok(true));
        assert!(restored);
        assert_eq!(calls, [Present(1), Present(2), Validate]);

        calls.clear();
        let (result, restored) = replacement_sequence(&[1, 2], |step| {
            calls.push(step);
            if step == Present(2) {
                Err("present failed")
            } else {
                Ok(true)
            }
        });
        assert_eq!(result, Err("present failed"));
        assert!(restored);
        assert_eq!(calls, [Present(1), Present(2), Restore(1), Restore(2)]);

        calls.clear();
        let (result, restored) = replacement_sequence(&[1, 2], |step| {
            calls.push(step);
            Ok::<_, &'static str>(step != Validate && step != Restore(2))
        });
        assert_eq!(result, Ok(false));
        assert!(
            !restored,
            "a retired lease must prevent claiming rollback succeeded"
        );
        assert_eq!(
            calls,
            [Present(1), Present(2), Validate, Restore(1), Restore(2)]
        );
    }

    #[test]
    fn recovery_schedule_spends_five_attempts_and_requires_an_explicit_reset() {
        let mut recovery = RecoverySchedule::default();
        let mut now = Instant::now();
        recovery.schedule(now, false);
        for attempt in 1..=MAX_RECOVERY_ATTEMPTS {
            let due = now + recovery_delay(attempt - 1);
            assert!(!recovery.take_due(due - Duration::from_millis(1)));
            // Another invalidation must not postpone the already scheduled attempt.
            recovery.schedule(due - Duration::from_millis(1), false);
            assert!(recovery.take_due(due));
            assert!(!recovery.take_due(due));
            assert_eq!(
                recovery.record_failure(due),
                attempt == MAX_RECOVERY_ATTEMPTS
            );
            now = due;
        }
        assert!(recovery.next.is_none());
        assert!(!recovery.take_due(now + TOPOLOGY_CHECK_INTERVAL));

        recovery = RecoverySchedule::default();
        recovery.schedule(now, true);
        assert!(recovery.take_due(now));
        assert_eq!(recovery.failures, 0);
    }

    #[test]
    fn an_attachment_device_fault_runs_terminal_cleanup_before_the_error_escapes() {
        use ascii_render::{Error, PresentOutcome, RecoverableReason};

        for (outcome, error) in [
            (
                Err(Error::OutOfMemory),
                WindowsHostError::Renderer(Error::OutOfMemory),
            ),
            (
                Ok(PresentOutcome::Recoverable(RecoverableReason::DeviceLost)),
                WindowsHostError::DeviceLost,
            ),
        ] {
            let mut terminal = false;
            assert_eq!(
                check_render_device(&outcome, || terminal = true),
                Err(error)
            );
            assert!(terminal);
        }
        let timeout = Ok(PresentOutcome::Recoverable(
            RecoverableReason::SurfaceTimeout,
        ));
        check_render_device(&timeout, || panic!("surface timeout is not a device fault")).unwrap();
        assert_eq!(
            require_attachment_frame(timeout),
            Err(WindowsHostError::FirstFrameNotPresented)
        );
    }

    fn native_host() -> WindowsHost {
        let budget = Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 20_000_000);
        let cancellation = Arc::new(CancellationToken::new());
        let glyph_table = Arc::new(
            ascii_convert::build_glyph_table(
                &synthetic_font::synthetic_font(false),
                &ascii_convert::GlyphRepertoire::new(" AB").unwrap(),
                &ascii_convert::GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
                &budget,
                &cancellation,
            )
            .unwrap(),
        );
        let frame = Arc::new(
            AsciiFrame::try_new(
                ascii_core::GridSize::new(1, 1),
                ascii_core::FrameMetadata::new(
                    GlyphTableId::new(*glyph_table.fingerprint()),
                    1,
                    1,
                    0,
                    0,
                ),
                vec![ascii_core::AsciiCell::new(1, [255; 4], [0, 0, 0, 255])],
                glyph_table.glyphs().len() as u32,
                &budget,
                &cancellation,
            )
            .unwrap(),
        );
        pollster::block_on(WindowsHost::new(WindowsHostConfig::new(
            glyph_table,
            frame,
            budget,
            cancellation,
        )))
        .expect("requires an active default desktop and compatible GPU")
    }

    #[test]
    #[ignore = "requires compatible Explorer placement and GPU; creates visible wallpaper briefly"]
    fn session_lease_lock_survives_disconnect_until_unlock() {
        let mut host = native_host();
        let display = *host.display_snapshot().iter().next().unwrap();
        let old = host.attach(&display).unwrap();
        let controller = host.controller.as_ref().unwrap();
        native::send_test_session_lock(controller, true);
        native::send_test_session_reconnect(controller);
        assert_eq!(
            host.check_session(SessionCheck::Fresh),
            Err(WindowsHostError::SessionUnavailable)
        );
        assert_eq!(host.leases.active_count(), 0);
        assert!(host.surfaces.iter().all(Option::is_none));
        assert!(host.events.drain().iter().any(
            |event| matches!(event, HostEvent::SurfaceRetired { lease, .. } if *lease == old)
        ));
        assert_eq!(
            host.check_session_with(
                SessionCheck::Fresh,
                Instant::now,
                native::session_notifications,
                || panic!("a known lock must block even an active WTS session"),
                || panic!("a known lock must block even the default desktop"),
            ),
            Err(WindowsHostError::SessionUnavailable)
        );
        native::send_test_session_lock(host.controller.as_ref().unwrap(), false);
        host.check_session_with(
            SessionCheck::Fresh,
            Instant::now,
            native::session_notifications,
            || Ok(true),
            || Ok(true),
        )
        .unwrap();
    }

    #[test]
    #[ignore = "requires compatible Explorer placement and GPU; creates visible wallpaper briefly"]
    fn session_lease_freshness_reobserves_without_retiring_leases() {
        let mut host = native_host();
        let display = *host.display_snapshot().iter().next().unwrap();
        let old = host
            .attach(&display)
            .expect("requires a supported Explorer hierarchy");
        native::send_test_session_lock(host.controller.as_ref().unwrap(), false);
        host.check_session(SessionCheck::Fresh).unwrap();
        let observed_lock = host.reconciliation_snapshot().feeds().next().copied();
        assert!(matches!(
            observed_lock,
            Some(FeedEvent::SessionLock {
                state: SessionLockState::Unlocked,
                ..
            })
        ));
        let _ = host.events.drain();

        // A busy loop let the observation age out: the poll re-observes and keeps the lease.
        host.last_session_check = Some(Instant::now() - MAX_SESSION_OBSERVATION_AGE);
        let expired = host.poll();
        assert_eq!(host.leases.active_count(), 1);
        assert!(
            !expired
                .iter()
                .any(|event| matches!(event, HostEvent::SurfaceRetired { .. }))
        );
        host.last_session_check = Some(Instant::now() - MAX_SESSION_OBSERVATION_AGE * 4);
        assert!(matches!(
            host.present(old, host.current_frame.clone()),
            Ok(_) | Err(WindowsHostError::SecureDesktop)
        ));
        assert_eq!(host.leases.active_count(), 1);
        let replacement = old;

        // A recorded lock still retires immediately.
        native::send_test_session_lock(host.controller.as_ref().unwrap(), true);
        assert_eq!(
            host.check_session(SessionCheck::Poll),
            Err(WindowsHostError::SessionUnavailable)
        );
        assert_eq!(host.leases.active_count(), 0);
        assert!(host.surfaces.iter().all(Option::is_none));
        assert!(host.events.drain().iter().any(
            |event| matches!(event, HostEvent::SurfaceRetired { lease, .. } if *lease == replacement)
        ));
        let observed_lock = host.reconciliation_snapshot().feeds().next().copied();

        let active = || Ok(true);
        let default_desktop = || Ok(true);
        for wts_result in [
            Ok(false),
            Err(native::NativeError::Win32 {
                operation: "WTSQuerySessionInformationW(WTSConnectState)",
                code: 5,
            }),
        ] {
            assert!(
                host.check_session_with(
                    SessionCheck::Fresh,
                    Instant::now,
                    native::session_notifications,
                    || wts_result,
                    || panic!("unverified WTS session must not consult the input desktop"),
                )
                .is_err()
            );
            assert_eq!(host.leases.active_count(), 0);
            assert_eq!(
                host.reconciliation_snapshot().feeds().next().copied(),
                observed_lock
            );
            assert_eq!(
                host.refresh_topology_with(true, || panic!("topology read while blocked")),
                Err(WindowsHostError::SessionUnavailable)
            );
            assert!(
                host.desired
                    .iter()
                    .flatten()
                    .any(|desired| desired.info == display)
            );
        }

        native::send_test_session_lock(host.controller.as_ref().unwrap(), false);
        host.check_session_with(
            SessionCheck::Fresh,
            Instant::now,
            native::session_notifications,
            active,
            default_desktop,
        )
        .unwrap();
        let _ = host.events.drain();
        assert_eq!(
            host.refresh_topology_with(true, || Err(native::NativeError::DisplayEnumerationFailed)),
            Err(WindowsHostError::DisplayEnumerationFailed)
        );
        for attempt in 1..=MAX_RECOVERY_ATTEMPTS {
            host.schedule_recovery(true);
            host.run_recovery_with(
                |_| Err(WindowsHostError::DisplayEnumerationFailed),
                |_, _| panic!("attachment using failed topology"),
            );
            assert_eq!(host.leases.active_count(), 0);
            assert_eq!(host.recovery_schedule.failures, attempt);
        }
        assert_eq!(host.capabilities().health(), HostHealth::Faulted);
        assert!(host.recovery_retry_required());
        host.run_recovery_with(
            |_| panic!("topology retry without controller action"),
            |_, _| panic!("attachment using failed topology"),
        );
        host.retry_recovery().unwrap();
        assert!(!host.recovery_retry_required());
        assert_eq!(host.capabilities().health(), HostHealth::Unavailable);
        let retried = host.poll();
        assert_eq!(host.leases.active_count(), 1);
        assert_eq!(
            retried
                .iter()
                .filter(|event| matches!(event, HostEvent::SurfaceAttached(lease) if *lease != replacement))
                .count(),
            1
        );
        assert!(
            retried
                .iter()
                .all(|event| !matches!(event, HostEvent::Feed(FeedEvent::SessionLock { .. })))
        );
    }

    #[test]
    #[ignore = "requires compatible Explorer placement, GPU and two outputs; reveals wallpaper"]
    fn session_lease_checkpoint_lock_aborts_recovery_without_spending_attempt() {
        let mut host = native_host();
        let displays = host.display_snapshot();
        let mut displays = displays.iter();
        let first = *displays.next().unwrap();
        let second = *displays.next().expect("requires two active outputs");
        for display in [first, second] {
            host.attach(&display)
                .expect("requires a supported Explorer hierarchy");
        }

        for (stop, expected_visible) in [
            (AttachmentCheckpoint::BeforeHiddenFrame, false),
            (AttachmentCheckpoint::BeforeReveal, false),
            (AttachmentCheckpoint::AfterReveal, true),
            (AttachmentCheckpoint::BeforePublish, true),
        ] {
            host.check_session(SessionCheck::Fresh).unwrap();
            host.recovery_schedule.failures = 2;
            host.schedule_recovery(true);
            let _ = host.events.drain();
            let mut aborted_window = None;
            host.run_recovery_with(
                |_| panic!("topology already verified"),
                |host, display| {
                    host.attach_with_checkpoints(display, false, |host, window, stage| {
                        assert!(
                            aborted_window.is_none(),
                            "ran another stage after observing lock"
                        );
                        if *display == second && stage == stop {
                            assert_eq!(window.is_visible(), expected_visible);
                            aborted_window = Some(window.raw_handle());
                            native::send_test_session_lock(host.controller.as_ref().unwrap(), true);
                        }
                        host.check_session(SessionCheck::Fresh)
                    })
                },
            );
            assert!(!native::test_window_exists(
                aborted_window.expect("recovery reached the interrupted stage")
            ));
            assert!(host.session_blocked);
            assert!(host.recovery_schedule.next.is_none());
            assert_eq!(host.recovery_schedule.failures, 2);
            assert_eq!(host.leases.active_count(), 0);
            assert!(host.surfaces.iter().all(Option::is_none));
            let events = host.events.drain();
            let mut published = events.iter().filter_map(|event| match event {
                HostEvent::SurfaceAttached(lease) => Some(*lease),
                _ => None,
            });
            let first_lease = published
                .next()
                .expect("first recovery attachment succeeded");
            assert!(
                published.next().is_none(),
                "interrupted attachment published a lease"
            );
            let mut retired = events.iter().filter_map(|event| match event {
                HostEvent::SurfaceRetired { lease, .. } => Some(*lease),
                _ => None,
            });
            assert_eq!(retired.next(), Some(first_lease));
            assert!(
                retired.next().is_none(),
                "interrupted attachment retired an unpublished lease"
            );
            native::send_test_session_lock(host.controller.as_ref().unwrap(), false);
            host.check_session(SessionCheck::Fresh).unwrap();
            host.refresh_topology(true).unwrap();
        }
    }

    #[test]
    fn idle_topology_recovery_allows_a_fresh_lease_without_masking_faults() {
        let owner = HostIdentity::new(
            "test.windows-idle-recovery",
            AdapterVersion {
                major: 1,
                minor: 0,
                patch: 0,
            },
            1,
        )
        .unwrap();
        let mut leases = SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
        let display = MonitorIdentity::new(
            MonitorId::new([1; 16]).unwrap(),
            MonitorFallbackMatch::new(0, 0, 1920, 1080).unwrap(),
        );
        leases.update_host_health(HostHealth::Unavailable).unwrap();
        assert_eq!(
            leases.attach(display),
            Err(SurfaceLeaseError::HostNotPresentable)
        );
        assert!(idle_topology_can_restore_health(
            leases.capabilities().health(),
            false,
            false,
        ));
        leases.update_host_health(HostHealth::Degraded).unwrap();
        assert!(leases.attach(display).is_ok());

        assert!(!idle_topology_can_restore_health(
            HostHealth::Unavailable,
            true,
            false
        ));
        assert!(!idle_topology_can_restore_health(
            HostHealth::Unavailable,
            false,
            true
        ));
        assert!(!idle_topology_can_restore_health(
            HostHealth::Faulted,
            false,
            false
        ));
        assert!(!idle_topology_can_restore_health(
            HostHealth::Healthy,
            false,
            false
        ));
    }

    #[test]
    fn attach_shell_check_invalidates_on_verified_exit_despite_placement_errors() {
        for operation in [
            Ok(()),
            Err(WindowsHostError::PlacementVerificationFailed),
            Err(WindowsHostError::AmbiguousHierarchy),
        ] {
            let mut invalidated = false;
            assert_eq!(
                check_attachment_shell_result(operation, Some(Ok(false)), || invalidated = true),
                Err(WindowsHostError::ShellUnavailable),
            );
            assert!(invalidated);
        }
    }

    #[test]
    fn attach_shell_check_preserves_live_hierarchy_and_query_errors() {
        let wait_error = native::NativeError::Win32 {
            operation: "WaitForSingleObject(shell process)",
            code: 6,
        };
        let still_current =
            || panic!("without a verified process exit, do not invalidate the shell");
        assert_eq!(
            check_attachment_shell_result(Ok(()), Some(Ok(true)), still_current),
            Ok(()),
        );
        assert_eq!(
            check_attachment_shell_result(Ok(()), Some(Err(wait_error)), still_current),
            Err(map_native(wait_error)),
        );
        for error in [
            validate_attach_probe(SHELL_PROBE_UNAVAILABLE, crate::HierarchySummary::default())
                .unwrap_err(),
            WindowsHostError::PlacementVerificationFailed,
            map_native(native::NativeError::UnsupportedHierarchy),
            WindowsHostError::AmbiguousHierarchy,
        ] {
            for alive in [None, Some(Ok(true)), Some(Err(wait_error))] {
                assert_eq!(
                    check_attachment_shell_result(
                        Err::<(), _>(error.clone()),
                        alive,
                        still_current
                    )
                    .unwrap_err(),
                    error,
                );
            }
        }
    }

    #[test]
    fn attach_shell_check_early_failure_retires_lease_before_replacement() {
        let owner = HostIdentity::new(
            "test.windows-shell-loss",
            AdapterVersion {
                major: 1,
                minor: 0,
                patch: 0,
            },
            1,
        )
        .unwrap();
        let display = MonitorIdentity::new(
            MonitorId::new([1; 16]).unwrap(),
            MonitorFallbackMatch::new(0, 0, 1920, 1080).unwrap(),
        );
        let scan_error = Err::<(), _>(native::NativeError::OwnedWindowInvalid);
        let exited_during_scan = Err::<(), _>(native::NativeError::ShellProcessExited);
        for (result, alive) in [
            (
                validate_attach_probe(SHELL_PROBE_UNAVAILABLE, crate::HierarchySummary::default()),
                Some(Ok(false)),
            ),
            (
                scan_error.map_err(map_native),
                discovery_process_alive(&scan_error, || Some(Ok(false))),
            ),
            (
                exited_during_scan.map_err(map_native),
                discovery_process_alive(&exited_during_scan, || {
                    panic!("the newly discovered process already proved it exited");
                }),
            ),
        ] {
            let mut leases = SurfaceLeaseRegistry::new(owner, HostRestrictions::empty()).unwrap();
            leases.update_host_health(HostHealth::Healthy).unwrap();
            let old = leases.attach(display).unwrap();
            let mut retirement = None;
            assert_eq!(
                check_attachment_shell_result(result, alive, || {
                    retirement =
                        retire_surface_lease(&mut leases, old, SurfaceRetirementReason::HostLost);
                }),
                Err(WindowsHostError::ShellUnavailable),
            );
            assert_eq!(
                retirement,
                Some(HostEvent::SurfaceRetired {
                    lease: old,
                    reason: SurfaceRetirementReason::HostLost,
                }),
            );
            assert_eq!(
                leases.validate_present(old, display),
                Err(SurfaceLeaseError::RetiredLease),
            );
            let replacement = leases.attach(display).unwrap();
            assert_eq!(
                leases.validate_present(old, display),
                Err(SurfaceLeaseError::StaleGeneration),
            );
            assert!(leases.validate_present(replacement, display).is_ok());
        }
    }

    #[test]
    fn attach_shell_check_preserves_security_and_cancellation_errors_on_exit() {
        for error in [
            WindowsHostError::SecureDesktop,
            WindowsHostError::InvalidFrame(ascii_core::Error::Cancelled),
        ] {
            let mut invalidated = false;
            assert_eq!(
                check_attachment_shell_result(Err::<(), _>(error.clone()), Some(Ok(false)), || {
                    invalidated = true;
                }),
                Err(error),
            );
            assert!(invalidated);
        }
    }

    #[test]
    fn recovery_backoff_is_finite_and_capped() {
        assert_eq!(recovery_delay(0), Duration::from_millis(100));
        assert_eq!(recovery_delay(1), Duration::from_millis(200));
        assert_eq!(recovery_delay(2), Duration::from_millis(400));
        assert_eq!(recovery_delay(3), Duration::from_millis(800));
        assert_eq!(recovery_delay(4), Duration::from_millis(1_600));
        assert_eq!(recovery_delay(u8::MAX), RECOVERY_MAX_DELAY);
        assert_eq!(MAX_RECOVERY_ATTEMPTS, 5);
    }

    #[test]
    fn monitor_ids_are_nonzero_and_change_without_wrap() {
        let first = next_monitor_id().expect("available process-local identity");
        let second = next_monitor_id().expect("available process-local identity");
        assert_ne!(first, second);
        assert_ne!(first.as_bytes(), &[0; ascii_core::ID_BYTES]);
    }
    #[test]
    fn surface_extent_preflight_rejects_zero_and_unrepresentable_sizes() {
        assert_eq!(
            validate_surface_extent(0, 1080, 8192),
            Err(WindowsHostError::InvalidDisplayBounds)
        );
        assert_eq!(
            validate_surface_extent(u32::MAX, 1080, u32::MAX),
            Err(WindowsHostError::InvalidDisplayBounds)
        );
    }

    #[test]
    fn surface_extent_preflight_respects_device_texture_limits() {
        assert_eq!(validate_surface_extent(3840, 2160, 8192), Ok(()));
        assert_eq!(
            validate_surface_extent(8193, 1080, 8192),
            Err(WindowsHostError::SurfaceUnsupported)
        );
    }

    #[test]
    fn disconnected_session_cannot_resume_on_default_input_desktop() {
        assert_eq!(
            require_active_session(Ok(false), || Ok(true)),
            Err(WindowsHostError::SessionUnavailable)
        );
        assert!(matches!(
            require_active_session(
                Err(native::NativeError::Win32 {
                    operation: "WTSQuerySessionInformationW(WTSConnectState)",
                    code: 5,
                }),
                || panic!("unknown connection state must not consult the desktop")
            ),
            Err(WindowsHostError::Win32 { .. })
        ));
    }

    #[test]
    fn active_reconnection_still_requires_default_input_desktop() {
        assert_eq!(
            require_active_session(Ok(true), || Ok(false)),
            Err(WindowsHostError::SecureDesktop)
        );
        assert_eq!(require_active_session(Ok(true), || Ok(true)), Ok(()));
    }
    #[test]
    fn hierarchy_attach_errors_identify_probe_and_native_discovery_stages() {
        let observation = crate::Observation {
            status: crate::ProbeStatus::Experimental,
            reason: crate::ObservationReason::ShellHierarchyObserved,
            error: None,
            win32_error: None,
        };
        let summary = crate::HierarchySummary {
            shell_owned_desktop_view_count: 1,
            desktop_views_parented_by_progman: 1,
            ..crate::HierarchySummary::default()
        };

        let probe_error = validate_attach_probe(SHELL_PROBE_UNAVAILABLE, summary).unwrap_err();
        let probe_message = probe_error.to_string();
        assert!(probe_message.contains("read-only shell hierarchy probe rejected attach"));
        assert!(probe_message.contains("shell-owned views 1"));

        let discovery_error = map_native_after_probe(
            native::NativeError::UnsupportedHierarchy,
            observation,
            summary,
        );
        let discovery_message = discovery_error.to_string();
        assert!(discovery_message.contains("production shell-target discovery"));
        assert!(discovery_message.contains("read-only probe ShellHierarchyObserved"));
        assert!(discovery_message.contains("Progman parents 1"));
    }

    fn test_hierarchy(workerw: usize) -> native::ShellHierarchy {
        native::ShellHierarchy {
            parent: 0x100 as _,
            process_id: 40,
            thread_id: 41,
            dpi_context: 0x7 as _,
            defview: 0x200 as _,
            workerw: workerw as _,
            layout: native::ShellLayout::Raised,
        }
    }

    #[test]
    fn slow_loop_iteration_reobserves_the_session_instead_of_blocking() {
        let start = Instant::now();
        // A heavy scene step or app-launch contention left the observation 2 s old.
        let stale = Some(start);
        let later = start + Duration::from_secs(2);
        for check in [
            SessionCheck::Present,
            SessionCheck::Poll,
            SessionCheck::Fresh,
        ] {
            assert_eq!(
                plan_session_check(check, false, stale, later, false, false),
                SessionPlan::Observe,
                "{check:?}"
            );
        }
        // A fresh observation keeps the per-frame path cheap.
        assert_eq!(
            plan_session_check(
                SessionCheck::Present,
                false,
                Some(start),
                start + Duration::from_millis(16),
                false,
                false
            ),
            SessionPlan::FastPresent
        );
        assert_eq!(
            plan_session_check(
                SessionCheck::Poll,
                false,
                Some(start),
                start + Duration::from_millis(16),
                false,
                false
            ),
            SessionPlan::Reuse
        );
    }

    #[test]
    fn recorded_lock_or_disconnect_still_blocks_and_blocked_presents_are_refused() {
        let now = Instant::now();
        for check in [
            SessionCheck::Present,
            SessionCheck::Poll,
            SessionCheck::Fresh,
        ] {
            assert_eq!(
                plan_session_check(check, false, Some(now), now, true, true),
                SessionPlan::Block
            );
        }
        assert_eq!(
            plan_session_check(SessionCheck::Present, true, None, now, false, false),
            SessionPlan::Refuse
        );
        // A non-blocking notification (unlock, desktop ready) is observed, not refused.
        assert_eq!(
            plan_session_check(SessionCheck::Present, false, Some(now), now, true, false),
            SessionPlan::Observe
        );
    }

    #[test]
    fn secure_desktop_suspends_presentation_without_retiring_surfaces() {
        assert!(!session_result_blocks(&Ok(()), true));
        assert!(!session_result_blocks(
            &Err(WindowsHostError::SecureDesktop),
            false
        ));
        assert!(session_result_blocks(
            &Err(WindowsHostError::SecureDesktop),
            true
        ));
        assert!(session_result_blocks(
            &Err(WindowsHostError::SessionUnavailable),
            false
        ));
    }

    #[test]
    fn hierarchy_watch_adopts_a_recreated_workerw_without_rebuilding() {
        let mut watch = HierarchyWatch::default();
        let now = Instant::now();
        let recreated = test_hierarchy(0x301);
        let action = watch.decide(native::PlacementVerdict::Repair(recreated), now, |slot| {
            assert_eq!(*slot, recreated);
            true
        });
        assert_eq!(action, HierarchyAction::Adopt(recreated));
    }

    #[test]
    fn hierarchy_watch_rebuilds_only_when_the_parent_is_lost() {
        let mut watch = HierarchyWatch::default();
        let now = Instant::now();
        assert_eq!(
            watch.decide(native::PlacementVerdict::Lost, now, |_| panic!("no repair")),
            HierarchyAction::Rebuild
        );
        assert_eq!(
            watch.decide(native::PlacementVerdict::Intact, now, |_| panic!(
                "no repair"
            )),
            HierarchyAction::Keep
        );
    }

    #[test]
    fn hierarchy_watch_holds_through_cloak_and_uncloak() {
        let mut watch = HierarchyWatch::default();
        let start = Instant::now();
        // Task View or a desktop switch can cloak the shell for many seconds.
        for second in 0..30 {
            assert_eq!(
                watch.decide(
                    native::PlacementVerdict::Hold,
                    start + Duration::from_secs(second),
                    |_| panic!("no repair while cloaked")
                ),
                HierarchyAction::Keep
            );
        }
        assert_eq!(
            watch.decide(
                native::PlacementVerdict::Intact,
                start + Duration::from_secs(31),
                |_| panic!("no repair")
            ),
            HierarchyAction::Keep
        );
    }

    #[test]
    fn hierarchy_watch_rebuilds_after_repairs_keep_failing_past_the_grace() {
        let mut watch = HierarchyWatch::default();
        let start = Instant::now();
        let slot = test_hierarchy(0x300);
        let repair = native::PlacementVerdict::Repair(slot);
        assert_eq!(
            watch.decide(repair, start, |_| false),
            HierarchyAction::Keep
        );
        assert_eq!(
            watch.decide(repair, start + REPAIR_GRACE / 2, |_| false),
            HierarchyAction::Keep
        );
        // A success resets the grace.
        assert_eq!(
            watch.decide(repair, start + REPAIR_GRACE / 2, |_| true),
            HierarchyAction::Adopt(slot)
        );
        assert_eq!(
            watch.decide(repair, start + REPAIR_GRACE, |_| false),
            HierarchyAction::Keep
        );
        assert_eq!(
            watch.decide(repair, start + REPAIR_GRACE * 2, |_| false),
            HierarchyAction::Rebuild
        );
    }

    #[test]
    fn taskbar_created_forces_an_immediate_inspection() {
        let mut watch = HierarchyWatch::default();
        let now = Instant::now();
        assert!(!watch.due(now, now));
        watch.force();
        assert!(watch.due(now, now));
        watch.begin();
        assert!(!watch.due(now, now));
        assert!(watch.due(now, now + HIERARCHY_CHECK_INTERVAL));
    }

    #[test]
    fn open_breaker_probes_half_open_automatically() {
        let start = Instant::now();
        let later = start + HALF_OPEN_PROBE_INTERVAL;
        assert!(half_open_probe_due(
            RecoveryCircuit::RetryRequired,
            start,
            later,
            true
        ));
        assert!(!half_open_probe_due(
            RecoveryCircuit::RetryRequired,
            start,
            start + HALF_OPEN_PROBE_INTERVAL / 2,
            true
        ));
        assert!(!half_open_probe_due(
            RecoveryCircuit::RetryRequired,
            start,
            later,
            false
        ));
        assert!(!half_open_probe_due(
            RecoveryCircuit::Closed,
            start,
            later,
            true
        ));
        assert!(!half_open_probe_due(
            RecoveryCircuit::Terminal,
            start,
            later,
            true
        ));
    }

    #[test]
    fn surfaces_adopt_a_new_slot_only_under_the_same_parent() {
        let current = test_hierarchy(0x300);
        assert!(same_shell_parent(&current, &test_hierarchy(0x301)));
        assert!(!same_shell_parent(
            &current,
            &native::ShellHierarchy {
                parent: 0x101 as _,
                ..current
            }
        ));
        assert!(!same_shell_parent(
            &current,
            &native::ShellHierarchy {
                process_id: 7,
                ..current
            }
        ));
        assert!(!same_shell_parent(
            &current,
            &native::ShellHierarchy {
                layout: native::ShellLayout::Legacy,
                ..current
            }
        ));
    }
}
