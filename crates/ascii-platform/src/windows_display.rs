//! Bounded Windows display-topology adaptation into the portable `ascii-core` contract.
//!
//! The native path uses only bounded read-only Win32 queries and caller-owned output HWNDs.
//! Missing scale or identity evidence rejects the entire capture; labels, paths, and handles
//! remain private. Descriptor conversion is independently testable without a live desktop.

use ascii_core::coordinates::{
    CharacterGrid, DesktopLogicalRect, DisplayRoutingMode, FitMode, FittedContent, OutputGeometry,
    OutputRotation, OutputScale, SceneRect, SurfaceRect, TopologySnapshot,
};
use ascii_core::{Generation, MonitorFallbackMatch, MonitorId, MonitorIdentity};
#[cfg(windows)]
use core::ffi::c_void;

/// Hard limit for one display topology enumeration/build.
pub const MAX_WINDOWS_OUTPUTS: usize = 16;

/// Why a complete Windows display snapshot could not be supplied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowsDisplayError {
    /// A required native query was inaccessible or raced with device removal.
    Inaccessible,
    /// Required active target identity or scale evidence could not be established.
    Unknown,
    /// Descriptor values or Windows-reported scale data are malformed.
    Invalid,
    /// The captured topology generation no longer matches the caller's current generation.
    Stale,
    /// The active-output set changed while it was being captured.
    TopologyChanged,
    /// Active source groups, monitor handles, or caller HWNDs do not form an unambiguous mapping.
    CountMismatch,
    /// An active target has no private device-path identity.
    MissingIdentity,
    /// Two active targets resolve to a duplicate identity.
    DuplicateIdentity,
    /// Windows returned an unsupported target rotation.
    UnknownRotation,
    /// Effective scale was absent, non-per-monitor-aware, or out of range.
    InvalidScale,
    /// Native dimension or scale arithmetic exceeded its representable range.
    Overflow,
    /// Enumeration or construction would exceed a fixed resource limit.
    ResourceLimit,
}

/// Bounded active-output record used for deterministic conversion.
///
/// `scale_percent` expresses `OutputScale` as output-surface pixels per output-logical unit, with
/// 100% meaning 1:1; it is not Windows monitor DPI. Native per-monitor-aware physical-pixel capture
/// uses 100%. `GetDpiForWindow` is validated as evidence only and never applied as a multiplier.
/// Synthetic/portable descriptors may represent explicit scales from 50% through 500%. `id` is
/// opaque and is never logged.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct WindowsOutputDescriptor {
    id: [u8; 16],
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    scale_numerator: u32,
    scale_denominator: u32,
    rotation: OutputRotation,
    columns: u32,
    rows: u32,
}

/// Physical virtual-desktop bounds in Windows' current orientation.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct WindowsOutputBounds {
    /// Left edge in physical virtual-desktop pixels; may be negative.
    pub left: i32,
    /// Top edge in physical virtual-desktop pixels; may be negative.
    pub top: i32,
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
}

impl WindowsOutputBounds {
    #[must_use]
    pub const fn new(left: i32, top: i32, width: u32, height: u32) -> Self {
        Self {
            left,
            top,
            width,
            height,
        }
    }
}

impl WindowsOutputDescriptor {
    /// Creates a descriptor from physical desktop bounds and an explicit `OutputScale` percentage.
    #[must_use]
    pub const fn new(
        id: [u8; 16],
        bounds: WindowsOutputBounds,
        scale_percent: u16,
        rotation: OutputRotation,
        columns: u32,
        rows: u32,
    ) -> Self {
        Self {
            id,
            left: bounds.left,
            top: bounds.top,
            width: bounds.width,
            height: bounds.height,
            scale_numerator: scale_percent as u32,
            scale_denominator: 100,
            rotation,
            columns,
            rows,
        }
    }

    fn with_physical_desktop_pixels(self, dpi: u32) -> Result<Self, WindowsDisplayError> {
        if !(48..=480).contains(&dpi) {
            return Err(WindowsDisplayError::InvalidScale);
        }
        // The core desktop points and output surface are both in PM-aware physical pixels.
        // Effective DPI is validated evidence, not another multiplier on physical bounds.
        Ok(self)
    }

    fn with_monitor_identity(
        mut self,
        identity: MonitorIdentity,
    ) -> Result<Self, WindowsDisplayError> {
        let fallback = identity.fallback();
        if fallback.desktop_origin_x() != self.left
            || fallback.desktop_origin_y() != self.top
            || fallback.width_px() != self.width
            || fallback.height_px() != self.height
        {
            return Err(WindowsDisplayError::Stale);
        }
        self.id = *identity.id().as_bytes();
        Ok(self)
    }

    /// Returns the core identity and geometry fallback encoded by this descriptor.
    pub fn identity(&self) -> Result<MonitorIdentity, WindowsDisplayError> {
        let id = MonitorId::new(self.id).map_err(|_| WindowsDisplayError::Invalid)?;
        let fallback = MonitorFallbackMatch::new(self.left, self.top, self.width, self.height)
            .map_err(|_| WindowsDisplayError::Invalid)?;
        Ok(MonitorIdentity::new(id, fallback))
    }
}

/// Converts a complete descriptor list to one validated portable topology value.
///
/// No partial result is returned: invalid IDs, duplicate IDs, incompatible mirror bounds,
/// unsupported scale values, bad dimensions, and over-budget inputs all reject the whole list.
pub fn build_windows_topology<const CAPACITY: usize>(
    generation: Generation,
    mode: DisplayRoutingMode,
    descriptors: &[WindowsOutputDescriptor],
) -> Result<TopologySnapshot<CAPACITY>, WindowsDisplayError> {
    if descriptors.is_empty()
        || descriptors.len() > MAX_WINDOWS_OUTPUTS
        || descriptors.len() > CAPACITY
    {
        return Err(
            if descriptors.len() > MAX_WINDOWS_OUTPUTS || descriptors.len() > CAPACITY {
                WindowsDisplayError::ResourceLimit
            } else {
                WindowsDisplayError::Invalid
            },
        );
    }

    let first_geometry = descriptor_geometry(&descriptors[0])?;
    let mut geometries = [first_geometry; MAX_WINDOWS_OUTPUTS];
    for index in 1..descriptors.len() {
        let descriptor = &descriptors[index];
        if descriptors[..index]
            .iter()
            .any(|prior| prior.id == descriptor.id)
        {
            return Err(WindowsDisplayError::DuplicateIdentity);
        }
        geometries[index] = descriptor_geometry(descriptor)?;
    }
    TopologySnapshot::new(generation, mode, &geometries[..descriptors.len()])
        .map_err(|_| WindowsDisplayError::Invalid)
}

