//! Win32 backend of `preview`: one ordinary top-level window painted with `StretchDIBits`.
//!
//! The window has no parent and no owner (it is never attached to the desktop, `WorkerW`, a
//! wallpaper host or a controller), uses the standard overlapped style, and owns its message
//! loop on the calling thread. A 100 ms timer polls the CLI cancellation token; a second timer
//! advances animation frames. Closing the window or pressing Esc ends the loop.

use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

use ascii_core::CancellationToken;

use crate::preview::{Closed, PreviewImage};

type Hwnd = *mut c_void;
type Handle = *mut c_void;
type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

/// Window class registered for preview windows (tests look windows up by this name).
pub(crate) const CLASS_NAME: &str = "AsciiwallCliPreview";

const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_NCCREATE: u32 = 0x0081;
const WM_KEYDOWN: u32 = 0x0100;
const WM_TIMER: u32 = 0x0113;
const VK_ESCAPE: usize = 0x1B;
const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;
const CW_USEDEFAULT: i32 = i32::MIN;
const SW_SHOWNORMAL: i32 = 1;
const CS_HREDRAW: u32 = 0x0002;
const CS_VREDRAW: u32 = 0x0001;
const GWLP_USERDATA: i32 = -21;
const IDC_ARROW: usize = 32512;
const BLACK_BRUSH: i32 = 4;
const DIB_RGB_COLORS: u32 = 0;
const SRCCOPY: u32 = 0x00CC_0020;
const COLORONCOLOR: i32 = 3;
const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;
const CANCEL_TIMER: usize = 1;
const FRAME_TIMER: usize = 2;
/// Largest initial client area; bigger rasters are scaled down to fit (aspect kept).
const MAX_CLIENT: (u32, u32) = (1600, 1000);

#[repr(C)]
struct WndClassExW {
    size: u32,
    style: u32,
    window_proc: Option<WndProc>,
    class_extra: i32,
    window_extra: i32,
    instance: Handle,
    icon: Handle,
    cursor: Handle,
    background: Handle,
    menu_name: *const u16,
    class_name: *const u16,
    small_icon: Handle,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: Point,
}

#[repr(C)]
struct PaintStruct {
    hdc: Handle,
    erase: i32,
    paint: Rect,
    restore: i32,
    inc_update: i32,
    reserved: [u8; 32],
}

#[repr(C)]
struct CreateStructW {
    create_params: *mut c_void,
    instance: Handle,
    menu: Handle,
    parent: Hwnd,
    cy: i32,
    cx: i32,
    y: i32,
    x: i32,
    style: i32,
    name: *const u16,
    class: *const u16,
    ex_style: u32,
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(module_name: *const u16) -> Handle;
    fn GetLastError() -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(class: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: Handle,
        instance: Handle,
        param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
    fn GetMessageW(message: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(message: *const Msg) -> i32;
    fn DispatchMessageW(message: *const Msg) -> isize;
    fn PostQuitMessage(exit_code: i32);
    fn DestroyWindow(hwnd: Hwnd) -> i32;
    fn ShowWindow(hwnd: Hwnd, command: i32) -> i32;
    fn UpdateWindow(hwnd: Hwnd) -> i32;
    fn SetTimer(hwnd: Hwnd, id: usize, elapse_ms: u32, timer_proc: *const c_void) -> usize;
    fn KillTimer(hwnd: Hwnd, id: usize) -> i32;
    fn InvalidateRect(hwnd: Hwnd, rect: *const Rect, erase: i32) -> i32;
    fn BeginPaint(hwnd: Hwnd, paint: *mut PaintStruct) -> Handle;
    fn EndPaint(hwnd: Hwnd, paint: *const PaintStruct) -> i32;
    fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn AdjustWindowRectEx(rect: *mut Rect, style: u32, menu: i32, ex_style: u32) -> i32;
    fn LoadCursorW(instance: Handle, name: *const u16) -> Handle;
    fn FillRect(hdc: Handle, rect: *const Rect, brush: Handle) -> i32;
    fn SetWindowLongPtrW(hwnd: Hwnd, index: i32, value: isize) -> isize;
    fn GetWindowLongPtrW(hwnd: Hwnd, index: i32) -> isize;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetStockObject(object: i32) -> Handle;
    fn SetStretchBltMode(hdc: Handle, mode: i32) -> i32;
    fn StretchDIBits(
        hdc: Handle,
        x_dest: i32,
        y_dest: i32,
        dest_width: i32,
        dest_height: i32,
        x_src: i32,
        y_src: i32,
        src_width: i32,
        src_height: i32,
        bits: *const c_void,
        info: *const BitmapInfo,
        usage: u32,
        rop: u32,
    ) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Window state reachable from the window procedure through `GWLP_USERDATA`.
struct State<'a> {
    image: &'a PreviewImage,
    current: usize,
    cancellation: Arc<CancellationToken>,
    closed: Closed,
}

/// Window-procedure failure: the window could not be created.
#[derive(Debug)]
pub(crate) struct WindowError;

/// Opens the window and runs its message loop until it is closed or cancelled.
pub(crate) fn show(
    image: &PreviewImage,
    title: &str,
    cancellation: &Arc<CancellationToken>,
) -> Result<Closed, WindowError> {
    if image.frames.is_empty() || image.width == 0 || image.height == 0 {
        return Err(WindowError);
    }
    let class_name = wide(CLASS_NAME);
    let title = wide(title);
    // SAFETY: A null module name returns the handle of the current executable.
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class = WndClassExW {
        size: std::mem::size_of::<WndClassExW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        window_proc: Some(window_proc),
        class_extra: 0,
        window_extra: 0,
        instance,
        icon: std::ptr::null_mut(),
        // SAFETY: IDC_ARROW is a predefined cursor resource identifier (MAKEINTRESOURCE).
        cursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW as *const u16) },
        // SAFETY: Stock objects are owned by the system and never freed by callers.
        background: unsafe { GetStockObject(BLACK_BRUSH) },
        menu_name: std::ptr::null(),
        class_name: class_name.as_ptr(),
        small_icon: std::ptr::null_mut(),
    };
    // SAFETY: `class` is fully initialized and its strings outlive the registration call.
    if unsafe { RegisterClassExW(&raw const class) } == 0
        // SAFETY: Reads the calling thread's last-error value.
        && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
    {
        return Err(WindowError);
    }

