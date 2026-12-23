use std::{
    cell::Cell,
    ffi::c_void,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use ascii_core::CancellationToken;

use windows_sys::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_DATA, GetLastError, HANDLE, HWND, LPARAM, LRESULT, RECT,
            SetLastError, WPARAM,
        },
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, ClientToScreen,
            CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint,
            EnumDisplayMonitors, GdiFlush, GetDC, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR,
            MONITORINFOEXW, PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::{
                WTS_CONNECTSTATE_CLASS, WTS_CURRENT_SESSION, WTSActive, WTSConnectState,
                WTSFreeMemory, WTSQuerySessionInformationW, WTSRegisterSessionNotification,
                WTSUnRegisterSessionNotification,
            },
            StationsAndDesktops::{
                CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop,
                UOI_NAME,
            },
            Threading::{
                GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_SYNCHRONIZE,
                WaitForSingleObject,
            },
        },
        UI::{
            HiDpi::{
                AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, DPI_AWARENESS_PER_MONITOR_AWARE,
                GetAwarenessFromDpiAwarenessContext, GetWindowDpiAwarenessContext,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows,
                FindWindowExW, GW_CHILD, GW_HWNDNEXT, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
                GetClientRect, GetForegroundWindow, GetParent, GetPropW, GetShellWindow, GetWindow,
                GetWindowLongPtrW, GetWindowThreadProcessId, IsWindow, IsWindowVisible, LWA_ALPHA,
                MA_NOACTIVATE, MSG, PM_REMOVE, PeekMessageW, RegisterClassExW,
                RegisterWindowMessageW, SMTO_ABORTIFHUNG, SW_HIDE, SW_SHOWNOACTIVATE,
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
                SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageTimeoutW, SetLayeredWindowAttributes,
                SetParent, SetPropW, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
                UnregisterClassW, WM_DISPLAYCHANGE as wm_displaychange,
                WM_ERASEBKGND as wm_erasebkgnd, WM_MOUSEACTIVATE as wm_mouseactivate, WNDCLASSEXW,
                WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_DISABLED, WS_EX_LAYERED,
                WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_POPUP, WS_VISIBLE,
            },
        },
    },
    core::BOOL,
};

pub(super) const MAX_NATIVE_DISPLAYS: usize = 16;
const MAX_HIERARCHY_RECORDS: usize = 512;
const HIERARCHY_DEADLINE: Duration = Duration::from_millis(250);
const WM_SPAWN_WORKERW: u32 = 0x052c;
const WORKERW_REQUEST_TIMEOUT_MS: u32 = 250;
const ERROR_GEN_FAILURE: u32 = 31;
const WM_WTSSESSION_CHANGE: u32 = 0x02b1;
const WTS_CONSOLE_CONNECT: usize = 0x1;
const WTS_CONSOLE_DISCONNECT: usize = 0x2;
const WTS_SESSION_REMOTE_CONNECT: usize = 0x3;
const WTS_SESSION_REMOTE_DISCONNECT: usize = 0x4;
const WTS_SESSION_LOGOFF: usize = 0x6;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
const WTS_SESSION_DESKTOP_READY: usize = 0xf;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;
const DESKTOP_NAME_CAPACITY: usize = 64;
const OWNED_CHILD_STYLE: u32 = WS_CHILD | WS_DISABLED | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
const OWNED_POPUP_CREATE_STYLE: u32 = WS_POPUP | WS_DISABLED | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
const OWNED_WINDOW_EX_STYLE: u32 = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
const OWNED_CHILD_EX_STYLE: u32 = OWNED_WINDOW_EX_STYLE | WS_EX_LAYERED;
const RAISED_PROGMAN_EX_STYLE: u32 = WS_EX_NOREDIRECTIONBITMAP;
const RAISED_DEFVIEW_EX_STYLE: u32 = WS_EX_LAYERED;
const WM_NCCREATE: u32 = 0x0081;
const WM_CREATE: u32 = 0x0001;
const CREATION_REACHED_NCCREATE: u32 = 1;
const CREATION_REACHED_CREATE: u32 = 2;
const OPAQUE_LAYER_ALPHA: u8 = 255;
static NEXT_WINDOW_ID: AtomicUsize = AtomicUsize::new(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NativeError {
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
    DisplayEnumerationFailed,
    DisplayCapacityExceeded,
    InvalidDisplayBounds,
    ShellUnavailable,
    ShellProcessExited,
    UnsupportedHierarchy,
    AmbiguousHierarchy,
    HierarchyBoundExceeded,
    DpiContextUnavailable,
    DpiContextMismatch,
    OwnedWindowInvalid,
    PlacementVerificationFailed,
    SecureDesktop,
    Cancelled,
    IdentityExhausted,
}

thread_local! {
    static CREATION_STAGE: Cell<u32> = const { Cell::new(0) };
    // APP-001: software surfaces of this thread, so `WM_PAINT` can repaint a window from its
    // retained pixels without a new frame (a paused wallpaper still repaints after damage).
    static SOFTWARE_SURFACES: std::cell::RefCell<Vec<(HWND, HDC)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    // Controllers on this thread observe the same session while at least one is registered.
    static SESSION_NOTIFICATIONS: Cell<SessionNotificationRegistry> =
        Cell::new(SessionNotificationRegistry::default());
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct NativeMonitor {
    pub device_name: [u16; 32],
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

impl NativeMonitor {
    const EMPTY: Self = Self {
        device_name: [0; 32],
        left: 0,
        top: 0,
        width: 0,
        height: 0,
    };
}

#[derive(Clone, Copy, Debug)]
pub(super) struct NativeMonitorSnapshot {
    pub records: [NativeMonitor; MAX_NATIVE_DISPLAYS],
    pub len: usize,
}

impl NativeMonitorSnapshot {
    pub fn iter(&self) -> impl Iterator<Item = &NativeMonitor> {
        self.records[..self.len].iter()
    }

    /// Appends simulated 1920 x 1080 monitors, to the right of the real ones, until there are
    /// `outputs` (capped at the fixed capacity). Only a cloaked measurement host asks for them.
    pub fn with_simulated(mut self, outputs: usize) -> Self {
        const WIDTH: u32 = 1920;
        const HEIGHT: u32 = 1080;
        let mut left = self
            .iter()
            .map(|monitor| monitor.left.saturating_add_unsigned(monitor.width))
            .max()
            .unwrap_or(0);
        while self.len < outputs.min(MAX_NATIVE_DISPLAYS) {
            let mut device_name = [0_u16; 32];
            for (unit, value) in device_name
                .iter_mut()
                .zip(format!("AsciiWall.Measure{}", self.len).encode_utf16())
            {
                *unit = value;
            }
            self.records[self.len] = NativeMonitor {
                device_name,
                left,
                top: 0,
                width: WIDTH,
                height: HEIGHT,
            };
            left = left.saturating_add_unsigned(WIDTH);
            self.len += 1;
        }
        self
    }
}

struct MonitorScan {
    records: [NativeMonitor; MAX_NATIVE_DISPLAYS],
    len: usize,
    failure: Option<NativeError>,
}

/// Re-enumerates the entire active output topology into fixed storage using physical-pixel
/// coordinates. DPI virtualization is disabled only for this read-only enumeration and restored.
pub(super) fn enumerate_monitors() -> Result<NativeMonitorSnapshot, NativeError> {
    let mut scan = MonitorScan {
        records: [NativeMonitor::EMPTY; MAX_NATIVE_DISPLAYS],
        len: 0,
        failure: None,
    };
    with_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, || {
        // SAFETY: EnumDisplayMonitors calls the callback synchronously. `scan` remains live until
        // the function returns, and the callback writes only within its fixed-capacity record array.
        let succeeded = unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(monitor_callback),
                (&mut scan as *mut MonitorScan) as LPARAM,
            )
        };
        if let Some(failure) = scan.failure {
            return Err(failure);
        }
        if succeeded == 0 || scan.len == 0 {
            return Err(NativeError::DisplayEnumerationFailed);
        }
        Ok(NativeMonitorSnapshot {
            records: scan.records,
            len: scan.len,
        })
    })
}

unsafe extern "system" fn monitor_callback(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    parameter: LPARAM,
) -> BOOL {
    if parameter == 0 {
        return 0;
    }
    // SAFETY: the caller passes a live MonitorScan pointer for this synchronous callback.
    let scan = unsafe { &mut *(parameter as *mut MonitorScan) };
    if scan.len == MAX_NATIVE_DISPLAYS {
        scan.failure = Some(NativeError::DisplayCapacityExceeded);
        return 0;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is writable with the layout expected by GetMonitorInfoW and `monitor` is
    // borrowed from the active EnumDisplayMonitors callback.
    if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0 {
        scan.failure = Some(NativeError::DisplayEnumerationFailed);
        return 0;
    }
    let bounds = info.monitorInfo.rcMonitor;
    let width = i64::from(bounds.right) - i64::from(bounds.left);
    let height = i64::from(bounds.bottom) - i64::from(bounds.top);
    let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
        scan.failure = Some(NativeError::InvalidDisplayBounds);
        return 0;
    };
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        scan.failure = Some(NativeError::InvalidDisplayBounds);
        return 0;
    }
    scan.records[scan.len] = NativeMonitor {
        device_name: info.szDevice,
        left: bounds.left,
        top: bounds.top,
        width,
        height,
    };
    scan.len += 1;
    1
}

pub(super) struct WindowClass {
    instance: *mut c_void,
    name: Arc<[u16]>,
    registered: bool,
}
#[derive(Clone, Copy)]
struct WindowCreateBounds {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

#[derive(Clone, Copy)]
struct WindowCreateOptions {
    extended_style: u32,
    style: u32,
    bounds: WindowCreateBounds,
    parent: HWND,
    dpi_context: Option<DPI_AWARENESS_CONTEXT>,
    kind: &'static str,
}

fn next_window_id() -> Option<usize> {
    NEXT_WINDOW_ID
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            (current != 0).then(|| current.checked_add(1)).flatten()
        })
        .ok()
}

impl WindowClass {
    pub fn register(name: String) -> Result<Self, NativeError> {
        let mut name: Vec<u16> = name.encode_utf16().collect();
        name.push(0);
        // SAFETY: null requests the current executable module; the returned module handle remains
        // valid for the lifetime of all windows created by this process.
        let instance = unsafe { GetModuleHandleW(null()) };
        if instance.is_null() {
            return Err(win32_error("GetModuleHandleW"));
        }
        let name: Arc<[u16]> = name.into();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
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
        // SAFETY: class points to initialized storage, and its name allocation is retained by the
        // WindowClass until after every owned HWND has been destroyed.
        if unsafe { RegisterClassExW(&class) } == 0 {
            return Err(win32_error("RegisterClassExW"));
        }
        Ok(Self {
            instance,
            name,
            registered: true,
        })
    }

    pub fn create_controller(&self) -> Result<Window, NativeError> {
        self.create(WindowCreateOptions {
            extended_style: OWNED_WINDOW_EX_STYLE,
            style: WS_POPUP | WS_DISABLED,
            bounds: WindowCreateBounds {
                left: 0,
                top: 0,
                width: 1,
                height: 1,
            },
            parent: null_mut(),
            dpi_context: None,
            kind: "controller",
        })
    }

