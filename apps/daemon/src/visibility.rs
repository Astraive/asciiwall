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
//   Windows wakes this thread for every location change of that process, carets and child
//   controls included, before the callback can discard it. So the location hook rests after each
//   delivery ([`LocationRest`]): a busy app cannot wake a hidden daemon more than once a second.
//
// The pure part decides which displays are covered; the run loop then presents only to visible
// displays and stops advancing the scene (and arms no frame timer) once none is visible.

use std::time::{Duration, Instant};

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

    fn area(&self) -> f64 {
        if self.is_empty() {
            return 0.0;
        }
        let width = i64::from(self.right) - i64::from(self.left);
        let height = i64::from(self.bottom) - i64::from(self.top);
        width as f64 * height as f64
    }

    /// The fraction of `display` this rectangle covers, from 0 to 1.
    fn coverage_of(&self, display: &Self) -> f64 {
        let overlap = Self::new(
            self.left.max(display.left),
            self.top.max(display.top),
            self.right.min(display.right),
            self.bottom.min(display.bottom),
        );
        let total = display.area();
        if total <= 0.0 {
            0.0
        } else {
            overlap.area() / total
        }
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

/// The user's visibility rules (CFG-011 `visibility.*`), as the daemon applies them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VisibilityRules {
    /// `visibility.pause-fullscreen`: pause behind fullscreen, Direct3D exclusive and
    /// presentation-mode apps.
    pub(crate) pause_fullscreen: bool,
    /// `visibility.pause-covered`: pause behind maximized or display-covering windows.
    pub(crate) pause_covered: bool,
    /// `visibility.covered-threshold`: the fraction of a display a window must cover before the
    /// display counts as covered.
    pub(crate) covered_threshold: f64,
    /// `visibility.resume-threshold`: a covered display stays covered until the window covers
    /// less than this fraction, so a window nudged by a few pixels does not flap.
    pub(crate) resume_threshold: f64,
    /// `visibility.pause-delay-ms`: coverage must last this long before the display pauses.
    pub(crate) pause_delay: Duration,
    /// `visibility.resume-delay-ms`: a display must stay uncovered this long before it resumes.
    pub(crate) resume_delay: Duration,
}

impl Default for VisibilityRules {
    fn default() -> Self {
        Self {
            pause_fullscreen: true,
            pause_covered: true,
            covered_threshold: 0.98,
            resume_threshold: 0.9,
            pause_delay: Duration::from_millis(1000),
            resume_delay: Duration::from_millis(300),
        }
    }
}

/// The hidden reason of the display whose full rectangle is `display`, or `None` when visible.
/// A display is covered when the foreground window is maximized on it, spans its work area, or
/// covers at least `covered_threshold` of it (`resume_threshold` while `was_covered`, the
/// hysteresis of the threshold pair).
pub(crate) fn display_hidden(
    inputs: &VisibilityInputs,
    display: ScreenRect,
    rules: &VisibilityRules,
    was_covered: bool,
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
        // A fullscreen app the user chose to keep animating behind is not "covered" either.
        return rules.pause_fullscreen.then_some(HiddenReason::Fullscreen);
    }
    if !rules.pause_covered {
        return None;
    }
    let threshold = if was_covered {
        rules.resume_threshold
    } else {
        rules.covered_threshold
    };
    if foreground.maximized
        || spans_monitor
        || (!foreground.work_area.is_empty() && foreground.window.contains(&foreground.work_area))
        || foreground.window.coverage_of(&display) >= threshold
    {
        return Some(HiddenReason::Covered);
    }
    None
}

/// Whether a hidden reason comes from windows on top of the wallpaper; only those are delayed by
/// `visibility.pause-delay-ms` and `visibility.resume-delay-ms`. Display power and the
/// measurement override apply at once.
const fn window_based(reason: Option<HiddenReason>) -> bool {
    matches!(
        reason,
        Some(HiddenReason::Covered | HiddenReason::Fullscreen)
    )
}

/// One display's debounced state.
#[derive(Clone, Copy, Debug)]
struct Debounced<K> {
    display: K,
    /// The latest undelayed decision (drives the threshold hysteresis).
    raw: Option<HiddenReason>,
    /// The decision in effect.
    applied: Option<HiddenReason>,
    /// A change waiting for its delay: the target and when it takes effect.
    pending: Option<(Option<HiddenReason>, Instant)>,
}

/// Applies `visibility.pause-delay-ms` and `visibility.resume-delay-ms` per display, so dragging
/// a window across the desktop does not pause and resume the wallpaper on every move. The loop
/// wakes at [`VisibilityDebounce::deadline`]; nothing polls.
#[derive(Clone, Debug)]
pub(crate) struct VisibilityDebounce<K> {
    displays: Vec<Debounced<K>>,
}

