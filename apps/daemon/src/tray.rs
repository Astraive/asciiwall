// Notification-area icon of the daemon (APP-001, UIX-001 tray criteria as rewritten by
// docs/ui/app-design.md "Tray lifecycle").
//
// The daemon has no window of its own: this icon is its only surface besides the wallpaper. The
// menu is a small, tested model over what the host really reports:
//
// 1. Open AsciiWall (default item; icon click and Enter) launches the settings app
//    `asciiwall-app.exe` from the daemon's own install directory, never from a configured path.
//    A running settings app is focused by its single-instance handling, so a second launch never
//    opens a second window. A missing app is reported in a tray notification and the daemon keeps
//    running.
// 2. Pause or Resume follows the controller's user pause state and is enabled only while a
//    wallpaper surface is live.
// 3. Next is present only while a playlist is active (APP-006 owns the playlist runtime).
// 4. Scenes: at most twelve entries with the active one checked.
// 5. Quit stops rendering, detaches surfaces, restores the static wallpaper (with consent) and
//    exits.
//
// The icon is the committed brand icon (`assets/branding/asciiwall.ico`), picked per DPI. It is
// re-added when Explorer restarts (`TaskbarCreated`) and removed on drop. When the shell refuses
// the icon the daemon runs without a tray; relaunching the daemon opens the settings app and the
// CLI keeps working.

use std::io;
use std::path::{Path, PathBuf};

/// Callback message the icon posts to the daemon window.
pub(crate) const TRAY_CALLBACK_MESSAGE: u32 =
    windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 1;
/// Icon identifier within the daemon window.
pub(crate) const TRAY_ICON_ID: u32 = 1;
/// Bytes of the tooltip buffer including the terminator (`NOTIFYICONDATAW::szTip`).
const TIP_CHARS: usize = 128;
/// Characters of a notification title and body including the terminator.
const INFO_TITLE_CHARS: usize = 64;
const INFO_CHARS: usize = 256;
/// Window class of the daemon's hidden window, used by a second launch to find this instance.
pub(crate) const DAEMON_CLASS: &str = "AsciiWall.Daemon";
/// Registered message a second launch posts to make the running daemon open the settings app.
pub(crate) const SHOW_SETTINGS_MESSAGE: &str = "AsciiWall.Daemon.OpenSettings";
/// The settings app shipped next to the daemon.
pub(crate) const SETTINGS_APP_IMAGE: &str = "asciiwall-app.exe";
/// Most scene entries in the tray's Scenes submenu.
pub(crate) const MAX_TRAY_SCENES: usize = 12;
/// The committed brand icon, embedded so the tray never depends on a file next to the exe.
pub(crate) const BRAND_ICON: &[u8] = include_bytes!("../../../assets/branding/asciiwall.ico");

/// One scene the tray offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TrayScene {
    /// Package ID the controller applies (`scene.particles`, a library package, ...).
    pub(crate) package: String,
    /// Display-safe title.
    pub(crate) title: String,
}

/// What the live host reports right now; the menu never claims more than this.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TrayStatus {
    /// A wallpaper surface is attached and presenting on at least one display.
    pub(crate) live: bool,
    /// The user pause reason is set.
    pub(crate) user_paused: bool,
    /// A playlist is active, so Next has something to advance (APP-006).
    pub(crate) playlist_active: bool,
    /// Display-safe title of the scene on screen.
    pub(crate) scene: String,
    /// Package of the scene on screen.
    pub(crate) active_package: String,
    /// Scenes the daemon can apply, most relevant first; only the first twelve are offered.
    pub(crate) scenes: Vec<TrayScene>,
    /// Why the wallpaper is hidden, if it is (covered, display off, session locked, ...).
    pub(crate) hidden_reason: Option<&'static str>,
}

/// A tray menu action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TrayAction {
    Open,
    PauseResume,
    Next,
    /// Apply the scene at this index of [`TrayStatus::scenes`].
    Scene(usize),
    Quit,
}

/// One menu entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TrayItem {
    pub(crate) action: TrayAction,
    pub(crate) label: String,
    pub(crate) enabled: bool,
    pub(crate) checked: bool,
}

/// The menu for one status: top-level items, and the Scenes submenu shown before Quit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TrayMenu {
    pub(crate) items: Vec<TrayItem>,
    pub(crate) scenes: Vec<TrayItem>,
}

