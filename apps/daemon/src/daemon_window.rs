// The daemon's hidden window (APP-001). Included into the `desktop` module.
//
// The resident process has no controls window and no UI pages. It keeps one hidden, never shown
// top-level window because Windows delivers the daemon's notifications to a window:
//
// - the notification-area icon's callbacks and Explorer's `TaskbarCreated` broadcast;
// - the registered open-settings message a second launch posts;
// - display, DPI and setting changes (`WM_DISPLAYCHANGE`, `WM_DPICHANGED`, `WM_SETTINGCHANGE`);
// - power source, console display state and battery saver (`WM_POWERBROADCAST`);
// - the foreground watcher's coalesced visibility message, and the controller's wake message;
// - the session end (`WM_QUERYENDSESSION`, `WM_ENDSESSION`).
//
// The run loop blocks in [`DaemonWindow::wait`] (`MsgWaitForMultipleObjectsEx`) on this thread's
// message queue, a high-resolution waitable timer armed only for the next animation frame, and
// the settings change handle. It never sleeps and never polls.

/// Posted by the controller's pipe thread when a client request needs the owner loop.
const WAKE_MESSAGE: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 2;
/// Posted by the foreground watcher on foreground, minimize and location events.
const VISIBILITY_MESSAGE: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 3;

/// Requests the window procedure records for the run loop.
#[derive(Debug, Default)]
struct ShellEvents {
    /// A second launch asked this instance to open the settings app.
    show_requested: bool,
    /// Explorer restarted: the notification-area icon must be added again.
    taskbar_recreated: bool,
    tray: Option<super::tray::TrayEvent>,
    /// The foreground window, its placement or the fullscreen state may have changed.
    foreground_changed: bool,
    /// Power source, display state or battery saver changed.
    power_changed: bool,
}

/// Power facts from `WM_POWERBROADCAST`, all event-driven.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PowerFacts {
    on_battery: bool,
    display_on: bool,
    battery_saver: bool,
}

impl Default for PowerFacts {
    fn default() -> Self {
        Self {
            on_battery: false,
            display_on: true,
            battery_saver: false,
        }
    }
}

struct DaemonWindowState {
    playback: PlaybackState,
    events: ShellEvents,
    power: PowerFacts,
    /// Registered open-settings and `TaskbarCreated` messages (0: none).
    show_message: u32,
    taskbar_created: u32,
    alive: bool,
}

struct WindowClass {
    name: Vec<u16>,
    instance: *mut c_void,
    registered: bool,
}

impl WindowClass {
    fn new() -> io::Result<Self> {
        let name = wide(super::tray::DAEMON_CLASS);
        let instance = unsafe { GetModuleHandleW(null()) };
        if instance.is_null() {
            return Err(io::Error::last_os_error());
        }
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: name.as_ptr(),
            hIconSm: null_mut(),
        };
        if unsafe { RegisterClassExW(&class) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            name,
            instance,
            registered: true,
        })
    }
}

impl Drop for WindowClass {
    fn drop(&mut self) {
        if self.registered {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::UnregisterClassW(
                    self.name.as_ptr(),
                    self.instance,
                )
            };
            self.registered = false;
        }
    }
}

/// The power notifications this window registered; unregistered on drop.
struct PowerRegistrations(Vec<windows_sys::Win32::System::Power::HPOWERNOTIFY>);

impl Drop for PowerRegistrations {
    fn drop(&mut self) {
        for handle in self.0.drain(..) {
            unsafe { windows_sys::Win32::System::Power::UnregisterPowerSettingNotification(handle) };
        }
    }
}

/// A high-resolution waitable timer for frame deadlines.
struct FrameTimer(HANDLE);

impl FrameTimer {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        let mut handle = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if handle.is_null() {
            // Older Windows: a normal timer still beats a polling sleep.
            handle = unsafe { CreateWaitableTimerExW(null(), null(), 0, TIMER_ALL_ACCESS) };
        }
        (!handle.is_null()).then_some(Self(handle))
    }

    fn arm(&self, after: Duration) -> bool {
        // Negative due time: relative, in 100 ns units.
        let due = -i64::try_from(after.as_nanos() / 100).unwrap_or(i64::MAX).max(1);
        unsafe {
            windows_sys::Win32::System::Threading::SetWaitableTimer(
                self.0,
                &due,
                0,
                None,
                null(),
                0,
            ) != 0
        }
    }

    fn cancel(&self) {
        unsafe { windows_sys::Win32::System::Threading::CancelWaitableTimer(self.0) };
    }
}

