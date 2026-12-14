// Desktop shell controller (UIX-001): binds the tested `ascii_ui` shell model to the native
// desktop host.
//
// - The tray menu and its actions are `Shell::tray_menu` / `Shell::tray_action` over a status
//   report built from what the host really reports: no report while no wallpaper surface is
//   live, so Pause/Resume cannot claim a state the host does not have.
// - Closing the controls runs `Shell::close` with the effective `ui.close-behavior` setting. Keep-running
//   hides the window to the tray (or minimises it to the taskbar when the desktop has no tray),
//   and the shell's explanation is shown once per run. Quit stops the wallpaper.
// - A second launch reopens the controls through `Shell::relaunched`, with or without a tray.
// - The last applied scene is persisted and restored at startup when it is still offered. Safe
//   mode, a damaged record or a scene that disappeared start the safe built-in scene instead.
// - A clean profile is an offline first run: it starts the safe built-in scene without any
//   account, network, observer prompt or download, and explains local operation once.

use std::sync::Arc;

use ascii_config::{Constraints, Registry};
use ascii_core::MonitorId;
use ascii_ui::capability::CapabilityState;
use ascii_ui::editor::EditorModel;
use ascii_ui::first_run::LOCAL_OPERATION_NOTICE;
use ascii_ui::shell::{CloseBehavior, Shell, ShellCommand, ShellHost, TrayAction, TrayItem};
use ascii_ui::status::{ActiveContent, HostMode, PauseReason, Playback, StatusReport};

use super::shell_state::{
    ClosePreference, LoadedShellState, ShellState, ShellStateFile, ShellStateIssue,
    valid_scene_package,
};

/// The safe built-in scene of a first run, safe mode and every fallback.
pub(crate) const SAFE_SCENE_PACKAGE: &str = "scene.particles";

/// What the live host reports right now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HostStatus {
    /// A wallpaper surface is attached and presenting on at least one display.
    pub(crate) live: bool,
    pub(crate) user_paused: bool,
    /// Display-safe name of the scene on screen.
    pub(crate) scene: String,
    /// The first covered display, for the report's output field.
    pub(crate) output: Option<MonitorId>,
}

/// One-line tray tooltip from host truth.
pub(crate) fn tooltip_text(status: &HostStatus) -> String {
    if !status.live {
        "AsciiWall - wallpaper not running".to_owned()
    } else if status.user_paused {
        format!("AsciiWall - paused: {}", status.scene)
    } else {
        format!("AsciiWall - live: {}", status.scene)
    }
}

/// The controller report the shell model reads. `None` until a surface is live.
pub(crate) fn status_report(status: &HostStatus) -> Option<StatusReport> {
    if !status.live {
        return None;
    }
    Some(StatusReport {
        output: status.output?,
        output_label: "Desktop".to_owned(),
        active: Some(ActiveContent {
            name: status.scene.clone(),
            version: "built-in".to_owned(),
        }),
        host: HostMode::Live,
        playback: if status.user_paused {
            Playback::Paused
        } else {
            Playback::Playing
        },
        pause_reasons: if status.user_paused {
            vec![PauseReason::User]
        } else {
            Vec::new()
        },
        effective_fps: None,
        profile: "default".to_owned(),
        missing_capabilities: Vec::new(),
        candidate: None,
    })
}

/// How the native window carries out `ShellCommand::HideControls`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HideMode {
    /// Remove the window; the tray icon reopens it.
    ToTray,
    /// No tray on this desktop: keep a taskbar button so the controls stay reachable.
    Minimise,
}

/// Result of a close request for the native window.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CloseAction {
    pub(crate) commands: Vec<ShellCommand>,
    /// Explanation to show, at most once per run for keep-running.
    pub(crate) explanation: Option<String>,
}

pub(crate) struct DesktopShell {
    shell: Shell,
    editor: EditorModel,
    file: ShellStateFile,
    state: ShellState,
    issue: Option<ShellStateIssue>,
    close: ClosePreference,
    tray: bool,
    background_explained: bool,
}

