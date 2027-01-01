// Daemon shell controller (APP-001, UIX-001 tray, status, first-run and relaunch criteria).
//
// The daemon has no window. This controller turns the few user entry points it still owns into
// commands for the run loop:
//
// - the tray menu (see `tray.rs`): Open AsciiWall, Pause/Resume, Next, a scene, Quit, each only
//   when the host's reported state allows it;
// - a relaunch of the daemon while it runs: open the settings app (the recovery path on desktops
//   without a notification area, together with the Start-menu shortcut of the app);
// - `startup.open-settings = true`: open the settings app once after an autostart;
// - the persisted shell state: the last applied scene is restored at startup when it is still
//   offered. Safe mode, a damaged record or a scene that disappeared start the safe built-in
//   scene instead;
// - an offline first run: a clean profile starts the safe built-in scene without any account,
//   network, observer prompt or download, and explains local operation once.
//
// Closing the settings app is the app's own business (`ui.close-behavior`); it never reaches the
// daemon except as an ordinary `controller.quit` request when the user chose to stop the
// wallpaper too.

use super::shell_state::{
    LoadedShellState, ShellState, ShellStateFile, ShellStateIssue, valid_scene_package,
};
use super::tray::{TrayAction, TrayStatus};

/// The safe built-in scene of a first run, safe mode and every fallback.
pub(crate) const SAFE_SCENE_PACKAGE: &str = "scene.particles";

/// The offline first-run explanation shown once, from the tray (or the event log without one).
pub(crate) const LOCAL_OPERATION_NOTICE: &str = "AsciiWall runs entirely on this computer. You do \
     not need an account, network access, or permission to watch your keyboard or mouse, and \
     nothing is downloaded. Open AsciiWall from this icon to pick a scene.";

/// What the run loop must do for a shell entry point.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DaemonCommand {
    /// Launch (or focus) the settings app.
    OpenSettings,
    /// Set or clear the user pause reason on every display.
    SetUserPaused(bool),
    /// Advance the active playlist.
    Next,
    /// Apply this scene package to every display.
    ApplyScene(String),
    /// Graceful shutdown: stop rendering, detach, restore the static wallpaper, exit.
    Quit,
}

pub(crate) struct DaemonShell {
    file: ShellStateFile,
    state: ShellState,
    issue: Option<ShellStateIssue>,
    tray: bool,
}

