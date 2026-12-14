//! Win32 renderer for [`PagePlan`]s.
//!
//! Every page window is created per-monitor DPI aware (v2) on the controls thread, so text and
//! controls are drawn at the monitor's real resolution (200 percent is crisp, not
//! bitmap-stretched) and re-laid out on `WM_DPICHANGED`. Sizes are the plan layout times the
//! user's `accessibility.ui-scale` and the monitor factor ([`ControlScale`]).
//!
//! Accessibility uses the standard Win32 semantics that Windows' MSAA/UIA proxies expose:
//! controls are created in plan order (tab order equals the model focus order), buttons and
//! check boxes carry their name as window text, combo boxes, trackbars, edits and list boxes are
//! named by the static label created immediately before them, list boxes keep their item text
//! (`LBS_HASSTRINGS`) even though they are owner-drawn, and disabled controls keep a visible
//! explanation. Keyboard: Tab/Shift+Tab, arrows, Space and Enter come from the dialog manager
//! (`IsDialogMessageW`), Escape closes or cancels, and overflowed actions are in a keyboard
//! menu. Colours follow the OS high-contrast theme when it is on, else the page palette.

use std::collections::VecDeque;
use std::ptr::{null, null_mut};
use std::sync::Once;

use ascii_ui::access_policy::{ControlScale, SystemSignal, SystemSignals};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    CreateCompatibleDC, CreateFontIndirectW, CreateSolidBrush, DT_CALCRECT, DT_EDITCONTROL,
    DT_NOPREFIX, DT_WORDBREAK, DeleteDC, DeleteObject, DrawFocusRect, DrawTextW, EndPaint, FW_BOLD,
    FillRect, GetMonitorInfoW, GetSysColor, GetTextMetricsW, HBRUSH, HDC, HFONT, HGDIOBJ,
    InvalidateRect, LOGFONTW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MapWindowPoints,
    MonitorFromWindow, PAINTSTRUCT, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RedrawWindow,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT, TextOutW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::{
    BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, ICC_BAR_CLASSES, ICC_UPDOWN_CLASS,
    INITCOMMONCONTROLSEX, InitCommonControlsEx, MEASUREITEMSTRUCT, NMHDR, NMUPDOWN, ODS_FOCUS,
    ODS_SELECTED, ODT_LISTBOX, ODT_STATIC, SetScrollInfo, TBM_SETLINESIZE, TBM_SETPAGESIZE,
    TBM_SETPOS, TBM_SETRANGEMAX, TBM_SETRANGEMIN, TBS_HORZ, TRACKBAR_CLASSW, UDM_SETBUDDY,
    UDM_SETPOS32, UDM_SETRANGE32, UDN_DELTAPOS, UDS_ALIGNRIGHT, UDS_ARROWKEYS, UDS_NOTHOUSANDS,
    UPDOWN_CLASSW,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    GetSystemMetricsForDpi, SetThreadDpiAwarenessContext, SystemParametersInfoForDpi,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, GetFocus, GetKeyState, IsWindowEnabled, SetFocus, VK_CONTROL,
    VK_OEM_PERIOD, VK_RETURN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_GROUPBOX, BS_MULTILINE,
    BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST,
    CREATESTRUCTW, CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, EN_KILLFOCUS, ES_AUTOHSCROLL, GWLP_USERDATA, GetClassNameW,
    GetClientRect, GetParent, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, IDCANCEL, IDOK, IsDialogMessageW, IsIconic, LB_ADDSTRING, LB_DELETESTRING,
    LB_GETCURSEL, LB_GETTOPINDEX, LB_INSERTSTRING, LB_SETCURSEL, LB_SETITEMHEIGHT, LBN_DBLCLK,
    LBN_SELCHANGE, LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, LBS_OWNERDRAWFIXED,
    MB_ICONERROR, MB_OK, MF_GRAYED, MF_STRING, MINMAXINFO, MSG, MessageBoxW, NONCLIENTMETRICSW,
    PM_REMOVE, PeekMessageW, RegisterClassExW, SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE,
    SM_CXVSCROLL, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SPI_GETNONCLIENTMETRICS,
    SW_HIDE, SW_SHOWNA, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, TPM_RETURNCMD, TrackPopupMenu, TranslateMessage, WM_ACTIVATE, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY,
    WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_HSCROLL, WM_KEYDOWN,
    WM_MEASUREITEM, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_SETFOCUS,
    WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_VSCROLL,
    WNDCLASSEXW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use super::plan::{
    AsciiThumbnail, PageLayout, PagePlan, Palette, PixelRect, PlannedControl, WidgetKind, layout,
};
use super::{Environment, UiEvent};

const PAGE_CLASS: &str = "AsciiWall.Desktop.Page";
const VIEW_CLASS: &str = "AsciiWall.Desktop.PageView";
/// Command id of the first planned control.
const BASE_ID: usize = 3000;
const MORE_ID: usize = 2999;
const TB_THUMBTRACK: u32 = 5;
const TBM_GETPOS: u32 = 0x0400;
const SS_LEFT: u32 = 0;
const SS_NOPREFIX: u32 = 0x80;
const SS_OWNERDRAW: u32 = 0x0d;
/// Logical client size of a new page window.
const PAGE_WIDTH: f64 = 600.0;
const PAGE_HEIGHT: f64 = 720.0;
const MIN_WIDTH: f64 = 300.0;
const MIN_HEIGHT: f64 = 260.0;
const LIST_ROW: f64 = 112.0;
const DROPDOWN: f64 = 220.0;

pub(crate) fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

const fn rgb(color: [u8; 3]) -> COLORREF {
    color[0] as u32 | (color[1] as u32) << 8 | (color[2] as u32) << 16
}

fn unrgb(color: u32) -> [u8; 3] {
    [
        (color & 0xff) as u8,
        ((color >> 8) & 0xff) as u8,
        ((color >> 16) & 0xff) as u8,
    ]
}

/// Creates windows per-monitor DPI aware (v2) for its lifetime, then restores the thread's
/// previous awareness (the controls window stays DPI unaware).
struct DpiScope(DPI_AWARENESS_CONTEXT);

impl DpiScope {
    fn new() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for DpiScope {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

/// The OS accessibility signals: high-contrast theme and client-area animation (off means the
/// user asked Windows to reduce motion). The dark app theme is not read.
#[must_use]
pub fn system_signals() -> SystemSignals {
    let mut contrast = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        dwFlags: 0,
        lpszDefaultScheme: null_mut(),
    };
    let high_contrast = if unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        )
    } != 0
    {
        if contrast.dwFlags & HCF_HIGHCONTRASTON != 0 {
            SystemSignal::Active
        } else {
            SystemSignal::Inactive
        }
    } else {
        SystemSignal::Unavailable
    };
    let mut animation: i32 = 1;
    let reduced_motion = if unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&raw mut animation).cast(),
            0,
        )
    } != 0
    {
        if animation == 0 {
            SystemSignal::Active
        } else {
            SystemSignal::Inactive
        }
    } else {
        SystemSignal::Unavailable
    };
    SystemSignals {
        reduced_motion,
        high_contrast,
        dark_theme: None,
    }
}