impl DesktopShell {
    /// Loads the persisted preferences; damaged records fall back to the defaults.
    pub(crate) fn load(file: ShellStateFile) -> Self {
        let LoadedShellState { state, issue } = file.load();
        let mut shell = Shell::new();
        shell.set_close_behavior(CloseBehavior::KeepRunning);
        let registry = Arc::new(
            Registry::new(Vec::new())
                .unwrap_or_else(|_| unreachable!("an empty settings registry is valid")),
        );
        Self {
            shell,
            editor: EditorModel::new(registry, Constraints::default()),
            file,
            state,
            issue,
            close: ClosePreference::KeepRunning,
            tray: false,
            background_explained: false,
        }
    }

    /// Why the persisted record was not used, if it was not.
    pub(crate) fn issue(&self) -> Option<ShellStateIssue> {
        self.issue
    }

    /// No usable record: a clean first launch.
    pub(crate) fn is_first_run(&self) -> bool {
        !self.state.first_run_completed
    }

    #[cfg(test)]
    pub(crate) fn close_preference(&self) -> ClosePreference {
        self.close
    }

    /// Records whether the platform accepted the tray icon.
    pub(crate) fn set_tray_available(&mut self, available: bool) {
        self.tray = available;
        self.shell.set_host(ShellHost {
            tray: if available {
                CapabilityState::Available
            } else {
                CapabilityState::Unavailable
            },
            // The desktop has no local playlist, so "Next" is never offered as a fake action.
            playlist_next_supported: false,
        });
    }

    pub(crate) fn hide_mode(&self) -> HideMode {
        if self.tray {
            HideMode::ToTray
        } else {
            HideMode::Minimise
        }
    }

    /// The scene to start with. Safe mode, a first run and a scene that is no longer offered all
    /// start the safe built-in scene.
    pub(crate) fn startup_scene(&self, safe_mode: bool, offered: impl Fn(&str) -> bool) -> String {
        match self.state.scene.as_deref() {
            Some(scene) if !safe_mode && valid_scene_package(scene) && offered(scene) => {
                scene.to_owned()
            }
            _ => SAFE_SCENE_PACKAGE.to_owned(),
        }
    }

    /// The first-run explanation, until the first live assignment completes it.
    pub(crate) fn first_run_notice(&self) -> Option<&'static str> {
        self.is_first_run().then_some(LOCAL_OPERATION_NOTICE)
    }

    /// A scene is live on the desktop: persist it, and complete a first run.
    pub(crate) fn scene_applied(&mut self, package: &str) -> std::io::Result<()> {
        let scene = valid_scene_package(package).then(|| package.to_owned());
        if self.state.scene == scene && self.state.first_run_completed {
            return Ok(());
        }
        self.state.scene = scene;
        self.state.first_run_completed = true;
        self.persist()
    }

    /// Follows the effective `ui.close-behavior` setting; nothing is persisted here, the
    /// settings file is the one record of it.
    pub(crate) fn set_close_preference(&mut self, close: ClosePreference) {
        self.close = close;
        self.shell.set_close_behavior(match close {
            ClosePreference::KeepRunning => CloseBehavior::KeepRunning,
            ClosePreference::Quit => CloseBehavior::Quit,
        });
    }

    fn persist(&mut self) -> std::io::Result<()> {
        self.file.save(&self.state)?;
        self.issue = None;
        Ok(())
    }

    /// The user closed the controls window.
    pub(crate) fn close(&mut self) -> CloseAction {
        let outcome = self.shell.close(&mut self.editor);
        let quitting = outcome.commands.contains(&ShellCommand::Quit);
        let explanation = if quitting || !self.background_explained {
            self.background_explained |= !quitting;
            Some(outcome.explanations.join(" "))
        } else {
            None
        };
        CloseAction {
            commands: outcome.commands,
            explanation: explanation.filter(|text| !text.is_empty()),
        }
    }

    /// A second launch asked this instance to reopen its controls.
    pub(crate) fn relaunched(&mut self) -> Vec<ShellCommand> {
        self.shell.relaunched(&mut self.editor)
    }

    #[cfg(test)]
    pub(crate) fn controls_visible(&self) -> bool {
        self.shell.controls_visible()
    }

    pub(crate) fn tray_menu(&self, status: &HostStatus) -> Option<Vec<TrayItem>> {
        self.shell.tray_menu(status_report(status).as_ref())
    }

    pub(crate) fn tray_action(
        &mut self,
        action: TrayAction,
        status: &HostStatus,
    ) -> Vec<ShellCommand> {
        self.shell
            .tray_action(action, status_report(status).as_ref())
    }
}

