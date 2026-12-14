//! Native receipts for the desktop pages: real (hidden) Win32 windows are created on the test
//! thread, driven with the same notifications the controls send, and read back through Win32
//! and Microsoft Active Accessibility (the proxies screen readers use). Nothing is shown on
//! screen and nothing outside the test's temporary directory is written.

use std::ffi::c_void;
use std::ptr::null_mut;

use ascii_core::MonitorId;
use windows_sys::Win32::Foundation::{HWND, RECT, SysFreeString};
use windows_sys::Win32::UI::Accessibility::AccessibleObjectFromWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, CB_SETCURSEL, CBN_SELCHANGE, GW_CHILD, GW_HWNDNEXT, GW_HWNDPREV, GWL_STYLE,
    GetDlgCtrlID, GetParent, GetWindow, GetWindowLongW, GetWindowRect, OBJID_CLIENT, SendMessageW,
    WM_COMMAND, WS_TABSTOP,
};

use super::native::{class_name, window_text};
use super::plan::WidgetKind;
use super::tests_support::{FakeThumbnails, scenes};
use super::{PageKind, UiContext, UiPages};

fn pages(dir: &std::path::Path) -> UiPages {
    UiPages::new(UiContext {
        settings_path: dir.join("config").join("settings.toml"),
        scenes: scenes(6),
        thumbnails: Box::new(FakeThumbnails::default()),
        current_scene: "scene.0".to_owned(),
        visible: false,
    })
}

/// Tab stops in z-order (the order the dialog manager tabs through), descending into the
/// viewport container.
fn tab_stops(parent: HWND, out: &mut Vec<HWND>) {
    let mut child = unsafe { GetWindow(parent, GW_CHILD) };
    while !child.is_null() {
        let style = unsafe { GetWindowLongW(child, GWL_STYLE) } as u32;
        if style & WS_TABSTOP != 0 {
            out.push(child);
        }
        if class_name(child).starts_with("AsciiWall.Desktop.PageView") {
            tab_stops(child, out);
        }
        child = unsafe { GetWindow(child, GW_HWNDNEXT) };
    }
}

fn notify(control: HWND, code: u32) {
    let parent = unsafe { GetParent(control) };
    let id = unsafe { GetDlgCtrlID(control) } as usize;
    unsafe {
        SendMessageW(
            parent,
            WM_COMMAND,
            id | ((code as usize) << 16),
            control as isize,
        );
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Variant {
    vt: u16,
    reserved: [u16; 3],
    value: [u64; 2],
}

const VT_I4: u16 = 3;

#[repr(C)]
struct AccessibleVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_type_info_count: usize,
    get_type_info: usize,
    get_ids_of_names: usize,
    invoke: usize,
    get_acc_parent: usize,
    get_acc_child_count: usize,
    get_acc_child: usize,
    get_acc_name: unsafe extern "system" fn(*mut c_void, Variant, *mut *mut u16) -> i32,
    get_acc_value: usize,
    get_acc_description: usize,
    get_acc_role: unsafe extern "system" fn(*mut c_void, Variant, *mut Variant) -> i32,
}

const IID_IACCESSIBLE: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x6187_36e0,
    data2: 0x3c3d,
    data3: 0x11cf,
    data4: [0x81, 0x0c, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
};

/// The (name, role) Windows' MSAA proxy reports for `hwnd`.
fn msaa(hwnd: HWND) -> Option<(String, u32)> {
    let mut object: *mut c_void = null_mut();
    let result = unsafe {
        AccessibleObjectFromWindow(hwnd, OBJID_CLIENT as u32, &IID_IACCESSIBLE, &mut object)
    };
    if result < 0 || object.is_null() {
        return None;
    }
    let vtable = unsafe { &**(object as *const *const AccessibleVtbl) };
    let me = Variant {
        vt: VT_I4,
        reserved: [0; 3],
        value: [0; 2],
    };
    let mut name: *mut u16 = null_mut();
    let name = if unsafe { (vtable.get_acc_name)(object, me, &mut name) } >= 0 && !name.is_null() {
        let mut length = 0;
        while unsafe { *name.add(length) } != 0 {
            length += 1;
        }
        let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, length) });
        unsafe { SysFreeString(name) };
        text
    } else {
        String::new()
    };
    let mut role = Variant {
        vt: 0,
        reserved: [0; 3],
        value: [0; 2],
    };
    let role = if unsafe { (vtable.get_acc_role)(object, me, &mut role) } >= 0 && role.vt == VT_I4 {
        role.value[0] as u32
    } else {
        0
    };
    unsafe { (vtable.release)(object) };
    Some((name, role))
}