/// The system colours (used while the OS high-contrast theme is on).
#[must_use]
pub fn system_palette() -> Palette {
    let color = |index| unrgb(unsafe { GetSysColor(index) });
    Palette {
        background: color(COLOR_WINDOW),
        text: color(COLOR_WINDOWTEXT),
        disabled_text: color(COLOR_GRAYTEXT),
        focus: color(COLOR_HIGHLIGHT),
        thumbnail_background: color(COLOR_WINDOW),
        artwork_colors: false,
    }
}

/// The user's locale name, e.g. `en-US`.
#[must_use]
pub fn system_locale() -> Option<String> {
    let mut buffer = [0_u16; 85];
    let length = unsafe {
        windows_sys::Win32::Globalization::GetUserDefaultLocaleName(
            buffer.as_mut_ptr(),
            buffer.len() as i32,
        )
    };
    (length > 1).then(|| String::from_utf16_lossy(&buffer[..length as usize - 1]))
}

pub fn report_error(message: &str) {
    let title = wide("AsciiWall Desktop");
    let message = wide(message);
    unsafe {
        MessageBoxW(
            null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

fn register_classes() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES | ICC_UPDOWN_CLASS,
        };
        InitCommonControlsEx(&controls);
        let instance = GetModuleHandleW(null());
        for name in [PAGE_CLASS, VIEW_CLASS] {
            let name = wide(name);
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(page_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: null_mut(),
                hCursor: windows_sys::Win32::UI::WindowsAndMessaging::LoadCursorW(
                    null_mut(),
                    windows_sys::Win32::UI::WindowsAndMessaging::IDC_ARROW,
                ),
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: name.as_ptr(),
                hIconSm: null_mut(),
            };
            // A second registration in the same process fails harmlessly.
            RegisterClassExW(&class);
        }
    });
}

/// Native handles of one planned control.
#[derive(Clone, Debug)]
struct NativeItem {
    id: String,
    label: HWND,
    control: HWND,
    /// Up-down buddy of a numeric entry.
    buddy: HWND,
    help: HWND,
    /// Last reported list viewport (first, visible).
    list_view: Option<(usize, usize)>,
}

struct Fonts {
    normal: HFONT,
    heading: HFONT,
}

impl Fonts {
    fn new(dpi: u32, ui_scale: f64) -> Self {
        let mut metrics: NONCLIENTMETRICSW = unsafe { std::mem::zeroed() };
        metrics.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        let mut font: LOGFONTW = if unsafe {
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&raw mut metrics).cast(),
                0,
                dpi,
            )
        } != 0
        {
            metrics.lfMessageFont
        } else {
            let mut fallback: LOGFONTW = unsafe { std::mem::zeroed() };
            fallback.lfHeight = -((9 * dpi as i32) / 72);
            for (slot, unit) in fallback
                .lfFaceName
                .iter_mut()
                .zip("Segoe UI".encode_utf16())
            {
                *slot = unit;
            }
            fallback
        };
        #[allow(clippy::cast_possible_truncation)]
        let scaled = |height: i32, factor: f64| (f64::from(height) * factor).round() as i32;
        font.lfHeight = scaled(font.lfHeight, ui_scale);
        let normal = unsafe { CreateFontIndirectW(&font) };
        font.lfWeight = FW_BOLD as i32;
        font.lfHeight = scaled(font.lfHeight, 1.25);
        let heading = unsafe { CreateFontIndirectW(&font) };
        Self { normal, heading }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.normal as HGDIOBJ);
            DeleteObject(self.heading as HGDIOBJ);
        }
    }
}

struct WindowState {
    hwnd: HWND,
    viewport: HWND,
    more: HWND,
    actions_help: HWND,
    plan: PagePlan,
    env: Environment,
    dpi: u32,
    fonts: Fonts,
    brush: HBRUSH,
    focus_brush: HBRUSH,
    items: Vec<NativeItem>,
    layout: Option<PageLayout>,
    scroll_y: i32,
    events: VecDeque<UiEvent>,
    alive: bool,
    building: bool,
    env_changed: bool,
    focus: HWND,
    focus_id: Option<String>,
}

impl WindowState {
    fn scale(&self) -> ControlScale {
        ControlScale::new(self.env.ui_scale, f64::from(self.dpi) / 96.0)
            .unwrap_or_else(|| ControlScale::new(1.0, 1.0).expect("unit scale"))
    }

    fn controls(&self) -> Vec<&PlannedControl> {
        self.plan.all().collect()
    }

    fn item_for(&self, hwnd: HWND) -> Option<usize> {
        if hwnd.is_null() {
            return None;
        }
        self.items
            .iter()
            .position(|item| item.control == hwnd || item.buddy == hwnd)
    }
}

/// One open page window.
pub struct PageWindow {
    state: Box<WindowState>,
}

fn create_child(parent: HWND, class: &str, text: &str, style: u32, id: usize) -> HWND {
    let class = wide(class);
    let text = wide(text);
    unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            10,
            10,
            parent,
            id as _,
            GetModuleHandleW(null()),
            null_mut(),
        )
    }
}

fn set_text(hwnd: HWND, text: &str) {
    if hwnd.is_null() {
        return;
    }
    if window_text(hwnd) != text {
        let text = wide(text);
        unsafe { SetWindowTextW(hwnd, text.as_ptr()) };
    }
}

/// The window text of `hwnd`.
#[must_use]
pub fn window_text(hwnd: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return String::new();
    }
    let mut buffer = vec![0_u16; length as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..copied.max(0) as usize])
}

/// The window class name of `hwnd`.
#[must_use]
pub fn class_name(hwnd: HWND) -> String {
    let mut buffer = [0_u16; 64];
    let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { SendMessageW(hwnd, message, wparam, lparam) }
}