#[cfg(test)]
mod desktop_shell_tests {
    use super::*;
    use std::path::PathBuf;

    fn data_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "asciiwall-desktop-shell-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn live(paused: bool) -> HostStatus {
        HostStatus {
            live: true,
            user_paused: paused,
            scene: "Event Horizon".to_owned(),
            output: Some(MonitorId::new([7; 16]).unwrap()),
        }
    }

    fn offline() -> HostStatus {
        HostStatus {
            live: false,
            user_paused: false,
            scene: "Particles".to_owned(),
            output: None,
        }
    }

    #[test]
    fn a_clean_offline_first_launch_starts_the_safe_scene_and_completes_on_live() {
        let root = data_root("first-run");
        let mut shell = DesktopShell::load(ShellStateFile::in_data_root(&root));
        assert!(shell.is_first_run());
        assert_eq!(shell.issue(), Some(ShellStateIssue::Missing));
        assert_eq!(shell.startup_scene(false, |_| true), SAFE_SCENE_PACKAGE);
        let notice = shell.first_run_notice().unwrap();
        assert!(notice.contains("runs entirely on this computer"));
        assert!(notice.contains("nothing is downloaded"));
        // Nothing is written until the safe scene is actually live.
        assert!(!root.exists());
        shell.scene_applied(SAFE_SCENE_PACKAGE).unwrap();
        assert!(!shell.is_first_run());
        let again = DesktopShell::load(ShellStateFile::in_data_root(&root));
        assert!(!again.is_first_run() && again.first_run_notice().is_none());
        assert_eq!(again.startup_scene(false, |_| true), SAFE_SCENE_PACKAGE);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_last_applied_scene_is_restored_unless_unsafe_or_gone() {
        let root = data_root("restore");
        let mut shell = DesktopShell::load(ShellStateFile::in_data_root(&root));
        shell
            .scene_applied("org.asciiwall.library.event-horizon")
            .unwrap();
        let restarted = DesktopShell::load(ShellStateFile::in_data_root(&root));
        assert_eq!(
            restarted.startup_scene(false, |scene| scene.ends_with("event-horizon")),
            "org.asciiwall.library.event-horizon"
        );
        // Safe mode never restores a scene that may be the cause of the crash loop.
        assert_eq!(restarted.startup_scene(true, |_| true), SAFE_SCENE_PACKAGE);
        // An uninstalled package falls back instead of failing the launch.
        assert_eq!(
            restarted.startup_scene(false, |_| false),
            SAFE_SCENE_PACKAGE
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn closing_keeps_running_in_the_tray_and_explains_once() {
        let root = data_root("close");
        let mut shell = DesktopShell::load(ShellStateFile::in_data_root(&root));
        shell.set_tray_available(true);
        assert_eq!(shell.hide_mode(), HideMode::ToTray);
        let first = shell.close();
        assert_eq!(first.commands, [ShellCommand::HideControls]);
        assert!(
            first
                .explanation
                .as_deref()
                .is_some_and(|text| text.contains("notification-area icon"))
        );
        assert!(!shell.controls_visible());
        assert_eq!(shell.close().explanation, None, "explained once per run");
        // The tray reopens the controls; so does a relaunch.
        assert_eq!(
            shell.tray_action(TrayAction::Open, &offline()),
            [ShellCommand::ShowControls]
        );
        assert!(shell.controls_visible());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn without_a_tray_close_minimises_and_relaunch_reopens() {
        let root = data_root("no-tray");
        let mut shell = DesktopShell::load(ShellStateFile::in_data_root(&root));
        shell.set_tray_available(false);
        assert_eq!(shell.hide_mode(), HideMode::Minimise);
        assert!(shell.tray_menu(&live(false)).is_none());
        let close = shell.close();
        assert_eq!(close.commands, [ShellCommand::HideControls]);
        assert!(close.explanation.unwrap().contains("start AsciiWall again"));
        assert_eq!(shell.relaunched(), [ShellCommand::ShowControls]);
        assert!(shell.controls_visible());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_quit_setting_stops_on_close_and_is_not_duplicated_in_the_shell_record() {
        let root = data_root("quit");
        let mut shell = DesktopShell::load(ShellStateFile::in_data_root(&root));
        assert_eq!(shell.close_preference(), ClosePreference::KeepRunning);
        shell.set_close_preference(ClosePreference::from_setting(Some(
            ascii_config::CloseBehavior::Quit,
        )));
        assert_eq!(shell.close_preference(), ClosePreference::Quit);
        // The settings file owns the preference: following it writes no shell record.
        assert!(!root.exists());
        // Switching back to background keeps running again.
        let mut restarted = DesktopShell::load(ShellStateFile::in_data_root(&root));
        assert_eq!(restarted.close_preference(), ClosePreference::KeepRunning);
        restarted.set_close_preference(ClosePreference::Quit);
        let close = restarted.close();
        assert_eq!(close.commands, [ShellCommand::Quit]);
        assert!(
            close
                .explanation
                .unwrap()
                .contains("animated wallpaper stops")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_tray_follows_host_truth_not_clicks() {
        let root = data_root("tray");
        let mut shell = DesktopShell::load(ShellStateFile::in_data_root(&root));
        shell.set_tray_available(true);
        // No live surface: Pause/Resume is shown but disabled and emits nothing.
        let menu = shell.tray_menu(&offline()).unwrap();
        assert!(
            !menu
                .iter()
                .any(|item| item.action == TrayAction::PauseResume && item.enabled)
        );
        assert!(
            shell
                .tray_action(TrayAction::PauseResume, &offline())
                .is_empty()
        );
        assert!(
            !menu
                .iter()
                .any(|item| item.action == TrayAction::NextPlaylistEntry)
        );
        // Live and playing: Pause asks the controller to pause; paused: Resume resumes.
        assert_eq!(
            shell.tray_action(TrayAction::PauseResume, &live(false)),
            [ShellCommand::SetUserPaused(true)]
        );
        let paused = shell.tray_menu(&live(true)).unwrap();
        assert!(
            paused
                .iter()
                .any(|item| item.label == "Resume" && item.enabled)
        );
        assert_eq!(
            shell.tray_action(TrayAction::PauseResume, &live(true)),
            [ShellCommand::SetUserPaused(false)]
        );
        assert_eq!(
            shell.tray_action(TrayAction::RefreshRepair, &live(false)),
            [ShellCommand::RefreshRepair]
        );
        assert_eq!(
            shell.tray_action(TrayAction::Quit, &offline()),
            [ShellCommand::Quit]
        );
        assert_eq!(
            tooltip_text(&offline()),
            "AsciiWall - wallpaper not running"
        );
        assert_eq!(
            tooltip_text(&live(true)),
            "AsciiWall - paused: Event Horizon"
        );
        assert_eq!(
            tooltip_text(&live(false)),
            "AsciiWall - live: Event Horizon"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