impl<K> Default for VisibilityDebounce<K> {
    fn default() -> Self {
        Self {
            displays: Vec::new(),
        }
    }
}

impl<K: Copy + Eq> VisibilityDebounce<K> {
    /// Whether the latest undelayed decision for `display` was "covered".
    pub(crate) fn was_covered(&self, display: K) -> bool {
        self.displays
            .iter()
            .any(|entry| entry.display == display && entry.raw == Some(HiddenReason::Covered))
    }

    /// Feeds this iteration's undelayed decisions (one per live display) and returns the
    /// displays hidden after the delays. Displays no longer live are forgotten.
    pub(crate) fn update(
        &mut self,
        decisions: &[(K, Option<HiddenReason>)],
        rules: &VisibilityRules,
        now: Instant,
    ) -> Vec<(K, HiddenReason)> {
        self.displays.retain(|entry| {
            decisions
                .iter()
                .any(|(display, _)| *display == entry.display)
        });
        let mut hidden = Vec::new();
        for &(display, target) in decisions {
            let index = match self
                .displays
                .iter()
                .position(|entry| entry.display == display)
            {
                Some(index) => index,
                None => {
                    // A display seen for the first time starts in its current state.
                    self.displays.push(Debounced {
                        display,
                        raw: target,
                        applied: target,
                        pending: None,
                    });
                    self.displays.len() - 1
                }
            };
            let entry = &mut self.displays[index];
            entry.raw = target;
            if entry.applied == target {
                entry.pending = None;
            } else {
                let delay = if target.is_none() && window_based(entry.applied) {
                    rules.resume_delay
                } else if entry.applied.is_none() && window_based(target) {
                    rules.pause_delay
                } else {
                    Duration::ZERO
                };
                let due = match entry.pending {
                    Some((pending, due)) if pending == target => due,
                    _ => now + delay,
                };
                if now >= due {
                    entry.applied = target;
                    entry.pending = None;
                } else {
                    entry.pending = Some((target, due));
                }
            }
            if let Some(reason) = entry.applied {
                hidden.push((display, reason));
            }
        }
        hidden
    }

    /// When the earliest delayed change takes effect, if one is waiting.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.displays
            .iter()
            .filter_map(|entry| entry.pending.map(|(_, due)| due))
            .min()
    }
}

/// Rest of the location hook while the wallpaper animates (the loop wakes for frames anyway).
pub(crate) const LOCATION_REST_ANIMATING: Duration = Duration::from_millis(500);
/// Rest of the location hook while nothing animates: one housekeeping period, so the wake that
/// ends the rest is the housekeeping wake and a busy foreground app adds at most one wake per
/// period (E1). It bounds how late a restored window is noticed, and only when that app sent
/// another location change just before; foreground and minimize events are never delayed.
pub(crate) const LOCATION_REST_IDLE: Duration = super::pacing::HOUSEKEEPING;

/// When the location hook may listen again after it delivered an event.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LocationRest {
    until: Option<Instant>,
}

/// What to do with the location hook in this iteration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LocationStep {
    /// Keep it as it is.
    Keep,
    /// It delivered something: remove it until the rest is over.
    Remove,
    /// The rest is over: listen again and re-read the foreground window once, because a change
    /// during the rest was not delivered.
    Listen,
}

impl LocationRest {
    pub(crate) fn step(&mut self, delivered: bool, now: Instant, rest: Duration) -> LocationStep {
        match self.until {
            None if delivered => {
                self.until = Some(now + rest);
                LocationStep::Remove
            }
            Some(until) if now >= until => {
                self.until = None;
                LocationStep::Listen
            }
            _ => LocationStep::Keep,
        }
    }

    /// Another process came to the foreground: listen to it at once.
    pub(crate) fn cancel(&mut self) {
        self.until = None;
    }

    pub(crate) fn resting(&self) -> bool {
        self.until.is_some()
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.until
    }
}

#[cfg(windows)]
pub(crate) use native::{ForegroundWatch, fullscreen_app_running, read_foreground};

#[cfg(windows)]
mod native {
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::time::{Duration, Instant};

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

    use super::{ForegroundWindow, LocationRest, LocationStep, ScreenRect};