impl PageWindow {
    /// Creates and (when `visible`) shows a page window for `plan`.
    pub fn create(plan: PagePlan, env: &Environment, visible: bool) -> Result<Self, String> {
        let _dpi = DpiScope::new();
        register_classes();
        let mut state = Box::new(WindowState {
            hwnd: null_mut(),
            viewport: null_mut(),
            more: null_mut(),
            actions_help: null_mut(),
            plan,
            env: env.clone(),
            dpi: 96,
            fonts: Fonts::new(96, env.ui_scale),
            brush: unsafe { CreateSolidBrush(rgb(env.palette.background)) },
            focus_brush: unsafe { CreateSolidBrush(rgb(env.palette.focus)) },
            items: Vec::new(),
            layout: None,
            scroll_y: 0,
            events: VecDeque::new(),
            alive: false,
            building: false,
            env_changed: false,
            focus: null_mut(),
            focus_id: None,
        });
        let class = wide(PAGE_CLASS);
        let title = wide(&state.plan.title);
        let pointer: *mut WindowState = &mut *state;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                640,
                760,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                pointer.cast(),
            )
        };
        if hwnd.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        state.hwnd = hwnd;
        state.dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        state.fonts = Fonts::new(state.dpi, state.env.ui_scale);
        let view_class = wide(VIEW_CLASS);
        state.viewport = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                view_class.as_ptr(),
                null(),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_CLIPCHILDREN,
                0,
                0,
                10,
                10,
                hwnd,
                null_mut(),
                GetModuleHandleW(null()),
                pointer.cast(),
            )
        };
        if state.viewport.is_null() {
            unsafe { DestroyWindow(hwnd) };
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut window = Self { state };
        window.size_to_monitor();
        unsafe { build(&mut window.state) };
        if visible {
            unsafe {
                ShowWindow(hwnd, SW_SHOWNORMAL);
                SetForegroundWindow(hwnd);
            }
            window.focus_first();
        }
        Ok(window)
    }

    fn size_to_monitor(&mut self) {
        let hwnd = self.state.hwnd;
        let factor = self.state.scale().factor();
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        #[allow(clippy::cast_possible_truncation)]
        let (mut width, mut height) = ((PAGE_WIDTH * factor) as i32, (PAGE_HEIGHT * factor) as i32);
        let mut x = 0;
        let mut y = 0;
        if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            let work = info.rcWork;
            width = width.min(work.right - work.left);
            height = height.min(work.bottom - work.top);
            x = work.left + ((work.right - work.left) - width) / 2;
            y = work.top + ((work.bottom - work.top) - height) / 2;
        }
        unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    fn focus_first(&self) {
        if let Some(item) =
            self.state
                .items
                .iter()
                .zip(self.state.plan.all())
                .find(|(item, control)| {
                    control.kind.focusable() && unsafe { IsWindowEnabled(item.control) } != 0
                })
        {
            unsafe { SetFocus(item.0.control) };
        }
    }

    #[must_use]
    pub fn hwnd(&self) -> HWND {
        self.state.hwnd
    }

    #[must_use]
    pub fn alive(&self) -> bool {
        self.state.alive
    }

    /// Brings the window forward.
    pub fn activate(&self) {
        unsafe {
            if IsIconic(self.state.hwnd) != 0 {
                ShowWindow(self.state.hwnd, SW_SHOWNORMAL);
            }
            SetForegroundWindow(self.state.hwnd);
        }
    }

    /// The plan currently rendered.
    #[must_use]
    pub fn plan(&self) -> &PagePlan {
        &self.state.plan
    }

    /// The native handles of the control with `id`: (label, control, help).
    #[must_use]
    pub fn handles(&self, id: &str) -> Option<(HWND, HWND, HWND)> {
        self.state
            .items
            .iter()
            .find(|item| item.id == id)
            .map(|item| (item.label, item.control, item.help))
    }

    /// The window's current DPI.
    #[must_use]
    pub fn dpi(&self) -> u32 {
        self.state.dpi
    }

    /// The content viewport window.
    #[must_use]
    pub fn viewport(&self) -> HWND {
        self.state.viewport
    }

    /// Test and diagnostics hook: pretend the window moved to a monitor of `dpi`.
    pub fn simulate_dpi(&mut self, dpi: u32) {
        let state = &mut *self.state;
        state.dpi = dpi.max(96);
        unsafe {
            replace_fonts(state);
            relayout(state);
        }
    }

    pub fn take_events(&mut self) -> Vec<UiEvent> {
        self.state.events.drain(..).collect()
    }

    pub fn take_environment_change(&mut self) -> bool {
        std::mem::take(&mut self.state.env_changed)
    }

    /// New palette, scale or focus outline: rebuild brushes and fonts and re-lay out.
    pub fn set_environment(&mut self, env: &Environment) {
        let state = &mut *self.state;
        if state.env == *env {
            return;
        }
        state.env = env.clone();
        unsafe {
            DeleteObject(state.brush as HGDIOBJ);
            DeleteObject(state.focus_brush as HGDIOBJ);
            state.brush = CreateSolidBrush(rgb(env.palette.background));
            state.focus_brush = CreateSolidBrush(rgb(env.palette.focus));
        }
        unsafe {
            replace_fonts(state);
            relayout(state);
            RedrawWindow(
                state.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    /// Dispatches this window's queued messages (bounded per call).
    pub fn pump(&mut self, editor_shortcuts: bool) {
        let hwnd = self.state.hwnd;
        for _ in 0..256 {
            let mut message = MSG::default();
            if unsafe { PeekMessageW(&mut message, hwnd, 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            if self.pre_translate(&message, editor_shortcuts) {
                continue;
            }
            unsafe {
                if IsDialogMessageW(hwnd, &message) != 0 {
                    continue;
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if self.state.alive {
            unsafe { track_focus(&mut self.state) };
        }
    }

    fn pre_translate(&mut self, message: &MSG, editor_shortcuts: bool) -> bool {
        if message.message != WM_KEYDOWN {
            return false;
        }
        let focus = unsafe { GetFocus() };
        let key = message.wParam as u16;
        let state = &mut *self.state;
        if key == VK_RETURN
            && let Some(index) = state.item_for(focus)
            && let Some(WidgetKind::List { .. }) = state.controls().get(index).map(|c| &c.kind)
        {
            let selected = send(focus, LB_GETCURSEL, 0, 0);
            if selected >= 0 {
                let id = state.items[index].id.clone();
                state
                    .events
                    .push_back(UiEvent::ListActivate(id, selected as usize));
            }
            return true;
        }
        if !editor_shortcuts || unsafe { GetKeyState(i32::from(VK_CONTROL)) } >= 0 {
            return false;
        }
        if class_name(focus).eq_ignore_ascii_case("edit") {
            return false;
        }
        let shift = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
        let chord = match (key, shift) {
            (0x5A, false) => "Ctrl+Z",
            (0x5A, true) => "Ctrl+Shift+Z",
            (0x59, _) => "Ctrl+Y",
            (0x50, _) => "Ctrl+P",
            (VK_RETURN, _) => "Ctrl+Enter",
            (0x52, true) => "Ctrl+Shift+R",
            (VK_OEM_PERIOD, true) => "Ctrl+Shift+Period",
            (0x45, _) => "Ctrl+E",
            _ => return false,
        };
        state.events.push_back(UiEvent::Shortcut(chord));
        true
    }

    /// Renders a new plan: updated in place when its structure is unchanged, else rebuilt.
    /// Focus stays on the same control id; a new modal takes focus and returns it on close.
    pub fn apply_plan(&mut self, plan: PagePlan) {
        let state = &mut *self.state;
        let old_modal = state.plan.modal().cloned();
        let same = state.plan.all().count() == plan.all().count()
            && state
                .plan
                .all()
                .zip(plan.all())
                .all(|(a, b)| a.id == b.id && a.kind.same_shape(&b.kind));
        set_text(state.hwnd, &plan.title);
        state.plan = plan;
        unsafe {
            if same {
                update_in_place(state);
                relayout(state);
            } else {
                build(state);
            }
        }
        let new_modal = state.plan.modal().cloned();
        let target = match (&old_modal, &new_modal) {
            (None, Some(modal)) => match &modal.kind {
                WidgetKind::ModalGroup { members, .. } => members.first().cloned(),
                _ => None,
            },
            (Some(modal), None) => match &modal.kind {
                WidgetKind::ModalGroup {
                    restores_focus_to, ..
                } => restores_focus_to.clone(),
                _ => None,
            },
            _ => state.focus_id.clone(),
        };
        let active = unsafe { GetActiveWindow() } == state.hwnd;
        if let Some(target) = target {
            state.focus_id = Some(target.clone());
            if active {
                unsafe { focus_id(state, &target) };
            }
        }
        if active {
            let focus = unsafe { GetFocus() };
            if focus.is_null() || unsafe { IsWindowEnabled(focus) } == 0 {
                unsafe { focus_next_enabled(state) };
            }
        }
    }
}

impl Drop for PageWindow {
    fn drop(&mut self) {
        let state = &mut *self.state;
        if state.alive && !state.hwnd.is_null() {
            unsafe { DestroyWindow(state.hwnd) };
        }
        unsafe {
            DeleteObject(state.brush as HGDIOBJ);
            DeleteObject(state.focus_brush as HGDIOBJ);
        }
    }
}

unsafe fn focus_id(state: &mut WindowState, id: &str) {
    if let Some(item) = state.items.iter().find(|item| item.id == id)
        && unsafe { IsWindowEnabled(item.control) } != 0
    {
        unsafe { SetFocus(item.control) };
    }
}

unsafe fn focus_next_enabled(state: &mut WindowState) {
    let controls: Vec<(HWND, bool)> = state
        .items
        .iter()
        .zip(state.plan.all())
        .map(|(item, control)| (item.control, control.kind.focusable()))
        .collect();
    for (hwnd, focusable) in controls {
        if focusable && unsafe { IsWindowEnabled(hwnd) } != 0 {
            unsafe { SetFocus(hwnd) };
            return;
        }
    }
}

unsafe fn track_focus(state: &mut WindowState) {
    let focus = unsafe { GetFocus() };
    if focus != state.focus {
        state.focus = focus;
        if let Some(index) = state.item_for(focus) {
            state.focus_id = Some(state.items[index].id.clone());
            unsafe { reveal(state, index) };
        }
        unsafe {
            InvalidateRect(state.viewport, null(), 1);
            InvalidateRect(state.hwnd, null(), 1);
        }
    }
    // Report list viewports (first visible entry and visible count).
    let factor = state.scale().factor();
    #[allow(clippy::cast_possible_truncation)]
    let row = ((LIST_ROW * factor) as i32).max(1);
    for item in &mut state.items {
        if class_name(item.control) != "ListBox" {
            continue;
        }
        let first = send(item.control, LB_GETTOPINDEX, 0, 0).max(0) as usize;
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(item.control, &mut client) };
        let visible = (((client.bottom - client.top) + row - 1) / row).max(1) as usize;
        if item.list_view != Some((first, visible)) {
            item.list_view = Some((first, visible));
            state
                .events
                .push_back(UiEvent::ListViewport(item.id.clone(), first, visible));
        }
    }
}

unsafe fn destroy_items(state: &mut WindowState) {
    for item in state.items.drain(..) {
        for hwnd in [item.label, item.control, item.buddy, item.help] {
            if !hwnd.is_null() {
                unsafe { DestroyWindow(hwnd) };
            }
        }
    }
    for hwnd in [state.more, state.actions_help] {
        if !hwnd.is_null() {
            unsafe { DestroyWindow(hwnd) };
        }
    }
    state.more = null_mut();
    state.actions_help = null_mut();
}

/// (Re)creates every native control in plan order.
unsafe fn build(state: &mut WindowState) {
    let _dpi = DpiScope::new();
    state.building = true;
    unsafe { destroy_items(state) };
    let content = state.plan.controls.len();
    let controls: Vec<PlannedControl> = state.plan.all().cloned().collect();
    for (index, control) in controls.iter().enumerate() {
        let parent = if index < content {
            state.viewport
        } else {
            state.hwnd
        };
        let id = BASE_ID + index;
        let label = if control.kind.labelled_by_preceding_static() {
            create_child(parent, "STATIC", &control.name, SS_LEFT | SS_NOPREFIX, 0)
        } else {
            null_mut()
        };
        let tab = if control.kind.focusable() {
            WS_TABSTOP
        } else {
            0
        };
        let (hwnd, buddy) = match &control.kind {
            WidgetKind::Heading | WidgetKind::Text | WidgetKind::Status => (
                create_child(
                    parent,
                    "STATIC",
                    &control.window_text(),
                    SS_LEFT | SS_NOPREFIX,
                    id,
                ),
                null_mut(),
            ),
            WidgetKind::Preview { .. } => (
                create_child(parent, "STATIC", &control.name, SS_OWNERDRAW, id),
                null_mut(),
            ),
            WidgetKind::Button => (
                create_child(
                    parent,
                    "BUTTON",
                    &control.name,
                    tab | (BS_PUSHBUTTON | BS_MULTILINE) as u32,
                    id,
                ),
                null_mut(),
            ),
            WidgetKind::Toggle { checked } => {
                let hwnd = create_child(
                    parent,
                    "BUTTON",
                    &control.name,
                    tab | (BS_AUTOCHECKBOX | BS_MULTILINE) as u32,
                    id,
                );
                send(
                    hwnd,
                    BM_SETCHECK,
                    if *checked { BST_CHECKED } else { BST_UNCHECKED } as usize,
                    0,
                );
                (hwnd, null_mut())
            }
            WidgetKind::ModalGroup { .. } => (
                create_child(parent, "BUTTON", &control.name, BS_GROUPBOX as u32, id),
                null_mut(),
            ),
            WidgetKind::Choice { options, selected } => {
                let hwnd = create_child(
                    parent,
                    "COMBOBOX",
                    "",
                    tab | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                    id,
                );
                for option in options {
                    let text = wide(option);
                    send(hwnd, CB_ADDSTRING, 0, text.as_ptr() as isize);
                }
                send(hwnd, CB_SETCURSEL, selected.unwrap_or(usize::MAX), 0);
                (hwnd, null_mut())
            }
            WidgetKind::Slider { scale, position } => {
                let class = String::from_utf16_lossy(unsafe {
                    std::slice::from_raw_parts(TRACKBAR_CLASSW, wcslen(TRACKBAR_CLASSW))
                });
                let hwnd = create_child(parent, &class, "", tab | TBS_HORZ, id);
                send(hwnd, TBM_SETRANGEMIN, 0, 0);
                send(hwnd, TBM_SETRANGEMAX, 1, scale.steps as isize);
                send(hwnd, TBM_SETLINESIZE, 0, 1);
                send(hwnd, TBM_SETPAGESIZE, 0, (scale.steps / 10).max(1) as isize);
                send(hwnd, TBM_SETPOS, 1, *position as isize);
                (hwnd, null_mut())
            }
            WidgetKind::NumberEntry | WidgetKind::TextEntry => {
                let hwnd = create_child(
                    parent,
                    "EDIT",
                    &control.window_text(),
                    tab | WS_BORDER | ES_AUTOHSCROLL as u32,
                    id,
                );
                let buddy = if control.kind == WidgetKind::NumberEntry {
                    let class = String::from_utf16_lossy(unsafe {
                        std::slice::from_raw_parts(UPDOWN_CLASSW, wcslen(UPDOWN_CLASSW))
                    });
                    let updown = create_child(
                        parent,
                        &class,
                        "",
                        UDS_ALIGNRIGHT | UDS_ARROWKEYS | UDS_NOTHOUSANDS,
                        0,
                    );
                    send(updown, UDM_SETRANGE32, 0, 100);
                    send(updown, UDM_SETPOS32, 0, 50);
                    send(updown, UDM_SETBUDDY, hwnd as usize, 0);
                    updown
                } else {
                    null_mut()
                };
                (hwnd, buddy)
            }
            WidgetKind::List { entries, selected } => {
                let hwnd = create_child(
                    parent,
                    "LISTBOX",
                    "",
                    tab | WS_VSCROLL
                        | WS_BORDER
                        | (LBS_NOTIFY | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT)
                            as u32,
                    id,
                );
                for entry in entries {
                    let text = wide(&entry.text);
                    send(hwnd, LB_ADDSTRING, 0, text.as_ptr() as isize);
                }
                send(hwnd, LB_SETCURSEL, selected.unwrap_or(usize::MAX), 0);
                (hwnd, null_mut())
            }
        };
        unsafe { EnableWindow(hwnd, i32::from(control.enabled)) };
        if !buddy.is_null() {
            unsafe { EnableWindow(buddy, i32::from(control.enabled)) };
        }
        let help = create_child(
            parent,
            "STATIC",
            control.help.as_deref().unwrap_or(""),
            SS_LEFT | SS_NOPREFIX,
            0,
        );
        state.items.push(NativeItem {
            id: control.id.clone(),
            label,
            control: hwnd,
            buddy,
            help,
            list_view: None,
        });
    }
    state.more = create_child(
        state.hwnd,
        "BUTTON",
        "More actions",
        WS_TABSTOP | BS_PUSHBUTTON as u32,
        MORE_ID,
    );
    state.actions_help = create_child(state.viewport, "STATIC", "", SS_LEFT | SS_NOPREFIX, 0);
    unsafe {
        apply_fonts(state);
        relayout(state);
    }
    state.building = false;
}

fn wcslen(text: *const u16) -> usize {
    let mut length = 0;
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    length
}

/// Swaps in fonts for the current DPI and UI scale; the old fonts are deleted only after every
/// control has the new ones.
unsafe fn replace_fonts(state: &mut WindowState) {
    let old = std::mem::replace(&mut state.fonts, Fonts::new(state.dpi, state.env.ui_scale));
    unsafe { apply_fonts(state) };
    drop(old);
}

unsafe fn apply_fonts(state: &WindowState) {
    let controls: Vec<&PlannedControl> = state.plan.all().collect();
    for (item, control) in state.items.iter().zip(controls) {
        let font = if matches!(
            control.kind,
            WidgetKind::Heading | WidgetKind::ModalGroup { .. }
        ) {
            state.fonts.heading
        } else {
            state.fonts.normal
        };
        for hwnd in [item.label, item.control, item.help] {
            if !hwnd.is_null() {
                send(hwnd, WM_SETFONT, font as usize, 1);
            }
        }
    }
    for hwnd in [state.more, state.actions_help] {
        if !hwnd.is_null() {
            send(hwnd, WM_SETFONT, state.fonts.normal as usize, 1);
        }
    }
}

unsafe fn update_in_place(state: &mut WindowState) {
    state.building = true;
    let focus = unsafe { GetFocus() };
    let controls: Vec<PlannedControl> = state.plan.all().cloned().collect();
    for (item, control) in state.items.iter().zip(&controls) {
        set_text(item.label, &control.name);
        match &control.kind {
            WidgetKind::NumberEntry | WidgetKind::TextEntry => {
                if item.control != focus {
                    set_text(item.control, &control.window_text());
                }
            }
            WidgetKind::Choice { selected, .. } => {
                let current = send(item.control, CB_GETCURSEL, 0, 0);
                let wanted = selected.map_or(-1, |s| s as isize);
                if current != wanted {
                    send(item.control, CB_SETCURSEL, wanted as usize, 0);
                }
            }
            WidgetKind::Toggle { checked } => {
                send(
                    item.control,
                    BM_SETCHECK,
                    if *checked { BST_CHECKED } else { BST_UNCHECKED } as usize,
                    0,
                );
                set_text(item.control, &control.name);
            }
            WidgetKind::Slider { position, .. } => {
                if send(item.control, TBM_GETPOS, 0, 0) != *position as isize {
                    send(item.control, TBM_SETPOS, 1, *position as isize);
                }
            }
            WidgetKind::List { entries, selected } => {
                for (index, entry) in entries.iter().enumerate() {
                    let mut buffer = vec![0_u16; 1024];
                    let length = send(
                        item.control,
                        windows_sys::Win32::UI::WindowsAndMessaging::LB_GETTEXTLEN,
                        index,
                        0,
                    );
                    let current = if (0..1024).contains(&length) {
                        send(
                            item.control,
                            windows_sys::Win32::UI::WindowsAndMessaging::LB_GETTEXT,
                            index,
                            buffer.as_mut_ptr() as isize,
                        );
                        String::from_utf16_lossy(&buffer[..length as usize])
                    } else {
                        String::new()
                    };
                    if current != entry.text {
                        let text = wide(&entry.text);
                        send(item.control, LB_DELETESTRING, index, 0);
                        send(item.control, LB_INSERTSTRING, index, text.as_ptr() as isize);
                    }
                }
                let wanted = selected.map_or(-1, |s| s as isize);
                if send(item.control, LB_GETCURSEL, 0, 0) != wanted {
                    send(item.control, LB_SETCURSEL, wanted as usize, 0);
                }
                unsafe { InvalidateRect(item.control, null(), 1) };
            }
            WidgetKind::Preview { .. } => unsafe {
                InvalidateRect(item.control, null(), 1);
            },
            _ => set_text(item.control, &control.window_text()),
        }
        unsafe { EnableWindow(item.control, i32::from(control.enabled)) };
        if !item.buddy.is_null() {
            unsafe { EnableWindow(item.buddy, i32::from(control.enabled)) };
        }
        set_text(item.help, control.help.as_deref().unwrap_or(""));
    }
    state.building = false;
}

fn measure_text(font: HFONT, text: &str, width: i32) -> i32 {
    if text.is_empty() {
        return 0;
    }
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let previous = SelectObject(dc, font as HGDIOBJ);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width.max(1),
            bottom: 0,
        };
        let text = text.encode_utf16().collect::<Vec<_>>();
        DrawTextW(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut rect,
            DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
        );
        SelectObject(dc, previous);
        DeleteDC(dc);
        rect.bottom - rect.top
    }
}

fn place(hwnd: HWND, rect: PixelRect, offset_y: i32, extra_height: i32) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            rect.x,
            rect.y - offset_y,
            rect.width.max(1),
            (rect.height + extra_height).max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Lays the plan out for the current client size, DPI and UI scale and positions everything.
unsafe fn relayout(state: &mut WindowState) {
    let mut client: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(state.hwnd, &mut client) } == 0 {
        return;
    }
    let width = client.right - client.left;
    let height = client.bottom - client.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let scrollbar = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, state.dpi) };
    let scale = state.scale();
    let factor = scale.factor();
    let (normal, heading) = (state.fonts.normal, state.fonts.heading);
    let measure = move |text: &str, w: i32, is_heading: bool| {
        measure_text(if is_heading { heading } else { normal }, text, w)
    };
    let Ok(laid) = layout(&state.plan, width - scrollbar, height, scale, &measure) else {
        return;
    };
    // Disabled actions explain themselves in a line at the end of the content.
    let action_help: Vec<String> = state
        .plan
        .actions
        .iter()
        .filter(|action| !action.enabled)
        .filter_map(|action| {
            action
                .help
                .as_ref()
                .map(|help| format!("{} is unavailable: {help}", action.name))
        })
        .collect();
    let action_help = action_help.join("\n");
    #[allow(clippy::cast_possible_truncation)]
    let margin = (14.0 * factor) as i32;
    let column = (width - scrollbar - 2 * margin).max(1);
    let help_height = measure_text(normal, &action_help, column);
    let extent = laid.content_height + help_height;
    let viewport_height = laid.viewport_height;
    state.scroll_y = state.scroll_y.clamp(0, (extent - viewport_height).max(0));
    let scroll_y = state.scroll_y;
    unsafe {
        SetWindowPos(
            state.viewport,
            null_mut(),
            0,
            0,
            width,
            viewport_height.max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let info = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: (extent - 1).max(0),
            nPage: viewport_height.max(0) as u32,
            nPos: scroll_y,
            nTrackPos: 0,
        };
        SetScrollInfo(state.viewport, SB_VERT, &info, 1);
    }
    #[allow(clippy::cast_possible_truncation)]
    let dropdown = (DROPDOWN * factor) as i32;
    #[allow(clippy::cast_possible_truncation)]
    let row = ((LIST_ROW * factor) as i32).max(1);
    let content = state.plan.controls.len();
    for (index, item) in state.items.iter().enumerate() {
        if index < content {
            let placed = laid.content[index];
            if let Some(label) = placed.label {
                place(item.label, label, scroll_y, 0);
            }
            let extra = if class_name(item.control) == "ComboBox" {
                dropdown
            } else {
                0
            };
            place(item.control, placed.control, scroll_y, extra);
            if !item.buddy.is_null() {
                send(item.buddy, UDM_SETBUDDY, item.control as usize, 0);
            }
            if class_name(item.control) == "ListBox" {
                send(item.control, LB_SETITEMHEIGHT, 0, row as isize);
            }
            match placed.help {
                Some(help) => {
                    place(item.help, help, scroll_y, 0);
                    unsafe { ShowWindow(item.help, SW_SHOWNA) };
                }
                None => unsafe {
                    ShowWindow(item.help, SW_HIDE);
                },
            }
        } else {
            unsafe { ShowWindow(item.help, SW_HIDE) };
            match laid.actions.get(index - content).copied().flatten() {
                Some(rect) => {
                    place(item.control, rect, 0, 0);
                    unsafe { ShowWindow(item.control, SW_SHOWNA) };
                }
                None => unsafe {
                    ShowWindow(item.control, SW_HIDE);
                },
            }
        }
    }
    match laid.more_actions {
        Some(rect) => {
            place(state.more, rect, 0, 0);
            unsafe { ShowWindow(state.more, SW_SHOWNA) };
        }
        None => unsafe {
            ShowWindow(state.more, SW_HIDE);
        },
    }
    set_text(state.actions_help, &action_help);
    place(
        state.actions_help,
        PixelRect {
            x: margin,
            y: laid.content_height,
            width: column,
            height: help_height.max(1),
        },
        scroll_y,
        0,
    );
    state.layout = Some(laid);
    unsafe {
        InvalidateRect(state.viewport, null(), 1);
        InvalidateRect(state.hwnd, null(), 1);
    }
}

/// Scrolls the viewport so item `index` (label, control and help) is visible.
unsafe fn reveal(state: &mut WindowState, index: usize) {
    let Some(laid) = state.layout.as_ref() else {
        return;
    };
    let Some(placed) = laid.content.get(index) else {
        return;
    };
    let top = placed.label.map_or(placed.control.y, |label| label.y);
    let bottom = placed
        .help
        .map_or(placed.control.bottom(), |help| help.bottom());
    let viewport = laid.viewport_height;
    let mut scroll = state.scroll_y;
    if top < scroll {
        scroll = top;
    } else if bottom > scroll + viewport {
        scroll = (bottom - viewport).min(top);
    }
    if scroll != state.scroll_y {
        state.scroll_y = scroll;
        unsafe { relayout(state) };
    }
}

unsafe fn scroll_by(state: &mut WindowState, delta: i32) {
    state.scroll_y = state.scroll_y.saturating_add(delta).max(0);
    unsafe { relayout(state) };
}

fn state_of(hwnd: HWND) -> *mut WindowState {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState }
}

