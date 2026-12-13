//! Native application shell model (UIX-001).
//!
//! Primary navigation with the source-defined subareas, keyboard traversal across navigation,
//! search and the persistent status, window-local shortcuts, tray/menu-bar actions, close
//! behaviour and relaunch (`docs/ui/information-architecture.md`).
//!
//! * Navigation is never blocked by permission, capability or consent state.
//! * Shortcuts are handled only while an AsciiWall window has keyboard focus. The shell has no
//!   command that installs a global keyboard hook; [`ShortcutScope`] has a single variant.
//! * Tray items exist only when the host reports a tray. "Next local playlist entry" appears
//!   only when the controller reports a local playlist that supports it; it is never shown as
//!   a fake live action.
//! * Closing the controls explains what keeps running and how to reopen them, and explains a
//!   retained unapplied draft. Relaunching the executable always reopens the controls, which is
//!   the recovery path on desktops without a tray.

use crate::capability::CapabilityState;
use crate::editor::{EditorAction, EditorModel, UiCommand};
use crate::errors::RecoveryAction;
use crate::progress::ProgressCommand;
use crate::status::{PauseReason, Playback, StatusReport};
use crate::{Navigation, Page};

/// A subarea of a primary page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Subarea {
    pub id: &'static str,
    pub title: &'static str,
}

const fn sub(id: &'static str, title: &'static str) -> Subarea {
    Subarea { id, title }
}

const LIBRARY: [Subarea; 6] = [
    sub("installed", "Installed packages"),
    sub("imports", "Your imports"),
    sub("favorites", "Favorites"),
    sub("tags", "Tags"),
    sub("compatibility", "Compatibility filters"),
    sub(
        "catalog",
        "Online catalog (optional, off until you enable it)",
    ),
];
const EDITOR: [Subarea; 7] = [
    sub("preview", "Preview"),
    sub("source", "Source and conversion"),
    sub("style", "Style"),
    sub("scene", "Scene and effects"),
    sub("interaction", "Interaction"),
    sub("transitions", "Transitions"),
    sub("export", "Export"),
];
const DISPLAYS: [Subarea; 4] = [
    sub("assignments", "Assignments"),
    sub("modes", "Mirror, span and sync"),
    sub("scale", "Scale diagnostics"),
    sub("status", "Per-display status"),
];
const SETTINGS: [Subarea; 6] = [
    sub("performance", "Performance and power"),
    sub("permissions", "Permissions"),
    sub("storage", "Storage"),
    sub("accessibility", "Accessibility"),
    sub("startup", "Startup"),
    sub("diagnostics", "Advanced diagnostics"),
];

impl Page {
    /// Navigation label.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Editor => "Editor",
            Self::Displays => "Displays",
            Self::Settings => "Settings",
        }
    }

    /// Source-defined subareas of this page, in order.
    #[must_use]
    pub const fn subareas(self) -> &'static [Subarea] {
        match self {
            Self::Library => &LIBRARY,
            Self::Editor => &EDITOR,
            Self::Displays => &DISPLAYS,
            Self::Settings => &SETTINGS,
        }
    }
}

/// A keyboard-focusable shell region.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FocusTarget {
    Navigation(Page),
    Search,
    Status,
    /// The current page's content (owned by the page itself).
    Content,
}

/// Tab order of the shell regions.
pub const FOCUS_ORDER: [FocusTarget; 7] = [
    FocusTarget::Navigation(Page::Library),
    FocusTarget::Navigation(Page::Editor),
    FocusTarget::Navigation(Page::Displays),
    FocusTarget::Navigation(Page::Settings),
    FocusTarget::Search,
    FocusTarget::Status,
    FocusTarget::Content,
];

/// Where a shortcut is active.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShortcutScope {
    /// Only while an AsciiWall window has keyboard focus. There is no global scope.
    FocusedWindow,
}

/// A visible keyboard shortcut.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Shortcut {
    pub chord: &'static str,
    pub label: &'static str,
    pub scope: ShortcutScope,
}

const fn shortcut(chord: &'static str, label: &'static str) -> Shortcut {
    Shortcut {
        chord,
        label,
        scope: ShortcutScope::FocusedWindow,
    }
}

/// Shell shortcuts, shown next to their controls. Editor shortcuts are
/// [`EditorAction::for_shortcut`].
pub const SHELL_SHORTCUTS: [Shortcut; 7] = [
    shortcut("Ctrl+1", "Go to Library"),
    shortcut("Ctrl+2", "Go to Editor"),
    shortcut("Ctrl+3", "Go to Displays"),
    shortcut("Ctrl+4", "Go to Settings"),
    shortcut("Ctrl+F", "Search settings"),
    shortcut("Tab", "Next area"),
    shortcut("Shift+Tab", "Previous area"),
];