impl Drop for FrameTimer {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Why [`DaemonWindow::wait`] returned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Woke {
    Message,
    FrameTimer,
    /// The extra handle at this index signalled.
    Handle(usize),
    Timeout,
}

struct DaemonWindow {
    class: WindowClass,
    hwnd: HWND,
    state: Box<DaemonWindowState>,
    status: PlaybackStatus,
    notice: ObserverNoticeState,
    /// Notices for the tray balloon (or the event log without a tray), oldest first.
    notices: std::collections::VecDeque<String>,
    timer: Option<FrameTimer>,
    _power: PowerRegistrations,
    /// Times the loop woke up from [`Self::wait`].
    wakeups: u64,
}

const MAX_PENDING_NOTICES: usize = 4;

impl DaemonWindow {
    fn new() -> io::Result<Self> {
        let class = WindowClass::new()?;
        let mut state = Box::new(DaemonWindowState {
            playback: PlaybackState::default(),
            events: ShellEvents::default(),
            power: PowerFacts::default(),
            show_message: super::tray::show_settings_message(),
            taskbar_created: super::tray::taskbar_created_message(),
            alive: false,
        });
        let title = wide("AsciiWall");
        // A hidden, never shown top-level tool window: top-level so it receives broadcasts
        // (`TaskbarCreated`) and power notifications; a tool window so it never gets a taskbar
        // button even if something shows it.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                class.instance,
                (&mut *state as *mut DaemonWindowState).cast(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let power = PowerRegistrations(
            [
                windows_sys::Win32::System::SystemServices::GUID_ACDC_POWER_SOURCE,
                windows_sys::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE,
                windows_sys::Win32::System::SystemServices::GUID_POWER_SAVING_STATUS,
            ]
            .iter()
            .filter_map(|guid| {
                let handle = unsafe {
                    windows_sys::Win32::System::Power::RegisterPowerSettingNotification(
                        hwnd,
                        guid,
                        windows_sys::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_WINDOW_HANDLE,
                    )
                };
                (handle != 0).then_some(handle)
            })
            .collect(),
        );
        Ok(Self {
            class,
            hwnd,
            state,
            status: PlaybackStatus::WaitingForHost,
            notice: ObserverNoticeState::default(),
            notices: std::collections::VecDeque::new(),
            timer: FrameTimer::new(),
            _power: power,
            wakeups: 0,
        })
    }

    fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// A function the controller's pipe thread calls to wake this loop. It only posts a
    /// message; it never touches loop state.
    fn waker(&self) -> std::sync::Arc<dyn Fn() + Send + Sync> {
        let target = self.hwnd as isize;
        std::sync::Arc::new(move || unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                target as HWND,
                WAKE_MESSAGE,
                0,
                0,
            );
        })
    }

    /// Whether the window procedure recorded work the loop has not handled yet.
    fn has_pending_events(&self) -> bool {
        let events = &self.state.events;
        let playback = &self.state.playback;
        events.show_requested
            || events.taskbar_recreated
            || events.tray.is_some()
            || events.foreground_changed
            || events.power_changed
            || playback.scene_request.is_some()
            || playback.recovery_requested
            || playback.display_changed
    }

    fn take_shell_events(&mut self) -> ShellEvents {
        std::mem::take(&mut self.state.events)
    }

    fn power(&self) -> PowerFacts {
        self.state.power
    }

    fn is_paused(&self) -> bool {
        self.state.playback.paused
    }

    /// Queues a notice for the tray balloon.
    fn set_notice(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.notices.len() >= MAX_PENDING_NOTICES {
            self.notices.pop_front();
        }
        self.notices.push_back(text.to_owned());
    }

    fn take_notice(&mut self) -> Option<String> {
        self.notices.pop_front()
    }

    fn is_stopped(&self) -> bool {
        self.state.playback.stopped
    }

    fn is_session_ending(&self) -> bool {
        self.state.playback.session_ending
    }

    fn request_stop(&mut self) {
        self.state.playback.request_stop();
    }

    fn take_recovery_request(&mut self) -> bool {
        self.state.playback.take_recovery_request()
    }

    fn take_scene_request(&mut self) -> Option<SceneChoice> {
        self.state.playback.scene_request.take()
    }