    /// APP-001 measurement surface: a top-level, disabled, non-activating popup at the display
    /// bounds, cloaked with `DWMWA_CLOAK` before it is shown. DXGI still presents into it and
    /// DWM still composes it, but nothing appears on screen and no shell window is touched.
    pub fn create_measurement_window(
        &self,
        screen_left: i32,
        screen_top: i32,
        width: u32,
        height: u32,
    ) -> Result<Window, NativeError> {
        let width = i32::try_from(width).map_err(|_| NativeError::InvalidDisplayBounds)?;
        let height = i32::try_from(height).map_err(|_| NativeError::InvalidDisplayBounds)?;
        let window = self.create(WindowCreateOptions {
            extended_style: OWNED_WINDOW_EX_STYLE,
            style: OWNED_POPUP_CREATE_STYLE,
            bounds: WindowCreateBounds {
                left: screen_left,
                top: screen_top,
                width,
                height,
            },
            parent: null_mut(),
            dpi_context: None,
            kind: "measurement",
        })?;
        let cloak: BOOL = 1;
        // SAFETY: the HWND was just created by this class on this thread; the attribute value
        // is a BOOL of the documented size.
        let result = unsafe {
            windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                window.hwnd,
                windows_sys::Win32::Graphics::Dwm::DWMWA_CLOAK as u32,
                (&raw const cloak).cast(),
                size_of::<BOOL>() as u32,
            )
        };
        if result < 0 {
            return Err(NativeError::Win32 {
                operation: "DwmSetWindowAttribute(DWMWA_CLOAK)",
                code: result as u32,
            });
        }
        // SAFETY: a live owned HWND; showing a cloaked, non-activating window takes no focus.
        unsafe { ShowWindow(window.hwnd, SW_SHOWNOACTIVATE) };
        Ok(window)
    }

    pub fn create_surface_window(
        &self,
        target: &ShellHierarchy,
        screen_left: i32,
        screen_top: i32,
        width: u32,
        height: u32,
    ) -> Result<Window, NativeError> {
        let width = i32::try_from(width).map_err(|_| NativeError::InvalidDisplayBounds)?;
        let height = i32::try_from(height).map_err(|_| NativeError::InvalidDisplayBounds)?;
        let mut point = windows_sys::Win32::Foundation::POINT {
            x: screen_left,
            y: screen_top,
        };
        with_thread_dpi_context(target.dpi_context, || {
            if unsafe { ScreenToClient(target.parent, &mut point) } == 0 {
                return Err(win32_error("ScreenToClient"));
            }
            // Match the passing isolated WGPU control: direct layered-child creation and late
            // layered setup fail on the observed build, so create a hidden popup before conversion.
            let window = self.create(WindowCreateOptions {
                extended_style: OWNED_WINDOW_EX_STYLE,
                style: OWNED_POPUP_CREATE_STYLE,
                bounds: WindowCreateBounds {
                    left: 0,
                    top: 0,
                    width,
                    height,
                },
                parent: null_mut(),
                dpi_context: Some(target.dpi_context),
                kind: "surface",
            })?;
            set_window_long(
                window.hwnd,
                GWL_STYLE,
                OWNED_CHILD_STYLE as isize,
                "SetWindowLongPtrW(GWL_STYLE)",
            )?;
            set_window_long(
                window.hwnd,
                GWL_EXSTYLE,
                OWNED_CHILD_EX_STYLE as isize,
                "SetWindowLongPtrW(GWL_EXSTYLE)",
            )?;
            // SetParent returns NULL both when the previous parent was NULL and on failure. Clear
            // last error so those cases are distinguishable, then verify the resulting parent.
            unsafe { SetLastError(0) };
            let previous_parent = unsafe { SetParent(window.hwnd, target.parent) };
            let parent_error = unsafe { GetLastError() };
            if previous_parent.is_null() && parent_error != 0 {
                return Err(NativeError::Win32 {
                    operation: "SetParent(surface)",
                    code: parent_error,
                });
            }
            if unsafe { GetParent(window.hwnd) } != target.parent {
                return Err(NativeError::PlacementVerificationFailed);
            }
            if unsafe {
                SetWindowPos(
                    window.hwnd,
                    null_mut(),
                    point.x,
                    point.y,
                    width,
                    height,
                    SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
                )
            } == 0
            {
                return Err(win32_error("SetWindowPos(surface child)"));
            }
            if unsafe { SetLayeredWindowAttributes(window.hwnd, 0, OPAQUE_LAYER_ALPHA, LWA_ALPHA) }
                == 0
            {
                return Err(win32_error("SetLayeredWindowAttributes(surface)"));
            }
            Ok(window)
        })
    }

    fn create(&self, options: WindowCreateOptions) -> Result<Window, NativeError> {
        let identity = next_window_id().ok_or(NativeError::IdentityExhausted)?;
        let previous_context = if let Some(context) = options.dpi_context {
            // SAFETY: `context` is a system DPI-awareness pseudo-handle obtained from a live shell
            // parent. It is used only for this window creation and restored before returning.
            let previous = unsafe { SetThreadDpiAwarenessContext(context) };
            if previous.is_null() {
                return Err(NativeError::DpiContextUnavailable);
            }
            Some(previous)
        } else {
            None
        };

        // Track which synchronous creation messages ran, so an error code of zero still
        // distinguishes API setup failure from window-procedure rejection.
        CREATION_STAGE.with(|stage| stage.set(0));
        // SAFETY: all pointers reference stable, NUL-terminated UTF-16 storage. The class owns the
        // registered class, and this call creates only this process's hidden, disabled HWND.
        unsafe { SetLastError(0) };
        let hwnd = unsafe {
            CreateWindowExW(
                options.extended_style,
                self.name.as_ptr(),
                null(),
                options.style,
                options.bounds.left,
                options.bounds.top,
                options.bounds.width,
                options.bounds.height,
                options.parent,
                null_mut(),
                self.instance,
                null(),
            )
        };
        let creation_failure = if hwnd.is_null() {
            Some((unsafe { GetLastError() }, CREATION_STAGE.with(Cell::get)))
        } else {
            None
        };

        let restore_error = previous_context.and_then(|previous| {
            // SAFETY: restores exactly the caller thread's prior DPI-awareness context.
            unsafe { SetThreadDpiAwarenessContext(previous) }
                .is_null()
                .then_some(NativeError::DpiContextUnavailable)
        });
        if let Some(error) = restore_error {
            if !hwnd.is_null() {
                // SAFETY: this handle was just created on the current thread and is still owned.
                unsafe { DestroyWindow(hwnd) };
            }
            return Err(error);
        }
        if hwnd.is_null() {
            let (code, stage) = creation_failure.unwrap_or((0, 0));
            return Err(NativeError::CreateWindowFailed {
                kind: options.kind,
                code,
                parent: options.parent as usize,
                style: options.style,
                extended_style: options.extended_style,
                left: options.bounds.left,
                top: options.bounds.top,
                width: options.bounds.width,
                height: options.bounds.height,
                stage,
            });
        }

        // SAFETY: hwnd is our own live window and the retained class name is a valid unique
        // property key. The nonzero token distinguishes this HWND from later handle reuse.
        if unsafe { SetPropW(hwnd, self.name.as_ptr(), identity as *mut c_void) } == 0 {
            let error = win32_error("SetPropW(owned HWND)");
            // SAFETY: this exact HWND was created above on the current thread.
            unsafe { DestroyWindow(hwnd) };
            return Err(error);
        }
        let process_id = unsafe { GetCurrentProcessId() };
        let thread_id = unsafe { GetCurrentThreadId() };
        if let Some(context) = options.dpi_context {
            // SAFETY: hwnd is the hidden window just created above.
            let actual = unsafe { GetWindowDpiAwarenessContext(hwnd) };
            // SAFETY: both values are system DPI-awareness pseudo-handles.
            if actual.is_null() || unsafe { AreDpiAwarenessContextsEqual(actual, context) } == 0 {
                // SAFETY: this handle was just created on the current thread and is still owned.
                unsafe { DestroyWindow(hwnd) };
                return Err(NativeError::DpiContextMismatch);
            }
        }
        Ok(Window {
            hwnd,
            class_name: self.name.clone(),
            process_id,
            thread_id,
            expected_client_rect: None,
            identity,
        })
    }
}

impl Drop for WindowClass {
    fn drop(&mut self) {
        if self.registered {
            // SAFETY: the host drops all owned windows before this class; the name allocation and
            // module handle remain valid through this call.
            unsafe { UnregisterClassW(self.name.as_ptr(), self.instance) };
            self.registered = false;
        }
    }
}
struct DpiContextGuard {
    previous: Option<DPI_AWARENESS_CONTEXT>,
}

impl DpiContextGuard {
    fn enter(context: DPI_AWARENESS_CONTEXT) -> Result<Self, NativeError> {
        // SAFETY: context is a system-provided pseudo-handle obtained from a live shell HWND.
        let previous = unsafe { SetThreadDpiAwarenessContext(context) };
        if previous.is_null() {
            Err(NativeError::DpiContextUnavailable)
        } else {
            Ok(Self {
                previous: Some(previous),
            })
        }
    }

    fn restore(&mut self) -> Result<(), NativeError> {
        let Some(previous) = self.previous else {
            return Ok(());
        };
        // SAFETY: restores the exact context captured on this same owner thread by `enter`.
        if unsafe { SetThreadDpiAwarenessContext(previous) }.is_null() {
            return Err(NativeError::DpiContextUnavailable);
        }
        self.previous = None;
        Ok(())
    }
}

impl Drop for DpiContextGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            // SAFETY: best-effort unwind fallback for restoring the owner thread's prior context.
            unsafe { SetThreadDpiAwarenessContext(previous) };
        }
    }
}

fn with_thread_dpi_context<T>(
    context: DPI_AWARENESS_CONTEXT,
    action: impl FnOnce() -> Result<T, NativeError>,
) -> Result<T, NativeError> {
    let mut guard = DpiContextGuard::enter(context)?;
    let result = action();
    guard.restore()?;
    result
}

pub(super) struct Window {
    hwnd: HWND,
    class_name: Arc<[u16]>,
    process_id: u32,
    thread_id: u32,
    expected_client_rect: Option<(i32, i32, i32, i32)>,
    identity: usize,
}