/// What closing the controls window does.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CloseBehavior {
    /// Keep the wallpaper running and hide the controls.
    #[default]
    KeepRunning,
    /// Stop the wallpaper and exit.
    Quit,
}

/// Tray or menu-bar action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayAction {
    Open,
    PauseResume,
    NextPlaylistEntry,
    Displays,
    RefreshRepair,
    Quit,
}

/// One tray menu item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrayItem {
    pub action: TrayAction,
    pub label: String,
    pub enabled: bool,
}

/// Commands the shell sends to the application controller.
#[derive(Clone, Debug, PartialEq)]
pub enum ShellCommand {
    /// An editor command (preview, Apply, cancel ...).
    Editor(UiCommand),
    /// Show and focus the controls window.
    ShowControls,
    /// Hide the controls; the wallpaper keeps running.
    HideControls,
    /// Pause or resume by user request; the controller reports the result.
    SetUserPaused(bool),
    /// Advance a supported local playlist.
    NextPlaylistEntry,
    /// Rebuild surfaces and graphics resources.
    RefreshRepair,
    /// Run an error's recovery action.
    Recover(RecoveryAction),
    /// Cancel a long task.
    Progress(ProgressCommand),
    /// Stop the wallpaper and exit.
    Quit,
}

/// Result of closing the controls.
#[derive(Clone, Debug, PartialEq)]
pub struct CloseOutcome {
    pub commands: Vec<ShellCommand>,
    /// Explanations shown as the window closes (or in the next launch if it is already gone).
    pub explanations: Vec<String>,
}

/// Host facts the shell needs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellHost {
    /// Tray or menu-bar availability as reported by the platform host.
    pub tray: CapabilityState,
    /// Whether the controller reports a local playlist that can advance.
    pub playlist_next_supported: bool,
}

impl Default for ShellHost {
    fn default() -> Self {
        Self {
            tray: CapabilityState::Unknown,
            playlist_next_supported: false,
        }
    }
}

/// The shell model.
#[derive(Clone, Debug)]
pub struct Shell {
    navigation: Navigation,
    focus: FocusTarget,
    search: String,
    close_behavior: CloseBehavior,
    host: ShellHost,
    controls_visible: bool,
}

impl Default for Shell {
    fn default() -> Self {
        Self::new()
    }
}

/// Maximum bytes of a settings search query.
pub const MAX_SEARCH_BYTES: usize = 128;