    /// The daemon window that receives the coalesced visibility wake message.
    static TARGET: AtomicIsize = AtomicIsize::new(0);
    static MESSAGE: AtomicIsize = AtomicIsize::new(0);
    /// The location hook delivered an event (of any object) since the loop last looked.
    static LOCATION_DELIVERED: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn on_event(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        object: i32,
        child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if event == EVENT_OBJECT_LOCATIONCHANGE {
            LOCATION_DELIVERED.store(true, Ordering::Release);
        }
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
        rest: LocationRest,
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
                rest: LocationRest::default(),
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
            if process == self.location_process && (!self.location.is_null() || self.rest.resting())
            {
                return;
            }
            self.rest.cancel();
            self.listen_to(if process == std::process::id() {
                0
            } else {
                process
            });
            self.location_process = process;
        }

        /// Lets the location hook rest after it delivered something, and listens again once the
        /// rest is over. Returns true when the foreground window must be read again.
        pub(crate) fn settle(&mut self, now: Instant, rest: Duration) -> bool {
            let delivered = LOCATION_DELIVERED.swap(false, Ordering::AcqRel);
            match self.rest.step(delivered, now, rest) {
                LocationStep::Keep => false,
                LocationStep::Remove => {
                    self.unhook_location();
                    false
                }
                LocationStep::Listen => {
                    self.listen_to(self.location_process);
                    true
                }
            }
        }

        /// Whether the location hook delivered something the loop has not settled yet.
        pub(crate) fn unsettled(&self) -> bool {
            LOCATION_DELIVERED.load(Ordering::Acquire) && !self.rest.resting()
        }

        /// When the location hook must listen again.
        pub(crate) fn deadline(&self) -> Option<Instant> {
            self.rest.deadline()
        }

        fn unhook_location(&mut self) {
            if !self.location.is_null() {
                unsafe { UnhookWinEvent(self.location) };
                self.location = std::ptr::null_mut();
            }
        }

        /// Hooks location changes of `process` (none for zero).
        fn listen_to(&mut self, process: u32) {
            self.unhook_location();
            if process != 0 {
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

    #[cfg(test)]
    mod native_tests {
        use windows_sys::Win32::UI::Accessibility::NotifyWinEvent;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, MWMO_INPUTAVAILABLE,
            MsgWaitForMultipleObjectsEx, OBJID_CARET, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
            WS_EX_TOOLWINDOW, WS_POPUP,
        };

        use super::*;

        /// A busy process (caret location changes every few milliseconds) must not keep waking a
        /// daemon whose wallpaper is hidden. The storm comes from this test process only.
        #[test]
        fn a_location_storm_wakes_a_resting_watch_at_most_twice_per_rest() {
            let mut watch = ForegroundWatch {
                system: [std::ptr::null_mut(); 2],
                location: std::ptr::null_mut(),
                location_process: std::process::id(),
                rest: LocationRest::default(),
            };
            watch.listen_to(std::process::id());
            assert!(!watch.location.is_null());
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let storm = std::thread::spawn({
                let stop = std::sync::Arc::clone(&stop);
                move || {
                    // Windows attributes an object event to the process that owns its window: a
                    // hidden window of this thread, never shown.
                    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
                    let window = unsafe {
                        CreateWindowExW(
                            WS_EX_TOOLWINDOW,
                            class.as_ptr(),
                            std::ptr::null(),
                            WS_POPUP,
                            0,
                            0,
                            0,
                            0,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null(),
                        )
                    };
                    assert!(!window.is_null());
                    let mut sent = 0_u32;
                    while !stop.load(Ordering::Acquire) {
                        unsafe {
                            NotifyWinEvent(EVENT_OBJECT_LOCATIONCHANGE, window, OBJID_CARET, 0)
                        };
                        sent += 1;
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    unsafe { DestroyWindow(window) };
                    sent
                }
            });
            let rest = Duration::from_millis(400);
            let start = Instant::now();
            let end = start + Duration::from_secs(2);
            let (mut wakes, mut listened) = (0_u32, 0_u32);
            loop {
                let mut message = MSG::default();
                while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) }
                    != 0
                {
                    unsafe { DispatchMessageW(&message) };
                }
                let now = Instant::now();
                if now >= end {
                    break;
                }
                listened += u32::from(watch.settle(now, rest));
                if watch.unsettled() {
                    continue;
                }
                let until = watch.deadline().map_or(end, |deadline| deadline.min(end));
                let wait = until.saturating_duration_since(now).as_millis() as u32 + 1;
                unsafe {
                    MsgWaitForMultipleObjectsEx(
                        0,
                        std::ptr::null(),
                        wait,
                        QS_ALLINPUT,
                        MWMO_INPUTAVAILABLE,
                    )
                };
                wakes += 1;
            }
            stop.store(true, Ordering::Release);
            let sent = storm.join().unwrap();
            drop(watch);
            assert!(sent > 100, "the storm sent only {sent} events");
            assert!(listened >= 2, "the hook listened again {listened} times");
            // Two seconds hold five rests: one delivery and one end of rest each, plus slack for
            // a wake the system adds on its own.
            eprintln!("{sent} events, {wakes} wakes, {listened} rests");
            assert!(wakes <= 14, "{sent} events woke the loop {wakes} times");
        }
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

    fn hidden(inputs: &VisibilityInputs, display: ScreenRect) -> Option<HiddenReason> {
        display_hidden(inputs, display, &VisibilityRules::default(), false)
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
        assert_eq!(hidden(&inputs(Some(small)), MONITOR), None);
        assert_eq!(hidden(&inputs(None), MONITOR), None);
    }

    #[test]
    fn a_maximized_or_monitor_sized_window_covers_only_its_display() {
        let maximized = window(ScreenRect::new(-8, -8, 1928, 1040), true);
        assert_eq!(
            hidden(&inputs(Some(maximized)), MONITOR),
            Some(HiddenReason::Covered)
        );
        assert_eq!(hidden(&inputs(Some(maximized)), SECOND), None);
        // A borderless window spanning the work area covers it even when not "maximized".
        let borderless = window(WORK, false);
        assert_eq!(
            hidden(&inputs(Some(borderless)), MONITOR),
            Some(HiddenReason::Covered)
        );
    }

    #[test]
    fn fullscreen_apps_are_reported_distinctly() {
        let fullscreen = VisibilityInputs {
            fullscreen_app: true,
            ..inputs(Some(window(MONITOR, false)))
        };
        assert_eq!(hidden(&fullscreen, MONITOR), Some(HiddenReason::Fullscreen));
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
            assert_eq!(hidden(&inputs(Some(covering)), MONITOR), None);
        }
    }