unsafe fn fill(dc: HDC, rect: &RECT, color: [u8; 3]) {
    unsafe {
        let brush = CreateSolidBrush(rgb(color));
        FillRect(dc, rect, brush);
        DeleteObject(brush as HGDIOBJ);
    }
}

/// Draws an ASCII thumbnail into `area`, one monospace cell per character.
unsafe fn draw_thumbnail(
    dc: HDC,
    area: RECT,
    thumbnail: Option<&AsciiThumbnail>,
    palette: &Palette,
    placeholder: &str,
    text_font: HFONT,
) {
    unsafe {
        fill(dc, &area, palette.thumbnail_background);
        let width = area.right - area.left;
        let height = area.bottom - area.top;
        let Some(thumbnail) = thumbnail else {
            // Neutral placeholder: a frame and words, never colour alone.
            let previous = SelectObject(dc, text_font as HGDIOBJ);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(
                dc,
                rgb(if palette.artwork_colors {
                    [200, 200, 200]
                } else {
                    palette.text
                }),
            );
            let mut rect = area;
            let text: Vec<u16> = placeholder.encode_utf16().collect();
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                &mut rect,
                DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(dc, previous);
            return;
        };
        let cell_h = (height / thumbnail.rows as i32).max(4);
        let mut font: LOGFONTW = std::mem::zeroed();
        font.lfHeight = -cell_h;
        for (slot, unit) in font.lfFaceName.iter_mut().zip("Consolas".encode_utf16()) {
            *slot = unit;
        }
        let mono = CreateFontIndirectW(&font);
        let previous = SelectObject(dc, mono as HGDIOBJ);
        let mut metrics: TEXTMETRICW = std::mem::zeroed();
        GetTextMetricsW(dc, &mut metrics);
        let cell_w = metrics.tmAveCharWidth.max(1);
        let grid_w = cell_w * thumbnail.columns as i32;
        let left = area.left + ((width - grid_w) / 2).max(0);
        SetBkMode(dc, TRANSPARENT as i32);
        for row in 0..thumbnail.rows {
            let y = area.top + row as i32 * cell_h;
            let start = row * thumbnail.columns;
            let mut column = 0;
            while column < thumbnail.columns {
                let color = thumbnail.colors[start + column];
                let mut end = column + 1;
                while end < thumbnail.columns
                    && (!palette.artwork_colors || thumbnail.colors[start + end] == color)
                {
                    end += 1;
                }
                let run: Vec<u16> = thumbnail.characters[start + column..start + end]
                    .iter()
                    .map(|c| *c as u16)
                    .collect();
                SetTextColor(
                    dc,
                    rgb(if palette.artwork_colors {
                        color
                    } else {
                        palette.text
                    }),
                );
                TextOutW(
                    dc,
                    left + column as i32 * cell_w,
                    y,
                    run.as_ptr(),
                    run.len() as i32,
                );
                column = end;
            }
        }
        SelectObject(dc, previous);
        DeleteObject(mono as HGDIOBJ);
    }
}