impl Window {
    pub fn raw_handle(&self) -> isize {
        self.hwnd as isize
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_owned(&self) -> bool {
        if self.hwnd.is_null() || unsafe { IsWindow(self.hwnd) } == 0 {
            return false;
        }
        // SAFETY: self.class_name is retained, NUL-terminated storage; this only queries an
        // adapter-owned property attached to the candidate HWND.
        if unsafe { GetPropW(self.hwnd, self.class_name.as_ptr()) } != self.identity as *mut c_void
        {
            return false;
        }
        let mut process_id = 0;
        // SAFETY: hwnd is checked as a live window; this query only writes a scalar process ID.
        let thread_id = unsafe { GetWindowThreadProcessId(self.hwnd, &mut process_id) };
        if process_id != self.process_id || thread_id != self.thread_id {
            return false;
        }
        let mut class_name = [0_u16; 128];
        // SAFETY: the buffer is writable and hwnd is live for this synchronous query.
        let length =
            unsafe { GetClassNameW(self.hwnd, class_name.as_mut_ptr(), class_name.len() as i32) };
        length > 0
            && class_name[..length as usize]
                == self.class_name[..self.class_name.len().saturating_sub(1)]
    }

    pub fn is_visible(&self) -> bool {
        self.is_owned() && unsafe { IsWindowVisible(self.hwnd) } != 0
    }

    pub fn hide(&self) {
        if self.is_owned() {
            // SAFETY: this call affects only the HWND created and retained by this object.
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    pub fn attach_to(
        &mut self,
        target: &ShellHierarchy,
        screen_left: i32,
        screen_top: i32,
        width: u32,
        height: u32,
    ) -> Result<(), NativeError> {
        if !self.is_owned() || unsafe { GetParent(self.hwnd) } != target.parent {
            return Err(NativeError::OwnedWindowInvalid);
        }
        let window_context = unsafe { GetWindowDpiAwarenessContext(self.hwnd) };
        let parent_context = unsafe { GetWindowDpiAwarenessContext(target.parent) };
        if window_context.is_null() || parent_context.is_null() {
            return Err(NativeError::DpiContextUnavailable);
        }
        if unsafe { AreDpiAwarenessContextsEqual(window_context, parent_context) } == 0 {
            return Err(NativeError::DpiContextMismatch);
        }
        let width = i32::try_from(width).map_err(|_| NativeError::InvalidDisplayBounds)?;
        let height = i32::try_from(height).map_err(|_| NativeError::InvalidDisplayBounds)?;

        with_thread_dpi_context(parent_context, || {
            set_window_long(
                self.hwnd,
                GWL_STYLE,
                OWNED_CHILD_STYLE as isize,
                "SetWindowLongPtrW(style)",
            )?;
            let extended = unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) } as u32;
            if extended & OWNED_CHILD_EX_STYLE != OWNED_CHILD_EX_STYLE
                || extended & WS_EX_TOPMOST != 0
            {
                return Err(NativeError::PlacementVerificationFailed);
            }
            let mut point = windows_sys::Win32::Foundation::POINT {
                x: screen_left,
                y: screen_top,
            };
            if unsafe { ScreenToClient(target.parent, &mut point) } == 0 {
                return Err(win32_error("ScreenToClient"));
            }
            // Raised: insert immediately after DefView, never behind the WorkerW slot or at
            // HWND_BOTTOM. Legacy: the wallpaper WorkerW holds only owned surfaces, so the top.
            let insert_after = match target.layout {
                ShellLayout::Raised => target.defview,
                ShellLayout::Legacy => null_mut(),
            };
            if unsafe {
                SetWindowPos(
                    self.hwnd,
                    insert_after,
                    point.x,
                    point.y,
                    width,
                    height,
                    SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
            } == 0
            {
                return Err(win32_error("SetWindowPos(wallpaper slot)"));
            }
            self.expected_client_rect = Some((point.x, point.y, width, height));
            Ok(())
        })
    }

    pub fn verify_hidden_placement(
        &self,
        target: &ShellHierarchy,
        owned_windows: &[Option<&Window>],
    ) -> Result<(), NativeError> {
        self.verify_placement(target, owned_windows, false)
    }

    pub fn verify_visible_placement(
        &self,
        target: &ShellHierarchy,
        owned_windows: &[Option<&Window>],
    ) -> Result<(), NativeError> {
        self.verify_placement(target, owned_windows, true)
    }

    pub fn verify_present_placement(&self, target: &ShellHierarchy) -> Result<(), NativeError> {
        if !self.is_visible() {
            return Err(NativeError::PlacementVerificationFailed);
        }
        verify_shell_parent_identity(target)?;
        verify_owned_child(self, target)
    }

    fn verify_placement(
        &self,
        target: &ShellHierarchy,
        owned_windows: &[Option<&Window>],
        visible: bool,
    ) -> Result<(), NativeError> {
        if !self.is_owned() || self.is_visible() != visible {
            return Err(NativeError::PlacementVerificationFailed);
        }
        verify_shell_hierarchy(target, owned_windows)?;
        let mut contains_self = false;
        for window in owned_windows.iter().flatten() {
            verify_owned_child(window, target)?;
            contains_self |= window.hwnd == self.hwnd;
        }
        if !contains_self {
            return Err(NativeError::PlacementVerificationFailed);
        }
        Ok(())
    }

    pub fn show_no_activate(
        &self,
        target: &ShellHierarchy,
        owned_windows: &[Option<&Window>],
    ) -> Result<(), NativeError> {
        self.verify_hidden_placement(target, owned_windows)?;
        unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
        if !reveal_kept_foreground(self.hwnd, unsafe { GetForegroundWindow() }) {
            self.hide();
            return Err(NativeError::PlacementVerificationFailed);
        }
        self.verify_visible_placement(target, owned_windows)
    }

    /// Classifies this surface for a present: `Lost` means it no longer exists as a child of
    /// the attached parent and must be rebuilt; `Drifted` means it is still a live child but
    /// another placement detail changed, which the periodic inspection repairs in place.
    pub fn present_placement(&self, target: &ShellHierarchy) -> PresentPlacement {
        if !self.is_owned() || unsafe { GetParent(self.hwnd) } != target.parent {
            return PresentPlacement::Lost;
        }
        if self.verify_present_placement(target).is_ok() {
            PresentPlacement::Verified
        } else {
            PresentPlacement::Drifted
        }
    }

    pub fn pump_messages(
        &self,
        taskbar_created: u32,
        remaining: &mut usize,
        signals: &mut NativeSignals,
    ) {
        if !self.is_owned() {
            signals.owned_window_destroyed = true;
            return;
        }
        while *remaining != 0 {
            let mut message = MSG::default();
            // SAFETY: the message storage is writable and hwnd restricts removal to this adapter's
            // own window, so the host never consumes the application's unrelated thread messages.
            if unsafe { PeekMessageW(&mut message, self.hwnd, 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            *remaining -= 1;
            match message.message {
                value if value == wm_displaychange => signals.display_changed = true,
                value if value == taskbar_created => signals.explorer_restarted = true,
                _ => {}
            }
            // SAFETY: the MSG was removed from this window's queue and is dispatched to its
            // registered WndProc.
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if self.is_owned() {
            // SAFETY: the property's token confirms this is still the exact HWND created by this
            // object. Destroy it only after its associated WGPU surface has been released.
            unsafe { DestroyWindow(self.hwnd) };
        }
        self.hwnd = null_mut();
    }
}

pub(super) struct ShellProcess {
    handle: HANDLE,
    process_id: u32,
}

impl ShellProcess {
    pub fn process_id(&self) -> u32 {
        self.process_id
    }

    pub fn is_alive(&self) -> Result<bool, NativeError> {
        // SAFETY: handle is an owned SYNCHRONIZE-only process handle.
        match unsafe { WaitForSingleObject(self.handle, 0) } {
            0x0000_0102 => Ok(true), // WAIT_TIMEOUT
            0 => Ok(false),          // WAIT_OBJECT_0
            _ => Err(win32_error("WaitForSingleObject(shell process)")),
        }
    }
}

impl Drop for ShellProcess {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: this process synchronization handle was opened by this object.
            unsafe { CloseHandle(self.handle) };
            self.handle = null_mut();
        }
    }
}

/// Which Explorer desktop layout a surface is attached to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ShellLayout {
    /// Windows 11 24H2 and later: Progman is raised (`WS_EX_NOREDIRECTIONBITMAP`) and owns
    /// DefView and the wallpaper WorkerW as children. Surfaces are Progman children placed
    /// directly after DefView, so they sit below the icons and above the WorkerW.
    Raised,
    /// Earlier builds: DefView lives in a top-level host window and a separate top-level
    /// WorkerW behind it draws the wallpaper. Surfaces are children of that WorkerW.
    Legacy,
}

/// Selects the layout from Progman's extended style.
pub(super) fn layout_for_progman_ex_style(progman_ex_style: u32) -> ShellLayout {
    if progman_ex_style & RAISED_PROGMAN_EX_STYLE == RAISED_PROGMAN_EX_STYLE {
        ShellLayout::Raised
    } else {
        ShellLayout::Legacy
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ShellHierarchy {
    pub parent: HWND,
    pub process_id: u32,
    pub thread_id: u32,
    pub dpi_context: DPI_AWARENESS_CONTEXT,
    pub defview: HWND,
    pub workerw: HWND,
    pub layout: ShellLayout,
}

impl ShellHierarchy {
    /// The placeholder hierarchy of a measurement surface, which has no shell parent.
    pub(super) const fn detached() -> Self {
        Self {
            parent: null_mut(),
            process_id: 0,
            thread_id: 0,
            dpi_context: DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
            defview: null_mut(),
            workerw: null_mut(),
            layout: ShellLayout::Legacy,
        }
    }
}

pub(super) struct ShellTarget {
    pub hierarchy: ShellHierarchy,
    pub process: ShellProcess,
}

pub(super) fn discover_shell_target_read_only(
    owned_windows: &[Option<&Window>],
) -> Result<ShellTarget, NativeError> {
    discover_shell_target(owned_windows, None)
}

pub(super) fn discover_shell_target_for_attach(
    owned_windows: &[Option<&Window>],
    cancellation: &CancellationToken,
) -> Result<ShellTarget, NativeError> {
    discover_shell_target(owned_windows, Some(cancellation))
}

fn discover_shell_target(
    owned_windows: &[Option<&Window>],
    allow_missing_slot_request: Option<&CancellationToken>,
) -> Result<ShellTarget, NativeError> {
    let mut scan = scan_hierarchy(owned_windows)?;
    if scan.hierarchy.workerw.is_null() {
        let Some(cancellation) = allow_missing_slot_request else {
            return Err(NativeError::UnsupportedHierarchy);
        };
        let target_thread_is_distinct = scan.hierarchy.thread_id != unsafe { GetCurrentThreadId() };
        if !default_input_desktop()? {
            return Err(NativeError::SecureDesktop);
        }
        if cancellation.is_cancelled() {
            return Err(NativeError::Cancelled);
        }
        if !decide_missing_worker_request(MissingWorkerRequestConditions {
            attach_or_recovery: true,
            unique_progman: scan.unique_progman,
            unique_defview: scan.unique_defview,
            recognized_layout: scan.recognized_layout,
            worker_count: scan.worker_count,
            unambiguous_siblings: scan.missing_slot_is_unambiguous,
            target_thread_is_distinct,
            default_desktop: true,
            cancelled: cancellation.is_cancelled(),
        }) {
            return if cancellation.is_cancelled() {
                Err(NativeError::Cancelled)
            } else {
                Err(NativeError::UnsupportedHierarchy)
            };
        }
        let requested_hierarchy = scan.hierarchy;
        let mut message_result = 0_usize;
        // This private shell message is used only for a verified missing raised slot. The target
        // thread differs from this thread because Win32 ignores same-thread message timeouts.
        // It is never sent by read-only hierarchy checks or the diagnostic probe.
        unsafe { SetLastError(0) };
        let sent = unsafe {
            SendMessageTimeoutW(
                scan.hierarchy.parent,
                WM_SPAWN_WORKERW,
                0,
                0,
                SMTO_ABORTIFHUNG,
                WORKERW_REQUEST_TIMEOUT_MS,
                &mut message_result,
            )
        };
        let request_error = (sent == 0).then(|| unsafe { GetLastError() });
        // A single fresh enumeration is mandatory after the bounded request, even if it timed out.
        scan = scan_hierarchy(owned_windows)?;
        if let Some(code) = request_error {
            return Err(NativeError::Win32 {
                operation: "SendMessageTimeoutW(WM_SPAWN_WORKERW)",
                code: if code == 0 { ERROR_GEN_FAILURE } else { code },
            });
        }
        // A legacy request moves DefView into a new WorkerW host and creates the wallpaper
        // WorkerW, so only the raised layout keeps the same parent across the request.
        let parent_changed = requested_hierarchy.layout == ShellLayout::Raised
            && scan.hierarchy.parent != requested_hierarchy.parent;
        if parent_changed
            || scan.hierarchy.layout != requested_hierarchy.layout
            || scan.hierarchy.process_id != requested_hierarchy.process_id
            || (requested_hierarchy.layout == ShellLayout::Raised
                && scan.hierarchy.thread_id != requested_hierarchy.thread_id)
            || scan.hierarchy.dpi_context != requested_hierarchy.dpi_context
            || scan.hierarchy.defview != requested_hierarchy.defview
        {
            return Err(NativeError::ShellUnavailable);
        }
        if scan.hierarchy.workerw.is_null() {
            return Err(NativeError::UnsupportedHierarchy);
        }
        if cancellation.is_cancelled() {
            return Err(NativeError::Cancelled);
        }
    }
    let hierarchy = scan.hierarchy;
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, hierarchy.process_id) };
    if process.is_null() {
        return Err(win32_error("OpenProcess(shell SYNCHRONIZE)"));
    }
    let process = ShellProcess {
        handle: process,
        process_id: hierarchy.process_id,
    };
    if !process.is_alive()? {
        return Err(NativeError::ShellProcessExited);
    }
    Ok(ShellTarget { hierarchy, process })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WindowKind {
    Progman,
    WorkerW,
    ShellDefView,
    Other,
}

fn class_of(hwnd: HWND) -> Option<WindowKind> {
    if hwnd.is_null() {
        return None;
    }
    let mut name = [0_u16; 64];
    let length = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) };
    if length <= 0 {
        return None;
    }
    let name = &name[..length as usize];
    if is_class(name, "Progman") {
        Some(WindowKind::Progman)
    } else if is_class(name, "WorkerW") {
        Some(WindowKind::WorkerW)
    } else if is_class(name, "SHELLDLL_DefView") {
        Some(WindowKind::ShellDefView)
    } else {
        Some(WindowKind::Other)
    }
}

fn is_class(actual: &[u16], expected: &str) -> bool {
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected.bytes())
            .all(|(wide, byte)| *wide == u16::from(byte))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SiblingNode {
    DefView,
    Owned(usize),
    WorkerW,
    Foreign,
}

#[derive(Clone, Copy)]
struct ScannedHierarchy {
    hierarchy: ShellHierarchy,
    unique_progman: bool,
    unique_defview: bool,
    /// The raised Progman styles or a recognized legacy WorkerW layout were observed.
    recognized_layout: bool,
    worker_count: usize,
    missing_slot_is_unambiguous: bool,
}

struct ProgmanScan {
    shell_pid: u32,
    candidate: HWND,
    count: usize,
    foreign_owner: bool,
    work: usize,
    deadline: Instant,
    failure: Option<NativeError>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProgmanCallbackDecision {
    Skip,
    CountCandidate,
    DeadlineExceeded,
    CandidateBudgetExceeded,
}

fn decide_progman_callback(
    is_progman: bool,
    before_deadline: bool,
    candidate_work: usize,
) -> ProgmanCallbackDecision {
    if !before_deadline {
        ProgmanCallbackDecision::DeadlineExceeded
    } else if !is_progman {
        ProgmanCallbackDecision::Skip
    } else if candidate_work >= MAX_HIERARCHY_RECORDS {
        ProgmanCallbackDecision::CandidateBudgetExceeded
    } else {
        ProgmanCallbackDecision::CountCandidate
    }
}

unsafe extern "system" fn progman_callback(window: HWND, parameter: LPARAM) -> BOOL {
    if parameter == 0 {
        return 0;
    }
    let scan = unsafe { &mut *(parameter as *mut ProgmanScan) };
    let before_deadline = Instant::now() < scan.deadline;
    let is_progman = before_deadline && class_of(window) == Some(WindowKind::Progman);
    match decide_progman_callback(is_progman, before_deadline, scan.work) {
        ProgmanCallbackDecision::Skip => return 1,
        ProgmanCallbackDecision::DeadlineExceeded
        | ProgmanCallbackDecision::CandidateBudgetExceeded => {
            scan.failure = Some(NativeError::HierarchyBoundExceeded);
            return 0;
        }
        ProgmanCallbackDecision::CountCandidate => {}
    }
    scan.work += 1;
    scan.count += 1;
    let mut process_id = 0;
    if unsafe { GetWindowThreadProcessId(window, &mut process_id) } == 0 {
        scan.failure = Some(NativeError::AmbiguousHierarchy);
        return 0;
    }
    if process_id != scan.shell_pid {
        scan.foreign_owner = true;
    } else {
        scan.candidate = window;
    }
    1
}

fn scan_raised_hierarchy(
    owned_windows: &[Option<&Window>],
) -> Result<ScannedHierarchy, NativeError> {
    let owned_count = validate_owned_windows(owned_windows)?;
    let shell = unsafe { GetShellWindow() };
    if shell.is_null() {
        return Err(NativeError::ShellUnavailable);
    }
    if class_of(shell) != Some(WindowKind::Progman) {
        return Err(NativeError::UnsupportedHierarchy);
    }
    let mut shell_pid = 0;
    if unsafe { GetWindowThreadProcessId(shell, &mut shell_pid) } == 0 || shell_pid == 0 {
        return Err(win32_error("GetWindowThreadProcessId(shell)"));
    }
    let started = Instant::now();
    let deadline = started.checked_add(HIERARCHY_DEADLINE).unwrap_or(started);
    let mut top = ProgmanScan {
        shell_pid,
        candidate: null_mut(),
        count: 0,
        foreign_owner: false,
        work: 0,
        deadline,
        failure: None,
    };
    let enumerated = unsafe {
        EnumWindows(
            Some(progman_callback),
            (&mut top as *mut ProgmanScan) as LPARAM,
        )
    };
    if let Some(error) = top.failure {
        return Err(error);
    }
    if enumerated == 0 || Instant::now() >= deadline {
        return Err(NativeError::HierarchyBoundExceeded);
    }
    if top.count != 1 || top.foreign_owner || top.candidate.is_null() {
        return Err(if top.count == 0 {
            NativeError::UnsupportedHierarchy
        } else {
            NativeError::AmbiguousHierarchy
        });
    }
    let parent = top.candidate;
    if parent != shell {
        return Err(NativeError::AmbiguousHierarchy);
    }
    if unsafe { IsWindow(parent) } == 0
        || !unsafe { GetParent(parent) }.is_null()
        || class_of(parent) != Some(WindowKind::Progman)
    {
        return Err(NativeError::UnsupportedHierarchy);
    }
    let mut parent_process = 0;
    let parent_thread = unsafe { GetWindowThreadProcessId(parent, &mut parent_process) };
    if parent_thread == 0 || parent_process != shell_pid {
        return Err(NativeError::AmbiguousHierarchy);
    }
    let parent_style = unsafe { GetWindowLongPtrW(parent, GWL_STYLE) } as u32;
    let parent_ex_style = unsafe { GetWindowLongPtrW(parent, GWL_EXSTYLE) } as u32;
    let raised_styles = parent_ex_style & RAISED_PROGMAN_EX_STYLE == RAISED_PROGMAN_EX_STYLE;
    if parent_style & WS_CHILD != 0 || !raised_styles {
        return Err(NativeError::UnsupportedHierarchy);
    }
    let dpi_context = unsafe { GetWindowDpiAwarenessContext(parent) };
    if dpi_context.is_null() {
        return Err(NativeError::DpiContextUnavailable);
    }
    if unsafe { GetAwarenessFromDpiAwarenessContext(dpi_context) }
        != DPI_AWARENESS_PER_MONITOR_AWARE
    {
        return Err(NativeError::DpiContextMismatch);
    }

    let mut nodes = [SiblingNode::Foreign; MAX_HIERARCHY_RECORDS];
    let mut node_count = 0;
    let mut defview = null_mut();
    let mut defview_count = 0;
    let mut workerw = null_mut();
    let mut worker_count = 0;
    let mut child = unsafe { GetWindow(parent, GW_CHILD) };
    while !child.is_null() {
        if Instant::now() >= deadline || node_count >= MAX_HIERARCHY_RECORDS {
            return Err(NativeError::HierarchyBoundExceeded);
        }
        if unsafe { IsWindow(child) } == 0 || unsafe { GetParent(child) } != parent {
            return Err(NativeError::AmbiguousHierarchy);
        }
        let kind = class_of(child).ok_or(NativeError::AmbiguousHierarchy)?;
        let mut child_process = 0;
        if unsafe { GetWindowThreadProcessId(child, &mut child_process) } == 0 {
            return Err(NativeError::AmbiguousHierarchy);
        }
        let owned_index = owned_windows[..owned_count]
            .iter()
            .position(|window| window.is_some_and(|owned| owned.hwnd == child));
        if let Some(index) = owned_index {
            let owned = owned_windows[index].expect("validated owned-window prefix");
            if kind != WindowKind::Other || unsafe { GetParent(child) } != parent {
                return Err(NativeError::PlacementVerificationFailed);
            }
            nodes[node_count] = SiblingNode::Owned(index);
            if !owned.is_owned() {
                return Err(NativeError::OwnedWindowInvalid);
            }
        } else {
            match kind {
                WindowKind::ShellDefView => {
                    if !raised_mode_styles_valid(parent_ex_style, unsafe {
                        GetWindowLongPtrW(child, GWL_EXSTYLE)
                    } as u32)
                    {
                        return Err(NativeError::UnsupportedHierarchy);
                    }
                    defview_count += 1;
                    defview = child;
                    nodes[node_count] = SiblingNode::DefView;
                }
                WindowKind::WorkerW => {
                    if child_process != shell_pid {
                        return Err(NativeError::AmbiguousHierarchy);
                    }
                    worker_count += 1;
                    workerw = child;
                    nodes[node_count] = SiblingNode::WorkerW;
                }
                _ => nodes[node_count] = SiblingNode::Foreign,
            }
        }
        node_count += 1;
        child = unsafe { GetWindow(child, GW_HWNDNEXT) };
    }
    if defview_count != 1 || worker_count > 1 {
        return Err(NativeError::AmbiguousHierarchy);
    }
    let siblings = &nodes[..node_count];
    let missing_slot_is_unambiguous =
        worker_count == 0 && can_request_missing_worker(siblings, owned_count);
    if worker_count == 1 {
        if !valid_owned_band(siblings, owned_count) {
            return Err(NativeError::AmbiguousHierarchy);
        }
    } else if !missing_slot_is_unambiguous {
        return Err(NativeError::AmbiguousHierarchy);
    }
    let hierarchy = ShellHierarchy {
        parent,
        process_id: shell_pid,
        thread_id: parent_thread,
        dpi_context,
        defview,
        workerw,
        layout: ShellLayout::Raised,
    };
    verify_shell_parent_identity(&hierarchy)?;
    Ok(ScannedHierarchy {
        hierarchy,
        unique_progman: true,
        unique_defview: true,
        recognized_layout: raised_styles,
        worker_count,
        missing_slot_is_unambiguous,
    })
}

/// Scans whichever Explorer desktop layout Progman currently reports.
fn scan_hierarchy(owned_windows: &[Option<&Window>]) -> Result<ScannedHierarchy, NativeError> {
    let shell = unsafe { GetShellWindow() };
    if shell.is_null() {
        return Err(NativeError::ShellUnavailable);
    }
    if class_of(shell) != Some(WindowKind::Progman) {
        return Err(NativeError::UnsupportedHierarchy);
    }
    let shell_ex_style = unsafe { GetWindowLongPtrW(shell, GWL_EXSTYLE) } as u32;
    match layout_for_progman_ex_style(shell_ex_style) {
        ShellLayout::Raised => scan_raised_hierarchy(owned_windows),
        ShellLayout::Legacy => scan_legacy_hierarchy(owned_windows, shell),
    }
}

struct DefViewHostScan {
    shell_pid: u32,
    host: HWND,
    defview: HWND,
    count: usize,
    work: usize,
    deadline: Instant,
    failure: Option<NativeError>,
}

unsafe extern "system" fn defview_host_callback(window: HWND, parameter: LPARAM) -> BOOL {
    if parameter == 0 {
        return 0;
    }
    let scan = unsafe { &mut *(parameter as *mut DefViewHostScan) };
    if Instant::now() >= scan.deadline {
        scan.failure = Some(NativeError::HierarchyBoundExceeded);
        return 0;
    }
    if !matches!(
        class_of(window),
        Some(WindowKind::Progman | WindowKind::WorkerW)
    ) {
        return 1;
    }
    scan.work += 1;
    if scan.work > MAX_HIERARCHY_RECORDS {
        scan.failure = Some(NativeError::HierarchyBoundExceeded);
        return 0;
    }
    let mut process_id = 0;
    if unsafe { GetWindowThreadProcessId(window, &mut process_id) } == 0
        || process_id != scan.shell_pid
    {
        return 1;
    }
    let class = wide_class("SHELLDLL_DefView");
    let defview = unsafe { FindWindowExW(window, null_mut(), class.as_ptr(), null()) };
    if !defview.is_null() {
        scan.count += 1;
        scan.host = window;
        scan.defview = defview;
    }
    1
}

fn wide_class(name: &str) -> [u16; 32] {
    let mut wide = [0_u16; 32];
    for (slot, byte) in wide.iter_mut().zip(name.bytes()) {
        *slot = u16::from(byte);
    }
    wide
}

/// Which window a legacy-layout surface must be parented to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LegacyParent {
    /// The shell-owned top-level WorkerW behind the DefView host draws the wallpaper.
    BackWorker,
    /// DefView moved out of Progman but no back WorkerW exists: Progman draws the wallpaper.
    Progman,
    /// DefView still lives in Progman: Explorer must first be asked for the wallpaper WorkerW.
    MissingWorker,
}

fn choose_legacy_parent(defview_host_is_progman: bool, back_worker_found: bool) -> LegacyParent {
    if back_worker_found {
        LegacyParent::BackWorker
    } else if defview_host_is_progman {
        LegacyParent::MissingWorker
    } else {
        LegacyParent::Progman
    }
}

/// A legacy wallpaper parent may hold only this adapter's surfaces, each exactly once.
fn valid_legacy_children(nodes: &[SiblingNode], owned_count: usize) -> bool {
    let mut seen = [false; MAX_NATIVE_DISPLAYS];
    for node in nodes {
        let SiblingNode::Owned(index) = *node else {
            return false;
        };
        if index >= owned_count || seen[index] {
            return false;
        }
        seen[index] = true;
    }
    seen[..owned_count].iter().all(|seen| *seen)
}

fn scan_legacy_hierarchy(
    owned_windows: &[Option<&Window>],
    shell: HWND,
) -> Result<ScannedHierarchy, NativeError> {
    let owned_count = validate_owned_windows(owned_windows)?;
    let mut shell_pid = 0;
    let shell_thread = unsafe { GetWindowThreadProcessId(shell, &mut shell_pid) };
    if shell_thread == 0 || shell_pid == 0 {
        return Err(win32_error("GetWindowThreadProcessId(shell)"));
    }
    let started = Instant::now();
    let deadline = started.checked_add(HIERARCHY_DEADLINE).unwrap_or(started);
    let mut scan = DefViewHostScan {
        shell_pid,
        host: null_mut(),
        defview: null_mut(),
        count: 0,
        work: 0,
        deadline,
        failure: None,
    };
    let enumerated = unsafe {
        EnumWindows(
            Some(defview_host_callback),
            (&mut scan as *mut DefViewHostScan) as LPARAM,
        )
    };
    if let Some(error) = scan.failure {
        return Err(error);
    }
    if enumerated == 0 || Instant::now() >= deadline {
        return Err(NativeError::HierarchyBoundExceeded);
    }
    match scan.count {
        0 => return Err(NativeError::UnsupportedHierarchy),
        1 => {}
        _ => return Err(NativeError::AmbiguousHierarchy),
    }
    // The wallpaper WorkerW is the next shell-owned top-level WorkerW behind the DefView host.
    let mut back_worker = null_mut();
    let mut next = unsafe { GetWindow(scan.host, GW_HWNDNEXT) };
    let mut steps = 0;
    while !next.is_null() {
        steps += 1;
        if steps > MAX_HIERARCHY_RECORDS || Instant::now() >= deadline {
            return Err(NativeError::HierarchyBoundExceeded);
        }
        if class_of(next) == Some(WindowKind::WorkerW) && unsafe { GetParent(next) }.is_null() {
            let mut process_id = 0;
            if unsafe { GetWindowThreadProcessId(next, &mut process_id) } != 0
                && process_id == shell_pid
            {
                back_worker = next;
                break;
            }
        }
        next = unsafe { GetWindow(next, GW_HWNDNEXT) };
    }
    let choice = choose_legacy_parent(scan.host == shell, !back_worker.is_null());
    let parent = match choice {
        LegacyParent::BackWorker => back_worker,
        LegacyParent::Progman | LegacyParent::MissingWorker => shell,
    };
    let mut parent_process = 0;
    let parent_thread = unsafe { GetWindowThreadProcessId(parent, &mut parent_process) };
    if parent_thread == 0 || parent_process != shell_pid {
        return Err(NativeError::AmbiguousHierarchy);
    }
    let dpi_context = unsafe { GetWindowDpiAwarenessContext(parent) };
    if dpi_context.is_null() {
        return Err(NativeError::DpiContextUnavailable);
    }
    if unsafe { GetAwarenessFromDpiAwarenessContext(dpi_context) }
        != DPI_AWARENESS_PER_MONITOR_AWARE
    {
        return Err(NativeError::DpiContextMismatch);
    }
    let missing = choice == LegacyParent::MissingWorker;
    let mut nodes = [SiblingNode::Foreign; MAX_HIERARCHY_RECORDS];
    let mut node_count = 0;
    if !missing {
        let mut child = unsafe { GetWindow(parent, GW_CHILD) };
        while !child.is_null() {
            if Instant::now() >= deadline || node_count >= MAX_HIERARCHY_RECORDS {
                return Err(NativeError::HierarchyBoundExceeded);
            }
            nodes[node_count] = owned_windows[..owned_count]
                .iter()
                .position(|window| window.is_some_and(|owned| owned.hwnd == child))
                .map_or(SiblingNode::Foreign, SiblingNode::Owned);
            node_count += 1;
            child = unsafe { GetWindow(child, GW_HWNDNEXT) };
        }
        if !valid_legacy_children(&nodes[..node_count], owned_count) {
            return Err(NativeError::AmbiguousHierarchy);
        }
    }
    let hierarchy = ShellHierarchy {
        parent,
        process_id: shell_pid,
        thread_id: parent_thread,
        dpi_context,
        defview: scan.defview,
        workerw: if missing { null_mut() } else { parent },
        layout: ShellLayout::Legacy,
    };
    if !missing {
        verify_shell_parent_identity(&hierarchy)?;
    }
    Ok(ScannedHierarchy {
        hierarchy,
        unique_progman: true,
        unique_defview: true,
        recognized_layout: true,
        worker_count: usize::from(!missing),
        missing_slot_is_unambiguous: missing && owned_count == 0,
    })
}

/// How a present should treat its surface after a cheap placement check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PresentPlacement {
    Verified,
    Drifted,
    Lost,
}