/// Builds the menu from host truth. Pause/Resume cannot fire while nothing is live, and Next is
/// absent without an active playlist, so neither can claim a state the host does not have.
pub(crate) fn tray_menu(status: &TrayStatus) -> TrayMenu {
    let mut items = vec![
        TrayItem {
            action: TrayAction::Open,
            label: "Open AsciiWall".to_owned(),
            enabled: true,
            checked: false,
        },
        TrayItem {
            action: TrayAction::PauseResume,
            label: if status.user_paused {
                "Resume".to_owned()
            } else {
                "Pause".to_owned()
            },
            enabled: status.live,
            checked: false,
        },
    ];
    if status.playlist_active {
        items.push(TrayItem {
            action: TrayAction::Next,
            label: "Next".to_owned(),
            enabled: status.live,
            checked: false,
        });
    }
    items.push(TrayItem {
        action: TrayAction::Quit,
        label: "Quit AsciiWall".to_owned(),
        enabled: true,
        checked: false,
    });
    let scenes = status
        .scenes
        .iter()
        .take(MAX_TRAY_SCENES)
        .enumerate()
        .map(|(index, scene)| TrayItem {
            action: TrayAction::Scene(index),
            label: scene.title.clone(),
            enabled: true,
            checked: scene.package == status.active_package,
        })
        .collect();
    TrayMenu { items, scenes }
}

/// Popup-menu command identifier of each tray action. Zero means the menu was dismissed.
pub(crate) const fn command_id(action: TrayAction) -> usize {
    match action {
        TrayAction::Open => 1,
        TrayAction::PauseResume => 2,
        TrayAction::Next => 3,
        TrayAction::Quit => 6,
        TrayAction::Scene(index) => 100 + index,
    }
}

/// The action of a menu command identifier, only if the shown menu offered it enabled.
pub(crate) fn action_for_command(menu: &TrayMenu, command: usize) -> Option<TrayAction> {
    menu.items
        .iter()
        .chain(&menu.scenes)
        .find(|item| command_id(item.action) == command)
        .filter(|item| item.enabled)
        .map(|item| item.action)
}

/// One rendered popup entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MenuEntry {
    pub(crate) command: usize,
    pub(crate) label: String,
    pub(crate) enabled: bool,
    pub(crate) checked: bool,
    /// Draw a separator before this entry.
    pub(crate) separator_before: bool,
    /// The Scenes submenu goes right before this entry.
    pub(crate) submenu_before: bool,
    /// Default (bold) item: Open.
    pub(crate) default: bool,
}

/// Lays out the menu: Open (default), Pause/Resume, Next, then the Scenes submenu and a separated
/// Quit. Ampersands in labels are literal.
pub(crate) fn menu_entries(menu: &TrayMenu) -> (Vec<MenuEntry>, Vec<MenuEntry>) {
    let render = |item: &TrayItem| MenuEntry {
        command: command_id(item.action),
        label: item.label.replace('&', "&&"),
        enabled: item.enabled,
        checked: item.checked,
        separator_before: item.action == TrayAction::Quit,
        submenu_before: item.action == TrayAction::Quit && !menu.scenes.is_empty(),
        default: item.action == TrayAction::Open,
    };
    (
        menu.items.iter().map(render).collect(),
        menu.scenes.iter().map(render).collect(),
    )
}

/// One-line tray tooltip from host truth.
pub(crate) fn tooltip_text(status: &TrayStatus) -> String {
    if !status.live {
        "AsciiWall - wallpaper not running".to_owned()
    } else if status.user_paused {
        format!("AsciiWall - paused: {}", status.scene)
    } else if let Some(reason) = status.hidden_reason {
        format!("AsciiWall - {reason}: {}", status.scene)
    } else {
        format!("AsciiWall - live: {}", status.scene)
    }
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

/// What a tray callback asks the daemon to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TrayEvent {
    /// Left click, or keyboard selection: Open AsciiWall.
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

/// Starts the settings app. Injected so tests never start a process.
pub(crate) trait AppLauncher {
    fn launch(&self, executable: &Path, working_directory: &Path) -> io::Result<()>;
}

/// What Open AsciiWall did.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum OpenOutcome {
    /// The app was started; a running app focuses its existing window instead.
    Launched,
    /// `asciiwall-app.exe` is not installed next to the daemon.
    Missing(PathBuf),
    /// The OS refused to start it.
    Failed(String),
}