unsafe fn draw_item(state: &WindowState, draw: &DRAWITEMSTRUCT) {
    let Some(index) = (draw.CtlID as usize).checked_sub(BASE_ID) else {
        return;
    };
    let Some(control) = state.plan.all().nth(index) else {
        return;
    };
    let palette = state.env.palette;
    let dc = draw.hDC;
    let rect = draw.rcItem;
    let factor = state.scale().factor();
    #[allow(clippy::cast_possible_truncation)]
    let pad = (6.0 * factor) as i32;
    unsafe {
        match (&control.kind, draw.CtlType) {
            (WidgetKind::Preview { thumbnail }, ODT_STATIC) => {
                draw_thumbnail(
                    dc,
                    rect,
                    thumbnail.as_deref(),
                    &palette,
                    "No preview",
                    state.fonts.normal,
                );
            }
            (WidgetKind::List { entries, .. }, ODT_LISTBOX) => {
                let Some(entry) = entries.get(draw.itemID as usize) else {
                    fill(dc, &rect, palette.background);
                    return;
                };
                let selected = draw.itemState & ODS_SELECTED != 0;
                fill(dc, &rect, palette.background);
                let has_thumbnail_area = entries.iter().any(|_| true);
                let thumb_width = if has_thumbnail_area {
                    ((rect.right - rect.left) * 2 / 5).max(1)
                } else {
                    0
                };
                let thumb = RECT {
                    left: rect.left + pad,
                    top: rect.top + pad,
                    right: rect.left + pad + thumb_width,
                    bottom: rect.bottom - pad,
                };
                draw_thumbnail(
                    dc,
                    thumb,
                    entry.thumbnail.as_deref(),
                    &palette,
                    "Still image not loaded",
                    state.fonts.normal,
                );
                let previous = SelectObject(dc, state.fonts.normal as HGDIOBJ);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, rgb(palette.text));
                let mut text_rect = RECT {
                    left: thumb.right + pad,
                    top: rect.top + pad,
                    right: rect.right - pad,
                    bottom: rect.bottom - pad,
                };
                let mut label = entry.text.clone();
                if selected {
                    // Selection is stated in words and with a frame, not by colour alone.
                    label = format!("Selected: {label}");
                }
                let text: Vec<u16> = label.encode_utf16().collect();
                DrawTextW(
                    dc,
                    text.as_ptr(),
                    text.len() as i32,
                    &mut text_rect,
                    DT_WORDBREAK | DT_NOPREFIX,
                );
                SelectObject(dc, previous);
                if selected {
                    let width =
                        ((f64::from(state.env.focus_outline) * factor).round() as i32).max(1);
                    frame(dc, rect, width, palette.focus);
                }
                if draw.itemState & ODS_FOCUS != 0 {
                    let mut focus = rect;
                    focus.left += 1;
                    focus.top += 1;
                    focus.right -= 1;
                    focus.bottom -= 1;
                    DrawFocusRect(dc, &focus);
                }
            }
            _ => {}
        }
    }
}

