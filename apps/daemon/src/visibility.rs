// Wallpaper visibility (APP-001, budget E1 of docs/ui/app-design.md).
//
// The daemon presents nothing while its wallpaper cannot be seen. Every input here comes from an
// OS notification, never from polling:
//
// - display power (`GUID_CONSOLE_DISPLAY_STATE`) and the power source / battery saver arrive as
//   `WM_POWERBROADCAST` on the daemon window;
// - session lock arrives through the Windows host's session notifications;
// - the foreground window comes from `SetWinEventHook` (foreground and minimize events, plus
//   location changes of the foreground process only, so cursor moves elsewhere never wake the
//   daemon). On each change the daemon reads the foreground window's placement once and asks
//   the shell whether a fullscreen or presentation app runs (`SHQueryUserNotificationState`).
//
// The pure part decides which displays are covered; the run loop then presents only to visible
// displays and stops advancing the scene (and arms no frame timer) once none is visible.

/// A screen rectangle in physical pixels, right/bottom exclusive.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ScreenRect {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

impl ScreenRect {
    pub(crate) const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    fn contains(&self, other: &Self) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
}

/// The foreground window as read once after a foreground, minimize or location event.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ForegroundWindow {
    /// The window's own rectangle.
    pub(crate) window: ScreenRect,
    /// The full rectangle of the monitor the window is on.
    pub(crate) monitor: ScreenRect,
    /// The work area of that monitor (the monitor minus the taskbar).
    pub(crate) work_area: ScreenRect,
    pub(crate) maximized: bool,
    pub(crate) minimized: bool,
    /// Cloaked by DWM (another virtual desktop, a suspended UWP app): not on screen.
    pub(crate) cloaked: bool,
    /// The shell desktop itself (Progman/WorkerW) or the taskbar: never covers the wallpaper.
    pub(crate) is_shell: bool,
}

/// Why the wallpaper (or one display of it) is not visible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HiddenReason {
    /// Every display is switched off (`GUID_CONSOLE_DISPLAY_STATE`).
    DisplayOff,
    /// A fullscreen, Direct3D exclusive or presentation-mode app runs.
    Fullscreen,
    /// A maximized or monitor-sized window covers the display.
    Covered,
    /// The measurement harness forced the hidden state (`--measure-state covered`).
    Override,
}

impl HiddenReason {
    /// Stable name for the measurement stats.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::DisplayOff => "display_off",
            Self::Fullscreen => "fullscreen",
            Self::Covered => "covered",
            Self::Override => "measure_override",
        }
    }

    /// Short text for the tray tooltip.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::DisplayOff => "paused while the display is off",
            Self::Fullscreen => "paused for a fullscreen app",
            Self::Covered => "paused while covered",
            Self::Override => "paused for measurement",
        }
    }
}

/// Inputs to the visibility decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VisibilityInputs {
    /// The console display is on (or dimmed). `power.pause-on-display-sleep` already applied.
    pub(crate) display_on: bool,
    /// `SHQueryUserNotificationState` reported a fullscreen, D3D or presentation app.
    pub(crate) fullscreen_app: bool,
    /// The foreground window, if one was read.
    pub(crate) foreground: Option<ForegroundWindow>,
    /// Harness override: force every display hidden.
    pub(crate) force_hidden: bool,
}

impl Default for VisibilityInputs {
    fn default() -> Self {
        Self {
            display_on: true,
            fullscreen_app: false,
            foreground: None,
            force_hidden: false,
        }
    }
}

/// The hidden reason of the display whose full rectangle is `display`, or `None` when visible.
/// A display is covered when the foreground window is maximized on it, or when the window
/// spans the whole monitor or work area (borderless fullscreen apps and games).
pub(crate) fn display_hidden(
    inputs: &VisibilityInputs,
    display: ScreenRect,
) -> Option<HiddenReason> {
    if inputs.force_hidden {
        return Some(HiddenReason::Override);
    }
    if !inputs.display_on {
        return Some(HiddenReason::DisplayOff);
    }
    let foreground = inputs.foreground?;
    if foreground.minimized || foreground.cloaked || foreground.is_shell {
        return None;
    }
    if foreground.monitor != display || display.is_empty() {
        return None;
    }
    let spans_monitor = foreground.window.contains(&foreground.monitor);
    if inputs.fullscreen_app && spans_monitor {
        return Some(HiddenReason::Fullscreen);
    }
    if foreground.maximized
        || spans_monitor
        || (!foreground.work_area.is_empty() && foreground.window.contains(&foreground.work_area))
    {
        return Some(HiddenReason::Covered);
    }
    None
}