impl DaemonShell {
    /// Loads the persisted state; damaged records fall back to the defaults.
    pub(crate) fn load(file: ShellStateFile) -> Self {
        let LoadedShellState { state, issue } = file.load();
        Self {
            file,
            state,
            issue,
            tray: false,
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

    /// Records whether the platform accepted the tray icon.
    pub(crate) fn set_tray_available(&mut self, available: bool) {
        self.tray = available;
    }

    /// Whether the daemon has a notification-area icon.
    #[cfg(test)]
    pub(crate) fn has_tray(&self) -> bool {
        self.tray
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
        self.file.save(&self.state)?;
        self.issue = None;
        Ok(())
    }

    /// A second launch of the daemon asked this instance to open the settings app.
    pub(crate) fn relaunched(&self) -> DaemonCommand {
        DaemonCommand::OpenSettings
    }

    /// Commands at startup: `startup.open-settings` opens the settings app once after an
    /// autostart. A manual start opens nothing by itself; the user started the daemon, not the
    /// app (the app's Start-menu shortcut starts the app, which starts the daemon if needed).
    pub(crate) fn startup_commands(
        &self,
        autostart: bool,
        open_settings: bool,
    ) -> Vec<DaemonCommand> {
        if autostart && open_settings {
            vec![DaemonCommand::OpenSettings]
        } else {
            Vec::new()
        }
    }

    /// The command for a tray action chosen from the menu built for `status`. An action the
    /// status does not allow (Pause while nothing is live, Next without a playlist, a scene index
    /// that is no longer offered) emits nothing.
    pub(crate) fn tray_action(
        &self,
        action: TrayAction,
        status: &TrayStatus,
    ) -> Option<DaemonCommand> {
        match action {
            TrayAction::Open => Some(DaemonCommand::OpenSettings),
            TrayAction::PauseResume => status
                .live
                .then_some(DaemonCommand::SetUserPaused(!status.user_paused)),
            TrayAction::Next => {
                (status.live && status.playlist_active).then_some(DaemonCommand::Next)
            }
            TrayAction::Scene(index) => status
                .scenes
                .get(index)
                .filter(|_| index < super::tray::MAX_TRAY_SCENES)
                .map(|scene| DaemonCommand::ApplyScene(scene.package.clone())),
            TrayAction::Quit => Some(DaemonCommand::Quit),
        }
    }
}

#[cfg(test)]
mod daemon_shell_tests {
    use super::*;
    use crate::tray::TrayScene;
    use std::path::PathBuf;

    fn data_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "asciiwall-daemon-shell-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn status(live: bool, paused: bool, playlist: bool) -> TrayStatus {
        TrayStatus {
            live,
            user_paused: paused,
            playlist_active: playlist,
            scene: "Event Horizon".to_owned(),
            active_package: "scene.event-horizon".to_owned(),
            scenes: vec![
                TrayScene {
                    package: "scene.particles".to_owned(),
                    title: "Particles".to_owned(),
                },
                TrayScene {
                    package: "scene.event-horizon".to_owned(),
                    title: "Event Horizon".to_owned(),
                },
            ],
            hidden_reason: None,
        }
    }

    #[test]
    fn a_clean_offline_first_launch_starts_the_safe_scene_and_completes_on_live() {
        let root = data_root("first-run");
        let mut shell = DaemonShell::load(ShellStateFile::in_data_root(&root));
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
        let again = DaemonShell::load(ShellStateFile::in_data_root(&root));
        assert!(!again.is_first_run() && again.first_run_notice().is_none());
        assert_eq!(again.startup_scene(false, |_| true), SAFE_SCENE_PACKAGE);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_last_applied_scene_is_restored_unless_unsafe_or_gone() {
        let root = data_root("restore");
        let mut shell = DaemonShell::load(ShellStateFile::in_data_root(&root));
        shell
            .scene_applied("org.asciiwall.library.event-horizon")
            .unwrap();
        let restarted = DaemonShell::load(ShellStateFile::in_data_root(&root));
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
    fn relaunch_and_autostart_open_the_settings_app_with_or_without_a_tray() {
        let root = data_root("relaunch");
        let mut shell = DaemonShell::load(ShellStateFile::in_data_root(&root));
        for tray in [true, false] {
            shell.set_tray_available(tray);
            assert_eq!(shell.has_tray(), tray);
            assert_eq!(shell.relaunched(), DaemonCommand::OpenSettings);
        }
        assert_eq!(
            shell.startup_commands(true, true),
            [DaemonCommand::OpenSettings]
        );
        assert!(shell.startup_commands(false, true).is_empty());
        assert!(shell.startup_commands(true, false).is_empty());
        assert!(!root.exists(), "entry points write no shell record");
    }

    #[test]
    fn tray_actions_follow_host_truth_not_clicks() {
        let root = data_root("tray");
        let shell = DaemonShell::load(ShellStateFile::in_data_root(&root));
        // No live surface: Pause/Resume and Next emit nothing.
        assert_eq!(
            shell.tray_action(TrayAction::PauseResume, &status(false, false, true)),
            None
        );
        assert_eq!(
            shell.tray_action(TrayAction::Next, &status(false, false, true)),
            None
        );
        // Live: Pause pauses, Resume resumes; Next only with a playlist.
        assert_eq!(
            shell.tray_action(TrayAction::PauseResume, &status(true, false, false)),
            Some(DaemonCommand::SetUserPaused(true))
        );
        assert_eq!(
            shell.tray_action(TrayAction::PauseResume, &status(true, true, false)),
            Some(DaemonCommand::SetUserPaused(false))
        );
        assert_eq!(
            shell.tray_action(TrayAction::Next, &status(true, false, false)),
            None
        );
        assert_eq!(
            shell.tray_action(TrayAction::Next, &status(true, false, true)),
            Some(DaemonCommand::Next)
        );
        assert_eq!(
            shell.tray_action(TrayAction::Scene(0), &status(true, false, false)),
            Some(DaemonCommand::ApplyScene("scene.particles".to_owned()))
        );
        assert_eq!(
            shell.tray_action(TrayAction::Scene(5), &status(true, false, false)),
            None
        );
        assert_eq!(
            shell.tray_action(TrayAction::Open, &status(false, false, false)),
            Some(DaemonCommand::OpenSettings)
        );
        assert_eq!(
            shell.tray_action(TrayAction::Quit, &status(false, false, false)),
            Some(DaemonCommand::Quit)
        );
    }
}