unsafe fn frame(dc: HDC, rect: RECT, width: i32, color: [u8; 3]) {
    let strips = [
        RECT {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.top + width,
        },
        RECT {
            left: rect.left,
            top: rect.bottom - width,
            right: rect.right,
            bottom: rect.bottom,
        },
        RECT {
            left: rect.left,
            top: rect.top,
            right: rect.left + width,
            bottom: rect.bottom,
        },
        RECT {
            left: rect.right - width,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        },
    ];
    for strip in strips {
        unsafe { fill(dc, &strip, color) };
    }
}

/// Paints the background and the focus ring around the focused control when it is a child of
/// `hwnd`. The ring is thicker in high contrast ([`Environment::focus_outline`]).
unsafe fn paint(state: &WindowState, hwnd: HWND) {
    unsafe {
        let mut paint: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(hwnd, &mut paint);
        let focus = GetFocus();
        if !focus.is_null() && GetParent(focus) == hwnd && state.item_for(focus).is_some() {
            let mut rect: RECT = std::mem::zeroed();
            GetWindowRect(focus, &mut rect);
            let mut points = [
                POINT {
                    x: rect.left,
                    y: rect.top,
                },
                POINT {
                    x: rect.right,
                    y: rect.bottom,
                },
            ];
            MapWindowPoints(null_mut(), hwnd, points.as_mut_ptr(), 2);
            let factor = state.scale().factor();
            #[allow(clippy::cast_possible_truncation)]
            let width = ((f64::from(state.env.focus_outline) * factor).round() as i32).max(1);
            let gap = 2;
            let ring = RECT {
                left: points[0].x - gap - width,
                top: points[0].y - gap - width,
                right: points[1].x + gap + width,
                bottom: points[1].y + gap + width,
            };
            frame(dc, ring, width, state.env.palette.focus);
        }
        EndPaint(hwnd, &paint);
    }
}