/// A reveal must never activate the surface. Another application taking the foreground while
/// the surface is revealed (an app launch, Task View, a desktop switch) is not a failure.
fn reveal_kept_foreground(surface: HWND, foreground_after: HWND) -> bool {
    foreground_after != surface
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(window: HWND, attribute: u32, value: *mut c_void, size: u32) -> i32;
}

const DWMWA_CLOAKED: u32 = 14;

fn is_cloaked(window: HWND) -> bool {
    let mut cloaked = 0_u32;
    // SAFETY: the out pointer references a live u32 of the declared size; the call only reads
    // compositor state for the given HWND.
    let result = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    result >= 0 && cloaked != 0
}

/// Read-only facts about attached surfaces, gathered without enumerating top-level windows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PlacementFacts {
    pub shell: HWND,
    pub shell_process_id: u32,
    pub shell_cloaked: bool,
    pub parent_alive: bool,
    pub parent_process_id: u32,
    pub parent_thread_id: u32,
    pub defview: HWND,
    pub defview_count: usize,
    pub workerw: HWND,
    pub worker_count: usize,
    pub owned_alive: bool,
    pub owned_parented: bool,
    pub owned_shown: bool,
    pub band_intact: bool,
}

/// What the steady-state hierarchy watch must do about attached surfaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PlacementVerdict {
    /// Same shell, same slot, surfaces shown and correctly ordered.
    Intact,
    /// Same Progman and parent, but Explorer recreated or re-ordered its windows: fix the
    /// z-order (and shown state) in place and adopt the refreshed hierarchy. Never hide.
    Repair(ShellHierarchy),
    /// The shell is cloaked or mid-transition (no unique DefView): keep presenting the last
    /// frame and look again on the next tick.
    Hold,
    /// The parent or an owned surface is gone, or Explorer was replaced: rebuild.
    Lost,
}

pub(super) fn classify_placement(
    previous: &ShellHierarchy,
    facts: &PlacementFacts,
) -> PlacementVerdict {
    let shell_replaced = facts.shell.is_null()
        || facts.shell_process_id != previous.process_id
        || (previous.layout == ShellLayout::Raised && facts.shell != previous.parent);
    if !facts.owned_alive
        || !facts.owned_parented
        || !facts.parent_alive
        || facts.parent_process_id != previous.process_id
        || facts.parent_thread_id != previous.thread_id
        || shell_replaced
    {
        return PlacementVerdict::Lost;
    }
    if facts.shell_cloaked || facts.defview_count != 1 {
        return PlacementVerdict::Hold;
    }
    let current = ShellHierarchy {
        defview: facts.defview,
        workerw: if facts.worker_count == 1 {
            facts.workerw
        } else {
            null_mut()
        },
        ..*previous
    };
    if facts.band_intact && facts.owned_shown && current == *previous {
        PlacementVerdict::Intact
    } else {
        PlacementVerdict::Repair(current)
    }
}

/// Positions of owned surfaces within the parent's children must form one contiguous run that
/// starts at `first_slot` (directly after DefView in the raised layout, the top in legacy).
fn owned_run_starts_at(nodes: &[SiblingNode], owned_count: usize, first_slot: usize) -> bool {
    let mut seen = [false; MAX_NATIVE_DISPLAYS];
    for (index, node) in nodes.iter().enumerate() {
        let in_run = index >= first_slot && index < first_slot + owned_count;
        match *node {
            SiblingNode::Owned(owned) if in_run && owned < owned_count && !seen[owned] => {
                seen[owned] = true;
            }
            SiblingNode::Owned(_) => return false,
            _ if in_run => return false,
            _ => {}
        }
    }
    seen[..owned_count].iter().all(|seen| *seen)
}

/// Gathers [`PlacementFacts`] for the attached surfaces. Read-only and bounded.
pub(super) fn inspect_placement(
    target: &ShellHierarchy,
    owned_windows: &[Option<&Window>],
) -> PlacementFacts {
    let shell = unsafe { GetShellWindow() };
    let mut shell_process_id = 0;
    if !shell.is_null() {
        unsafe { GetWindowThreadProcessId(shell, &mut shell_process_id) };
    }
    let parent_alive =
        unsafe { IsWindow(target.parent) } != 0 && unsafe { GetParent(target.parent) }.is_null();
    let mut parent_process_id = 0;
    let parent_thread_id = if parent_alive {
        unsafe { GetWindowThreadProcessId(target.parent, &mut parent_process_id) }
    } else {
        0
    };
    let owned_count = validate_owned_windows(owned_windows);
    let owned = owned_count.map_or(&owned_windows[..0], |count| &owned_windows[..count]);
    let owned_alive = owned_count.is_ok() && owned.iter().flatten().all(|window| window.is_owned());
    let owned_parented = owned_alive
        && owned
            .iter()
            .flatten()
            .all(|window| unsafe { GetParent(window.hwnd) } == target.parent);
    let owned_shown = owned_alive
        && owned.iter().flatten().all(|window| {
            (unsafe { GetWindowLongPtrW(window.hwnd, GWL_STYLE) } as u32) & WS_VISIBLE != 0
        });
    let mut facts = PlacementFacts {
        shell,
        shell_process_id,
        shell_cloaked: !shell.is_null() && is_cloaked(shell),
        parent_alive,
        parent_process_id,
        parent_thread_id,
        defview: null_mut(),
        defview_count: 0,
        workerw: null_mut(),
        worker_count: 0,
        owned_alive,
        owned_parented,
        owned_shown,
        band_intact: false,
    };
    if !parent_alive || !owned_parented {
        return facts;
    }
    let mut nodes = [SiblingNode::Foreign; MAX_HIERARCHY_RECORDS];
    let mut node_count = 0;
    let mut defview_index = None;
    let mut child = unsafe { GetWindow(target.parent, GW_CHILD) };
    while !child.is_null() && node_count < MAX_HIERARCHY_RECORDS {
        let owned_index = owned
            .iter()
            .position(|window| window.is_some_and(|window| window.hwnd == child));
        nodes[node_count] = if let Some(index) = owned_index {
            SiblingNode::Owned(index)
        } else {
            match class_of(child) {
                Some(WindowKind::ShellDefView) => {
                    facts.defview_count += 1;
                    facts.defview = child;
                    defview_index = Some(node_count);
                    SiblingNode::DefView
                }
                Some(WindowKind::WorkerW) => {
                    facts.worker_count += 1;
                    facts.workerw = child;
                    SiblingNode::WorkerW
                }
                _ => SiblingNode::Foreign,
            }
        };
        node_count += 1;
        child = unsafe { GetWindow(child, GW_HWNDNEXT) };
    }
    let owned_count = owned.len();
    let first_slot = match target.layout {
        ShellLayout::Raised => defview_index.map(|index| index + 1),
        ShellLayout::Legacy => {
            // DefView lives in its own top-level host; keep the attached identity while it lives.
            let defview_alive = unsafe { IsWindow(target.defview) } != 0
                && class_of(target.defview) == Some(WindowKind::ShellDefView);
            facts.defview_count = usize::from(defview_alive);
            facts.defview = target.defview;
            facts.worker_count = 1;
            facts.workerw = target.workerw;
            Some(0)
        }
    };
    facts.band_intact = node_count < MAX_HIERARCHY_RECORDS
        && first_slot
            .is_some_and(|slot| owned_run_starts_at(&nodes[..node_count], owned_count, slot));
    facts
}