const ROLE_TEXT: u32 = 42;
const ROLE_PUSHBUTTON: u32 = 43;
const ROLE_CHECKBUTTON: u32 = 44;
const ROLE_COMBOBOX: u32 = 46;
const ROLE_LIST: u32 = 33;
const ROLE_SLIDER: u32 = 51;

#[test]
fn settings_window_tab_order_names_and_roles_match_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut pages = pages(dir.path());
    pages.open(PageKind::Settings);
    pages.pump();
    let window = pages.window(PageKind::Settings).expect("settings window");
    let plan = window.plan().clone();
    plan.validate().unwrap();
    // Native tab order is exactly the model focus order.
    let mut stops = Vec::new();
    tab_stops(window.hwnd(), &mut stops);
    let expected: Vec<HWND> = plan
        .all()
        .filter(|control| control.kind.focusable())
        .map(|control| window.handles(&control.id).unwrap().1)
        .collect();
    let stops_without_more: Vec<HWND> = stops
        .into_iter()
        .filter(|hwnd| window_text(*hwnd) != "More actions")
        .collect();
    assert_eq!(stops_without_more, expected, "tab order equals focus order");
    let mut checked = [0_usize; 6];
    for control in plan.all() {
        let (label, hwnd, _) = window.handles(&control.id).unwrap();
        if control.kind.labelled_by_preceding_static() {
            assert_eq!(unsafe { GetWindow(hwnd, GW_HWNDPREV) }, label);
            assert_eq!(window_text(label), control.name);
        }
        assert_eq!(
            unsafe { IsWindowEnabled(hwnd) } != 0,
            control.enabled,
            "{}",
            control.id
        );
        let (role, slot) = match control.kind {
            WidgetKind::Button => (ROLE_PUSHBUTTON, 0),
            WidgetKind::Toggle { .. } => (ROLE_CHECKBUTTON, 1),
            WidgetKind::Choice { .. } => (ROLE_COMBOBOX, 2),
            WidgetKind::Slider { .. } => (ROLE_SLIDER, 3),
            WidgetKind::NumberEntry | WidgetKind::TextEntry => (ROLE_TEXT, 4),
            WidgetKind::List { .. } => (ROLE_LIST, 5),
            _ => continue,
        };
        let (name, native_role) = msaa(hwnd).expect("MSAA proxy");
        assert_eq!(native_role, role, "{} role", control.id);
        assert_eq!(name, control.name, "{} accessible name", control.id);
        checked[slot] += 1;
    }
    assert!(checked[..5].iter().all(|count| *count > 0), "{checked:?}");
}

#[test]
fn native_edit_and_save_writes_the_settings_file_and_restyles_every_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut pages = pages(dir.path());
    pages.open(PageKind::Settings);
    pages.open(PageKind::Gallery);
    let window = pages.window(PageKind::Settings).unwrap();
    let plan = window.plan().clone();
    let combo = window.handles("accessibility.high-contrast").unwrap().1;
    let WidgetKind::Choice { options, .. } =
        &plan.find("accessibility.high-contrast").unwrap().kind
    else {
        panic!("choice");
    };
    let on = options.iter().position(|o| o == "on").unwrap();
    unsafe { SendMessageW(combo, CB_SETCURSEL, on, 0) };
    notify(combo, CBN_SELCHANGE);
    pages.pump();
    let save = pages
        .window(PageKind::Settings)
        .unwrap()
        .handles("settings.save")
        .unwrap()
        .1;
    assert!(
        unsafe { IsWindowEnabled(save) } != 0,
        "Save enabled once dirty"
    );
    notify(save, BN_CLICKED);
    pages.pump();
    let text = std::fs::read_to_string(dir.path().join("config").join("settings.toml")).unwrap();
    assert!(text.contains("high-contrast"), "{text}");
    assert!(pages.environment().high_contrast, "explicit on wins");
    assert!(pages.environment().focus_outline >= 3);
    let status = pages
        .window(PageKind::Settings)
        .unwrap()
        .plan()
        .find("settings.status")
        .unwrap()
        .value
        .clone();
    assert!(status.contains("Saved revision 1"), "{status}");
}