    fn take_display_change(&mut self) -> bool {
        std::mem::take(&mut self.state.playback.display_changed)
    }

    /// Queues a scene switch (tray Scenes entry, refresh `restart-scene`).
    fn request_scene(&mut self, choice: SceneChoice) {
        if !self.state.playback.stopped {
            self.state.playback.scene_request = Some(choice);
        }
    }

    /// Queues a host recovery retry on behalf of the controller (`reattach-desktop`).
    fn request_recovery(&mut self) {
        self.state.playback.request_recovery(true);
    }

    /// Mirrors the controller's user pause state (tray, CLI or settings app).
    fn set_paused(&mut self, paused: bool) {
        if !self.state.playback.stopped {
            self.state.playback.paused = paused;
        }
    }

    fn scene_selection_result(&mut self, _choice: SceneChoice, success: bool) {
        if !success {
            self.set_notice("Scene change failed. The previous scene keeps running.");
        }
    }

    fn pointer_observation_enabled(&self) -> bool {
        self.state.playback.pointer_observation_enabled
    }

    fn take_click_scope_request(&mut self) -> Option<ClickScope> {
        self.state.playback.click_scope_request.take()
    }

    /// INT-002: the click reaction scope from `privacy.interaction-scope`.
    fn set_click_scope(&mut self, scope: ClickScope) {
        if !self.state.playback.stopped && self.state.playback.click_scope != scope {
            self.state.playback.click_scope = scope;
            self.state.playback.click_scope_request = Some(scope);
        }
    }

    fn set_pointer_observation_enabled(&mut self, enabled: bool) {
        if !self.state.playback.stopped {
            self.state.playback.pointer_observation_enabled = enabled;
        }
    }

    fn set_session_lock_notice(
        &mut self,
        saw_locked: bool,
        last_state: Option<ascii_platform::SessionLockState>,
        was_enabled: bool,
    ) {
        let before = self.notice;
        let message = self.notice.session_events(saw_locked, last_state, was_enabled);
        if self.notice != before && was_enabled {
            self.set_notice(message);
        }
    }

    fn revoke_pointer_observation(&mut self, stop: ObserverStop) {
        let message = self
            .notice
            .observer_stopped(stop, &mut self.state.playback);
        self.set_notice(message);
    }

    /// Records the host status; it feeds the tray tooltip and the status report.
    fn update_status(&mut self, status: PlaybackStatus) -> io::Result<()> {
        if self.status != status && status.offers_retry() {
            self.set_notice(status.label());
        }
        self.status = status;
        Ok(())
    }