/// Restores the attached slot in place: each owned surface is shown (without activation) and
/// z-ordered directly after DefView (raised) or at the top of the wallpaper WorkerW (legacy).
/// Never hides, moves or resizes anything, and touches only this adapter's windows.
pub(super) fn repair_placement(
    target: &ShellHierarchy,
    owned_windows: &[Option<&Window>],
) -> Result<(), NativeError> {
    restore_owned_slot(target, owned_windows, true)
}

fn restore_owned_slot(
    target: &ShellHierarchy,
    owned_windows: &[Option<&Window>],
    show_hidden: bool,
) -> Result<(), NativeError> {
    let count = validate_owned_windows(owned_windows)?;
    let mut insert_after = match target.layout {
        ShellLayout::Raised => target.defview,
        ShellLayout::Legacy => null_mut(),
    };
    for window in owned_windows[..count].iter().flatten() {
        if !window.is_owned() || unsafe { GetParent(window.hwnd) } != target.parent {
            return Err(NativeError::OwnedWindowInvalid);
        }
        let style = unsafe { GetWindowLongPtrW(window.hwnd, GWL_STYLE) } as u32;
        let show = if show_hidden && style & WS_VISIBLE == 0 {
            SWP_SHOWWINDOW
        } else {
            0
        };
        // SAFETY: only this adapter's verified child is repositioned in z-order; position and
        // size are preserved and activation is suppressed.
        if unsafe {
            SetWindowPos(
                window.hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | show,
            )
        } == 0
        {
            return Err(win32_error("SetWindowPos(repair wallpaper slot)"));
        }
        insert_after = window.hwnd;
    }
    Ok(())
}

/// Whether a read-only scan finds a shell layout that an attach could use right now.
pub(super) fn shell_looks_attachable(owned_windows: &[Option<&Window>]) -> bool {
    scan_hierarchy(owned_windows).is_ok()
}

fn validate_owned_windows(owned_windows: &[Option<&Window>]) -> Result<usize, NativeError> {
    if owned_windows.len() > MAX_NATIVE_DISPLAYS {
        return Err(NativeError::PlacementVerificationFailed);
    }
    let mut count = 0;
    let mut saw_empty = false;
    for slot in owned_windows {
        let Some(window) = slot else {
            saw_empty = true;
            continue;
        };
        if saw_empty || !window.is_owned() {
            return Err(NativeError::OwnedWindowInvalid);
        }
        if owned_windows[..count]
            .iter()
            .flatten()
            .any(|previous| previous.hwnd == window.hwnd || previous.identity == window.identity)
        {
            return Err(NativeError::PlacementVerificationFailed);
        }
        count += 1;
    }
    Ok(count)
}

fn valid_owned_band(nodes: &[SiblingNode], owned_count: usize) -> bool {
    let Some(defview_index) = unique_node_index(nodes, SiblingNode::DefView) else {
        return false;
    };
    let Some(worker_index) = unique_node_index(nodes, SiblingNode::WorkerW) else {
        return false;
    };
    if worker_index <= defview_index {
        return false;
    }
    let mut seen = [false; MAX_NATIVE_DISPLAYS];
    for (index, node) in nodes.iter().enumerate() {
        if let SiblingNode::Owned(owned_index) = *node {
            if index <= defview_index
                || index >= worker_index
                || owned_index >= owned_count
                || seen[owned_index]
            {
                return false;
            }
            seen[owned_index] = true;
        } else if index > defview_index && index < worker_index {
            return false;
        }
    }
    seen[..owned_count].iter().all(|seen| *seen)
}

fn can_request_missing_worker(nodes: &[SiblingNode], owned_count: usize) -> bool {
    let Some(defview_index) = unique_node_index(nodes, SiblingNode::DefView) else {
        return false;
    };
    if nodes.contains(&SiblingNode::WorkerW) {
        return false;
    }
    let mut seen = [false; MAX_NATIVE_DISPLAYS];
    for (index, node) in nodes.iter().enumerate() {
        if index <= defview_index {
            if matches!(node, SiblingNode::Owned(_)) {
                return false;
            }
            continue;
        }
        let SiblingNode::Owned(owned_index) = *node else {
            return false;
        };
        if owned_index >= owned_count || seen[owned_index] {
            return false;
        }
        seen[owned_index] = true;
    }
    seen[..owned_count].iter().all(|seen| *seen)
}

fn unique_node_index(nodes: &[SiblingNode], expected: SiblingNode) -> Option<usize> {
    let mut found = None;
    for (index, node) in nodes.iter().enumerate() {
        if *node == expected {
            if found.is_some() {
                return None;
            }
            found = Some(index);
        }
    }
    found
}

#[derive(Clone, Copy)]
struct MissingWorkerRequestConditions {
    attach_or_recovery: bool,
    unique_progman: bool,
    unique_defview: bool,
    recognized_layout: bool,
    worker_count: usize,
    unambiguous_siblings: bool,
    target_thread_is_distinct: bool,
    default_desktop: bool,
    cancelled: bool,
}

fn decide_missing_worker_request(conditions: MissingWorkerRequestConditions) -> bool {
    conditions.attach_or_recovery
        && conditions.unique_progman
        && conditions.unique_defview
        && conditions.recognized_layout
        && conditions.worker_count == 0
        && conditions.unambiguous_siblings
        && conditions.target_thread_is_distinct
        && conditions.default_desktop
        && !conditions.cancelled
}

fn verify_shell_parent_identity(target: &ShellHierarchy) -> Result<(), NativeError> {
    let expected_class = match target.layout {
        ShellLayout::Raised => class_of(target.parent) == Some(WindowKind::Progman),
        ShellLayout::Legacy => matches!(
            class_of(target.parent),
            Some(WindowKind::Progman | WindowKind::WorkerW)
        ),
    };
    if target.parent.is_null()
        || unsafe { IsWindow(target.parent) } == 0
        || !unsafe { GetParent(target.parent) }.is_null()
        || !expected_class
    {
        return Err(NativeError::PlacementVerificationFailed);
    }
    let mut process_id = 0;
    let thread_id = unsafe { GetWindowThreadProcessId(target.parent, &mut process_id) };
    if thread_id != target.thread_id || process_id != target.process_id {
        return Err(NativeError::PlacementVerificationFailed);
    }
    let style = unsafe { GetWindowLongPtrW(target.parent, GWL_STYLE) } as u32;
    let extended = unsafe { GetWindowLongPtrW(target.parent, GWL_EXSTYLE) } as u32;
    let raised = extended & RAISED_PROGMAN_EX_STYLE == RAISED_PROGMAN_EX_STYLE;
    if style & WS_CHILD != 0 || (target.layout == ShellLayout::Raised && !raised) {
        return Err(NativeError::PlacementVerificationFailed);
    }
    verify_defview_identity(target)?;
    let context = unsafe { GetWindowDpiAwarenessContext(target.parent) };
    if context.is_null() {
        return Err(NativeError::DpiContextUnavailable);
    }
    if unsafe { AreDpiAwarenessContextsEqual(context, target.dpi_context) } == 0 {
        return Err(NativeError::DpiContextMismatch);
    }
    Ok(())
}

fn raised_mode_styles_valid(progman_ex_style: u32, defview_ex_style: u32) -> bool {
    progman_ex_style & RAISED_PROGMAN_EX_STYLE == RAISED_PROGMAN_EX_STYLE
        && defview_ex_style & RAISED_DEFVIEW_EX_STYLE == RAISED_DEFVIEW_EX_STYLE
}

fn verify_defview_identity(target: &ShellHierarchy) -> Result<(), NativeError> {
    let defview = target.defview;
    let defview_parent = unsafe { GetParent(defview) };
    // Raised: DefView is a sibling inside Progman. Legacy: it lives in its own top-level host.
    let parent_matches = match target.layout {
        ShellLayout::Raised => defview_parent == target.parent,
        ShellLayout::Legacy => !defview_parent.is_null() && defview_parent != target.parent,
    };
    if defview.is_null()
        || unsafe { IsWindow(defview) } == 0
        || !parent_matches
        || class_of(defview) != Some(WindowKind::ShellDefView)
    {
        return Err(NativeError::PlacementVerificationFailed);
    }
    let mut process_id = 0;
    if unsafe { GetWindowThreadProcessId(defview, &mut process_id) } == 0
        || process_id != target.process_id
    {
        return Err(NativeError::PlacementVerificationFailed);
    }
    let extended = unsafe { GetWindowLongPtrW(defview, GWL_EXSTYLE) } as u32;
    if target.layout == ShellLayout::Raised
        && extended & RAISED_DEFVIEW_EX_STYLE != RAISED_DEFVIEW_EX_STYLE
    {
        return Err(NativeError::PlacementVerificationFailed);
    }
    Ok(())
}

fn verify_shell_hierarchy(
    target: &ShellHierarchy,
    owned_windows: &[Option<&Window>],
) -> Result<(), NativeError> {
    let current = scan_hierarchy(owned_windows)?;
    if current.hierarchy != *target || current.worker_count != 1 {
        return Err(NativeError::PlacementVerificationFailed);
    }
    Ok(())
}

fn verify_owned_child(window: &Window, target: &ShellHierarchy) -> Result<(), NativeError> {
    if !window.is_owned()
        || unsafe { GetParent(window.hwnd) } != target.parent
        || unsafe { IsWindowEnabled(window.hwnd) } != 0
    {
        return Err(NativeError::PlacementVerificationFailed);
    }
    let style = unsafe { GetWindowLongPtrW(window.hwnd, GWL_STYLE) } as u32;
    let extended = unsafe { GetWindowLongPtrW(window.hwnd, GWL_EXSTYLE) } as u32;
    if style & OWNED_CHILD_STYLE != OWNED_CHILD_STYLE
        || style & WS_POPUP != 0
        || extended & OWNED_CHILD_EX_STYLE != OWNED_CHILD_EX_STYLE
        || extended & WS_EX_TOPMOST != 0
    {
        return Err(NativeError::PlacementVerificationFailed);
    }
    let window_context = unsafe { GetWindowDpiAwarenessContext(window.hwnd) };
    let parent_context = unsafe { GetWindowDpiAwarenessContext(target.parent) };
    if window_context.is_null() || parent_context.is_null() {
        return Err(NativeError::DpiContextUnavailable);
    }
    if unsafe { AreDpiAwarenessContextsEqual(window_context, target.dpi_context) } == 0
        || unsafe { AreDpiAwarenessContextsEqual(parent_context, target.dpi_context) } == 0
    {
        return Err(NativeError::DpiContextMismatch);
    }
    let Some((expected_x, expected_y, expected_width, expected_height)) =
        window.expected_client_rect
    else {
        return Err(NativeError::PlacementVerificationFailed);
    };
    let geometry_matches = with_thread_dpi_context(target.dpi_context, || {
        let mut client_rect = RECT::default();
        let mut client_origin = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        if unsafe { GetClientRect(window.hwnd, &mut client_rect) } == 0
            || unsafe { ClientToScreen(window.hwnd, &mut client_origin) } == 0
            || unsafe { ScreenToClient(target.parent, &mut client_origin) } == 0
        {
            return Err(win32_error("GetClientRect/ClientToScreen/ScreenToClient"));
        }
        Ok(client_origin.x == expected_x
            && client_origin.y == expected_y
            && client_rect.left == 0
            && client_rect.top == 0
            && client_rect.right == expected_width
            && client_rect.bottom == expected_height)
    })?;
    if !geometry_matches {
        return Err(NativeError::PlacementVerificationFailed);
    }
    Ok(())
}

pub(super) fn current_session_active() -> Result<bool, NativeError> {
    const OPERATION: &str = "WTSQuerySessionInformationW(WTSConnectState)";
    let mut buffer = null_mut();
    let mut bytes = 0;
    // SAFETY: null is WTS_CURRENT_SERVER_HANDLE (the local server). Both outputs are writable.
    let queried = unsafe {
        WTSQuerySessionInformationW(
            null_mut(),
            WTS_CURRENT_SESSION,
            WTSConnectState,
            &mut buffer,
            &mut bytes,
        )
    };
    if queried == 0 {
        return Err(win32_error(OPERATION));
    }
    if buffer.is_null() {
        return Err(NativeError::Win32 {
            operation: OPERATION,
            code: ERROR_INVALID_DATA,
        });
    }
    let result = if bytes as usize == size_of::<WTS_CONNECTSTATE_CLASS>() {
        // SAFETY: the successful query returned a live buffer of the documented state size.
        let state = unsafe { buffer.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned() };
        Ok(state == WTSActive)
    } else {
        Err(NativeError::Win32 {
            operation: OPERATION,
            code: ERROR_INVALID_DATA,
        })
    };
    // SAFETY: this is the non-null buffer returned by the successful query above.
    unsafe { WTSFreeMemory(buffer.cast()) };
    result
}

pub(super) fn default_input_desktop() -> Result<bool, NativeError> {
    // SAFETY: opens the current input desktop for read-only name inspection; no desktop is switched.
    let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if desktop.is_null() {
        return Err(win32_error("OpenInputDesktop"));
    }
    let mut name = [0_u16; DESKTOP_NAME_CAPACITY];
    let mut needed = 0;
    // SAFETY: name is writable and its size is supplied in bytes, as required by the API.
    let queried = unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast::<c_void>(),
            (name.len() * size_of::<u16>()) as u32,
            &mut needed,
        )
    };
    // SAFETY: desktop is the handle opened immediately above.
    unsafe { CloseDesktop(desktop) };
    if queried == 0 {
        return Err(win32_error("GetUserObjectInformationW(UOI_NAME)"));
    }
    let end = name
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(name.len());
    let expected = *b"Default";
    Ok(end == expected.len()
        && name[..end]
            .iter()
            .zip(expected)
            .all(|(wide, byte)| *wide == u16::from(byte)))
}

