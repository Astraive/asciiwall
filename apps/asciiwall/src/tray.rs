// Native notification-area icon of the desktop controls (UIX-001).
//
// The menu is never hand-written here: it is `ascii_ui::shell::Shell::tray_menu` for the current
// controller status, rendered as a Win32 popup menu, and the chosen entry goes back through
// `Shell::tray_action`, so a disabled or unsupported entry (the playlist entry while no local
// playlist exists) can never emit a command. The icon reports its own availability: when the
// shell refuses it (no notification area, Explorer not running), the shell model is told the tray
// is unavailable and closing the controls explains that relaunching reopens them.
//
// The icon is re-added when Explorer restarts (`TaskbarCreated`) and removed on drop.

use ascii_ui::shell::{TrayAction, TrayItem};

/// Callback message the icon posts to the controls window.
pub(crate) const TRAY_CALLBACK_MESSAGE: u32 =
    windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 1;
/// Icon identifier within the controls window.
pub(crate) const TRAY_ICON_ID: u32 = 1;
/// Bytes of the tooltip buffer including the terminator (`NOTIFYICONDATAW::szTip`).
const TIP_CHARS: usize = 128;
/// Characters of a notification title and body including the terminator.
const INFO_TITLE_CHARS: usize = 64;
const INFO_CHARS: usize = 256;
/// Window class of the desktop controls, used by a second launch to find this instance.
pub(crate) const CONTROLS_CLASS: &str = "AsciiWall.Desktop.Controls";
/// Registered message a second launch posts to reopen the running instance's controls.
pub(crate) const SHOW_CONTROLS_MESSAGE: &str = "AsciiWall.Desktop.ShowControls";

/// Popup-menu command identifier of each tray action. Zero means the menu was dismissed.
pub(crate) const fn command_id(action: TrayAction) -> usize {
    match action {
        TrayAction::Open => 1,
        TrayAction::PauseResume => 2,
        TrayAction::NextPlaylistEntry => 3,
        TrayAction::Displays => 4,
        TrayAction::RefreshRepair => 5,
        TrayAction::Quit => 6,
    }
}

/// The action of a menu command identifier, only if the shown menu offered it enabled.
pub(crate) fn action_for_command(items: &[TrayItem], command: usize) -> Option<TrayAction> {
    items
        .iter()
        .find(|item| command_id(item.action) == command)
        .filter(|item| item.enabled)
        .map(|item| item.action)
}

/// One rendered popup entry: identifier, label, enabled, and a separator before it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MenuEntry {
    pub(crate) command: usize,
    pub(crate) label: String,
    pub(crate) enabled: bool,
    pub(crate) separator_before: bool,
}

/// Lays out the shell's tray items. Quit is separated from the other entries.
pub(crate) fn menu_entries(items: &[TrayItem]) -> Vec<MenuEntry> {
    items
        .iter()
        .map(|item| MenuEntry {
            command: command_id(item.action),
            label: item.label.replace('&', "&&"),
            enabled: item.enabled,
            separator_before: item.action == TrayAction::Quit,
        })
        .collect()
}

/// The icon tooltip: bounded to the shell buffer, control characters removed.
pub(crate) fn tooltip(text: &str) -> Vec<u16> {
    bounded_wide(text, TIP_CHARS)
}

/// UTF-16 text bounded to `chars` including the terminator, control characters removed and
/// never split inside a surrogate pair.
pub(crate) fn bounded_wide(text: &str, chars: usize) -> Vec<u16> {
    let mut wide = Vec::new();
    for character in text.chars().filter(|character| !character.is_control()) {
        let mut buffer = [0_u16; 2];
        let encoded = character.encode_utf16(&mut buffer);
        if wide.len() + encoded.len() > chars - 1 {
            break;
        }
        wide.extend_from_slice(encoded);
    }
    wide.push(0);
    wide
}

/// What a tray callback asks the controls window to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TrayEvent {
    /// Left click, or keyboard selection: open the controls.
    Activate,
    /// Right click or the context-menu key: show the menu.
    Menu {
        x: i32,
        y: i32,
    },
    Ignored,
}

/// Decodes a `NOTIFYICON_VERSION_4` callback.
pub(crate) fn decode_callback(wparam: usize, lparam: isize) -> TrayEvent {
    use windows_sys::Win32::UI::Shell::NIN_SELECT;
    /// `NIN_SELECT | NINF_KEY`: the icon was selected with the keyboard.
    const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CONTEXTMENU, WM_LBUTTONDBLCLK};
    let event = (lparam as usize & 0xffff) as u32;
    let icon = ((lparam as usize >> 16) & 0xffff) as u32;
    if icon != TRAY_ICON_ID {
        return TrayEvent::Ignored;
    }
    match event {
        NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONDBLCLK => TrayEvent::Activate,
        WM_CONTEXTMENU => TrayEvent::Menu {
            x: i32::from((wparam & 0xffff) as u16 as i16),
            y: i32::from(((wparam >> 16) & 0xffff) as u16 as i16),
        },
        _ => TrayEvent::Ignored,
    }
}

