//! MON-001 native capture on the current Windows machine using hidden, never-shown windows.
//!
//! One hidden per-monitor-aware popup window per active monitor supplies DPI and source-group
//! evidence to `enumerate_active_windows_topology`. Nothing is shown, parented to Explorer or
//! activated, so the test leaves the user's desktop untouched.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::ptr::{null, null_mut};

use ascii_core::coordinates::{
    CoordinateError, DesktopLogicalPoint, DisplayRoutingMode, TopologySnapshot,
};
use ascii_core::{Generation, MonitorFallbackMatch, MonitorId, MonitorIdentity};
use ascii_platform::{
    MAX_WINDOWS_OUTPUTS, WindowsDisplayError, WindowsSurfaceWindow, ensure_windows_generation,
    enumerate_active_windows_topology,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, IsWindowVisible, RegisterClassExW,
            UnregisterClassW, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        },
    },
};
use windows_sys::core::BOOL;

/// Distinct per-test classes: tests run on parallel threads and must not unregister each other's.
const CAPTURE_CLASS: &[u16] = &[
    b'A' as u16,
    b'W' as u16,
    b'M' as u16,
    b'o' as u16,
    b'n' as u16,
    b'C' as u16,
    0,
];
const PARTIAL_CLASS: &[u16] = &[
    b'A' as u16,
    b'W' as u16,
    b'M' as u16,
    b'o' as u16,
    b'n' as u16,
    b'P' as u16,
    0,
];
const COLUMNS: u32 = 80;
const ROWS: u32 = 25;
const TOLERANCE: f64 = 1e-6;

unsafe extern "system" fn collect(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `data` is the `Vec<RECT>` passed by `monitors` for the duration of the call.
    let rects = unsafe { &mut *(data as *mut Vec<RECT>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rcWork: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        dwFlags: 0,
    };
    // SAFETY: `info` is initialized with its size.
    if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 && rects.len() < MAX_WINDOWS_OUTPUTS {
        rects.push(info.rcMonitor);
    }
    1
}

fn monitors() -> Vec<RECT> {
    let mut rects: Vec<RECT> = Vec::new();
    // SAFETY: the callback only writes into `rects`, which outlives the call.
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(collect),
            &mut rects as *mut Vec<RECT> as LPARAM,
        );
    }
    rects
}

struct HiddenWindows {
    class: &'static [u16],
    handles: Vec<HWND>,
}

impl Drop for HiddenWindows {
    fn drop(&mut self) {
        for hwnd in self.handles.drain(..) {
            // SAFETY: each handle was created by this test on this thread.
            unsafe { DestroyWindow(hwnd) };
        }
        // SAFETY: the class was registered by this test; failure only leaks a class atom.
        unsafe { UnregisterClassW(self.class.as_ptr(), GetModuleHandleW(null())) };
    }
}

fn hidden_windows(class_name: &'static [u16], rects: &[RECT]) -> HiddenWindows {
    // SAFETY: plain Win32 calls with valid, static arguments; windows are never shown.
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&class);
        let mut windows = HiddenWindows {
            class: class_name,
            handles: Vec::new(),
        };
        for rect in rects {
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                null(),
                WS_POPUP,
                rect.left + 1,
                rect.top + 1,
                8,
                8,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            assert!(!hwnd.is_null(), "hidden evidence window created");
            assert_eq!(IsWindowVisible(hwnd), 0, "evidence window stays hidden");
            windows.handles.push(hwnd);
        }
        windows
    }
}

fn identity(index: usize, rect: &RECT) -> MonitorIdentity {
    let mut bytes = [0u8; 16];
    bytes[0] = 0x4d;
    bytes[15] = u8::try_from(index + 1).expect("bounded monitor count");
    MonitorIdentity::new(
        MonitorId::new(bytes).expect("nonzero id"),
        MonitorFallbackMatch::new(
            rect.left,
            rect.top,
            u32::try_from(rect.right - rect.left).expect("positive width"),
            u32::try_from(rect.bottom - rect.top).expect("positive height"),
        )
        .expect("valid fallback"),
    )
}

fn point(x: f64, y: f64) -> DesktopLogicalPoint {
    DesktopLogicalPoint::new(x, y).expect("finite point")
}

fn assert_round_trip(
    topology: &TopologySnapshot<MAX_WINDOWS_OUTPUTS>,
    monitor: MonitorId,
    desktop: DesktopLogicalPoint,
    generation: Generation,
) {
    let scene = topology
        .desktop_to_scene(monitor, desktop, generation)
        .expect("desktop point maps into the scene");
    let back = topology
        .scene_to_desktop(monitor, scene, generation)
        .expect("scene point maps back");
    assert!(
        (back.x() - desktop.x()).abs() < TOLERANCE && (back.y() - desktop.y()).abs() < TOLERANCE,
        "round trip drifted: {desktop:?} -> {back:?}"
    );
}