pub(super) fn register_session_notifications(hwnd: HWND) -> Result<(), NativeError> {
    SESSION_NOTIFICATIONS.with(|registry| {
        let mut state = registry.get();
        state.register();
        registry.set(state);
    });
    // SAFETY: hwnd is an owned hidden controller window with a message queue.
    if unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } == 0 {
        let error = win32_error("WTSRegisterSessionNotification");
        SESSION_NOTIFICATIONS.with(|registry| {
            let mut state = registry.get();
            state.unregister();
            registry.set(state);
        });
        return Err(error);
    }
    Ok(())
}

pub(super) fn unregister_session_notifications(hwnd: HWND) {
    // SAFETY: unregisters the notification registration owned by this adapter.
    unsafe { WTSUnRegisterSessionNotification(hwnd) };
    SESSION_NOTIFICATIONS.with(|registry| {
        let mut state = registry.get();
        state.unregister();
        registry.set(state);
    });
}

pub(super) fn register_taskbar_created() -> Result<u32, NativeError> {
    let name = [
        84, 97, 115, 107, 98, 97, 114, 67, 114, 101, 97, 116, 101, 100, 0,
    ];
    // SAFETY: name is NUL-terminated and RegisterWindowMessageW is a read-only registration query.
    let message = unsafe { RegisterWindowMessageW(name.as_ptr()) };
    if message == 0 {
        Err(win32_error("RegisterWindowMessageW(TaskbarCreated)"))
    } else {
        Ok(message)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct SessionNotificationRegistry {
    controllers: usize,
    notifications: SessionNotifications,
}

impl SessionNotificationRegistry {
    fn register(&mut self) {
        self.controllers += 1;
    }

    fn unregister(&mut self) {
        debug_assert!(self.controllers > 0);
        self.controllers -= 1;
        if self.controllers == 0 {
            self.notifications = SessionNotifications::default();
        }
    }

    fn observe(&mut self, reason: WPARAM, observed_at: Instant) {
        if self.controllers != 0 {
            self.notifications.observe(reason, observed_at);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct SessionNotifications {
    revision: u64,
    blocked_revision: u64,
    lock_revision: u64,
    lock_blocks_resume: bool,
    lock_observation: Option<(crate::SessionLockState, Instant)>,
}

impl SessionNotifications {
    fn observe(&mut self, reason: WPARAM, observed_at: Instant) {
        let blocking = match reason {
            WTS_CONSOLE_DISCONNECT
            | WTS_SESSION_REMOTE_DISCONNECT
            | WTS_SESSION_LOGOFF
            | WTS_SESSION_LOCK => true,
            WTS_CONSOLE_CONNECT
            | WTS_SESSION_REMOTE_CONNECT
            | WTS_SESSION_UNLOCK
            | WTS_SESSION_DESKTOP_READY => false,
            _ => return,
        };
        self.revision = self.revision.wrapping_add(1);
        if blocking {
            self.blocked_revision = self.revision;
        }
        match reason {
            WTS_SESSION_LOCK | WTS_SESSION_UNLOCK => {
                self.lock_revision = self.revision;
                let state = if reason == WTS_SESSION_LOCK {
                    crate::SessionLockState::Locked
                } else {
                    crate::SessionLockState::Unlocked
                };
                self.lock_blocks_resume = reason == WTS_SESSION_LOCK;
                self.lock_observation = Some((state, observed_at));
            }
            WTS_CONSOLE_DISCONNECT | WTS_SESSION_REMOTE_DISCONNECT | WTS_SESSION_LOGOFF => {
                self.lock_revision = self.revision;
                self.lock_observation = None;
            }
            _ => {}
        }
    }

    pub(super) fn blocked_since(self, previous: Self) -> bool {
        self.blocked_revision != previous.blocked_revision
    }

    pub(super) fn lock_changed_since(self, previous: Self) -> bool {
        self.lock_revision != previous.lock_revision
    }

    pub(super) fn lock_blocks_resume(self) -> bool {
        self.lock_blocks_resume
    }

    pub(super) fn lock_feed(self, started_at: Instant) -> Option<crate::FeedEvent> {
        let (state, observed_at) = self.lock_observation?;
        let age = observed_at.checked_duration_since(started_at)?;
        Some(crate::FeedEvent::SessionLock {
            state,
            observed_at_ms: age.as_millis().min(u128::from(u64::MAX)) as u64,
        })
    }
}

pub(super) fn session_notifications() -> SessionNotifications {
    SESSION_NOTIFICATIONS.with(|registry| registry.get().notifications)
}

#[cfg(test)]
pub(super) fn send_test_session_lock(controller: &Window, locked: bool) {
    // SAFETY: the controller is owned by the test host on the same thread.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            controller.hwnd(),
            WM_WTSSESSION_CHANGE,
            if locked {
                WTS_SESSION_LOCK
            } else {
                WTS_SESSION_UNLOCK
            },
            0,
        )
    };
}

#[cfg(test)]
pub(super) fn send_test_session_reconnect(controller: &Window) {
    // SAFETY: the controller is owned by the test host on the same thread.
    unsafe {
        for reason in [WTS_SESSION_REMOTE_DISCONNECT, WTS_SESSION_REMOTE_CONNECT] {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                controller.hwnd(),
                WM_WTSSESSION_CHANGE,
                reason,
                0,
            );
        }
    }
}

#[cfg(test)]
pub(super) fn test_window_exists(raw_handle: isize) -> bool {
    // SAFETY: IsWindow only checks whether the handle is still a live HWND.
    unsafe { IsWindow(raw_handle as HWND) != 0 }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct NativeSignals {
    pub display_changed: bool,
    pub explorer_restarted: bool,
    pub owned_window_destroyed: bool,
}

fn set_window_long_failed(api_return: isize, error: u32) -> bool {
    api_return == 0 && error != 0
}

fn set_window_long(
    hwnd: HWND,
    index: i32,
    value: isize,
    operation: &'static str,
) -> Result<(), NativeError> {
    // One pre-call IsWindow query captures liveness; further identity/style inspection is
    // failure-only and does not add allocations or logging.
    let is_window_before = index == GWL_STYLE && unsafe { IsWindow(hwnd) } != 0;
    unsafe { SetLastError(0) };
    let api_return = unsafe { SetWindowLongPtrW(hwnd, index, value) };
    let error = unsafe { GetLastError() };
    if !set_window_long_failed(api_return, error) {
        Ok(())
    } else if index != GWL_STYLE {
        Err(NativeError::Win32 {
            operation,
            code: error,
        })
    } else {
        let is_window_after = unsafe { IsWindow(hwnd) } != 0;
        let mut owner_pid = 0;
        let owner_tid = unsafe { GetWindowThreadProcessId(hwnd, &mut owner_pid) };
        let current_pid = unsafe { GetCurrentProcessId() };
        let current_tid = unsafe { GetCurrentThreadId() };
        unsafe { SetLastError(0) };
        let observed_style = unsafe { GetWindowLongPtrW(hwnd, index) };
        let observed_style_error = unsafe { GetLastError() };
        let observed_style_readable = observed_style != 0 || observed_style_error == 0;
        Err(NativeError::StyleMutationFailed {
            operation,
            code: error,
            hwnd: hwnd as usize,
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
        })
    }
}

fn win32_error(operation: &'static str) -> NativeError {
    NativeError::Win32 {
        operation,
        // SAFETY: reads the calling thread's last Win32 error immediately after a failed API.
        code: unsafe { GetLastError() },
    }
}

const WM_PAINT: u32 = 0x000F;

/// Repaints the invalid region of a software surface window from its retained pixels. Returns
/// `false` for every other window, which then takes the default path.
fn software_paint(hwnd: HWND) -> bool {
    let source = SOFTWARE_SURFACES.with(|surfaces| {
        surfaces
            .borrow()
            .iter()
            .find(|(window, _)| *window == hwnd)
            .map(|&(_, memory)| memory)
    });
    let Some(memory) = source else {
        return false;
    };
    // SAFETY: zero is a valid PAINTSTRUCT; BeginPaint fills it for this live window on its own
    // thread, and the memory DC stays selected with its DIB until the surface unregisters.
    let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let target = unsafe { BeginPaint(hwnd, &mut paint) };
    if !target.is_null() {
        let area = paint.rcPaint;
        // SAFETY: both DCs are live; BitBlt clips to the window and the DIB extents.
        unsafe {
            BitBlt(
                target,
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                memory,
                area.left,
                area.top,
                SRCCOPY,
            );
        }
    }
    // SAFETY: pairs the BeginPaint above.
    unsafe { EndPaint(hwnd, &paint) };
    true
}

/// APP-001 software presentation target: a top-down 32-bit DIB section the size of one surface
/// window, selected into a memory DC. Frames are drawn into its pixels on the CPU and copied to
/// the window with `BitBlt`, only over damaged rectangles; no GPU device or swapchain exists.
pub(super) struct SoftwareSurface {
    hwnd: HWND,
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u32,
    width: u32,
    height: u32,
}

impl SoftwareSurface {
    /// Creates the DIB for `window` and registers it for `WM_PAINT` repaints.
    pub fn new(window: &Window, width: u32, height: u32) -> Result<Self, NativeError> {
        let signed_width = i32::try_from(width).map_err(|_| NativeError::InvalidDisplayBounds)?;
        let signed_height = i32::try_from(height).map_err(|_| NativeError::InvalidDisplayBounds)?;
        if signed_width == 0 || signed_height == 0 {
            return Err(NativeError::InvalidDisplayBounds);
        }
        // SAFETY: a null DC requests a memory DC compatible with the screen.
        let memory = unsafe { CreateCompatibleDC(null_mut()) };
        if memory.is_null() {
            return Err(win32_error("CreateCompatibleDC"));
        }
        // SAFETY: zero is a valid BITMAPINFO; the header is filled below.
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: signed_width,
            // Negative height: top-down rows, matching the canvas's row-major pixels.
            biHeight: -signed_height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..info.bmiHeader
        };
        let mut bits: *mut c_void = null_mut();
        // SAFETY: the header describes a 32-bit top-down DIB; GDI allocates and owns the pixels
        // and writes their address to `bits`.
        let bitmap =
            unsafe { CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
        if bitmap.is_null() || bits.is_null() {
            let error = win32_error("CreateDIBSection");
            // SAFETY: the DC was created above and holds no selection yet.
            unsafe { DeleteDC(memory) };
            return Err(error);
        }
        // SAFETY: both handles were created above on this thread.
        let previous = unsafe { SelectObject(memory, bitmap as HGDIOBJ) };
        if previous.is_null() {
            let error = win32_error("SelectObject(DIB)");
            // SAFETY: the bitmap is not selected; both handles are released exactly once.
            unsafe {
                DeleteObject(bitmap as HGDIOBJ);
                DeleteDC(memory);
            }
            return Err(error);
        }
        SOFTWARE_SURFACES.with(|surfaces| {
            surfaces.borrow_mut().push((window.hwnd, memory));
        });
        Ok(Self {
            hwnd: window.hwnd,
            memory,
            bitmap,
            previous,
            bits: bits.cast(),
            width,
            height,
        })
    }

    /// The DIB's pixels: `width * height` row-major BGRX values.
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: the DIB section owns exactly width * height 32-bit pixels at `bits` until it is
        // deleted in `drop`; the exclusive borrow of self prevents aliasing, and GDI touches the
        // pixels only inside the BitBlt calls below, which never overlap this borrow.
        unsafe {
            std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize)
        }
    }

    /// Copies the damaged rectangles of the DIB to the window.
    pub fn blit(&self, rects: &[ascii_render::PixelRect]) -> Result<(), NativeError> {
        // SAFETY: the HWND is the live surface window this object was created for.
        let target = unsafe { GetDC(self.hwnd) };
        if target.is_null() {
            return Err(win32_error("GetDC(surface)"));
        }
        let mut result = Ok(());
        for rect in rects {
            // Rectangles come from a canvas of this surface's size, which fits in i32.
            let [x, y, width, height] =
                [rect.x, rect.y, rect.width, rect.height].map(|value| value as i32);
            // SAFETY: both DCs are live; BitBlt clips to the window and DIB extents.
            if unsafe { BitBlt(target, x, y, width, height, self.memory, x, y, SRCCOPY) } == 0 {
                result = Err(win32_error("BitBlt(surface)"));
                break;
            }
        }
        // SAFETY: flushes this thread's batched GDI calls, then pairs the GetDC above.
        unsafe {
            GdiFlush();
            ReleaseDC(self.hwnd, target);
        }
        result
    }
}

impl Drop for SoftwareSurface {
    fn drop(&mut self) {
        SOFTWARE_SURFACES.with(|surfaces| {
            surfaces
                .borrow_mut()
                .retain(|&(_, memory)| memory != self.memory);
        });
        // SAFETY: restores the DC's original bitmap before deleting the DIB, then the DC; each
        // handle is released exactly once.
        unsafe {
            SelectObject(self.memory, self.previous);
            DeleteObject(self.bitmap as HGDIOBJ);
            DeleteDC(self.memory);
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        CREATION_STAGE.with(|stage| stage.set(stage.get() | CREATION_REACHED_NCCREATE));
    } else if message == WM_CREATE {
        CREATION_STAGE.with(|stage| stage.set(stage.get() | CREATION_REACHED_CREATE));
    } else if message == WM_WTSSESSION_CHANGE {
        SESSION_NOTIFICATIONS.with(|notifications| {
            let mut state = notifications.get();
            state.observe(wparam, Instant::now());
            notifications.set(state);
        });
        return 0;
    }
    if message == wm_mouseactivate {
        MA_NOACTIVATE as LRESULT
    } else if message == wm_erasebkgnd {
        1
    } else if message == WM_PAINT && software_paint(hwnd) {
        0
    } else {
        // SAFETY: all other messages are delegated to the default procedure; this adapter never
        // subclasses or invokes Explorer code.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::WS_VISIBLE;

    #[test]
    fn session_registry_retains_lock_until_last_controller_stops() {
        let mut registry = SessionNotificationRegistry::default();
        let now = Instant::now();
        registry.register();
        registry.register();
        registry.observe(WTS_SESSION_LOCK, now);
        registry.unregister();
        registry.observe(WTS_SESSION_REMOTE_DISCONNECT, now);
        registry.observe(WTS_SESSION_REMOTE_CONNECT, now);
        assert!(registry.notifications.lock_blocks_resume());
        assert_eq!(registry.notifications.lock_feed(now), None);
        registry.observe(WTS_SESSION_UNLOCK, now);
        assert!(!registry.notifications.lock_blocks_resume());
        assert_eq!(
            registry.notifications.lock_feed(now),
            Some(crate::FeedEvent::SessionLock {
                state: crate::SessionLockState::Unlocked,
                observed_at_ms: 0,
            })
        );
        registry.observe(WTS_SESSION_LOCK, now);
        registry.unregister();
        assert_eq!(registry.notifications, SessionNotifications::default());
        registry.observe(WTS_SESSION_LOCK, now);
        assert_eq!(registry.notifications, SessionNotifications::default());
        registry.register();
        assert!(!registry.notifications.lock_blocks_resume());
        assert_eq!(registry.notifications.lock_feed(now), None);
        registry.unregister();
    }

    #[test]
    fn reconnect_notification_does_not_erase_batched_disconnect() {
        let initial = SessionNotifications::default();
        let observed_at = Instant::now();
        for (disconnect, reconnect) in [
            (WTS_SESSION_REMOTE_DISCONNECT, WTS_SESSION_REMOTE_CONNECT),
            (WTS_CONSOLE_DISCONNECT, WTS_CONSOLE_CONNECT),
            (WTS_SESSION_LOCK, WTS_SESSION_UNLOCK),
        ] {
            let mut notifications = initial;
            notifications.observe(disconnect, observed_at);
            let blocked = notifications;
            notifications.observe(reconnect, observed_at);
            assert!(notifications.blocked_since(initial));
            assert_ne!(notifications, blocked);
            assert!(!notifications.blocked_since(blocked));
        }
    }

    #[test]
    fn only_explicit_wts_lock_events_supply_a_lock_feed() {
        let started_at = Instant::now();
        let observed_at = started_at + std::time::Duration::from_millis(17);
        let mut notifications = SessionNotifications::default();
        assert_eq!(notifications.lock_feed(started_at), None);

        notifications.observe(WTS_SESSION_LOCK, observed_at);
        assert!(notifications.lock_blocks_resume());
        let locked = Some(crate::FeedEvent::SessionLock {
            state: crate::SessionLockState::Locked,
            observed_at_ms: 17,
        });
        assert_eq!(notifications.lock_feed(started_at), locked);
        assert_eq!(
            notifications.lock_feed(observed_at),
            Some(crate::FeedEvent::SessionLock {
                state: crate::SessionLockState::Locked,
                observed_at_ms: 0,
            })
        );
        assert_eq!(
            notifications.lock_feed(observed_at + std::time::Duration::from_millis(1)),
            None
        );
        let before_wake = notifications;
        let later = observed_at + std::time::Duration::from_millis(20);
        notifications.observe(WTS_SESSION_DESKTOP_READY, later);
        assert!(!notifications.lock_changed_since(before_wake));
        assert_eq!(notifications.lock_feed(started_at), locked);

        for reason in [
            WTS_SESSION_REMOTE_DISCONNECT,
            WTS_CONSOLE_DISCONNECT,
            WTS_SESSION_LOGOFF,
        ] {
            let mut disconnected = before_wake;
            disconnected.observe(reason, later);
            disconnected.observe(WTS_SESSION_REMOTE_CONNECT, later);
            assert!(disconnected.blocked_since(before_wake));
            assert!(disconnected.lock_changed_since(before_wake));
            assert_eq!(disconnected.lock_feed(started_at), None);
            assert!(disconnected.lock_blocks_resume());
            disconnected.observe(WTS_SESSION_UNLOCK, later);
            assert!(!disconnected.lock_blocks_resume());
            assert_eq!(
                disconnected.lock_feed(started_at),
                Some(crate::FeedEvent::SessionLock {
                    state: crate::SessionLockState::Unlocked,
                    observed_at_ms: 37,
                })
            );
        }
    }

    #[test]
    fn set_window_long_failure_requires_zero_return_and_nonzero_error() {
        assert!(!set_window_long_failed(1, 5));
        assert!(!set_window_long_failed(0, 0));
        assert!(set_window_long_failed(0, 5));
    }

    #[test]
    fn surface_window_applies_layered_style_after_hidden_creation() {
        assert_ne!(OWNED_POPUP_CREATE_STYLE & WS_POPUP, 0);
        assert_eq!(OWNED_POPUP_CREATE_STYLE & (WS_CHILD | WS_VISIBLE), 0);
        assert_eq!(OWNED_WINDOW_EX_STYLE & WS_EX_LAYERED, 0);

        let class_name = format!(
            "AsciiWallWnd002Lifecycle_{}_{}",
            unsafe { GetCurrentProcessId() },
            unsafe { GetCurrentThreadId() },
        );
        let class = WindowClass::register(class_name).expect("register private test class");
        let controller = class
            .create_controller()
            .expect("create hidden test controller");
        let dpi_context = unsafe { GetWindowDpiAwarenessContext(controller.hwnd) };
        assert!(!dpi_context.is_null());
        let target = ShellHierarchy {
            parent: controller.hwnd,
            process_id: unsafe { GetCurrentProcessId() },
            thread_id: unsafe { GetCurrentThreadId() },
            dpi_context,
            defview: null_mut(),
            workerw: null_mut(),
            layout: ShellLayout::Raised,
        };

        let child = class
            .create_surface_window(&target, 0, 0, 1, 1)
            .expect("create hidden surface child");
        assert_eq!(unsafe { GetParent(child.hwnd) }, controller.hwnd);
        let style = unsafe { GetWindowLongPtrW(child.hwnd, GWL_STYLE) as u32 };
        assert_ne!(style & WS_CHILD, 0);
        assert_eq!(style & WS_VISIBLE, 0);
        assert_eq!(unsafe { IsWindowVisible(child.hwnd) }, 0);
        let ex_style = unsafe { GetWindowLongPtrW(child.hwnd, GWL_EXSTYLE) as u32 };
        assert_ne!(ex_style & WS_EX_LAYERED, 0);
        assert_eq!(ex_style & WS_EX_TOPMOST, 0);

        let mut color_key = 0;
        let mut alpha = 0;
        let mut flags = 0;
        assert_ne!(
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::GetLayeredWindowAttributes(
                    child.hwnd,
                    &mut color_key,
                    &mut alpha,
                    &mut flags,
                )
            },
            0
        );
        assert_eq!(alpha, OPAQUE_LAYER_ALPHA);
        assert_eq!(flags, LWA_ALPHA);
    }

    #[test]
    fn recovery_window_style_is_child_disabled_and_never_topmost() {
        assert_ne!(OWNED_CHILD_STYLE & WS_CHILD, 0);
        assert_ne!(OWNED_CHILD_STYLE & WS_DISABLED, 0);
        assert_eq!(OWNED_WINDOW_EX_STYLE & WS_EX_TOPMOST, 0);
        assert_ne!(OWNED_WINDOW_EX_STYLE & WS_EX_NOACTIVATE, 0);
    }

    #[test]
    fn raised_window_style_is_layered_opaque_nonactivating_and_bounded() {
        assert_ne!(OWNED_CHILD_EX_STYLE & WS_EX_LAYERED, 0);
        assert_ne!(OWNED_CHILD_EX_STYLE & WS_EX_NOACTIVATE, 0);
        assert_ne!(OWNED_CHILD_STYLE & WS_CHILD, 0);
        assert_ne!(OWNED_CHILD_STYLE & WS_DISABLED, 0);
        assert_eq!(OWNED_CHILD_EX_STYLE & WS_EX_TOPMOST, 0);
        assert_eq!(OPAQUE_LAYER_ALPHA, 255);
        assert_eq!(WORKERW_REQUEST_TIMEOUT_MS, 250);
        assert_eq!(WM_SPAWN_WORKERW, 0x052c);
        assert_eq!(
            RAISED_PROGMAN_EX_STYLE & WS_EX_NOREDIRECTIONBITMAP,
            WS_EX_NOREDIRECTIONBITMAP
        );
        assert_eq!(RAISED_PROGMAN_EX_STYLE & WS_EX_LAYERED, 0);
        assert_eq!(RAISED_DEFVIEW_EX_STYLE & WS_EX_NOREDIRECTIONBITMAP, 0);
        assert_eq!(RAISED_DEFVIEW_EX_STYLE & WS_EX_LAYERED, WS_EX_LAYERED);
    }

    #[test]
    fn raised_style_bits_are_split_between_progman_and_defview() {
        assert!(raised_mode_styles_valid(
            WS_EX_NOREDIRECTIONBITMAP,
            WS_EX_LAYERED,
        ));
        assert!(raised_mode_styles_valid(
            WS_EX_NOREDIRECTIONBITMAP,
            WS_EX_LAYERED | WS_EX_TOOLWINDOW,
        ));
        assert!(!raised_mode_styles_valid(0, WS_EX_LAYERED));
        assert!(!raised_mode_styles_valid(WS_EX_NOREDIRECTIONBITMAP, 0));
    }

    #[test]
    fn unrelated_top_level_classes_do_not_consume_candidate_budget() {
        let mut candidate_work = MAX_HIERARCHY_RECORDS - 1;
        for _ in 0..=MAX_HIERARCHY_RECORDS {
            assert_eq!(
                decide_progman_callback(false, true, candidate_work),
                ProgmanCallbackDecision::Skip,
            );
        }
        assert_eq!(candidate_work, MAX_HIERARCHY_RECORDS - 1);
        assert_eq!(
            decide_progman_callback(true, true, candidate_work),
            ProgmanCallbackDecision::CountCandidate,
        );
        candidate_work += 1;
        assert_eq!(
            decide_progman_callback(true, true, candidate_work),
            ProgmanCallbackDecision::CandidateBudgetExceeded,
        );
    }

    #[test]
    fn candidate_work_budget_exhaustion_fails_closed() {
        assert_eq!(
            decide_progman_callback(true, true, MAX_HIERARCHY_RECORDS),
            ProgmanCallbackDecision::CandidateBudgetExceeded,
        );
    }

    #[test]
    fn deadline_is_checked_for_skipped_unrelated_top_level_classes() {
        assert_eq!(
            decide_progman_callback(false, false, 0),
            ProgmanCallbackDecision::DeadlineExceeded,
        );
    }

    #[test]
    fn simulated_measurement_monitors_extend_the_real_ones_up_to_capacity() {
        let mut records = [NativeMonitor::EMPTY; MAX_NATIVE_DISPLAYS];
        records[0] = NativeMonitor {
            device_name: [1; 32],
            left: -100,
            top: 0,
            width: 2560,
            height: 1440,
        };
        let real = NativeMonitorSnapshot { records, len: 1 };
        // Zero or fewer than the real displays changes nothing.
        assert_eq!(real.with_simulated(0).len, 1);
        assert_eq!(real.with_simulated(1).len, 1);
        let three = real.with_simulated(3);
        assert_eq!(three.len, 3);
        assert_eq!(three.records[0], real.records[0]);
        assert_eq!((three.records[1].left, three.records[2].left), (2460, 4380));
        assert_eq!(
            (three.records[2].width, three.records[2].height),
            (1920, 1080)
        );
        // Stable, distinct names: a later enumeration matches the same outputs.
        assert_ne!(three.records[1].device_name, three.records[2].device_name);
        assert_eq!(three.records[1], real.with_simulated(3).records[1]);
        assert_eq!(real.with_simulated(usize::MAX).len, MAX_NATIVE_DISPLAYS);
    }

    #[test]
    fn native_display_and_hierarchy_capacity_are_fixed_and_bounded() {
        assert_eq!(MAX_NATIVE_DISPLAYS, 16);
        assert_eq!(MAX_HIERARCHY_RECORDS, 512);
        assert_eq!(HIERARCHY_DEADLINE, Duration::from_millis(250));
    }

    #[test]
    fn complete_owned_band_allows_multiple_surfaces_once_between_shell_views() {
        let nodes = [
            SiblingNode::Foreign,
            SiblingNode::DefView,
            SiblingNode::Owned(1),
            SiblingNode::Owned(0),
            SiblingNode::WorkerW,
            SiblingNode::Foreign,
        ];
        assert!(valid_owned_band(&nodes, 2));
        assert!(!valid_owned_band(&nodes, 3));
    }

    #[test]
    fn complete_owned_band_rejects_foreign_or_repeated_intervening_windows() {
        assert!(!valid_owned_band(
            &[
                SiblingNode::DefView,
                SiblingNode::Owned(0),
                SiblingNode::Foreign,
                SiblingNode::WorkerW,
            ],
            1,
        ));
        assert!(!valid_owned_band(
            &[
                SiblingNode::DefView,
                SiblingNode::Owned(0),
                SiblingNode::Owned(0),
                SiblingNode::WorkerW,
            ],
            1,
        ));
        assert!(!valid_owned_band(
            &[
                SiblingNode::DefView,
                SiblingNode::WorkerW,
                SiblingNode::Owned(0),
            ],
            1,
        ));
        assert!(!valid_owned_band(
            &[
                SiblingNode::DefView,
                SiblingNode::DefView,
                SiblingNode::WorkerW,
            ],
            0,
        ));
        assert!(!valid_owned_band(
            &[
                SiblingNode::DefView,
                SiblingNode::WorkerW,
                SiblingNode::WorkerW,
            ],
            0,
        ));
        assert!(!valid_owned_band(
            &[
                SiblingNode::Owned(0),
                SiblingNode::DefView,
                SiblingNode::Owned(0),
                SiblingNode::WorkerW,
            ],
            1,
        ));
    }

    #[test]
    fn missing_worker_request_requires_unambiguous_owned_tail() {
        assert!(can_request_missing_worker(
            &[
                SiblingNode::Foreign,
                SiblingNode::DefView,
                SiblingNode::Owned(0),
                SiblingNode::Owned(1),
            ],
            2,
        ));
        assert!(can_request_missing_worker(&[SiblingNode::DefView], 0));
        assert!(!can_request_missing_worker(
            &[SiblingNode::DefView, SiblingNode::Foreign],
            0,
        ));
        assert!(!can_request_missing_worker(
            &[
                SiblingNode::DefView,
                SiblingNode::Owned(0),
                SiblingNode::Owned(0),
            ],
            1,
        ));
        assert!(!can_request_missing_worker(
            &[
                SiblingNode::DefView,
                SiblingNode::Owned(0),
                SiblingNode::Owned(1),
            ],
            1,
        ));
        assert!(!can_request_missing_worker(
            &[
                SiblingNode::Owned(0),
                SiblingNode::DefView,
                SiblingNode::Owned(0),
            ],
            1,
        ));
    }

    #[test]
    fn missing_worker_request_is_gated_by_raised_mode_session_and_cancellation() {
        let conditions = MissingWorkerRequestConditions {
            attach_or_recovery: true,
            unique_progman: true,
            unique_defview: true,
            recognized_layout: true,
            worker_count: 0,
            unambiguous_siblings: true,
            target_thread_is_distinct: true,
            default_desktop: true,
            cancelled: false,
        };
        assert!(decide_missing_worker_request(conditions));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                attach_or_recovery: false,
                ..conditions
            }
        ));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                unique_progman: false,
                ..conditions
            }
        ));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                unique_defview: false,
                ..conditions
            }
        ));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                recognized_layout: false,
                ..conditions
            }
        ));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                worker_count: 1,
                ..conditions
            }
        ));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                unambiguous_siblings: false,
                ..conditions
            }
        ));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                target_thread_is_distinct: false,
                ..conditions
            }
        ));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                default_desktop: false,
                ..conditions
            }
        ));
        assert!(!decide_missing_worker_request(
            MissingWorkerRequestConditions {
                cancelled: true,
                ..conditions
            }
        ));
    }

    fn fake(raw: usize) -> HWND {
        raw as HWND
    }

    fn raised_hierarchy() -> ShellHierarchy {
        ShellHierarchy {
            parent: fake(0x100),
            process_id: 40,
            thread_id: 41,
            dpi_context: fake(0x7) as DPI_AWARENESS_CONTEXT,
            defview: fake(0x200),
            workerw: fake(0x300),
            layout: ShellLayout::Raised,
        }
    }

    fn intact_facts(target: &ShellHierarchy) -> PlacementFacts {
        PlacementFacts {
            shell: target.parent,
            shell_process_id: target.process_id,
            shell_cloaked: false,
            parent_alive: true,
            parent_process_id: target.process_id,
            parent_thread_id: target.thread_id,
            defview: target.defview,
            defview_count: 1,
            workerw: target.workerw,
            worker_count: 1,
            owned_alive: true,
            owned_parented: true,
            owned_shown: true,
            band_intact: true,
        }
    }

    #[test]
    fn steady_hierarchy_is_intact() {
        let target = raised_hierarchy();
        assert_eq!(
            classify_placement(&target, &intact_facts(&target)),
            PlacementVerdict::Intact
        );
    }

    #[test]
    fn recreated_workerw_is_repaired_in_place_and_adopted() {
        let target = raised_hierarchy();
        // Explorer replaced the WorkerW and inserted it above the surface.
        let facts = PlacementFacts {
            workerw: fake(0x301),
            band_intact: false,
            ..intact_facts(&target)
        };
        assert_eq!(
            classify_placement(&target, &facts),
            PlacementVerdict::Repair(ShellHierarchy {
                workerw: fake(0x301),
                ..target
            })
        );
        // Only the handle changed: no z-order damage, still adopt the new slot.
        let renamed = PlacementFacts {
            workerw: fake(0x302),
            ..intact_facts(&target)
        };
        assert!(matches!(
            classify_placement(&target, &renamed),
            PlacementVerdict::Repair(current) if current.workerw == fake(0x302)
        ));
    }

    #[test]
    fn missing_or_duplicate_workerw_keeps_the_surface_after_defview() {
        let target = raised_hierarchy();
        for worker_count in [0, 2] {
            let facts = PlacementFacts {
                worker_count,
                ..intact_facts(&target)
            };
            assert_eq!(
                classify_placement(&target, &facts),
                PlacementVerdict::Repair(ShellHierarchy {
                    workerw: null_mut(),
                    ..target
                })
            );
        }
    }

    #[test]
    fn reordered_or_hidden_surface_is_repaired_not_rebuilt() {
        let target = raised_hierarchy();
        for facts in [
            PlacementFacts {
                band_intact: false,
                ..intact_facts(&target)
            },
            PlacementFacts {
                owned_shown: false,
                ..intact_facts(&target)
            },
        ] {
            assert_eq!(
                classify_placement(&target, &facts),
                PlacementVerdict::Repair(target)
            );
        }
    }

    #[test]
    fn cloaked_or_transitioning_shell_is_held_without_hiding() {
        let target = raised_hierarchy();
        let cloaked = PlacementFacts {
            shell_cloaked: true,
            band_intact: false,
            ..intact_facts(&target)
        };
        assert_eq!(
            classify_placement(&target, &cloaked),
            PlacementVerdict::Hold
        );
        for defview_count in [0, 2] {
            let facts = PlacementFacts {
                defview_count,
                ..intact_facts(&target)
            };
            assert_eq!(classify_placement(&target, &facts), PlacementVerdict::Hold);
        }
        // Uncloaking returns to the steady state without any rebuild.
        assert_eq!(
            classify_placement(&target, &intact_facts(&target)),
            PlacementVerdict::Intact
        );
    }

    #[test]
    fn lost_parent_surface_or_replaced_explorer_rebuilds() {
        let target = raised_hierarchy();
        let lost = [
            PlacementFacts {
                parent_alive: false,
                ..intact_facts(&target)
            },
            PlacementFacts {
                owned_alive: false,
                ..intact_facts(&target)
            },
            PlacementFacts {
                owned_parented: false,
                ..intact_facts(&target)
            },
            // Explorer restarted: a new Progman from a new process.
            PlacementFacts {
                shell: fake(0x900),
                shell_process_id: 77,
                ..intact_facts(&target)
            },
            PlacementFacts {
                shell: null_mut(),
                ..intact_facts(&target)
            },
            PlacementFacts {
                parent_thread_id: 99,
                ..intact_facts(&target)
            },
        ];
        for facts in lost {
            assert_eq!(classify_placement(&target, &facts), PlacementVerdict::Lost);
        }
        // Even while cloaked, a destroyed parent is never held.
        let cloaked_lost = PlacementFacts {
            shell_cloaked: true,
            parent_alive: false,
            ..intact_facts(&target)
        };
        assert_eq!(
            classify_placement(&target, &cloaked_lost),
            PlacementVerdict::Lost
        );
    }

    #[test]
    fn legacy_surface_survives_while_its_workerw_lives() {
        let target = ShellHierarchy {
            parent: fake(0x500),
            workerw: fake(0x500),
            layout: ShellLayout::Legacy,
            ..raised_hierarchy()
        };
        // Progman is the shell window, not the legacy parent: this is not a replacement.
        let facts = PlacementFacts {
            shell: fake(0x100),
            ..intact_facts(&target)
        };
        assert_eq!(
            classify_placement(&target, &facts),
            PlacementVerdict::Intact
        );
        let replaced = PlacementFacts {
            shell_process_id: 9,
            ..facts
        };
        assert_eq!(
            classify_placement(&target, &replaced),
            PlacementVerdict::Lost
        );
    }

    #[test]
    fn owned_run_must_directly_follow_the_slot() {
        let nodes = [
            SiblingNode::DefView,
            SiblingNode::Owned(0),
            SiblingNode::Owned(1),
            SiblingNode::WorkerW,
        ];
        assert!(owned_run_starts_at(&nodes, 2, 1));
        assert!(!owned_run_starts_at(&nodes, 2, 0));
        // A recreated WorkerW inserted between DefView and the surface breaks the band.
        assert!(!owned_run_starts_at(
            &[
                SiblingNode::DefView,
                SiblingNode::WorkerW,
                SiblingNode::Owned(0),
            ],
            1,
            1,
        ));
        assert!(!owned_run_starts_at(
            &[SiblingNode::DefView, SiblingNode::Owned(0)],
            2,
            1
        ));
        assert!(owned_run_starts_at(
            &[SiblingNode::Owned(0), SiblingNode::Foreign],
            1,
            0
        ));
    }

    #[test]
    fn layout_follows_progman_redirection_style() {
        assert_eq!(
            layout_for_progman_ex_style(0x0020_0080),
            ShellLayout::Raised
        );
        assert_eq!(
            layout_for_progman_ex_style(0x0000_0080),
            ShellLayout::Legacy
        );
    }

    #[test]
    fn legacy_parent_prefers_the_back_workerw() {
        assert_eq!(choose_legacy_parent(false, true), LegacyParent::BackWorker);
        assert_eq!(choose_legacy_parent(true, true), LegacyParent::BackWorker);
        assert_eq!(choose_legacy_parent(false, false), LegacyParent::Progman);
        assert_eq!(
            choose_legacy_parent(true, false),
            LegacyParent::MissingWorker
        );
    }

    #[test]
    fn legacy_wallpaper_parent_holds_only_owned_surfaces() {
        assert!(valid_legacy_children(&[], 0));
        assert!(valid_legacy_children(
            &[SiblingNode::Owned(1), SiblingNode::Owned(0)],
            2
        ));
        assert!(!valid_legacy_children(
            &[SiblingNode::Owned(0), SiblingNode::Foreign],
            1
        ));
        assert!(!valid_legacy_children(&[SiblingNode::Owned(0)], 2));
        assert!(!valid_legacy_children(
            &[SiblingNode::Owned(0), SiblingNode::Owned(0)],
            1
        ));
    }

    #[test]
    fn foreground_churn_never_fails_a_reveal() {
        let surface = fake(0x42);
        for foreground in [null_mut(), fake(0x1), fake(0x2), fake(0x3)] {
            assert!(reveal_kept_foreground(surface, foreground));
        }
        assert!(!reveal_kept_foreground(surface, surface));
    }

    /// Native smoke test against the real Explorer hierarchy. It creates only its own hidden,
    /// disabled 64x64 child window, never shows it, never sends WM_SPAWN_WORKERW and destroys the
    /// window before returning. Run with `--ignored` on an interactive desktop.
    #[test]
    #[ignore = "uses the real Explorer hierarchy with a hidden throwaway child window"]
    fn smoke_hidden_child_attaches_and_repairs_in_the_real_hierarchy() {
        let scanned = scan_hierarchy(&[]).expect("supported Explorer layout");
        let target = scanned.hierarchy;
        eprintln!(
            "layout={:?} parent={:#x} defview={:#x} workerw={:#x} workers={}",
            target.layout,
            target.parent as usize,
            target.defview as usize,
            target.workerw as usize,
            scanned.worker_count
        );
        assert!(
            !target.workerw.is_null(),
            "the wallpaper WorkerW slot is missing; the smoke test never requests one"
        );
        let class = WindowClass::register(format!(
            "AsciiWallWnd004Smoke_{}_{}",
            unsafe { GetCurrentProcessId() },
            unsafe { GetCurrentThreadId() },
        ))
        .expect("register private smoke class");
        let mut window = class
            .create_surface_window(&target, 0, 0, 64, 64)
            .expect("create hidden child");
        window
            .attach_to(&target, 0, 0, 64, 64)
            .expect("place hidden child in the wallpaper slot");
        let owned = [Some(&window)];
        assert!(!window.is_visible());
        window
            .verify_hidden_placement(&target, &owned)
            .expect("hidden child verified in the real hierarchy");

        let facts = inspect_placement(&target, &owned);
        assert!(facts.parent_alive && facts.owned_alive && facts.owned_parented);
        assert!(facts.band_intact, "{facts:?}");
        assert_eq!(facts.defview, target.defview);
        // Hidden on purpose: the classifier asks for a repair (show), never a rebuild.
        assert_eq!(
            classify_placement(&target, &facts),
            PlacementVerdict::Repair(target)
        );

        // Simulate Explorer re-ordering: push the hidden child to the bottom, behind WorkerW.
        assert_ne!(
            unsafe {
                SetWindowPos(
                    window.hwnd,
                    1 as HWND, // HWND_BOTTOM
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
            },
            0
        );
        let drifted = inspect_placement(&target, &owned);
        assert!(!drifted.band_intact, "{drifted:?}");
        assert!(matches!(
            classify_placement(&target, &drifted),
            PlacementVerdict::Repair(_)
        ));
        restore_owned_slot(&target, &owned, false).expect("z-order repair");
        let repaired = inspect_placement(&target, &owned);
        assert!(repaired.band_intact, "{repaired:?}");
        assert!(!window.is_visible(), "the smoke window must never be shown");
        window
            .verify_hidden_placement(&target, &owned)
            .expect("repaired slot verifies again");
        drop(window);
    }

    /// Reads back `width x height` pixels of a window's DC into BGRX values.
    fn read_window(hwnd: HWND, width: u32, height: u32) -> Vec<u32> {
        let class_window = Window {
            hwnd,
            class_name: Arc::from(&[0_u16][..]),
            process_id: 0,
            thread_id: 0,
            expected_client_rect: None,
            identity: 0,
        };
        // A scratch DIB of the same size receives the copy.
        let scratch = SoftwareSurface::new(&class_window, width, height).expect("scratch DIB");
        let source = unsafe { GetDC(hwnd) };
        assert!(!source.is_null());
        let copied = unsafe {
            BitBlt(
                scratch.memory,
                0,
                0,
                width as i32,
                height as i32,
                source,
                0,
                0,
                SRCCOPY,
            )
        };
        unsafe {
            GdiFlush();
            ReleaseDC(hwnd, source);
        }
        assert_ne!(copied, 0, "BitBlt from the window");
        // SAFETY: the scratch DIB holds width * height pixels until it drops below.
        let pixels = unsafe { std::slice::from_raw_parts(scratch.bits, (width * height) as usize) }
            .iter()
            .map(|pixel| pixel & 0x00FF_FFFF)
            .collect();
        // The scratch surface's window is not owned: forget it without destroying anything.
        std::mem::forget(class_window);
        pixels
    }

    #[test]
    fn software_surface_blits_damage_and_repaints_from_retained_pixels() {
        use windows_sys::Win32::Graphics::Gdi::{RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow};

        let class = WindowClass::register(format!(
            "AsciiWallSoftwareSurface_{}_{}",
            unsafe { GetCurrentProcessId() },
            unsafe { GetCurrentThreadId() },
        ))
        .expect("register private test class");
        // Cloaked: composed by DWM but never shown on the desktop.
        let window = class
            .create_measurement_window(0, 0, 64, 32)
            .expect("cloaked test window");
        let mut surface = SoftwareSurface::new(&window, 64, 32).expect("software surface");
        assert!(SoftwareSurface::new(&window, 0, 32).is_err());

        let first: Vec<u32> = (0..64 * 32)
            .map(|index| 0xFF00_0000 | (index * 2_053))
            .collect();
        surface.pixels_mut().copy_from_slice(&first);
        surface
            .blit(&[ascii_render::PixelRect {
                x: 0,
                y: 0,
                width: 64,
                height: 32,
            }])
            .expect("full blit");
        let masked = |pixels: &[u32]| pixels.iter().map(|p| p & 0x00FF_FFFF).collect::<Vec<_>>();
        assert_eq!(read_window(window.hwnd, 64, 32), masked(&first));

        // Only the damaged rectangle reaches the window.
        let second: Vec<u32> = first.iter().map(|pixel| pixel ^ 0x00FF_FFFF).collect();
        surface.pixels_mut().copy_from_slice(&second);
        surface
            .blit(&[ascii_render::PixelRect {
                x: 8,
                y: 4,
                width: 16,
                height: 8,
            }])
            .expect("partial blit");
        let shown = read_window(window.hwnd, 64, 32);
        for y in 0..32 {
            for x in 0..64 {
                let index = y * 64 + x;
                let inside = (8..24).contains(&x) && (4..12).contains(&y);
                let expected = if inside { second[index] } else { first[index] };
                assert_eq!(shown[index], expected & 0x00FF_FFFF, "pixel {x},{y}");
            }
        }

        // WM_PAINT repaints the invalid region from the retained pixels, without a new blit.
        unsafe {
            RedrawWindow(
                window.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_UPDATENOW,
            )
        };
        assert_eq!(read_window(window.hwnd, 64, 32), masked(&second));

        // Dropping the surface unregisters it: painting falls back to the default procedure.
        drop(surface);
        assert!(!SOFTWARE_SURFACES.with(|surfaces| {
            surfaces
                .borrow()
                .iter()
                .any(|&(hwnd, _)| hwnd == window.hwnd)
        }));
        drop(window);
    }
}