    /// Dispatches every queued message of this thread (the daemon window, the Windows host's
    /// own windows and the event hooks), at most a bounded batch per call.
    fn pump_messages(&mut self) {
        let mut remaining = 512;
        while remaining != 0 {
            let mut message = MSG::default();
            if unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            remaining -= 1;
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    /// Blocks until a message arrives, `extra` signals, the frame timer fires (`frame`) or
    /// `timeout` elapses. Call after [`Self::pump_messages`] drained the queue.
    fn wait(&mut self, frame: Option<Duration>, timeout: Option<Duration>, extra: &[HANDLE]) -> Woke {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
        };
        let mut handles: Vec<HANDLE> = Vec::with_capacity(extra.len() + 1);
        handles.extend_from_slice(extra);
        let timer_index = match (&self.timer, frame) {
            (Some(timer), Some(after)) if timer.arm(after) => {
                handles.push(timer.0);
                Some(handles.len() - 1)
            }
            _ => None,
        };
        // Without a timer handle, the frame deadline becomes the wait timeout.
        let effective = match (timer_index, frame, timeout) {
            (None, Some(frame), Some(timeout)) => Some(frame.min(timeout)),
            (None, Some(frame), None) => Some(frame),
            (_, _, timeout) => timeout,
        };
        let milliseconds = effective.map_or(u32::MAX, |duration| {
            // Rounded up: a wait that ends within the last millisecond would only wait again.
            u32::try_from(duration.as_nanos().div_ceil(1_000_000)).unwrap_or(u32::MAX - 1)
        });
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(
                handles.len() as u32,
                handles.as_ptr(),
                milliseconds,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        self.wakeups = self.wakeups.saturating_add(1);
        if let Some(timer) = &self.timer
            && timer_index.is_some()
        {
            timer.cancel();
        }
        let count = handles.len() as u32;
        if result == WAIT_TIMEOUT {
            Woke::Timeout
        } else if result == WAIT_OBJECT_0 + count {
            Woke::Message
        } else if let Some(index) = result
            .checked_sub(WAIT_OBJECT_0)
            .filter(|index| *index < count)
            .map(|index| index as usize)
        {
            if Some(index) == timer_index {
                Woke::FrameTimer
            } else {
                Woke::Handle(index)
            }
        } else {
            // WAIT_FAILED: never spin; treat as a timeout of the requested length.
            Woke::Timeout
        }
    }

    fn wakeups(&self) -> u64 {
        self.wakeups
    }
}

impl Drop for DaemonWindow {
    fn drop(&mut self) {
        if self.state.alive && !self.hwnd.is_null() {
            unsafe { DestroyWindow(self.hwnd) };
        }
        let _ = &self.class;
    }
}

/// Reads a `WM_POWERBROADCAST` / `PBT_POWERSETTINGCHANGE` payload into `power`. Returns whether
/// a fact changed.
///
/// # Safety
/// `setting` must point at a `POWERBROADCAST_SETTING` the system delivered with the message.
unsafe fn apply_power_setting(
    power: &mut PowerFacts,
    setting: *const windows_sys::Win32::System::Power::POWERBROADCAST_SETTING,
) -> bool {
    use windows_sys::Win32::System::SystemServices::{
        GUID_ACDC_POWER_SOURCE, GUID_CONSOLE_DISPLAY_STATE, GUID_POWER_SAVING_STATUS,
    };
    if setting.is_null() {
        return false;
    }
    let header = unsafe { &*setting };
    if header.DataLength < 4 {
        return false;
    }
    let data = unsafe {
        std::ptr::read_unaligned(std::ptr::addr_of!(header.Data).cast::<u32>())
    };
    let same = |a: &windows_sys::core::GUID, b: &windows_sys::core::GUID| {
        a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
    };
    let before = *power;
    if same(&header.PowerSetting, &GUID_ACDC_POWER_SOURCE) {
        // 0: AC, 1: battery, 2: short-term source (UPS); both of the latter save power.
        power.on_battery = data != 0;
    } else if same(&header.PowerSetting, &GUID_CONSOLE_DISPLAY_STATE) {
        // 0: off, 1: on, 2: dimmed (still visible).
        power.display_on = data != 0;
    } else if same(&header.PowerSetting, &GUID_POWER_SAVING_STATUS) {
        power.battery_saver = data != 0;
    }
    *power != before
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        if lparam == 0 {
            return 0;
        }
        let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
        let state = create.lpCreateParams.cast::<DaemonWindowState>();
        if state.is_null() {
            return 0;
        }
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            (*state).alive = true;
        }
        return 1;
    }

    let state_pointer =
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DaemonWindowState };
    if state_pointer.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let state = unsafe { &mut *state_pointer };

    match message {
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            state.playback.display_changed = true;
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_POWERBROADCAST => {
            if wparam as u32 == windows_sys::Win32::UI::WindowsAndMessaging::PBT_POWERSETTINGCHANGE
                && unsafe { apply_power_setting(&mut state.power, lparam as *const _) }
            {
                state.events.power_changed = true;
            }
            1
        }
        super::tray::TRAY_CALLBACK_MESSAGE => {
            state.events.tray = Some(super::tray::decode_callback(wparam, lparam));
            0
        }
        WAKE_MESSAGE => 0,
        VISIBILITY_MESSAGE => {
            state.events.foreground_changed = true;
            0
        }
        registered if registered != 0 && registered == state.show_message => {
            state.events.show_requested = true;
            0
        }
        registered if registered != 0 && registered == state.taskbar_created => {
            state.events.taskbar_recreated = true;
            0
        }
        // Nothing can show or close this window but the system (for example an "End task" that
        // targets it): treat a close as a graceful quit.
        WM_CLOSE | WM_DESTROY => {
            state.playback.request_stop();
            if message == WM_CLOSE {
                0
            } else {
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION if wparam != 0 => {
            state.playback.session_ending = true;
            state.playback.request_stop();
            0
        }
        WM_NCDESTROY => unsafe {
            (*state_pointer).alive = false;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, message, wparam, lparam)
        },
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}