    #[test]
    fn display_off_and_the_override_hide_every_display() {
        let off = VisibilityInputs {
            display_on: false,
            ..VisibilityInputs::default()
        };
        assert_eq!(hidden(&off, MONITOR), Some(HiddenReason::DisplayOff));
        assert_eq!(hidden(&off, SECOND), Some(HiddenReason::DisplayOff));
        let forced = VisibilityInputs {
            force_hidden: true,
            ..VisibilityInputs::default()
        };
        assert_eq!(hidden(&forced, SECOND), Some(HiddenReason::Override));
        assert!(HiddenReason::Covered.label().contains("covered"));
    }

    #[test]
    fn the_user_rules_turn_fullscreen_and_covered_pausing_off() {
        let fullscreen = VisibilityInputs {
            fullscreen_app: true,
            ..inputs(Some(window(MONITOR, false)))
        };
        let keep_fullscreen = VisibilityRules {
            pause_fullscreen: false,
            ..VisibilityRules::default()
        };
        // Kept animating behind a fullscreen app: not reported as covered either.
        assert_eq!(
            display_hidden(&fullscreen, MONITOR, &keep_fullscreen, false),
            None
        );
        let keep_covered = VisibilityRules {
            pause_covered: false,
            ..VisibilityRules::default()
        };
        let maximized = inputs(Some(window(ScreenRect::new(-8, -8, 1928, 1040), true)));
        assert_eq!(
            display_hidden(&maximized, MONITOR, &keep_covered, false),
            None
        );
        // Turning covered pausing off leaves fullscreen pausing on.
        assert_eq!(
            display_hidden(&fullscreen, MONITOR, &keep_covered, false),
            Some(HiddenReason::Fullscreen)
        );
    }

    #[test]
    fn the_threshold_pair_covers_with_hysteresis() {
        let rules = VisibilityRules {
            covered_threshold: 0.9,
            resume_threshold: 0.6,
            ..VisibilityRules::default()
        };
        // 1920 x 1000 of 1920 x 1080 is about 92.6 %: covered.
        let large = inputs(Some(window(ScreenRect::new(0, 80, 1920, 1080), false)));
        assert_eq!(
            display_hidden(&large, MONITOR, &rules, false),
            Some(HiddenReason::Covered)
        );
        // 1920 x 800 is about 74 %: below the cover threshold, above the resume threshold.
        let shrunk = inputs(Some(window(ScreenRect::new(0, 280, 1920, 1080), false)));
        assert_eq!(display_hidden(&shrunk, MONITOR, &rules, false), None);
        assert_eq!(
            display_hidden(&shrunk, MONITOR, &rules, true),
            Some(HiddenReason::Covered)
        );
        // 1920 x 500 is about 46 %: resumes.
        let small = inputs(Some(window(ScreenRect::new(0, 580, 1920, 1080), false)));
        assert_eq!(display_hidden(&small, MONITOR, &rules, true), None);
        // Partly off-screen windows count only their overlap.
        let off_screen = inputs(Some(window(ScreenRect::new(-1800, 0, 120, 1080), false)));
        assert_eq!(display_hidden(&off_screen, MONITOR, &rules, false), None);
    }