#[cfg(windows)]
pub(crate) use native::{ForegroundWatch, fullscreen_app_running, read_foreground};

#[cfg(windows)]
mod native {
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows_sys::Win32::UI::Shell::{
        QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
        SHQueryUserNotificationState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
        EVENT_SYSTEM_MINIMIZESTART, GetClassNameW, GetForegroundWindow, GetWindowRect,
        GetWindowThreadProcessId, IsIconic, IsZoomed, OBJID_WINDOW, PostMessageW,
        WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };

    use super::{ForegroundWindow, ScreenRect};

    /// The daemon window that receives the coalesced visibility wake message.
    static TARGET: AtomicIsize = AtomicIsize::new(0);
    static MESSAGE: AtomicIsize = AtomicIsize::new(0);
    /// The process whose window is in the foreground; only its location changes matter.
    static FOREGROUND_PROCESS: AtomicIsize = AtomicIsize::new(0);

    unsafe extern "system" fn on_event(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        object: i32,
        child: i32,
        _thread: u32,
        _time: u32,
    ) {
        // Location changes: only the top-level window itself, never carets, cursors or children.
        if event == EVENT_OBJECT_LOCATIONCHANGE && (object != OBJID_WINDOW || child != 0) {
            return;
        }
        if hwnd.is_null() && event == EVENT_OBJECT_LOCATIONCHANGE {
            return;
        }
        let target = TARGET.load(Ordering::Acquire);
        let message = MESSAGE.load(Ordering::Acquire);
        if target != 0 && message != 0 {
            unsafe { PostMessageW(target as HWND, message as u32, event as usize, 0) };
        }
    }

    /// The installed event hooks. They run on the daemon's UI thread (out of context, delivered
    /// through its message queue) and are removed on drop.
    pub(crate) struct ForegroundWatch {
        system: [HWINEVENTHOOK; 2],
        location: HWINEVENTHOOK,
        location_process: u32,
    }