#[test]
fn page_relayouts_at_200_percent_without_overlap_or_clipping() {
    let dir = tempfile::tempdir().unwrap();
    let mut pages = pages(dir.path());
    pages.open(PageKind::Gallery);
    pages.pump();
    let window = pages.window(PageKind::Gallery).unwrap();
    let plan = window.plan().clone();
    let rects_at = |window: &super::native::PageWindow| -> Vec<RECT> {
        plan.controls
            .iter()
            .map(|control| {
                let mut rect: RECT = unsafe { std::mem::zeroed() };
                unsafe { GetWindowRect(window.handles(&control.id).unwrap().1, &mut rect) };
                rect
            })
            .collect()
    };
    let before = rects_at(window);
    let mut pages = pages;
    let (_, window) = pages
        .windows
        .iter_mut()
        .find(|(kind, _)| *kind == PageKind::Gallery)
        .unwrap();
    window.simulate_dpi(window.dpi() * 2);
    let after = rects_at(window);
    let mut viewport: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(window.viewport(), &mut viewport) };
    for (index, (small, large)) in before.iter().zip(&after).enumerate() {
        let small_h = small.bottom - small.top;
        let large_h = large.bottom - large.top;
        assert!(large_h >= small_h, "control {index} did not shrink at 200%");
        assert!(
            large.left >= viewport.left && large.right <= viewport.right,
            "no clipping"
        );
        for other in &after[index + 1..] {
            let overlap = large.left < other.right
                && other.left < large.right
                && large.top < other.bottom
                && other.top < large.bottom;
            assert!(!overlap, "controls overlap at 200%");
        }
    }
    let list = plan.find(super::gallery::LIST_ID).unwrap();
    let index = plan.controls.iter().position(|c| c.id == list.id).unwrap();
    assert!(
        after[index].bottom - after[index].top
            >= 2 * (before[index].bottom - before[index].top) - 4,
        "list rows scale with DPI"
    );
}

#[test]
fn editor_window_applies_through_the_desktop_scene_switch() {
    let dir = tempfile::tempdir().unwrap();
    let mut pages = pages(dir.path());
    let display = MonitorId::new([4; 16]).unwrap();
    pages.sync_outputs(&[display]);
    pages.open(PageKind::Editor);
    pages.pump();
    let window = pages.window(PageKind::Editor).unwrap();
    let combo = window.handles(super::editor::CONTENT_ID).unwrap().1;
    unsafe { SendMessageW(combo, CB_SETCURSEL, 3, 0) };
    notify(combo, CBN_SELCHANGE);
    pages.pump();
    let apply_id = super::editor::action_id(ascii_ui::editor::PanelActionId::Apply);
    let window = pages.window(PageKind::Editor).unwrap();
    let apply = window.handles(&apply_id).unwrap().1;
    assert_eq!(window_text(apply), "Apply to Display 1 only");
    assert!(unsafe { IsWindowEnabled(apply) } != 0);
    notify(apply, BN_CLICKED);
    pages.pump();
    assert_eq!(pages.take_scene_request().as_deref(), Some("scene.3"));
    pages.scene_result("scene.3", true);
    pages.pump();
    let saved = pages.editor().model().saved(display).unwrap();
    assert_eq!((saved.content.as_str(), saved.revision), ("scene.3", 2));
    assert_eq!(pages.current_scene(), ("scene.3", 2));
    // A switch made elsewhere (controls window or CLI) is followed by the editor.
    pages.scene_result("scene.1", true);
    assert_eq!(
        pages.editor().model().saved(display).unwrap().content,
        "scene.1"
    );
}