#[cfg(windows)]
pub(crate) use native::{
    NotifyIcon, reopen_running_controls, show_controls_message, show_menu, taskbar_created_message,
};

#[cfg(windows)]
mod native {
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ASFW_ANY, AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, DestroyMenu, FindWindowW,
        GetCursorPos, HICON, IDI_APPLICATION, LoadIconW, MF_GRAYED, MF_SEPARATOR, MF_STRING,
        PostMessageW, RegisterWindowMessageW, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
    };

    use super::{
        CONTROLS_CLASS, INFO_CHARS, INFO_TITLE_CHARS, MenuEntry, SHOW_CONTROLS_MESSAGE,
        TRAY_CALLBACK_MESSAGE, TRAY_ICON_ID, bounded_wide, tooltip,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Message Explorer broadcasts when the taskbar is (re)created; zero if unavailable.
    pub(crate) fn taskbar_created_message() -> u32 {
        let name = wide("TaskbarCreated");
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    }

    /// The controls window's notification-area icon.
    pub(crate) struct NotifyIcon {
        hwnd: HWND,
        icon: HICON,
        tip: Vec<u16>,
        added: bool,
    }

    impl NotifyIcon {
        /// Adds the icon. `None` when the shell refused it: the host then has no tray.
        pub(crate) fn add(hwnd: HWND, tip: &str) -> Option<Self> {
            let icon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
            let mut this = Self {
                hwnd,
                icon,
                tip: tooltip(tip),
                added: false,
            };
            this.readd().then_some(this)
        }

        fn data(&self) -> NOTIFYICONDATAW {
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_ICON_ID,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
                uCallbackMessage: TRAY_CALLBACK_MESSAGE,
                hIcon: self.icon,
                ..NOTIFYICONDATAW::default()
            };
            data.szTip[..self.tip.len()].copy_from_slice(&self.tip);
            data
        }

        /// (Re-)adds the icon, for example after Explorer restarted. Returns whether it shows.
        pub(crate) fn readd(&mut self) -> bool {
            let mut data = self.data();
            if self.added {
                unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            }
            self.added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
            if self.added {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
            }
            self.added
        }

        /// Shows a quiet notification from the icon (first run, background explanation).
        pub(crate) fn notify(&self, title: &str, text: &str) -> bool {
            if !self.added {
                return false;
            }
            let mut data = self.data();
            data.uFlags = NIF_INFO;
            let title = bounded_wide(title, INFO_TITLE_CHARS);
            let text = bounded_wide(text, INFO_CHARS);
            data.szInfoTitle[..title.len()].copy_from_slice(&title);
            data.szInfo[..text.len()].copy_from_slice(&text);
            data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
        }

        /// Updates the tooltip when it changed.
        pub(crate) fn set_tooltip(&mut self, text: &str) {
            let tip = tooltip(text);
            if tip != self.tip {
                self.tip = tip;
                if self.added {
                    let data = self.data();
                    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
                }
            }
        }
    }

    impl Drop for NotifyIcon {
        fn drop(&mut self) {
            if self.added {
                let data = self.data();
                unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
                self.added = false;
            }
        }
    }

    /// The registered show-controls message; zero if registration failed.
    pub(crate) fn show_controls_message() -> u32 {
        let name = wide(SHOW_CONTROLS_MESSAGE);
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    }

    /// A second launch: asks the running instance in this session to reopen its controls. The
    /// message only shows that window; it carries no data. Returns whether it was delivered.
    pub(crate) fn reopen_running_controls() -> bool {
        let message = show_controls_message();
        if message == 0 {
            return false;
        }
        let class = wide(CONTROLS_CLASS);
        let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if hwnd.is_null() {
            return false;
        }
        unsafe {
            // Let the running instance bring its controls to the foreground.
            AllowSetForegroundWindow(ASFW_ANY);
            PostMessageW(hwnd, message, 0, 0) != 0
        }
    }

    /// Shows `entries` as a popup menu at `(x, y)` (the cursor when the anchor is unusable) and
    /// returns the chosen command identifier, or zero when dismissed.
    pub(crate) fn show_menu(hwnd: HWND, entries: &[MenuEntry], x: i32, y: i32) -> usize {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return 0;
        }
        for entry in entries {
            let label = wide(&entry.label);
            unsafe {
                if entry.separator_before {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                }
                AppendMenuW(
                    menu,
                    MF_STRING | if entry.enabled { 0 } else { MF_GRAYED },
                    entry.command,
                    label.as_ptr(),
                );
            }
        }
        let (mut x, mut y) = (x, y);
        if x == 0 && y == 0 {
            let mut cursor = POINT { x: 0, y: 0 };
            if unsafe { GetCursorPos(&mut cursor) } != 0 {
                (x, y) = (cursor.x, cursor.y);
            }
        }
        // The documented pattern: the owner must be foreground for the menu to dismiss on an
        // outside click, and a posted no-op lets the next click reach the shell.
        let command = unsafe {
            SetForegroundWindow(hwnd);
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                x,
                y,
                0,
                hwnd,
                std::ptr::null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            command
        };
        usize::try_from(command).unwrap_or(0)
    }
}