#[test]
fn hidden_per_monitor_windows_capture_the_active_topology() {
    // SAFETY: affects only this test thread; the previous context is restored below.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    assert!(
        !previous.is_null(),
        "per-monitor-v2 DPI awareness available"
    );
    let rects = monitors();
    if rects.is_empty() {
        eprintln!("no active monitors in this session; native capture not exercised");
        return;
    }
    // Count only: monitor geometry is never logged.
    eprintln!(
        "capturing {} active monitor(s) through hidden evidence windows",
        rects.len()
    );
    let windows = hidden_windows(CAPTURE_CLASS, &rects);
    let generation = Generation::from_value(7);
    let evidence: Vec<WindowsSurfaceWindow> = rects
        .iter()
        .enumerate()
        .zip(&windows.handles)
        .map(|((index, rect), hwnd)| {
            WindowsSurfaceWindow::from_raw(*hwnd, identity(index, rect), COLUMNS, ROWS)
                .expect("valid evidence window")
        })
        .collect();

    let topology =
        enumerate_active_windows_topology(generation, DisplayRoutingMode::PerDisplay, &evidence)
            .expect("active topology captured from hidden evidence windows");
    assert_eq!(topology.generation(), generation);
    assert_eq!(ensure_windows_generation(&topology, generation), Ok(()));
    assert_eq!(
        ensure_windows_generation(&topology, Generation::from_value(8)),
        Err(WindowsDisplayError::Stale)
    );

    for (index, rect) in rects.iter().enumerate() {
        let monitor = identity(index, rect).id();
        let (left, top) = (f64::from(rect.left), f64::from(rect.top));
        let (right, bottom) = (f64::from(rect.right), f64::from(rect.bottom));
        let center = point((left + right) / 2.0, (top + bottom) / 2.0);

        // Half-open routing: the center belongs to exactly this monitor.
        let route = topology
            .route_desktop_point(center, generation)
            .expect("center is routed");
        assert!(route.outputs().any(|routed| routed == monitor));

        // Corners (closed outer edges) and center round-trip within the declared tolerance,
        // including negative origins of monitors left of or above the primary.
        for corner in [
            point(left, top),
            point(right, top),
            point(left, bottom),
            point(right, bottom),
            center,
        ] {
            assert_round_trip(&topology, monitor, corner, generation);
        }

        // A stale generation is refused rather than misdirected.
        assert_eq!(
            topology.desktop_to_scene(monitor, center, Generation::from_value(8)),
            Err(CoordinateError::StaleGeneration)
        );
    }

    // Pointer motion across every seam stays continuous: one physical pixel either side of a
    // shared edge routes to the two neighbouring monitors without a gap or double scale.
    for (a_index, a) in rects.iter().enumerate() {
        for (b_index, b) in rects.iter().enumerate() {
            if a.right != b.left || a.bottom <= b.top || b.bottom <= a.top {
                continue;
            }
            let y = f64::from(a.top.max(b.top) + a.bottom.min(b.bottom)) / 2.0;
            let left_of_seam = point(f64::from(a.right) - 0.5, y);
            let right_of_seam = point(f64::from(b.left) + 0.5, y);
            let routed = |p| {
                topology
                    .route_desktop_point(p, generation)
                    .expect("seam point routed")
                    .outputs()
                    .collect::<Vec<_>>()
            };
            assert_eq!(routed(left_of_seam), vec![identity(a_index, a).id()]);
            assert_eq!(routed(right_of_seam), vec![identity(b_index, b).id()]);
        }
    }

    drop(windows);
    // SAFETY: restores this thread's original context.
    unsafe { SetThreadDpiAwarenessContext(previous) };
}

#[test]
fn missing_evidence_window_is_rejected_not_guessed() {
    // SAFETY: affects only this test thread; the previous context is restored below.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    assert!(!previous.is_null());
    assert_eq!(
        enumerate_active_windows_topology(
            Generation::from_value(1),
            DisplayRoutingMode::PerDisplay,
            &[]
        )
        .err(),
        Some(WindowsDisplayError::Unknown)
    );
    let rects = monitors();
    if rects.len() > 1 {
        // Evidence for only one of several monitors cannot describe the full topology.
        let windows = hidden_windows(PARTIAL_CLASS, &rects[..1]);
        let evidence =
            [
                WindowsSurfaceWindow::from_raw(windows.handles[0], identity(0, &rects[0]), 8, 8)
                    .expect("valid"),
            ];
        assert_eq!(
            enumerate_active_windows_topology(
                Generation::from_value(1),
                DisplayRoutingMode::PerDisplay,
                &evidence,
            )
            .err(),
            Some(WindowsDisplayError::CountMismatch)
        );
    }
    // SAFETY: restores this thread's original context.
    unsafe { SetThreadDpiAwarenessContext(previous) };
}