    #[test]
    fn coverage_pauses_and_resumes_only_after_the_user_delays() {
        let rules = VisibilityRules::default();
        let start = Instant::now();
        let ms = |value: u64| start + Duration::from_millis(value);
        let mut debounce = VisibilityDebounce::default();
        assert!(debounce.update(&[(1, None)], &rules, start).is_empty());
        assert_eq!(debounce.deadline(), None);
        // Covered: still visible until the pause delay (1000 ms) has passed.
        let covered = [(1, Some(HiddenReason::Covered))];
        assert!(debounce.update(&covered, &rules, ms(10)).is_empty());
        assert_eq!(debounce.deadline(), Some(ms(1010)));
        assert!(debounce.was_covered(1));
        assert!(debounce.update(&covered, &rules, ms(500)).is_empty());
        assert_eq!(
            debounce.update(&covered, &rules, ms(1010)),
            vec![(1, HiddenReason::Covered)]
        );
        assert_eq!(debounce.deadline(), None);
        // Uncovered for less than the resume delay (300 ms), then covered again: never resumes.
        assert_eq!(
            debounce.update(&[(1, None)], &rules, ms(2000)),
            vec![(1, HiddenReason::Covered)]
        );
        assert_eq!(debounce.deadline(), Some(ms(2300)));
        assert_eq!(
            debounce.update(&covered, &rules, ms(2100)),
            vec![(1, HiddenReason::Covered)]
        );
        assert_eq!(debounce.deadline(), None);
        // Uncovered for the full resume delay: resumes.
        debounce.update(&[(1, None)], &rules, ms(3000));
        assert!(debounce.update(&[(1, None)], &rules, ms(3300)).is_empty());
    }

    #[test]
    fn the_location_hook_rests_after_a_delivery_and_reads_again_afterwards() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let rest = LOCATION_REST_IDLE;
        let over = u64::try_from(rest.as_millis()).unwrap();
        let mut hook = LocationRest::default();
        assert_eq!(hook.step(false, at(0), rest), LocationStep::Keep);
        assert_eq!(hook.step(true, at(0), rest), LocationStep::Remove);
        assert!(hook.resting());
        assert_eq!(hook.deadline(), Some(at(over)));
        // Late deliveries that were already queued change nothing.
        assert_eq!(hook.step(true, at(10), rest), LocationStep::Keep);
        assert_eq!(hook.step(false, at(over), rest), LocationStep::Listen);
        assert!(!hook.resting());
        // Another foreground process is listened to at once.
        assert_eq!(hook.step(true, at(over), rest), LocationStep::Remove);
        hook.cancel();
        assert_eq!(hook.deadline(), None);
        // A delivery and an end of rest per period stay within E1's one wakeup per second.
        assert!(2.0 / LOCATION_REST_IDLE.as_secs_f64() <= 1.0);
    }

    #[test]
    fn display_power_and_the_override_are_never_delayed() {
        let rules = VisibilityRules::default();
        let now = Instant::now();
        let mut debounce = VisibilityDebounce::default();
        debounce.update(&[(1, None), (2, None)], &rules, now);
        let off = [
            (1, Some(HiddenReason::DisplayOff)),
            (2, Some(HiddenReason::Override)),
        ];
        assert_eq!(
            debounce.update(&off, &rules, now),
            vec![(1, HiddenReason::DisplayOff), (2, HiddenReason::Override)]
        );
        assert!(
            debounce
                .update(&[(1, None), (2, None)], &rules, now)
                .is_empty()
        );
        // A display that goes away is forgotten; a new one starts in its current state.
        assert_eq!(
            debounce.update(&[(3, Some(HiddenReason::Covered))], &rules, now),
            vec![(3, HiddenReason::Covered)]
        );
        assert_eq!(debounce.displays.len(), 1);
        // Zero delays apply window coverage at once.
        let instant = VisibilityRules {
            pause_delay: Duration::ZERO,
            resume_delay: Duration::ZERO,
            ..rules
        };
        assert!(debounce.update(&[(3, None)], &instant, now).is_empty());
    }
}