impl OpenOutcome {
    /// Notification text for a failed open, or `None` on success.
    pub(crate) fn notice(&self) -> Option<String> {
        match self {
            Self::Launched => None,
            Self::Missing(path) => Some(format!(
                "The AsciiWall settings app is not installed ({} is missing). The wallpaper \
                 keeps running; reinstall AsciiWall to restore it.",
                path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| { name.to_string_lossy().into_owned() }
                )
            )),
            Self::Failed(reason) => Some(format!(
                "The AsciiWall settings app could not start ({reason}). The wallpaper keeps \
                 running."
            )),
        }
    }
}

/// The settings app's path: always the daemon's own install directory.
pub(crate) fn settings_app_path(install_directory: &Path) -> PathBuf {
    install_directory.join(SETTINGS_APP_IMAGE)
}

/// Open AsciiWall: launch (or, through the app's single-instance handling, focus) the settings
/// app installed next to the daemon.
pub(crate) fn open_settings_app(
    install_directory: &Path,
    launcher: &dyn AppLauncher,
) -> OpenOutcome {
    let executable = settings_app_path(install_directory);
    if !executable.is_file() {
        return OpenOutcome::Missing(executable);
    }
    match launcher.launch(&executable, install_directory) {
        Ok(()) => OpenOutcome::Launched,
        Err(error) => OpenOutcome::Failed(error.kind().to_string()),
    }
}

/// One image of an `.ico` file: its square size and its PNG or DIB bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct IconImage<'a> {
    pub(crate) size: u32,
    pub(crate) bytes: &'a [u8],
}

/// Parses an `.ico` directory, bounded: at most 32 images, each inside the file.
pub(crate) fn icon_images(ico: &[u8]) -> Vec<IconImage<'_>> {
    let read16 = |at: usize| {
        ico.get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let read32 = |at: usize| {
        ico.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let (Some(0), Some(1), Some(count)) = (read16(0), read16(2), read16(4)) else {
        return Vec::new();
    };
    let mut images = Vec::new();
    for index in 0..usize::from(count).min(32) {
        let entry = 6 + index * 16;
        let (Some(&width), Some(length), Some(offset)) =
            (ico.get(entry), read32(entry + 8), read32(entry + 12))
        else {
            break;
        };
        let (Ok(start), Ok(length)) = (usize::try_from(offset), usize::try_from(length)) else {
            continue;
        };
        if let Some(bytes) = start
            .checked_add(length)
            .and_then(|end| ico.get(start..end))
        {
            images.push(IconImage {
                size: if width == 0 { 256 } else { u32::from(width) },
                bytes,
            });
        }
    }
    images
}

/// The image to show at `wanted` pixels: the smallest one at least that large, else the largest.
pub(crate) fn pick_icon<'a>(images: &[IconImage<'a>], wanted: u32) -> Option<IconImage<'a>> {
    images
        .iter()
        .filter(|image| image.size >= wanted)
        .min_by_key(|image| image.size)
        .or_else(|| images.iter().max_by_key(|image| image.size))
        .copied()
}

#[cfg(windows)]
pub(crate) use native::{
    NotifyIcon, ProcessLauncher, reopen_running_daemon, show_menu, show_settings_message,
    taskbar_created_message,
};