    impl ForegroundWatch {
        /// Hooks foreground and minimize events; each posts `message` to `target`.
        pub(crate) fn install(target: HWND, message: u32) -> Self {
            TARGET.store(target as isize, Ordering::Release);
            MESSAGE.store(message as isize, Ordering::Release);
            let hook = |first: u32, last: u32| unsafe {
                SetWinEventHook(
                    first,
                    last,
                    std::ptr::null_mut(),
                    Some(on_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            let mut watch = Self {
                system: [
                    hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                    hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                ],
                location: std::ptr::null_mut(),
                location_process: 0,
            };
            watch.follow_foreground();
            watch
        }

        /// Re-scopes the location hook to the current foreground process, so maximize, restore
        /// and resize of that app wake the daemon and nothing else does.
        pub(crate) fn follow_foreground(&mut self) {
            let foreground = unsafe { GetForegroundWindow() };
            let mut process = 0_u32;
            if !foreground.is_null() {
                unsafe { GetWindowThreadProcessId(foreground, &mut process) };
            }
            FOREGROUND_PROCESS.store(process as isize, Ordering::Release);
            if process == self.location_process && !self.location.is_null() {
                return;
            }
            if !self.location.is_null() {
                unsafe { UnhookWinEvent(self.location) };
                self.location = std::ptr::null_mut();
            }
            self.location_process = process;
            if process != 0 && process != std::process::id() {
                self.location = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_LOCATIONCHANGE,
                        EVENT_OBJECT_LOCATIONCHANGE,
                        std::ptr::null_mut(),
                        Some(on_event),
                        process,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
            }
        }
    }

    impl Drop for ForegroundWatch {
        fn drop(&mut self) {
            for hook in self.system.into_iter().chain([self.location]) {
                if !hook.is_null() {
                    unsafe { UnhookWinEvent(hook) };
                }
            }
            TARGET.store(0, Ordering::Release);
        }
    }

    fn rect(value: RECT) -> ScreenRect {
        ScreenRect::new(value.left, value.top, value.right, value.bottom)
    }

    fn class_is(hwnd: HWND, names: &[&str]) -> bool {
        let mut buffer = [0_u16; 64];
        let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        let Ok(length) = usize::try_from(length) else {
            return false;
        };
        let class = String::from_utf16_lossy(&buffer[..length.min(buffer.len())]);
        names.iter().any(|name| class == *name)
    }

    /// Reads the foreground window's placement once. `None` without a foreground window.
    pub(crate) fn read_foreground() -> Option<ForegroundWindow> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }
        let mut window = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut window) } == 0 {
            return None;
        }
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
        if monitor.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..MONITORINFO::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return None;
        }
        let mut cloaked = 0_u32;
        let cloak_read = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut cloaked as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        Some(ForegroundWindow {
            window: rect(window),
            monitor: rect(info.rcMonitor),
            work_area: rect(info.rcWork),
            maximized: unsafe { IsZoomed(hwnd) } != 0,
            minimized: unsafe { IsIconic(hwnd) } != 0,
            cloaked: cloak_read == 0 && cloaked != 0,
            is_shell: class_is(
                hwnd,
                &[
                    "Progman",
                    "WorkerW",
                    "Shell_TrayWnd",
                    "Shell_SecondaryTrayWnd",
                ],
            ),
        })
    }

    /// Whether the shell reports a fullscreen, Direct3D exclusive or presentation-mode app.
    pub(crate) fn fullscreen_app_running() -> bool {
        let mut state = 0;
        let result = unsafe { SHQueryUserNotificationState(&mut state) };
        result >= 0
            && matches!(
                state,
                QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE
            )
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;

    const MONITOR: ScreenRect = ScreenRect::new(0, 0, 1920, 1080);
    const WORK: ScreenRect = ScreenRect::new(0, 0, 1920, 1032);
    const SECOND: ScreenRect = ScreenRect::new(1920, 0, 3840, 1080);

    fn window(rect: ScreenRect, maximized: bool) -> ForegroundWindow {
        ForegroundWindow {
            window: rect,
            monitor: MONITOR,
            work_area: WORK,
            maximized,
            ..ForegroundWindow::default()
        }
    }

    fn inputs(foreground: Option<ForegroundWindow>) -> VisibilityInputs {
        VisibilityInputs {
            foreground,
            ..VisibilityInputs::default()
        }
    }

    #[test]
    fn a_normal_window_leaves_the_wallpaper_visible() {
        let small = window(ScreenRect::new(100, 100, 900, 700), false);
        assert_eq!(display_hidden(&inputs(Some(small)), MONITOR), None);
        assert_eq!(display_hidden(&inputs(None), MONITOR), None);
    }

    #[test]
    fn a_maximized_or_monitor_sized_window_covers_only_its_display() {
        let maximized = window(ScreenRect::new(-8, -8, 1928, 1040), true);
        assert_eq!(
            display_hidden(&inputs(Some(maximized)), MONITOR),
            Some(HiddenReason::Covered)
        );
        assert_eq!(display_hidden(&inputs(Some(maximized)), SECOND), None);
        // A borderless window spanning the work area covers it even when not "maximized".
        let borderless = window(WORK, false);
        assert_eq!(
            display_hidden(&inputs(Some(borderless)), MONITOR),
            Some(HiddenReason::Covered)
        );
    }

    #[test]
    fn fullscreen_apps_are_reported_distinctly() {
        let fullscreen = VisibilityInputs {
            fullscreen_app: true,
            ..inputs(Some(window(MONITOR, false)))
        };
        assert_eq!(
            display_hidden(&fullscreen, MONITOR),
            Some(HiddenReason::Fullscreen)
        );
    }

    #[test]
    fn minimized_cloaked_and_shell_windows_never_cover() {
        for flag in 0..3 {
            let mut covering = window(MONITOR, true);
            match flag {
                0 => covering.minimized = true,
                1 => covering.cloaked = true,
                _ => covering.is_shell = true,
            }
            assert_eq!(display_hidden(&inputs(Some(covering)), MONITOR), None);
        }
    }

    #[test]
    fn display_off_and_the_override_hide_every_display() {
        let off = VisibilityInputs {
            display_on: false,
            ..VisibilityInputs::default()
        };
        assert_eq!(
            display_hidden(&off, MONITOR),
            Some(HiddenReason::DisplayOff)
        );
        assert_eq!(display_hidden(&off, SECOND), Some(HiddenReason::DisplayOff));
        let forced = VisibilityInputs {
            force_hidden: true,
            ..VisibilityInputs::default()
        };
        assert_eq!(
            display_hidden(&forced, SECOND),
            Some(HiddenReason::Override)
        );
        assert!(HiddenReason::Covered.label().contains("covered"));
    }
}