fn descriptor_geometry(
    descriptor: &WindowsOutputDescriptor,
) -> Result<OutputGeometry, WindowsDisplayError> {
    let monitor = descriptor.identity()?.id();
    if descriptor.scale_denominator == 0 {
        return Err(WindowsDisplayError::InvalidScale);
    }
    let scale = f64::from(descriptor.scale_numerator) / f64::from(descriptor.scale_denominator);
    if !(0.5..=5.0).contains(&scale) {
        return Err(WindowsDisplayError::InvalidScale);
    }
    let desktop = DesktopLogicalRect::new(
        f64::from(descriptor.left),
        f64::from(descriptor.top),
        f64::from(descriptor.width),
        f64::from(descriptor.height),
    )
    .map_err(|_| WindowsDisplayError::Invalid)?;
    let output_scale = OutputScale::new(scale, scale).map_err(|_| WindowsDisplayError::Invalid)?;
    let (surface_width, surface_height) = match descriptor.rotation {
        OutputRotation::None | OutputRotation::Clockwise180 => (
            f64::from(descriptor.width) * scale,
            f64::from(descriptor.height) * scale,
        ),
        OutputRotation::Clockwise90 | OutputRotation::Clockwise270 => (
            f64::from(descriptor.height) * scale,
            f64::from(descriptor.width) * scale,
        ),
    };
    let surface = SurfaceRect::new(0.0, 0.0, surface_width, surface_height)
        .map_err(|_| WindowsDisplayError::Invalid)?;
    let scene = SceneRect::new(0.0, 0.0, 1.0, 1.0).map_err(|_| WindowsDisplayError::Invalid)?;
    let fitted = FittedContent::new(surface, scene, FitMode::Stretch)
        .map_err(|_| WindowsDisplayError::Invalid)?;
    let grid = CharacterGrid::new(descriptor.columns, descriptor.rows)
        .map_err(|_| WindowsDisplayError::Invalid)?;
    OutputGeometry::new(
        monitor,
        desktop,
        output_scale,
        descriptor.rotation,
        fitted,
        grid,
    )
    .map_err(|_| WindowsDisplayError::Invalid)
}

/// Native monitor bounds and desktop points are already in the target's current orientation.
/// Validate the reported target rotation, but never apply it again to the physical surface.
fn native_surface_rotation(target_rotation: u32) -> Result<OutputRotation, WindowsDisplayError> {
    match target_rotation {
        1..=4 => Ok(OutputRotation::None),
        _ => Err(WindowsDisplayError::UnknownRotation),
    }
}

/// Checks that a snapshot remains applicable to a caller's current topology generation.
pub fn ensure_windows_generation<const CAPACITY: usize>(
    snapshot: &TopologySnapshot<CAPACITY>,
    current: Generation,
) -> Result<(), WindowsDisplayError> {
    if snapshot.generation().is_current(current) {
        Ok(())
    } else {
        Err(WindowsDisplayError::Stale)
    }
}

/// Existing caller-owned output HWND and its host-assigned identity/grid; ownership stays caller-side.
///
/// Keep this handle valid for enumeration. The identity ID is reused verbatim in the returned
/// `ascii-core` topology, so host events can select the same transform without a translation table.
#[cfg(windows)]
#[derive(Clone, Copy)]
pub struct WindowsSurfaceWindow {
    hwnd: *mut c_void,
    identity: MonitorIdentity,
    columns: u32,
    rows: u32,
}

#[cfg(windows)]
impl WindowsSurfaceWindow {
    /// Wraps an existing HWND with the host's current monitor identity and prepared grid.
    #[must_use]
    pub const fn from_raw(
        hwnd: *mut c_void,
        identity: MonitorIdentity,
        columns: u32,
        rows: u32,
    ) -> Option<Self> {
        if hwnd.is_null() || columns == 0 || rows == 0 {
            None
        } else {
            Some(Self {
                hwnd,
                identity,
                columns,
                rows,
            })
        }
    }

    /// Returns the caller-owned identity reused by the topology snapshot.
    #[must_use]
    pub const fn identity(self) -> MonitorIdentity {
        self.identity
    }
}