unsafe fn more_actions_menu(state: &mut WindowState) {
    let Some(laid) = state.layout.as_ref() else {
        return;
    };
    let content = state.plan.controls.len();
    let hidden: Vec<(usize, PlannedControl)> = state
        .plan
        .actions
        .iter()
        .enumerate()
        .filter(|(index, _)| laid.actions.get(*index).copied().flatten().is_none())
        .map(|(index, action)| (index, action.clone()))
        .collect();
    unsafe {
        let menu = CreatePopupMenu();
        for (index, action) in &hidden {
            let text = wide(&action.name);
            AppendMenuW(
                menu,
                MF_STRING | if action.enabled { 0 } else { MF_GRAYED },
                BASE_ID + content + index,
                text.as_ptr(),
            );
        }
        let mut rect: RECT = std::mem::zeroed();
        GetWindowRect(state.more, &mut rect);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD,
            rect.left,
            rect.bottom,
            0,
            state.hwnd,
            null(),
        );
        DestroyMenu(menu);
        if chosen > 0
            && let Some(index) = (chosen as usize).checked_sub(BASE_ID + content)
            && let Some(action) = state.plan.actions.get(index)
            && action.enabled
        {
            state.events.push_back(UiEvent::Activate(action.id.clone()));
        }
    }
}