    let (client_width, client_height) = initial_client(image.width, image.height);
    let mut frame = Rect {
        left: 0,
        top: 0,
        right: client_width,
        bottom: client_height,
    };
    // SAFETY: `frame` is a valid, writable RECT.
    unsafe { AdjustWindowRectEx(&raw mut frame, WS_OVERLAPPEDWINDOW, 0, WS_EX_APPWINDOW) };
    let mut state = State {
        image,
        current: 0,
        cancellation: Arc::clone(cancellation),
        closed: Closed::User,
    };
    // SAFETY: The class is registered; `state` outlives the window because the message loop
    // below runs until the window is destroyed, and the pointer is cleared on WM_DESTROY.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            frame.right - frame.left,
            frame.bottom - frame.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            (&raw mut state).cast(),
        )
    };
    if hwnd.is_null() {
        return Err(WindowError);
    }
    // SAFETY: `hwnd` is the window created above, owned by this thread.
    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        UpdateWindow(hwnd);
        SetTimer(hwnd, CANCEL_TIMER, 100, std::ptr::null());
    }
    schedule_next(hwnd, image, 0);

    let mut message = Msg {
        hwnd: std::ptr::null_mut(),
        message: 0,
        wparam: 0,
        lparam: 0,
        time: 0,
        point: Point { x: 0, y: 0 },
    };
    loop {
        // SAFETY: `message` is a valid, writable MSG; a null window reads all of this thread's
        // messages, including WM_QUIT.
        let result = unsafe { GetMessageW(&raw mut message, std::ptr::null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        // SAFETY: `message` was filled by GetMessageW.
        unsafe {
            TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
    Ok(state.closed)
}

/// Initial client size: the raster's own size, scaled down to fit `MAX_CLIENT`.
fn initial_client(width: u32, height: u32) -> (i32, i32) {
    let scale = f64::min(
        1.0,
        f64::min(
            f64::from(MAX_CLIENT.0) / f64::from(width),
            f64::from(MAX_CLIENT.1) / f64::from(height),
        ),
    );
    (
        ((f64::from(width) * scale).round() as i32).max(1),
        ((f64::from(height) * scale).round() as i32).max(1),
    )
}

fn schedule_next(hwnd: Hwnd, image: &PreviewImage, current: usize) {
    if image.frames.len() < 2 {
        return;
    }
    let delay = image.frames[current]
        .delay
        .unwrap_or(Duration::from_millis(100))
        .as_millis()
        .clamp(10, u128::from(u32::MAX));
    // SAFETY: `hwnd` is a live window of this thread; re-setting a timer id replaces it.
    unsafe { SetTimer(hwnd, FRAME_TIMER, delay as u32, std::ptr::null()) };
}

/// Destination rectangle that fits the image into the client area with its aspect ratio.
fn fit(client: Rect, width: u32, height: u32) -> Rect {
    let (client_width, client_height) = (
        i64::from((client.right - client.left).max(1)),
        i64::from((client.bottom - client.top).max(1)),
    );
    let (width, height) = (i64::from(width), i64::from(height));
    let (out_width, out_height) = if client_width * height <= client_height * width {
        (client_width, (client_width * height / width).max(1))
    } else {
        ((client_height * width / height).max(1), client_height)
    };
    let left = (client_width - out_width) / 2;
    let top = (client_height - out_height) / 2;
    Rect {
        left: left as i32,
        top: top as i32,
        right: (left + out_width) as i32,
        bottom: (top + out_height) as i32,
    }
}

fn paint(hwnd: Hwnd, state: &State<'_>) {
    let image = state.image;
    let mut paint = PaintStruct {
        hdc: std::ptr::null_mut(),
        erase: 0,
        paint: Rect::default(),
        restore: 0,
        inc_update: 0,
        reserved: [0; 32],
    };
    let mut client = Rect::default();
    // SAFETY: `hwnd` is the window being painted; `paint` and `client` are writable.
    let hdc = unsafe {
        GetClientRect(hwnd, &raw mut client);
        BeginPaint(hwnd, &raw mut paint)
    };
    if !hdc.is_null() {
        let target = fit(client, image.width, image.height);
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                width: image.width as i32,
                // Negative height: rows are stored top-down.
                height: -(image.height as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        let pixels = &image.frames[state.current].bgra;
        // SAFETY: `hdc` comes from BeginPaint; `pixels` holds width * height BGRA8 pixels as
        // described by `info`; the brush is a stock object.
        unsafe {
            FillRect(hdc, &raw const client, GetStockObject(BLACK_BRUSH));
            SetStretchBltMode(hdc, COLORONCOLOR);
            StretchDIBits(
                hdc,
                target.left,
                target.top,
                target.right - target.left,
                target.bottom - target.top,
                0,
                0,
                image.width as i32,
                image.height as i32,
                pixels.as_ptr().cast(),
                &raw const info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    }
    // SAFETY: Pairs with BeginPaint above.
    unsafe { EndPaint(hwnd, &raw const paint) };
}

unsafe extern "system" fn window_proc(
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    if message == WM_NCCREATE {
        // SAFETY: For WM_NCCREATE, `lparam` points to the CREATESTRUCTW whose create
        // parameter is the `State` passed to CreateWindowExW.
        let create = unsafe { &*(lparam as *const CreateStructW) };
        // SAFETY: Stores the state pointer in this window's user data slot.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.create_params as isize) };
        // SAFETY: Default processing for a message this procedure does not consume.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // SAFETY: Reads the pointer stored on WM_NCCREATE (null before it and after WM_DESTROY).
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut State<'_>;
    if state.is_null() {
        // SAFETY: Default processing.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // SAFETY: The state lives on `show`'s stack for the whole message loop, which is the only
    // place messages for this window are dispatched, and only one message runs at a time.
    let state = unsafe { &mut *state };
    match message {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(hwnd, state);
            0
        }
        WM_TIMER if wparam == CANCEL_TIMER => {
            if state.cancellation.is_cancelled() {
                state.closed = Closed::Cancelled;
                // SAFETY: Destroys this thread's own window.
                unsafe { DestroyWindow(hwnd) };
            }
            0
        }
        WM_TIMER if wparam == FRAME_TIMER => {
            state.current = (state.current + 1) % state.image.frames.len();
            schedule_next(hwnd, state.image, state.current);
            // SAFETY: Invalidates this window's whole client area.
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            0
        }
        WM_KEYDOWN if wparam == VK_ESCAPE => {
            // SAFETY: Destroys this thread's own window.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_CLOSE => {
            // SAFETY: Destroys this thread's own window.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            // SAFETY: Timers belong to this window; clearing user data stops later messages
            // from reaching the state after the loop returns.
            unsafe {
                KillTimer(hwnd, CANCEL_TIMER);
                KillTimer(hwnd, FRAME_TIMER);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            0
        }
        // SAFETY: Default processing.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_aspect_and_centers() {
        let client = Rect {
            left: 0,
            top: 0,
            right: 400,
            bottom: 100,
        };
        let target = fit(client, 200, 100);
        assert_eq!(
            (target.left, target.top, target.right, target.bottom),
            (100, 0, 300, 100)
        );
        assert_eq!(initial_client(3200, 1000), (1600, 500));
        assert_eq!(initial_client(80, 60), (80, 60));
    }
}