/// Captures a complete active Windows topology using existing per-source surface windows as
/// per-monitor DPI evidence. Active target paths sharing a source are grouped to one monitor/HWND.
///
/// Caller HWNDs and their monitor mappings must remain valid throughout capture. The bounded
/// double-read detects observed mid-capture changes only; topology may change immediately after
/// return. Callers must invalidate the generation on later topology/mapping changes and recheck
/// the snapshot generation when using its transforms. The adapter never changes thread DPI
/// context and does not use `GetDpiForMonitor`.
#[cfg(windows)]
pub fn enumerate_active_windows_topology(
    generation: Generation,
    mode: DisplayRoutingMode,
    windows: &[WindowsSurfaceWindow],
) -> Result<TopologySnapshot<MAX_WINDOWS_OUTPUTS>, WindowsDisplayError> {
    native::enumerate(generation, mode, windows)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod native {
    use super::{
        DisplayRoutingMode, Generation, MAX_WINDOWS_OUTPUTS, TopologySnapshot, WindowsDisplayError,
        WindowsOutputBounds, WindowsOutputDescriptor, WindowsSurfaceWindow, build_windows_topology,
        native_surface_rotation,
    };
    use core::ffi::c_void;
    use core::mem::size_of;

    type Handle = *mut c_void;
    type Bool = i32;
    type Lparam = isize;
    const MAX_MODES: usize = MAX_WINDOWS_OUTPUTS * 2;
    const QDC_ONLY_ACTIVE_PATHS: u32 = 2;
    const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
    const DPI_AWARENESS_PER_MONITOR: i32 = 2;
    const MONITOR_DEFAULTTONULL: u32 = 0;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct MonitorInfoExW {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
        device: [u16; 32],
    }
    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Luid {
        low: u32,
        high: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rational {
        numerator: u32,
        denominator: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SourceInfo {
        adapter: Luid,
        id: u32,
        mode_index: u32,
        flags: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct TargetInfo {
        adapter: Luid,
        id: u32,
        mode_index: u32,
        technology: u32,
        rotation: u32,
        scaling: u32,
        refresh: Rational,
        scanline: u32,
        available: Bool,
        flags: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PathInfo {
        source: SourceInfo,
        target: TargetInfo,
        flags: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Region {
        width: u32,
        height: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VideoSignalInfo {
        pixel_rate: u64,
        hsync: Rational,
        vsync: Rational,
        active: Region,
        total: Region,
        standard: u32,
        scanline: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct TargetMode {
        signal: VideoSignalInfo,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SourceMode {
        width: u32,
        height: u32,
        pixel_format: u32,
        x: i32,
        y: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    union ModeData {
        target: TargetMode,
        source: SourceMode,
        padding: [u64; 6],
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ModeInfo {
        kind: u32,
        id: u32,
        adapter: Luid,
        data: ModeData,
    }
    #[repr(C)]
    struct DeviceInfoHeader {
        kind: u32,
        size: u32,
        adapter: Luid,
        id: u32,
    }
    #[repr(C)]
    struct SourceDeviceName {
        header: DeviceInfoHeader,
        name: [u16; 32],
    }
    #[repr(C)]
    struct TargetDeviceName {
        header: DeviceInfoHeader,
        flags: u32,
        technology: u32,
        manufacturer: u16,
        product: u16,
        connector: u32,
        friendly: [u16; 64],
        path: [u16; 128],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplayMonitors(
            dc: Handle,
            clip: *const Rect,
            callback: Option<unsafe extern "system" fn(Handle, Handle, *mut Rect, Lparam) -> Bool>,
            data: Lparam,
        ) -> Bool;
        fn GetMonitorInfoW(monitor: Handle, info: *mut MonitorInfoExW) -> Bool;
        fn GetDisplayConfigBufferSizes(
            flags: u32,
            path_count: *mut u32,
            mode_count: *mut u32,
        ) -> i32;
        fn QueryDisplayConfig(
            flags: u32,
            path_count: *mut u32,
            paths: *mut PathInfo,
            mode_count: *mut u32,
            modes: *mut ModeInfo,
            topology_id: *mut u32,
        ) -> i32;
        fn DisplayConfigGetDeviceInfo(header: *mut DeviceInfoHeader) -> i32;
        fn MonitorFromWindow(window: Handle, flags: u32) -> Handle;
        fn GetDpiForWindow(window: Handle) -> u32;
        fn GetWindowDpiAwarenessContext(window: Handle) -> Handle;
        fn GetThreadDpiAwarenessContext() -> Handle;
        fn GetAwarenessFromDpiAwarenessContext(context: Handle) -> i32;
    }

    #[derive(Clone, Copy)]
    struct Monitor {
        handle: Handle,
        bounds: Rect,
        device: [u16; 32],
    }
    const EMPTY_MONITOR: Monitor = Monitor {
        handle: core::ptr::null_mut(),
        bounds: Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        device: [0; 32],
    };
    struct MonitorScan {
        entries: [Monitor; MAX_WINDOWS_OUTPUTS],
        len: usize,
        error: Option<WindowsDisplayError>,
    }

    unsafe extern "system" fn visit_monitor(
        handle: Handle,
        _dc: Handle,
        _rect: *mut Rect,
        data: Lparam,
    ) -> Bool {
        // SAFETY: EnumDisplayMonitors invokes this callback synchronously with the live scan pointer.
        let scan = unsafe { &mut *(data as *mut MonitorScan) };
        if scan.len == MAX_WINDOWS_OUTPUTS {
            scan.error = Some(WindowsDisplayError::ResourceLimit);
            return 0;
        }
        let mut info = MonitorInfoExW {
            size: size_of::<MonitorInfoExW>() as u32,
            monitor: Rect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            work: Rect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            flags: 0,
            device: [0; 32],
        };
        // SAFETY: callback monitor is live and info is writable for the duration of this call.
        if unsafe { GetMonitorInfoW(handle, &mut info) } == 0
            || info.monitor.right <= info.monitor.left
            || info.monitor.bottom <= info.monitor.top
            || !terminated(&info.device)
            || info.device[0] == 0
        {
            scan.error = Some(WindowsDisplayError::Inaccessible);
            return 0;
        }
        scan.entries[scan.len] = Monitor {
            handle,
            bounds: info.monitor,
            device: info.device,
        };
        scan.len += 1;
        1
    }

    fn terminated(value: &[u16]) -> bool {
        value.contains(&0)
    }
    fn fold_ascii(unit: u16) -> u16 {
        if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
            unit + 32
        } else {
            unit
        }
    }
    fn same_name(a: &[u16], b: &[u16]) -> bool {
        let a_len = a.iter().position(|ch| *ch == 0).unwrap_or(a.len());
        let b_len = b.iter().position(|ch| *ch == 0).unwrap_or(b.len());
        a_len == b_len
            && a[..a_len]
                .iter()
                .zip(&b[..b_len])
                .all(|(x, y)| fold_ascii(*x) == fold_ascii(*y))
    }

    fn monitor_set() -> Result<MonitorScan, WindowsDisplayError> {
        let mut scan = MonitorScan {
            entries: [EMPTY_MONITOR; MAX_WINDOWS_OUTPUTS],
            len: 0,
            error: None,
        };
        // SAFETY: synchronous enumeration retains no callback data after returning.
        let ok = unsafe {
            EnumDisplayMonitors(
                core::ptr::null_mut(),
                core::ptr::null(),
                Some(visit_monitor),
                &mut scan as *mut _ as Lparam,
            )
        };
        if let Some(error) = scan.error {
            return Err(error);
        }
        if ok == 0 {
            return Err(WindowsDisplayError::Inaccessible);
        }
        if scan.len == 0 {
            return Err(WindowsDisplayError::Unknown);
        }
        Ok(scan)
    }

    fn source_name(path: &PathInfo) -> Result<[u16; 32], WindowsDisplayError> {
        let mut value = SourceDeviceName {
            header: DeviceInfoHeader {
                kind: 1,
                size: size_of::<SourceDeviceName>() as u32,
                adapter: path.source.adapter,
                id: path.source.id,
            },
            name: [0; 32],
        };
        // SAFETY: the tagged source-name record is writable and has the required exact layout.
        if unsafe { DisplayConfigGetDeviceInfo(&mut value.header) } != 0 {
            return Err(WindowsDisplayError::Inaccessible);
        }
        if !terminated(&value.name) || value.name[0] == 0 {
            return Err(WindowsDisplayError::CountMismatch);
        }
        Ok(value.name)
    }

    fn target_path(path: &PathInfo) -> Result<[u16; 128], WindowsDisplayError> {
        let mut value = TargetDeviceName {
            header: DeviceInfoHeader {
                kind: 2,
                size: size_of::<TargetDeviceName>() as u32,
                adapter: path.target.adapter,
                id: path.target.id,
            },
            flags: 0,
            technology: 0,
            manufacturer: 0,
            product: 0,
            connector: 0,
            friendly: [0; 64],
            path: [0; 128],
        };
        // SAFETY: the tagged target-name record is writable and has the required exact layout.
        if unsafe { DisplayConfigGetDeviceInfo(&mut value.header) } != 0 {
            return Err(WindowsDisplayError::Inaccessible);
        }
        if !terminated(&value.path) || value.path[0] == 0 {
            return Err(WindowsDisplayError::MissingIdentity);
        }
        Ok(value.path)
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Capture {
        descriptors: [WindowsOutputDescriptor; MAX_WINDOWS_OUTPUTS],
        handles: [Handle; MAX_WINDOWS_OUTPUTS],
        window_handles: [Handle; MAX_WINDOWS_OUTPUTS],
        target_paths: [[u16; 128]; MAX_WINDOWS_OUTPUTS],
        target_source_names: [[u16; 32]; MAX_WINDOWS_OUTPUTS],
        target_count: usize,
        len: usize,
    }

    pub(super) fn record_source_group(
        groups: &mut [[u16; 32]; MAX_WINDOWS_OUTPUTS],
        count: &mut usize,
        source: [u16; 32],
    ) -> Result<bool, WindowsDisplayError> {
        if groups[..*count]
            .iter()
            .any(|prior| same_name(prior, &source))
        {
            return Ok(false);
        }
        if *count == MAX_WINDOWS_OUTPUTS {
            return Err(WindowsDisplayError::ResourceLimit);
        }
        groups[*count] = source;
        *count += 1;
        Ok(true)
    }

    pub(super) fn record_target_path(
        paths: &mut [[u16; 128]; MAX_WINDOWS_OUTPUTS],
        count: &mut usize,
        path: [u16; 128],
    ) -> Result<(), WindowsDisplayError> {
        if paths[..*count].contains(&path) {
            return Err(WindowsDisplayError::DuplicateIdentity);
        }
        if *count == MAX_WINDOWS_OUTPUTS {
            return Err(WindowsDisplayError::ResourceLimit);
        }
        paths[*count] = path;
        *count += 1;
        Ok(())
    }

    fn validate_query_counts(
        allocated_paths: u32,
        allocated_modes: u32,
        path_count: u32,
        mode_count: u32,
    ) -> Result<(), WindowsDisplayError> {
        // GetDisplayConfigBufferSizes can overestimate the required capacity.
        if path_count > allocated_paths || mode_count > allocated_modes {
            return Err(WindowsDisplayError::TopologyChanged);
        }
        Ok(())
    }

    fn query_bounded_counts(
        estimated_paths: u32,
        estimated_modes: u32,
        query: impl FnOnce(&mut u32, &mut u32) -> i32,
    ) -> Result<(u32, u32), WindowsDisplayError> {
        let mut path_count = estimated_paths.min(MAX_WINDOWS_OUTPUTS as u32);
        let mut mode_count = estimated_modes.min(MAX_MODES as u32);
        let allocated_paths = path_count;
        let allocated_modes = mode_count;
        let status = query(&mut path_count, &mut mode_count);
        if status == ERROR_INSUFFICIENT_BUFFER {
            // Either estimate may have become too small, including the one not clamped.
            return Err(WindowsDisplayError::TopologyChanged);
        }
        if status != 0 {
            return Err(WindowsDisplayError::Inaccessible);
        }
        validate_query_counts(allocated_paths, allocated_modes, path_count, mode_count)?;
        Ok((path_count, mode_count))
    }

    fn capture(windows: &[WindowsSurfaceWindow]) -> Result<Capture, WindowsDisplayError> {
        let thread_context = unsafe { GetThreadDpiAwarenessContext() };
        if thread_context.is_null()
            || unsafe { GetAwarenessFromDpiAwarenessContext(thread_context) }
                != DPI_AWARENESS_PER_MONITOR
        {
            return Err(WindowsDisplayError::InvalidScale);
        }
        let monitors = monitor_set()?;
        if windows.len() != monitors.len {
            return Err(WindowsDisplayError::CountMismatch);
        }
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        // SAFETY: output pointers refer to writable scalar values.
        let status = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        };
        if status != 0 {
            return Err(WindowsDisplayError::Inaccessible);
        }
        if path_count == 0 {
            return Err(WindowsDisplayError::Unknown);
        }
        let zero_luid = Luid { low: 0, high: 0 };
        let zero_rational = Rational {
            numerator: 0,
            denominator: 0,
        };
        let empty_path = PathInfo {
            source: SourceInfo {
                adapter: zero_luid,
                id: 0,
                mode_index: 0,
                flags: 0,
            },
            target: TargetInfo {
                adapter: zero_luid,
                id: 0,
                mode_index: 0,
                technology: 0,
                rotation: 0,
                scaling: 0,
                refresh: zero_rational,
                scanline: 0,
                available: 0,
                flags: 0,
            },
            flags: 0,
        };
        let empty_mode = ModeInfo {
            kind: 0,
            id: 0,
            adapter: zero_luid,
            data: ModeData { padding: [0; 6] },
        };
        let mut paths = [empty_path; MAX_WINDOWS_OUTPUTS];
        let mut modes = [empty_mode; MAX_MODES];
        // QDC_ONLY_ACTIVE_PATHS requires a null currentTopologyId.
        let (path_count, _mode_count) =
            query_bounded_counts(path_count, mode_count, |path_count, mode_count| {
                // SAFETY: the counts are clamped to the initialized arrays' capacities, and the
                // topology ID is deliberately null per the API contract.
                unsafe {
                    QueryDisplayConfig(
                        QDC_ONLY_ACTIVE_PATHS,
                        path_count,
                        paths.as_mut_ptr(),
                        mode_count,
                        modes.as_mut_ptr(),
                        core::ptr::null_mut(),
                    )
                }
            })?;
        if (path_count as usize) < monitors.len {
            return Err(WindowsDisplayError::CountMismatch);
        }

        let mut source_groups = [[0; 32]; MAX_WINDOWS_OUTPUTS];
        let mut source_count = 0usize;
        let mut target_paths = [[0; 128]; MAX_WINDOWS_OUTPUTS];
        let mut target_source_names = [[0; 32]; MAX_WINDOWS_OUTPUTS];
        let mut target_count = 0usize;
        let mut result: Option<Capture> = None;
        for path in &paths[..path_count as usize] {
            // An active path can become unavailable transiently during monitor removal.
            if path.target.available == 0 {
                return Err(WindowsDisplayError::TopologyChanged);
            }
            let source = source_name(path)?;
            let new_source = record_source_group(&mut source_groups, &mut source_count, source)?;
            let mut matched_monitor = None;
            for candidate in &monitors.entries[..monitors.len] {
                if same_name(&candidate.device, &source) {
                    if matched_monitor.is_some() {
                        return Err(WindowsDisplayError::CountMismatch);
                    }
                    matched_monitor = Some(candidate);
                }
            }
            let monitor = matched_monitor.ok_or(WindowsDisplayError::CountMismatch)?;
            let path_name = target_path(path)?;
            record_target_path(&mut target_paths, &mut target_count, path_name)?;
            target_source_names[target_count - 1] = source;

            let mut selected_window: Option<&WindowsSurfaceWindow> = None;
            for candidate in windows {
                let found_monitor =
                    unsafe { MonitorFromWindow(candidate.hwnd, MONITOR_DEFAULTTONULL) };
                if found_monitor == monitor.handle {
                    if selected_window.is_some() {
                        return Err(WindowsDisplayError::CountMismatch);
                    }
                    selected_window = Some(candidate);
                }
            }
            let evidence = selected_window.ok_or(WindowsDisplayError::CountMismatch)?;
            let hwnd = evidence.hwnd;
            let context = unsafe { GetWindowDpiAwarenessContext(hwnd) };
            if context.is_null()
                || unsafe { GetAwarenessFromDpiAwarenessContext(context) }
                    != DPI_AWARENESS_PER_MONITOR
            {
                return Err(WindowsDisplayError::InvalidScale);
            }
            let dpi = unsafe { GetDpiForWindow(hwnd) };
            if dpi == 0 {
                return Err(WindowsDisplayError::InvalidScale);
            }
            let bounds = monitor.bounds;
            let width = u32::try_from(i64::from(bounds.right) - i64::from(bounds.left))
                .map_err(|_| WindowsDisplayError::Overflow)?;
            let height = u32::try_from(i64::from(bounds.bottom) - i64::from(bounds.top))
                .map_err(|_| WindowsDisplayError::Overflow)?;
            let rotation = native_surface_rotation(path.target.rotation)?;
            if !new_source {
                continue;
            }
            let descriptor = WindowsOutputDescriptor::new(
                *evidence.identity.id().as_bytes(),
                WindowsOutputBounds::new(bounds.left, bounds.top, width, height),
                100,
                rotation,
                evidence.columns,
                evidence.rows,
            )
            .with_physical_desktop_pixels(dpi)?
            .with_monitor_identity(evidence.identity)?;
            if let Some(current) = result.as_mut() {
                if current.len == MAX_WINDOWS_OUTPUTS {
                    return Err(WindowsDisplayError::ResourceLimit);
                }
                current.descriptors[current.len] = descriptor;
                current.handles[current.len] = monitor.handle;
                current.window_handles[current.len] = hwnd;
                current.len += 1;
            } else {
                let mut handles = [core::ptr::null_mut(); MAX_WINDOWS_OUTPUTS];
                let mut window_handles = [core::ptr::null_mut(); MAX_WINDOWS_OUTPUTS];
                handles[0] = monitor.handle;
                window_handles[0] = hwnd;
                result = Some(Capture {
                    descriptors: [descriptor; MAX_WINDOWS_OUTPUTS],
                    handles,
                    window_handles,
                    target_paths: [[0; 128]; MAX_WINDOWS_OUTPUTS],
                    target_source_names: [[0; 32]; MAX_WINDOWS_OUTPUTS],
                    target_count: 0,
                    len: 1,
                });
            }
        }
        if source_count != monitors.len {
            return Err(WindowsDisplayError::CountMismatch);
        }
        let mut capture = result.ok_or(WindowsDisplayError::Unknown)?;
        capture.target_paths = target_paths;
        capture.target_source_names = target_source_names;
        capture.target_count = target_count;
        Ok(capture)
    }

    pub(super) fn enumerate(
        generation: Generation,
        mode: DisplayRoutingMode,
        windows: &[WindowsSurfaceWindow],
    ) -> Result<TopologySnapshot<MAX_WINDOWS_OUTPUTS>, WindowsDisplayError> {
        if windows.is_empty() {
            return Err(WindowsDisplayError::Unknown);
        }
        if windows.len() > MAX_WINDOWS_OUTPUTS {
            return Err(WindowsDisplayError::ResourceLimit);
        }
        let initial = capture(windows)?;
        let current = capture(windows)?;
        if initial != current {
            return Err(WindowsDisplayError::TopologyChanged);
        }
        if matches!(mode, DisplayRoutingMode::Mirror { .. }) && initial.len < 2 {
            return Err(WindowsDisplayError::CountMismatch);
        }
        build_windows_topology(generation, mode, &initial.descriptors[..initial.len])
    }
    #[cfg(test)]
    mod abi_tests {
        use super::*;
        #[test]
        fn query_accepts_overestimated_buffer_sizes() {
            assert_eq!(validate_query_counts(4, 8, 2, 4), Ok(()));
            assert_eq!(validate_query_counts(2, 4, 2, 4), Ok(()));
            assert_eq!(
                validate_query_counts(2, 4, 3, 4),
                Err(WindowsDisplayError::TopologyChanged)
            );
            assert_eq!(
                validate_query_counts(2, 4, 2, 5),
                Err(WindowsDisplayError::TopologyChanged)
            );
        }

        #[test]
        fn bounded_query_accepts_overestimates_and_reports_insufficient_buffers() {
            let estimate_paths = MAX_WINDOWS_OUTPUTS as u32 + 1;
            let estimate_modes = MAX_MODES as u32 + 1;
            let result = query_bounded_counts(estimate_paths, estimate_modes, |paths, modes| {
                assert_eq!(
                    (*paths, *modes),
                    (MAX_WINDOWS_OUTPUTS as u32, MAX_MODES as u32)
                );
                *paths = MAX_WINDOWS_OUTPUTS as u32;
                *modes = MAX_MODES as u32;
                0
            });
            assert_eq!(
                result,
                Ok((MAX_WINDOWS_OUTPUTS as u32, MAX_MODES as u32))
            );
            assert_eq!(
                query_bounded_counts(estimate_paths, estimate_modes, |paths, modes| {
                    assert_eq!(
                        (*paths, *modes),
                        (MAX_WINDOWS_OUTPUTS as u32, MAX_MODES as u32)
                    );
                    ERROR_INSUFFICIENT_BUFFER
                }),
                Err(WindowsDisplayError::TopologyChanged)
            );
            // The path estimate can exceed the cap while the mode estimate has become
            // stale: 15 actual paths fit, but three modes no longer fit in the estimated two.
            assert_eq!(
                query_bounded_counts(estimate_paths, 2, |paths, modes| {
                    assert_eq!((*paths, *modes), (MAX_WINDOWS_OUTPUTS as u32, 2));
                    ERROR_INSUFFICIENT_BUFFER
                }),
                Err(WindowsDisplayError::TopologyChanged)
            );
            assert_eq!(
                query_bounded_counts(1, 2, |_, _| ERROR_INSUFFICIENT_BUFFER),
                Err(WindowsDisplayError::TopologyChanged)
            );
        }

        #[test]
        fn repr_c_layouts_match_windows_sdk_abi() {
            assert_eq!(size_of::<Rect>(), 16);
            assert_eq!(core::mem::offset_of!(Rect, right), 8);
            assert_eq!(core::mem::offset_of!(Rect, bottom), 12);

            assert_eq!(size_of::<MonitorInfoExW>(), 104);
            assert_eq!(core::mem::offset_of!(MonitorInfoExW, monitor), 4);
            assert_eq!(core::mem::offset_of!(MonitorInfoExW, work), 20);
            assert_eq!(core::mem::offset_of!(MonitorInfoExW, flags), 36);
            assert_eq!(core::mem::offset_of!(MonitorInfoExW, device), 40);

            assert_eq!(size_of::<Luid>(), 8);
            assert_eq!(size_of::<Rational>(), 8);
            assert_eq!(size_of::<SourceInfo>(), 20);
            assert_eq!(core::mem::offset_of!(SourceInfo, id), 8);
            assert_eq!(core::mem::offset_of!(SourceInfo, mode_index), 12);
            assert_eq!(size_of::<TargetInfo>(), 48);
            assert_eq!(core::mem::offset_of!(TargetInfo, refresh), 28);
            assert_eq!(core::mem::offset_of!(TargetInfo, available), 40);
            assert_eq!(core::mem::offset_of!(TargetInfo, flags), 44);
            assert_eq!(size_of::<PathInfo>(), 72);
            assert_eq!(core::mem::offset_of!(PathInfo, target), 20);
            assert_eq!(core::mem::offset_of!(PathInfo, flags), 68);

            assert_eq!(size_of::<Region>(), 8);
            assert_eq!(size_of::<VideoSignalInfo>(), 48);
            assert_eq!(core::mem::offset_of!(VideoSignalInfo, active), 24);
            assert_eq!(core::mem::offset_of!(VideoSignalInfo, standard), 40);
            assert_eq!(size_of::<TargetMode>(), 48);
            assert_eq!(size_of::<SourceMode>(), 20);
            assert_eq!(size_of::<ModeData>(), 48);
            assert_eq!(size_of::<ModeInfo>(), 64);
            assert_eq!(core::mem::offset_of!(ModeInfo, data), 16);

            assert_eq!(size_of::<DeviceInfoHeader>(), 20);
            assert_eq!(core::mem::offset_of!(DeviceInfoHeader, adapter), 8);
            assert_eq!(core::mem::offset_of!(DeviceInfoHeader, id), 16);
            assert_eq!(size_of::<SourceDeviceName>(), 84);
            assert_eq!(core::mem::offset_of!(SourceDeviceName, name), 20);
            assert_eq!(size_of::<TargetDeviceName>(), 420);
            assert_eq!(core::mem::offset_of!(TargetDeviceName, friendly), 36);
            assert_eq!(core::mem::offset_of!(TargetDeviceName, path), 164);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ascii_core::coordinates::{CoordinateError, DesktopLogicalPoint, SceneClockGroupId};

    fn descriptor(
        id: u8,
        left: i32,
        top: i32,
        width: u32,
        height: u32,
        scale: u16,
        rotation: OutputRotation,
    ) -> WindowsOutputDescriptor {
        let mut bytes = [0; 16];
        bytes[15] = id;
        WindowsOutputDescriptor::new(
            bytes,
            WindowsOutputBounds::new(left, top, width, height),
            scale,
            rotation,
            80,
            45,
        )
    }

    fn synthetic_source_name(name: &str) -> [u16; 32] {
        let mut result = [0; 32];
        for (out, byte) in result.iter_mut().zip(name.bytes()) {
            *out = u16::from(byte);
        }
        result
    }

    fn synthetic_target_path(path: &str) -> [u16; 128] {
        let mut result = [0; 128];
        for (out, byte) in result.iter_mut().zip(path.bytes()) {
            *out = u16::from(byte);
        }
        result
    }

    #[test]
    fn clone_target_paths_group_by_source_and_compare_exact_paths() {
        let mut groups = [[0; 32]; MAX_WINDOWS_OUTPUTS];
        let mut group_count = 0;
        assert!(
            native::record_source_group(
                &mut groups,
                &mut group_count,
                synthetic_source_name(r"\\.\DISPLAY1")
            )
            .unwrap()
        );
        assert!(
            !native::record_source_group(
                &mut groups,
                &mut group_count,
                synthetic_source_name(r"\\.\display1")
            )
            .unwrap()
        );
        assert!(
            native::record_source_group(
                &mut groups,
                &mut group_count,
                synthetic_source_name(r"\\.\DISPLAY2")
            )
            .unwrap()
        );
        assert_eq!(group_count, 2);

        let mut target_paths = [[0; 128]; MAX_WINDOWS_OUTPUTS];
        let mut target_count = 0;
        let first = synthetic_target_path(r"\\?\DISPLAY#TARGET1");
        let second = synthetic_target_path(r"\\?\DISPLAY#TARGET2");
        native::record_target_path(&mut target_paths, &mut target_count, first).unwrap();
        native::record_target_path(&mut target_paths, &mut target_count, second).unwrap();
        assert_eq!(target_count, 2);
        assert!(matches!(
            native::record_target_path(&mut target_paths, &mut target_count, first),
            Err(WindowsDisplayError::DuplicateIdentity)
        ));
    }

    #[test]
    fn supported_scales_preserve_geometry_and_round_trip() {
        for (id, scale) in [(1, 100), (2, 125), (3, 150), (4, 200)] {
            let generation = Generation::from_value(u64::from(id));
            let topology = build_windows_topology::<4>(
                generation,
                DisplayRoutingMode::PerDisplay,
                &[descriptor(
                    id,
                    -1920,
                    -40,
                    1920,
                    1080,
                    scale,
                    OutputRotation::None,
                )],
            )
            .unwrap();
            let transform = topology
                .output_transform(
                    MonitorId::new({
                        let mut b = [0; 16];
                        b[15] = id;
                        b
                    })
                    .unwrap(),
                    generation,
                )
                .unwrap();
            let desktop = DesktopLogicalPoint::new(-960.0, 500.0).unwrap();
            let local = transform
                .desktop_to_output_logical(generation, desktop)
                .unwrap();
            let mapped = transform
                .output_logical_to_surface(generation, local)
                .unwrap();
            let reverse = transform
                .surface_to_output_logical(generation, mapped)
                .unwrap();
            assert!((reverse.x() - local.x()).abs() < 1e-9);
            let round_trip = transform
                .output_logical_to_desktop(generation, reverse)
                .unwrap();
            assert!((round_trip.x() - desktop.x()).abs() < 1e-9);
            assert!((round_trip.y() - desktop.y()).abs() < 1e-9);
            assert!((mapped.x() - 960.0 * f64::from(scale) / 100.0).abs() < 1e-9);
        }
    }

    #[test]
    fn per_monitor_dpi_does_not_rescale_physical_bounds_twice() {
        let generation = Generation::INITIAL;
        for (id, dpi, percent) in [(1, 96, 100), (2, 120, 125), (3, 144, 150), (4, 192, 200)] {
            assert_eq!(dpi * 100 / 96, percent);
            let physical = descriptor(id, -1920, 0, 1920, 1080, 100, OutputRotation::None)
                .with_physical_desktop_pixels(dpi)
                .unwrap();
            let topology = build_windows_topology::<1>(
                generation,
                DisplayRoutingMode::PerDisplay,
                &[physical],
            )
            .unwrap();
            let transform = topology
                .output_transform(physical.identity().unwrap().id(), generation)
                .unwrap();
            let desktop = DesktopLogicalPoint::new(-960.0, 540.0).unwrap();
            let local = transform
                .desktop_to_output_logical(generation, desktop)
                .unwrap();
            let surface = transform
                .output_logical_to_surface(generation, local)
                .unwrap();
            assert_eq!((surface.x(), surface.y()), (960.0, 540.0));
            let physical_bottom_right = DesktopLogicalPoint::new(0.0, 1080.0).unwrap();
            let edge = transform
                .desktop_to_output_logical(generation, physical_bottom_right)
                .unwrap();
            let edge_surface = transform
                .output_logical_to_surface(generation, edge)
                .unwrap();
            assert_eq!((edge_surface.x(), edge_surface.y()), (1920.0, 1080.0));
        }
        assert!(matches!(
            descriptor(5, 0, 0, 1920, 1080, 100, OutputRotation::None)
                .with_physical_desktop_pixels(0),
            Err(WindowsDisplayError::InvalidScale),
        ));
    }

    #[test]
    fn scale_and_rotation_transform_all_orientations_consistently() {
        let generation = Generation::INITIAL;
        let width = 1000.0;
        let height = 600.0;
        let left = -1000.0;
        let top = 200.0;
        for (id, scale) in [(1, 50), (2, 100), (3, 125), (4, 150), (5, 200), (6, 500)] {
            for rotation in [
                OutputRotation::None,
                OutputRotation::Clockwise90,
                OutputRotation::Clockwise180,
                OutputRotation::Clockwise270,
            ] {
                let output_descriptor = descriptor(
                    id,
                    left as i32,
                    top as i32,
                    width as u32,
                    height as u32,
                    scale,
                    rotation,
                );
                let topology = build_windows_topology::<1>(
                    generation,
                    DisplayRoutingMode::PerDisplay,
                    &[output_descriptor],
                )
                .unwrap();
                let transform = topology
                    .output_transform(output_descriptor.identity().unwrap().id(), generation)
                    .unwrap();
                let factor = f64::from(scale) / 100.0;
                for (x, y) in [
                    (0.0, 0.0),
                    (width, 0.0),
                    (0.0, height),
                    (width, height),
                    (123.0, 57.0),
                ] {
                    let desktop = DesktopLogicalPoint::new(left + x, top + y).unwrap();
                    let local = transform
                        .desktop_to_output_logical(generation, desktop)
                        .unwrap();
                    let surface = transform
                        .output_logical_to_surface(generation, local)
                        .unwrap();
                    let expected = match rotation {
                        OutputRotation::None => (x * factor, y * factor),
                        OutputRotation::Clockwise90 => ((height - y) * factor, x * factor),
                        OutputRotation::Clockwise180 => {
                            ((width - x) * factor, (height - y) * factor)
                        }
                        OutputRotation::Clockwise270 => (y * factor, (width - x) * factor),
                    };
                    assert!(
                        (surface.x() - expected.0).abs() < 1e-9
                            && (surface.y() - expected.1).abs() < 1e-9,
                        "scale {scale}%, rotation {rotation:?}, point ({x}, {y})"
                    );
                    let recovered = transform
                        .surface_to_output_logical(generation, surface)
                        .unwrap();
                    assert!(
                        (recovered.x() - x).abs() < 1e-9 && (recovered.y() - y).abs() < 1e-9,
                        "inverse scale {scale}%, rotation {rotation:?}, point ({x}, {y})"
                    );
                    let round_trip = transform
                        .output_logical_to_desktop(generation, recovered)
                        .unwrap();
                    assert!(
                        (round_trip.x() - desktop.x()).abs() < 1e-9
                            && (round_trip.y() - desktop.y()).abs() < 1e-9,
                        "desktop round-trip scale {scale}%, rotation {rotation:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn native_portrait_bounds_are_not_rotated_a_second_time() {
        let generation = Generation::INITIAL;
        let rotation = native_surface_rotation(2).unwrap();
        assert_eq!(rotation, OutputRotation::None);
        let physical = descriptor(8, -1080, -1920, 1080, 1920, 100, rotation)
            .with_physical_desktop_pixels(144)
            .unwrap();
        let topology =
            build_windows_topology::<1>(generation, DisplayRoutingMode::PerDisplay, &[physical])
                .unwrap();
        let transform = topology
            .output_transform(physical.identity().unwrap().id(), generation)
            .unwrap();
        let lower_right = DesktopLogicalPoint::new(0.0, 0.0).unwrap();
        let local = transform
            .desktop_to_output_logical(generation, lower_right)
            .unwrap();
        let surface = transform
            .output_logical_to_surface(generation, local)
            .unwrap();
        assert_eq!((surface.x(), surface.y()), (1080.0, 1920.0));
        assert_eq!(
            native_surface_rotation(0),
            Err(WindowsDisplayError::UnknownRotation)
        );
    }

    #[test]
    fn caller_monitor_identity_is_the_topology_routing_id() {
        let generation = Generation::INITIAL;
        let host_identity = descriptor(1, -1920, 0, 1920, 1080, 100, OutputRotation::None)
            .identity()
            .unwrap();
        let hwnd = core::ptr::NonNull::<u8>::dangling()
            .as_ptr()
            .cast::<core::ffi::c_void>();
        let window = WindowsSurfaceWindow::from_raw(hwnd, host_identity, 80, 45).unwrap();
        assert_eq!(window.identity(), host_identity);
        let output = descriptor(9, -1920, 0, 1920, 1080, 100, OutputRotation::None)
            .with_monitor_identity(window.identity())
            .unwrap();
        let snapshot =
            build_windows_topology::<1>(generation, DisplayRoutingMode::PerDisplay, &[output])
                .unwrap();
        assert!(
            snapshot
                .output_transform(host_identity.id(), generation)
                .is_ok()
        );
        assert!(matches!(
            descriptor(9, 0, 0, 1920, 1080, 100, OutputRotation::None)
                .with_monitor_identity(host_identity),
            Err(WindowsDisplayError::Stale),
        ));
    }

    #[test]
    fn negative_origin_and_rotation_are_preserved() {
        let generation = Generation::INITIAL;
        let topology = build_windows_topology::<2>(
            generation,
            DisplayRoutingMode::PerDisplay,
            &[descriptor(
                1,
                -1080,
                -1920,
                1080,
                1920,
                150,
                OutputRotation::Clockwise90,
            )],
        )
        .unwrap();
        let transform = topology
            .output_transform(
                MonitorId::new({
                    let mut b = [0; 16];
                    b[15] = 1;
                    b
                })
                .unwrap(),
                generation,
            )
            .unwrap();
        let local = transform
            .desktop_to_output_logical(
                generation,
                DesktopLogicalPoint::new(-1080.0, -1920.0).unwrap(),
            )
            .unwrap();
        let surface = transform
            .output_logical_to_surface(generation, local)
            .unwrap();
        assert_eq!((surface.x(), surface.y()), (2880.0, 0.0));
        assert!(matches!(
            transform.desktop_to_output_logical(
                Generation::from_value(1),
                DesktopLogicalPoint::new(-500.0, 0.0).unwrap()
            ),
            Err(CoordinateError::StaleGeneration)
        ));
    }

    #[test]
    fn mirror_requires_compatible_bounds_and_unique_valid_ids() {
        let generation = Generation::INITIAL;
        let mirror = DisplayRoutingMode::Mirror {
            clock_group: SceneClockGroupId::new(7),
        };
        assert!(
            build_windows_topology::<2>(
                generation,
                mirror,
                &[
                    descriptor(1, 0, 0, 800, 600, 100, OutputRotation::None),
                    descriptor(2, 0, 0, 800, 600, 125, OutputRotation::None)
                ]
            )
            .is_ok()
        );
        assert_eq!(
            build_windows_topology::<2>(
                generation,
                mirror,
                &[
                    descriptor(1, 0, 0, 800, 600, 100, OutputRotation::None),
                    descriptor(1, 0, 0, 800, 600, 100, OutputRotation::None)
                ]
            )
            .unwrap_err(),
            WindowsDisplayError::DuplicateIdentity
        );
        let mut zero = descriptor(3, 0, 0, 800, 600, 100, OutputRotation::None);
        zero.id = [0; 16];
        assert_eq!(
            build_windows_topology::<1>(generation, DisplayRoutingMode::PerDisplay, &[zero])
                .unwrap_err(),
            WindowsDisplayError::Invalid
        );
    }

    #[test]
    fn rejected_scale_capacity_and_stale_generation_are_explicit() {
        let generation = Generation::INITIAL;
        let mut invalid_scale = descriptor(1, 0, 0, 800, 600, 0, OutputRotation::None);
        assert_eq!(
            build_windows_topology::<1>(
                generation,
                DisplayRoutingMode::PerDisplay,
                &[invalid_scale]
            )
            .unwrap_err(),
            WindowsDisplayError::InvalidScale
        );
        invalid_scale.scale_numerator = 100;
        let topology = build_windows_topology::<1>(
            generation,
            DisplayRoutingMode::PerDisplay,
            &[invalid_scale],
        )
        .unwrap();
        assert_eq!(
            ensure_windows_generation(&topology, Generation::from_value(1)),
            Err(WindowsDisplayError::Stale)
        );
        assert_eq!(
            build_windows_topology::<1>(
                generation,
                DisplayRoutingMode::PerDisplay,
                &[
                    invalid_scale,
                    descriptor(2, 800, 0, 800, 600, 100, OutputRotation::None)
                ]
            )
            .unwrap_err(),
            WindowsDisplayError::ResourceLimit
        );
    }
}