#[cfg(windows)]
mod native {
    use std::io;
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ASFW_ANY, AllowSetForegroundWindow, AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu,
        DestroyIcon, DestroyMenu, FindWindowW, GetCursorPos, GetSystemMetrics, HICON,
        IDI_APPLICATION, LR_DEFAULTCOLOR, LoadIconW, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
        MF_STRING, PostMessageW, RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow,
        SetMenuDefaultItem, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
    };

    use super::{
        AppLauncher, BRAND_ICON, DAEMON_CLASS, INFO_CHARS, INFO_TITLE_CHARS, MenuEntry,
        SHOW_SETTINGS_MESSAGE, TRAY_CALLBACK_MESSAGE, TRAY_ICON_ID, bounded_wide, icon_images,
        pick_icon, tooltip,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Message Explorer broadcasts when the taskbar is (re)created; zero if unavailable.
    pub(crate) fn taskbar_created_message() -> u32 {
        let name = wide("TaskbarCreated");
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    }

    /// The brand icon at the small-icon size of the current DPI, or `None` if it cannot load.
    fn brand_icon() -> Option<HICON> {
        let wanted = u32::try_from(unsafe { GetSystemMetrics(SM_CXSMICON) })
            .ok()
            .filter(|size| *size > 0)
            .unwrap_or(16);
        let images = icon_images(BRAND_ICON);
        let image = pick_icon(&images, wanted)?;
        let size = i32::try_from(wanted).ok()?;
        let length = u32::try_from(image.bytes.len()).ok()?;
        // SAFETY: the bytes are one complete PNG or DIB icon image from the embedded `.ico`;
        // the call copies them into a new icon owned by this process.
        let icon = unsafe {
            CreateIconFromResourceEx(
                image.bytes.as_ptr(),
                length,
                1,
                0x0003_0000,
                size,
                size,
                LR_DEFAULTCOLOR,
            )
        };
        (!icon.is_null()).then_some(icon)
    }

    /// The daemon's notification-area icon.
    pub(crate) struct NotifyIcon {
        hwnd: HWND,
        icon: HICON,
        owns_icon: bool,
        tip: Vec<u16>,
        added: bool,
    }

    impl NotifyIcon {
        /// Adds the icon. `None` when the shell refused it: the daemon then has no tray.
        pub(crate) fn add(hwnd: HWND, tip: &str) -> Option<Self> {
            let (icon, owns_icon) = match brand_icon() {
                Some(icon) => (icon, true),
                None => (unsafe { LoadIconW(null_mut(), IDI_APPLICATION) }, false),
            };
            let mut this = Self {
                hwnd,
                icon,
                owns_icon,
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

        /// Shows a quiet notification from the icon (first run, failures).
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
            if self.owns_icon {
                unsafe { DestroyIcon(self.icon) };
            }
        }
    }

    /// The registered open-settings message; zero if registration failed.
    pub(crate) fn show_settings_message() -> u32 {
        let name = wide(SHOW_SETTINGS_MESSAGE);
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    }

    /// A second launch: asks the running daemon in this session to open the settings app. The
    /// message carries no data. Returns whether it was delivered.
    pub(crate) fn reopen_running_daemon() -> bool {
        let message = show_settings_message();
        if message == 0 {
            return false;
        }
        let class = wide(DAEMON_CLASS);
        let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if hwnd.is_null() {
            return false;
        }
        unsafe {
            // Let the running daemon hand the foreground to the settings app it starts.
            AllowSetForegroundWindow(ASFW_ANY);
            PostMessageW(hwnd, message, 0, 0) != 0
        }
    }

    /// Starts a process detached from the daemon, granting it the foreground.
    pub(crate) struct ProcessLauncher;

    impl AppLauncher for ProcessLauncher {
        fn launch(&self, executable: &Path, working_directory: &Path) -> io::Result<()> {
            unsafe { AllowSetForegroundWindow(ASFW_ANY) };
            std::process::Command::new(executable)
                .current_dir(working_directory)
                .spawn()
                .map(drop)
        }
    }

    fn append(menu: windows_sys::Win32::UI::WindowsAndMessaging::HMENU, entry: &MenuEntry) {
        let label = wide(&entry.label);
        let flags = MF_STRING
            | if entry.enabled { 0 } else { MF_GRAYED }
            | if entry.checked { MF_CHECKED } else { 0 };
        unsafe { AppendMenuW(menu, flags, entry.command, label.as_ptr()) };
    }

    /// Shows the menu at `(x, y)` (the cursor when the anchor is unusable) and returns the chosen
    /// command identifier, or zero when dismissed.
    pub(crate) fn show_menu(
        hwnd: HWND,
        entries: &[MenuEntry],
        scenes: &[MenuEntry],
        x: i32,
        y: i32,
    ) -> usize {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return 0;
        }
        let submenu = if scenes.is_empty() {
            null_mut()
        } else {
            unsafe { CreatePopupMenu() }
        };
        for scene in scenes {
            if !submenu.is_null() {
                append(submenu, scene);
            }
        }
        let scenes_label = wide("Scenes");
        let mut submenu_attached = false;
        for entry in entries {
            unsafe {
                if entry.submenu_before && !submenu.is_null() {
                    AppendMenuW(
                        menu,
                        MF_STRING | MF_POPUP,
                        submenu as usize,
                        scenes_label.as_ptr(),
                    );
                    submenu_attached = true;
                }
                if entry.separator_before {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                }
            }
            append(menu, entry);
            if entry.default {
                unsafe { SetMenuDefaultItem(menu, entry.command as u32, 0) };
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
            // Destroying the parent also destroys an attached submenu.
            DestroyMenu(menu);
            if !submenu_attached && !submenu.is_null() {
                DestroyMenu(submenu);
            }
            command
        };
        usize::try_from(command).unwrap_or(0)
    }
}

#[cfg(test)]
mod tray_tests {
    use super::*;
    use std::cell::RefCell;

    fn status(live: bool, paused: bool, playlist: bool) -> TrayStatus {
        TrayStatus {
            live,
            user_paused: paused,
            playlist_active: playlist,
            scene: "Matrix rain".to_owned(),
            active_package: "scene.matrix".to_owned(),
            scenes: ["particles", "matrix", "starfield"]
                .iter()
                .map(|name| TrayScene {
                    package: format!("scene.{name}"),
                    title: (*name).to_owned(),
                })
                .collect(),
            hidden_reason: None,
        }
    }

    fn labels(items: &[TrayItem]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn the_menu_lists_open_pause_scenes_and_a_separated_quit() {
        let menu = tray_menu(&status(true, false, false));
        assert_eq!(
            labels(&menu.items),
            ["Open AsciiWall", "Pause", "Quit AsciiWall"]
        );
        assert!(menu.items.iter().all(|item| item.enabled));
        assert_eq!(labels(&menu.scenes), ["particles", "matrix", "starfield"]);
        // The active scene is checked, and only that one.
        assert_eq!(menu.scenes.iter().filter(|item| item.checked).count(), 1);
        assert!(menu.scenes[1].checked);
        let (entries, scenes) = menu_entries(&menu);
        assert!(entries[0].default, "Open is the default item");
        let quit = entries.last().unwrap();
        assert!(quit.separator_before && quit.submenu_before);
        assert_eq!(scenes.len(), 3);
        let mut ids: Vec<usize> = entries.iter().chain(&scenes).map(|e| e.command).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), entries.len() + scenes.len());
        assert!(!ids.contains(&0), "zero is the dismissed menu");
    }

    #[test]
    fn pause_resume_follows_the_reported_state_and_is_disabled_while_not_live() {
        let paused = tray_menu(&status(true, true, false));
        assert_eq!(paused.items[1].label, "Resume");
        assert!(paused.items[1].enabled);
        let not_live = tray_menu(&status(false, false, false));
        assert_eq!(not_live.items[1].label, "Pause");
        assert!(!not_live.items[1].enabled);
        assert_eq!(
            action_for_command(&not_live, command_id(TrayAction::PauseResume)),
            None,
            "a disabled entry never maps to an action"
        );
        assert_eq!(
            action_for_command(&paused, command_id(TrayAction::PauseResume)),
            Some(TrayAction::PauseResume)
        );
    }

    #[test]
    fn next_is_present_only_while_a_playlist_is_active() {
        let without = tray_menu(&status(true, false, false));
        assert!(
            !without
                .items
                .iter()
                .any(|item| item.action == TrayAction::Next)
        );
        assert_eq!(
            action_for_command(&without, command_id(TrayAction::Next)),
            None
        );
        let with = tray_menu(&status(true, false, true));
        assert_eq!(
            labels(&with.items),
            ["Open AsciiWall", "Pause", "Next", "Quit AsciiWall"]
        );
        assert_eq!(
            action_for_command(&with, command_id(TrayAction::Next)),
            Some(TrayAction::Next)
        );
    }

    #[test]
    fn the_scenes_submenu_is_capped_at_twelve_entries() {
        let mut many = status(true, false, false);
        many.scenes = (0..40)
            .map(|index| TrayScene {
                package: format!("scene.s{index}"),
                title: format!("Scene {index}"),
            })
            .collect();
        let menu = tray_menu(&many);
        assert_eq!(menu.scenes.len(), MAX_TRAY_SCENES);
        assert_eq!(
            action_for_command(&menu, command_id(TrayAction::Scene(11))),
            Some(TrayAction::Scene(11))
        );
        assert_eq!(
            action_for_command(&menu, command_id(TrayAction::Scene(12))),
            None
        );
        assert_eq!(action_for_command(&menu, 0), None);
        assert_eq!(action_for_command(&menu, 99), None);
    }

    #[test]
    fn tooltips_are_bounded_truthful_and_ampersands_are_literal() {
        let tip = tooltip(&format!("AsciiWall\n{}", "x".repeat(400)));
        assert_eq!(tip.len(), TIP_CHARS);
        assert_eq!(*tip.last().unwrap(), 0);
        assert!(!tip.contains(&u16::from(b'\n')));
        assert_eq!(
            tooltip_text(&status(false, false, false)),
            "AsciiWall - wallpaper not running"
        );
        assert_eq!(
            tooltip_text(&status(true, true, false)),
            "AsciiWall - paused: Matrix rain"
        );
        let mut hidden = status(true, false, false);
        hidden.hidden_reason = Some("hidden while covered");
        assert_eq!(
            tooltip_text(&hidden),
            "AsciiWall - hidden while covered: Matrix rain"
        );
        let mut menu = tray_menu(&status(true, false, false));
        menu.scenes[0].label = "A&B".to_owned();
        assert_eq!(menu_entries(&menu).1[0].label, "A&&B");
    }

    #[test]
    fn notification_text_never_splits_a_surrogate_pair() {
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

    /// Records launches instead of starting processes.
    #[derive(Default)]
    struct RecordingLauncher {
        launched: RefCell<Vec<(PathBuf, PathBuf)>>,
        refuse: bool,
    }

    impl AppLauncher for RecordingLauncher {
        fn launch(&self, executable: &Path, working_directory: &Path) -> io::Result<()> {
            if self.refuse {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.launched
                .borrow_mut()
                .push((executable.to_owned(), working_directory.to_owned()));
            Ok(())
        }
    }

    #[test]
    fn open_launches_the_settings_app_from_the_install_directory_only() {
        let install = tempfile::tempdir().unwrap();
        let launcher = RecordingLauncher::default();
        // Missing app: a notice with the reason, nothing started, the daemon keeps running.
        let outcome = open_settings_app(install.path(), &launcher);
        assert_eq!(
            outcome,
            OpenOutcome::Missing(install.path().join(SETTINGS_APP_IMAGE))
        );
        assert!(
            outcome
                .notice()
                .unwrap()
                .contains("asciiwall-app.exe is missing")
        );
        assert!(launcher.launched.borrow().is_empty());

        std::fs::write(install.path().join(SETTINGS_APP_IMAGE), b"MZ").unwrap();
        assert_eq!(
            open_settings_app(install.path(), &launcher),
            OpenOutcome::Launched
        );
        // A second Open launches again; the app's single-instance handling focuses the
        // running window instead of opening another one.
        assert_eq!(
            open_settings_app(install.path(), &launcher),
            OpenOutcome::Launched
        );
        let launched = launcher.launched.borrow();
        assert_eq!(launched.len(), 2);
        assert_eq!(launched[0].0, install.path().join(SETTINGS_APP_IMAGE));
        assert_eq!(launched[0].1, install.path());

        let refusing = RecordingLauncher {
            refuse: true,
            ..RecordingLauncher::default()
        };
        let failed = open_settings_app(install.path(), &refusing);
        assert!(matches!(failed, OpenOutcome::Failed(_)));
        assert!(failed.notice().unwrap().contains("could not start"));
    }

    #[test]
    fn the_brand_icon_parses_and_picks_a_size_per_dpi() {
        let images = icon_images(BRAND_ICON);
        let sizes: Vec<u32> = images.iter().map(|image| image.size).collect();
        assert_eq!(sizes, [16, 24, 32, 48, 64, 128, 256]);
        assert!(
            images
                .iter()
                .all(|image| image.bytes.starts_with(b"\x89PNG"))
        );
        assert_eq!(pick_icon(&images, 16).unwrap().size, 16);
        assert_eq!(pick_icon(&images, 20).unwrap().size, 24);
        assert_eq!(pick_icon(&images, 40).unwrap().size, 48);
        assert_eq!(pick_icon(&images, 512).unwrap().size, 256);
        assert!(icon_images(b"not an icon").is_empty());
        let mut truncated = BRAND_ICON[..64].to_vec();
        truncated.truncate(64);
        assert!(
            icon_images(&truncated).is_empty(),
            "entries outside the file are skipped"
        );
    }
}