#[cfg(test)]
mod tray_tests {
    use super::*;
    use ascii_ui::capability::CapabilityState;
    use ascii_ui::shell::{Shell, ShellHost};

    fn shell(tray: CapabilityState, playlist: bool) -> Shell {
        let mut shell = Shell::new();
        shell.set_host(ShellHost {
            tray,
            playlist_next_supported: playlist,
        });
        shell
    }

    #[test]
    fn the_menu_is_the_shell_model_menu_with_quit_separated() {
        let items = shell(CapabilityState::Available, false)
            .tray_menu(None)
            .unwrap();
        let entries = menu_entries(&items);
        let labels: Vec<&str> = entries.iter().map(|entry| entry.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Open AsciiWall",
                "Pause",
                "Display assignments",
                "Refresh and repair",
                "Quit AsciiWall"
            ]
        );
        // No controller status yet: Pause/Resume is shown but cannot fire.
        assert!(!entries[1].enabled);
        assert_eq!(action_for_command(&items, entries[1].command), None);
        assert!(
            entries
                .iter()
                .filter(|entry| entry.separator_before)
                .count()
                == 1
        );
        assert!(entries.last().unwrap().separator_before);
        let ids: std::collections::BTreeSet<usize> =
            entries.iter().map(|entry| entry.command).collect();
        assert_eq!(ids.len(), entries.len());
        assert!(!ids.contains(&0), "zero is the dismissed menu");
    }

    #[test]
    fn unsupported_or_disabled_commands_never_map_to_an_action() {
        let items = shell(CapabilityState::Available, false)
            .tray_menu(None)
            .unwrap();
        assert_eq!(
            action_for_command(&items, command_id(TrayAction::NextPlaylistEntry)),
            None,
            "no local playlist: the entry is not offered"
        );
        assert_eq!(action_for_command(&items, 0), None);
        assert_eq!(action_for_command(&items, 99), None);
        assert_eq!(
            action_for_command(&items, command_id(TrayAction::Quit)),
            Some(TrayAction::Quit)
        );
        // Without a tray the shell offers no menu at all.
        assert!(
            shell(CapabilityState::Unavailable, true)
                .tray_menu(None)
                .is_none()
        );
    }

    #[test]
    fn tooltips_are_bounded_and_ampersands_are_literal() {
        let tip = tooltip(&format!("AsciiWall\n{}", "x".repeat(400)));
        assert_eq!(tip.len(), TIP_CHARS);
        assert_eq!(*tip.last().unwrap(), 0);
        assert!(!tip.contains(&u16::from(b'\n')));
        let items = vec![TrayItem {
            action: TrayAction::Open,
            label: "Open A&B".to_owned(),
            enabled: true,
        }];
        assert_eq!(menu_entries(&items)[0].label, "Open A&&B");
    }

    #[test]
    fn notification_text_never_splits_a_surrogate_pair() {
        // 62 ASCII characters leave one slot before the terminator: the emoji (two units) is
        // dropped whole instead of leaving half a pair.
        let text = format!("{}\u{1F30C}", "a".repeat(62));
        let wide = bounded_wide(&text, INFO_TITLE_CHARS);
        assert_eq!(wide.len(), 63);
        assert!(String::from_utf16(&wide[..62]).is_ok());
        assert_eq!(bounded_wide("", 4), [0]);
    }

    #[test]
    fn version_four_callbacks_decode_to_activate_or_menu() {
        use windows_sys::Win32::UI::Shell::NIN_SELECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CONTEXTMENU, WM_MOUSEMOVE};
        let lparam = |event: u32, icon: u32| ((icon << 16) | event) as isize;
        assert_eq!(
            decode_callback(0, lparam(NIN_SELECT, TRAY_ICON_ID)),
            TrayEvent::Activate
        );
        let anchor = ((300_usize) << 16) | (1200 & 0xffff);
        assert_eq!(
            decode_callback(anchor, lparam(WM_CONTEXTMENU, TRAY_ICON_ID)),
            TrayEvent::Menu { x: 1200, y: 300 }
        );
        // Negative coordinates on a monitor left of the primary one survive the decode.
        let negative = (40_usize << 16) | usize::from((-50_i16) as u16);
        assert_eq!(
            decode_callback(negative, lparam(WM_CONTEXTMENU, TRAY_ICON_ID)),
            TrayEvent::Menu { x: -50, y: 40 }
        );
        assert_eq!(
            decode_callback(0, lparam(WM_MOUSEMOVE, TRAY_ICON_ID)),
            TrayEvent::Ignored
        );
        assert_eq!(
            decode_callback(0, lparam(NIN_SELECT, TRAY_ICON_ID + 1)),
            TrayEvent::Ignored
        );
    }
}