impl Shell {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            navigation: Navigation::new(),
            focus: FocusTarget::Navigation(Page::Library),
            search: String::new(),
            close_behavior: CloseBehavior::KeepRunning,
            host: ShellHost {
                tray: CapabilityState::Unknown,
                playlist_next_supported: false,
            },
            controls_visible: true,
        }
    }

    #[must_use]
    pub const fn page(&self) -> Page {
        self.navigation.current()
    }

    #[must_use]
    pub const fn focus(&self) -> FocusTarget {
        self.focus
    }

    #[must_use]
    pub fn search(&self) -> &str {
        &self.search
    }

    #[must_use]
    pub const fn controls_visible(&self) -> bool {
        self.controls_visible
    }

    #[must_use]
    pub const fn close_behavior(&self) -> CloseBehavior {
        self.close_behavior
    }

    pub fn set_close_behavior(&mut self, behavior: CloseBehavior) {
        self.close_behavior = behavior;
    }

    pub fn set_host(&mut self, host: ShellHost) {
        self.host = host;
    }

    /// Moves to `page`. Never blocked.
    pub fn go(&mut self, page: Page) {
        self.navigation.go(page);
    }

    /// Sets the settings search text (bounded; control characters dropped). Typing a query
    /// shows the Settings page.
    pub fn set_search(&mut self, query: &str) {
        self.search.clear();
        for character in query.chars().filter(|character| !character.is_control()) {
            if self.search.len() + character.len_utf8() > MAX_SEARCH_BYTES {
                break;
            }
            self.search.push(character);
        }
        if !self.search.trim().is_empty() {
            self.navigation.go(Page::Settings);
        }
    }

    /// Handles a window-local key chord. Returns whether the shell consumed it.
    pub fn key(&mut self, chord: &str) -> bool {
        match chord {
            "Tab" => self.step_focus(1),
            "Shift+Tab" => self.step_focus(FOCUS_ORDER.len() - 1),
            "Ctrl+1" => self.go(Page::Library),
            "Ctrl+2" => self.go(Page::Editor),
            "Ctrl+3" => self.go(Page::Displays),
            "Ctrl+4" => self.go(Page::Settings),
            "Ctrl+F" => self.focus = FocusTarget::Search,
            "Enter" | "Space" => match self.focus {
                FocusTarget::Navigation(page) => self.go(page),
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    fn step_focus(&mut self, by: usize) {
        let index = FOCUS_ORDER
            .iter()
            .position(|target| *target == self.focus)
            .unwrap_or(0);
        self.focus = FOCUS_ORDER[(index + by) % FOCUS_ORDER.len()];
    }

    /// Tray items, or `None` when the host has no tray. Pause/Resume follows the controller's
    /// reported user pause, not the last click.
    #[must_use]
    pub fn tray_menu(&self, status: Option<&StatusReport>) -> Option<Vec<TrayItem>> {
        if self.host.tray != CapabilityState::Available {
            return None;
        }
        let user_paused = status.is_some_and(|report| {
            report.pause_reasons.contains(&PauseReason::User)
                || report.playback == Playback::Stopped
        });
        let mut items = vec![
            item(TrayAction::Open, "Open AsciiWall", true),
            item(
                TrayAction::PauseResume,
                if user_paused { "Resume" } else { "Pause" },
                status.is_some(),
            ),
        ];
        if self.host.playlist_next_supported {
            items.push(item(
                TrayAction::NextPlaylistEntry,
                "Next playlist entry",
                status.is_some_and(|report| report.active.is_some()),
            ));
        }
        items.extend([
            item(TrayAction::Displays, "Display assignments", true),
            item(TrayAction::RefreshRepair, "Refresh and repair", true),
            item(TrayAction::Quit, "Quit AsciiWall", true),
        ]);
        Some(items)
    }

    /// Runs a tray action. Unsupported or disabled actions emit nothing.
    pub fn tray_action(
        &mut self,
        action: TrayAction,
        status: Option<&StatusReport>,
    ) -> Vec<ShellCommand> {
        let Some(menu) = self.tray_menu(status) else {
            return Vec::new();
        };
        if !menu
            .iter()
            .any(|entry| entry.action == action && entry.enabled)
        {
            return Vec::new();
        }
        match action {
            TrayAction::Open => self.show(),
            TrayAction::PauseResume => {
                let resume = menu
                    .iter()
                    .any(|entry| entry.action == action && entry.label == "Resume");
                vec![ShellCommand::SetUserPaused(!resume)]
            }
            TrayAction::NextPlaylistEntry => vec![ShellCommand::NextPlaylistEntry],
            TrayAction::Displays => {
                self.navigation.go(Page::Displays);
                self.show()
            }
            TrayAction::RefreshRepair => vec![ShellCommand::RefreshRepair],
            TrayAction::Quit => vec![ShellCommand::Quit],
        }
    }

    /// Closes the controls window according to the close behaviour. The editor panel is
    /// closed through `dispatch`, so a dirty draft is retained and explained, never applied.
    pub fn close(&mut self, editor: &mut EditorModel) -> CloseOutcome {
        let mut explanations = Vec::new();
        let draft = editor.unapplied_explanation();
        let mut commands: Vec<ShellCommand> = editor
            .dispatch(EditorAction::ClosePanel)
            .unwrap_or_default()
            .into_iter()
            .map(ShellCommand::Editor)
            .collect();
        match self.close_behavior {
            CloseBehavior::Quit => {
                if let Some(draft) = draft {
                    explanations.push(format!(
                        "{draft} It is not applied and is discarded when AsciiWall quits."
                    ));
                }
                explanations.push(
                    "AsciiWall quits and the animated wallpaper stops. You can change this in \
                     Settings > Startup."
                        .to_owned(),
                );
                commands.push(ShellCommand::Quit);
            }
            CloseBehavior::KeepRunning => {
                if let Some(draft) = draft {
                    explanations.push(format!(
                        "{draft} It is kept as a draft and is not applied until you select Apply."
                    ));
                }
                explanations.push(if self.host.tray == CapabilityState::Available {
                    "AsciiWall keeps running in the background. Open it again from its \
                     notification-area icon, or start AsciiWall again."
                        .to_owned()
                } else {
                    "AsciiWall keeps running in the background. This desktop has no \
                     notification-area icon, so start AsciiWall again to reopen these controls."
                        .to_owned()
                });
                self.controls_visible = false;
                commands.push(ShellCommand::HideControls);
            }
        }
        CloseOutcome {
            commands,
            explanations,
        }
    }

    /// A second launch of the executable (or a single-instance activation). Always reopens the
    /// controls, with or without a tray.
    pub fn relaunched(&mut self, editor: &mut EditorModel) -> Vec<ShellCommand> {
        let _ = editor.dispatch(EditorAction::OpenPanel);
        self.show()
    }

    fn show(&mut self) -> Vec<ShellCommand> {
        self.controls_visible = true;
        vec![ShellCommand::ShowControls]
    }
}

fn item(action: TrayAction, label: &str, enabled: bool) -> TrayItem {
    TrayItem {
        action,
        label: label.to_owned(),
        enabled,
    }
}