#[test]
fn gallery_window_decodes_visible_stills_and_applies_on_activation() {
    let dir = tempfile::tempdir().unwrap();
    let mut pages = pages(dir.path());
    pages.open(PageKind::Gallery);
    for _ in 0..20 {
        pages.pump();
    }
    let window = pages.window(PageKind::Gallery).unwrap();
    let WidgetKind::List { entries, .. } =
        &window.plan().find(super::gallery::LIST_ID).unwrap().kind
    else {
        panic!("list");
    };
    assert!(entries.iter().all(|entry| entry.thumbnail.is_some()));
    assert!(entries[0].text.contains("shown as a still image"));
    let apply = window.handles(super::gallery::APPLY_ID).unwrap().1;
    assert_eq!(
        unsafe { IsWindowEnabled(apply) },
        0,
        "scene.0 is already current"
    );
    let list = window.handles(super::gallery::LIST_ID).unwrap().1;
    unsafe {
        SendMessageW(
            list,
            windows_sys::Win32::UI::WindowsAndMessaging::LB_SETCURSEL,
            2,
            0,
        );
    }
    notify(
        list,
        windows_sys::Win32::UI::WindowsAndMessaging::LBN_SELCHANGE,
    );
    pages.pump();
    let apply = pages
        .window(PageKind::Gallery)
        .unwrap()
        .handles(super::gallery::APPLY_ID)
        .unwrap()
        .1;
    assert!(unsafe { IsWindowEnabled(apply) } != 0);
    assert_eq!(window_text(apply), "Show Scene 2 on all displays");
    notify(apply, BN_CLICKED);
    pages.pump();
    assert_eq!(pages.take_scene_request().as_deref(), Some("scene.2"));
    pages.scene_result("scene.2", false);
    pages.pump();
    let status = pages
        .window(PageKind::Gallery)
        .unwrap()
        .plan()
        .find("gallery.status")
        .unwrap()
        .value
        .clone();
    assert!(status.contains("previous wallpaper stays"), "{status}");
    // Escape closes the page window.
    pages.handle(PageKind::Gallery, &super::UiEvent::Escape);
    pages.close_all();
    assert!(!pages.is_open(PageKind::Gallery));
}

#[test]
fn close_behavior_comes_from_the_settings_file_and_the_tray_shapes_its_explanation() {
    use ascii_config::{
        CloseBehavior, SettingChange, SettingKey, SettingValue, SettingsController,
        standard_registry,
    };
    let dir = tempfile::tempdir().unwrap();
    // No settings file: the registry default keeps running in the background.
    let mut defaults = pages(dir.path());
    assert_eq!(defaults.close_behavior(), Some(CloseBehavior::Background));
    let explanation = |pages: &UiPages| pages.settings.as_ref().unwrap().page().context().has_tray;
    // Until the desktop's icon is accepted the page never promises a tray.
    assert!(!explanation(&defaults));
    defaults.set_has_tray(true);
    assert!(explanation(&defaults));
    drop(defaults);

    // `ui.close-behavior = quit` saved by the Settings page (or another writer) is what the
    // desktop's close follows; nothing else stores it.
    let path = dir.path().join("config").join("settings.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let controller =
        SettingsController::open(&path, std::sync::Arc::new(standard_registry().unwrap())).unwrap();
    let revision = controller.snapshot().unwrap().revision();
    controller
        .apply_batch(
            revision,
            &[(
                SettingKey::new("ui.close-behavior").unwrap(),
                SettingChange::Set(SettingValue::text("quit")),
            )],
        )
        .unwrap();
    let quitting = pages(dir.path());
    assert_eq!(quitting.close_behavior(), Some(CloseBehavior::Quit));
}