unsafe fn command(state: &mut WindowState, wparam: WPARAM, lparam: LPARAM) {
    let id = wparam & 0xffff;
    let code = ((wparam >> 16) & 0xffff) as u32;
    if state.building {
        return;
    }
    if id == IDCANCEL as usize && lparam == 0 {
        state.events.push_back(UiEvent::Escape);
        return;
    }
    if id == IDCANCEL as usize {
        state.events.push_back(UiEvent::Escape);
        return;
    }
    if id == IDOK as usize {
        // Enter: commit an entry, activate a list entry or press the focused button.
        let focus = unsafe { GetFocus() };
        if let Some(index) = state.item_for(focus) {
            let control = state.plan.all().nth(index).cloned();
            match control.map(|c| c.kind) {
                Some(WidgetKind::NumberEntry | WidgetKind::TextEntry) => {
                    let text = window_text(state.items[index].control);
                    state
                        .events
                        .push_back(UiEvent::Commit(state.items[index].id.clone(), text));
                }
                Some(WidgetKind::Button) => {
                    state
                        .events
                        .push_back(UiEvent::Activate(state.items[index].id.clone()));
                }
                _ => {}
            }
        }
        return;
    }
    if id == MORE_ID && code == BN_CLICKED {
        unsafe { more_actions_menu(state) };
        return;
    }
    let Some(index) = id.checked_sub(BASE_ID) else {
        return;
    };
    let Some(control) = state.plan.all().nth(index).cloned() else {
        return;
    };
    let hwnd = state.items[index].control;
    let event = match (&control.kind, code) {
        (WidgetKind::Button, BN_CLICKED) => Some(UiEvent::Activate(control.id)),
        (WidgetKind::Toggle { .. }, BN_CLICKED) => Some(UiEvent::Toggle(
            control.id,
            send(hwnd, BM_GETCHECK, 0, 0) == BST_CHECKED as isize,
        )),
        (WidgetKind::Choice { .. }, CBN_SELCHANGE) => {
            let selected = send(hwnd, CB_GETCURSEL, 0, 0);
            (selected >= 0).then_some(UiEvent::Choose(control.id, selected as usize))
        }
        (WidgetKind::NumberEntry | WidgetKind::TextEntry, EN_KILLFOCUS) => {
            Some(UiEvent::Commit(control.id, window_text(hwnd)))
        }
        (WidgetKind::List { .. }, LBN_SELCHANGE) => {
            let selected = send(hwnd, LB_GETCURSEL, 0, 0);
            (selected >= 0).then_some(UiEvent::ListSelect(control.id, selected as usize))
        }
        (WidgetKind::List { .. }, LBN_DBLCLK) => {
            let selected = send(hwnd, LB_GETCURSEL, 0, 0);
            (selected >= 0).then_some(UiEvent::ListActivate(control.id, selected as usize))
        }
        _ => None,
    };
    if let Some(event) = event {
        state.events.push_back(event);
    }
}

unsafe extern "system" fn page_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize) };
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let pointer = state_of(hwnd);
    if pointer.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // SAFETY: the state box outlives both windows; it is cleared on WM_NCDESTROY.
    let state = unsafe { &mut *pointer };
    let is_page = state.hwnd.is_null() || hwnd == state.hwnd;
    match message {
        WM_SIZE if is_page && !state.hwnd.is_null() => {
            unsafe { relayout(state) };
            0
        }
        WM_GETMINMAXINFO if is_page => {
            let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
            let factor = f64::from(state.dpi) / 96.0 * state.env.ui_scale.max(1.0);
            #[allow(clippy::cast_possible_truncation)]
            {
                info.ptMinTrackSize.x = (MIN_WIDTH * factor) as i32;
                info.ptMinTrackSize.y = (MIN_HEIGHT * factor) as i32;
            }
            0
        }
        WM_DPICHANGED if is_page => {
            state.dpi = ((wparam >> 16) & 0xffff) as u32;
            let suggested = unsafe { &*(lparam as *const RECT) };
            unsafe {
                replace_fonts(state);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                relayout(state);
            }
            0
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE if is_page => {
            state.env_changed = true;
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_ERASEBKGND => {
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            unsafe {
                GetClientRect(hwnd, &mut rect);
                FillRect(wparam as HDC, &rect, state.brush);
            }
            1
        }
        WM_PAINT => {
            unsafe { paint(state, hwnd) };
            0
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
            let dc = wparam as HDC;
            let enabled = unsafe { IsWindowEnabled(lparam as HWND) } != 0;
            let palette = state.env.palette;
            unsafe {
                SetTextColor(
                    dc,
                    rgb(if enabled {
                        palette.text
                    } else {
                        palette.disabled_text
                    }),
                );
                SetBkColor(dc, rgb(palette.background));
            }
            state.brush as LRESULT
        }
        WM_COMMAND => {
            unsafe { command(state, wparam, lparam) };
            0
        }
        WM_NOTIFY => {
            let header = unsafe { &*(lparam as *const NMHDR) };
            if header.code == UDN_DELTAPOS
                && let Some(index) = state.item_for(header.hwndFrom)
            {
                let updown = unsafe { &*(lparam as *const NMUPDOWN) };
                let id = state.items[index].id.clone();
                state
                    .events
                    .push_back(UiEvent::Step(id, updown.iDelta.signum()));
                // Keep the buddy text: the model owns the value.
                return 1;
            }
            0
        }
        WM_HSCROLL if lparam != 0 => {
            let code = (wparam & 0xffff) as u32;
            let trackbar = lparam as HWND;
            if code != TB_THUMBTRACK
                && !state.building
                && let Some(index) = state.item_for(trackbar)
            {
                let position = send(trackbar, TBM_GETPOS, 0, 0) as i32;
                let id = state.items[index].id.clone();
                state.events.push_back(UiEvent::Slide(id, position));
            }
            0
        }
        WM_VSCROLL if lparam == 0 && hwnd == state.viewport => {
            let page = state.layout.as_ref().map_or(100, |l| l.viewport_height);
            let line = (24.0 * state.scale().factor()) as i32;
            let request = (wparam & 0xffff) as i32;
            let position = ((wparam >> 16) & 0xffff) as i32;
            unsafe {
                match request {
                    0 => scroll_by(state, -line),
                    1 => scroll_by(state, line),
                    2 => scroll_by(state, -page),
                    3 => scroll_by(state, page),
                    4 | 5 => {
                        state.scroll_y = position;
                        relayout(state);
                    }
                    6 => {
                        state.scroll_y = 0;
                        relayout(state);
                    }
                    7 => {
                        state.scroll_y = i32::MAX / 2;
                        relayout(state);
                    }
                    _ => {}
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = i32::from(((wparam >> 16) & 0xffff) as u16 as i16);
            let line = (48.0 * state.scale().factor()) as i32;
            unsafe { scroll_by(state, -delta.signum() * line) };
            0
        }
        WM_MEASUREITEM => {
            let measure = unsafe { &mut *(lparam as *mut MEASUREITEMSTRUCT) };
            measure.itemHeight = ((LIST_ROW * state.scale().factor()) as u32).max(1);
            1
        }
        WM_DRAWITEM => {
            let draw = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
            unsafe { draw_item(state, draw) };
            1
        }
        WM_ACTIVATE if is_page => {
            if wparam & 0xffff != 0
                && let Some(id) = state.focus_id.clone()
            {
                unsafe { focus_id(state, &id) };
                return 0;
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_SETFOCUS if is_page => {
            match state.focus_id.clone() {
                Some(id) => unsafe { focus_id(state, &id) },
                None => unsafe { focus_next_enabled(state) },
            }
            0
        }
        WM_CLOSE if is_page => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY if is_page => {
            state.alive = false;
            0
        }
        WM_NCDESTROY => {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        _ => {
            if message == windows_sys::Win32::UI::WindowsAndMessaging::WM_CREATE && is_page {
                state.alive = true;
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}
