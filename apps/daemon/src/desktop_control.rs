// Desktop controller integration (SEC-001 production integration, QA-001 live host).
//
// `DesktopControl` owns the authenticated per-session controller endpoint of the desktop
// (`ascii_ipc::ControllerService`, namespace `desktop`) and its discovery authority, so the
// separately started `asciiwall` CLI can find it. The command state behind the endpoint is the
// first-party `ControllerCommands` handler. The UI thread polls this module once per loop
// iteration and executes what clients asked for against the live `WindowsHost`:
//
// - display IDs (`display-1`, ...) are the host's current outputs ordered by origin; a topology
//   change publishes a new display set and a new revision;
// - every display starts with the shared scene assigned (`scene.<name>` built-in packages);
// - `wallpaper pause|resume` gates presentation per display; the Pause button is the same user
//   reason on every display, and a locked session adds the controller-owned `session_locked`
//   reason that a client resume cannot clear;
// - `wallpaper stop` detaches that display's surface and keeps it uncovered until a client
//   applies a scene to it again; `wallpaper apply scene.<name>` switches the one shared scene;
// - `quit` runs the normal graceful shutdown; `refresh` scopes are executed by the loop;
// - each assigned display's surface is a supervised in-process host: losing it programs the
//   bounded restart policy, and three failures in five minutes disable only that display.
//
// The pipe owner thread never calls UI or native code; it only touches the shared command state.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, MutexGuard};
use std::time::Instant;

use ascii_core::MonitorId;
use ascii_ipc::app_feed::{CellSnapshot, SceneEntry, Topic};
use ascii_ipc::commands::{
    CommandState, ControllerCommands, HostComponent, HostDisplay, HostReport, NoStaging,
    PauseReason, Permissions, Request,
};
use ascii_ipc::{ControllerService, Error as IpcError, HostState, HostTicket, Outcome};
use ascii_runtime::diagnostics::{
    ErrorCategory, EventId, EventLog, LogEvent, LogPolicy, RotatingLogFile,
};
use ascii_runtime::refresh::RefreshScope;

/// Controller namespace shared with the CLI's discovery locator.
pub(crate) const CONTROLLER_APPLICATION: &str = "desktop";
/// Prefix of the built-in scene packages the desktop installs at startup.
pub(crate) const SCENE_PACKAGE_PREFIX: &str = "scene.";

/// Why the desktop controller endpoint could not be started.
#[derive(Debug)]
pub(crate) enum StartError {
    /// Another AsciiWall desktop controller already runs for this user, logon and integrity.
    AlreadyRunning,
}

/// One physical output as the host currently enumerates it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LiveDisplay {
    pub monitor: MonitorId,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// A wallpaper surface lease currently covers this display.
    pub covered: bool,
}

/// Work the UI loop must perform after a poll.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Directives {
    /// A client asked the controller to quit: run the graceful shutdown.
    pub quit: bool,
    /// A client assigned this built-in scene package; switch the shared scene to it.
    pub scene: Option<String>,
    /// Accepted refresh scopes, oldest first.
    pub refreshes: Vec<RefreshScope>,
    /// A client asked the active playlist for its next entry (APP-001 hook, APP-006 runtime).
    pub next: bool,
}

/// Facts the UI loop collects for `wallpaper status` and `asciiwall doctor`.
pub(crate) struct LiveFacts {
    pub health: &'static str,
    pub scene: &'static str,
    pub pointer_observation: bool,
    pub observer_running: bool,
    /// INT-002: `desktop-only` or `global-observed`.
    pub reaction_scope: &'static str,
    /// INT-005: `(feature key, granted | disabled-reason code)`; never observed data.
    pub consent: [(&'static str, &'static str); 3],
}

pub(crate) struct DesktopControl {
    commands: Arc<ControllerCommands>,
    service: Option<ControllerService>,
    /// Current display ID -> monitor mapping.
    displays: Vec<(String, MonitorId)>,
    /// Per-session display numbers by monitor identity.
    numbers: BTreeMap<[u8; ascii_core::ID_BYTES], u32>,
    next_number: u32,
    /// Display IDs a client stopped; they stay uncovered until a client applies a scene again.
    stopped: BTreeSet<String>,
    tickets: BTreeMap<String, HostTicket>,
    current_package: String,
    session_locked: bool,
    static_wallpaper_restore: bool,
    last_report: Option<HostReport>,
    /// Structured, rate-limited lifecycle events and their bounded rotating file sink.
    events: EventLog,
    event_file: Option<RotatingLogFile>,
}

impl DesktopControl {
    /// Starts the production endpoint. `packages` are the built-in scene package IDs and
    /// `current` the package of the scene shown first.
    pub(crate) fn start_in(
        application: &str,
        packages: &[String],
        current: &str,
    ) -> Result<Self, StartError> {
        let mut state = CommandState::awaiting_displays();
        for package in packages {
            let installed = state.owner_publish(&Request::Import {
                package_id: package.clone(),
                units: 1,
            });
            debug_assert!(matches!(installed, Outcome::Succeeded { .. }));
        }
        let commands = Arc::new(ControllerCommands::new(state, Permissions::ALL, NoStaging));
        let service = match ControllerService::start(application, Arc::clone(&commands)) {
            Ok(service) => Some(service),
            Err(IpcError::ControllerOccupied) => return Err(StartError::AlreadyRunning),
            // The wallpaper still runs without CLI control; the host report says so.
            Err(_) => None,
        };
        Ok(Self {
            commands,
            service,
            displays: Vec::new(),
            numbers: BTreeMap::new(),
            next_number: 0,
            stopped: BTreeSet::new(),
            tickets: BTreeMap::new(),
            current_package: current.to_owned(),
            session_locked: false,
            static_wallpaper_restore: false,
            last_report: None,
            events: EventLog::new(LogPolicy::default()),
            event_file: None,
        })
    }

    /// Whether separately started clients can reach this controller.
    pub(crate) fn reachable(&self) -> bool {
        self.service
            .as_ref()
            .is_some_and(|service| service.discovery_error().is_none())
    }

    fn state(&self) -> Option<MutexGuard<'_, CommandState>> {
        self.commands.state()
    }

    /// Publishes the live outputs, assigns the shared scene to displays that (re)appear unless a
    /// client stopped them, and supervises each assigned display's surface as an in-process host.
    pub(crate) fn sync_displays(&mut self, live: &[LiveDisplay], now: Instant) {
        // Stable per-session IDs: a monitor keeps its number while the controller runs, so an
        // unplug/replug of the same identity never moves a client's target to another output.
        let mut present: Vec<(u32, LiveDisplay)> = live
            .iter()
            .map(|display| {
                let number = *self
                    .numbers
                    .entry(*display.monitor.as_bytes())
                    .or_insert_with(|| {
                        self.next_number = self.next_number.saturating_add(1);
                        self.next_number
                    });
                (number, *display)
            })
            .collect();
        present.sort_by_key(|(number, _)| *number);
        present.truncate(ascii_ipc::commands::MAX_DISPLAYS);
        let mapping: Vec<(String, LiveDisplay)> = present
            .into_iter()
            .map(|(number, display)| (format!("display-{number}"), display))
            .collect();
        let Some(mut state) = self.commands.state() else {
            return;
        };
        let ids: Vec<String> = mapping.iter().map(|(id, _)| id.clone()).collect();
        if state.replace_displays(ids).is_err() {
            return;
        }
        for (id, _) in &mapping {
            let appeared = !self.displays.iter().any(|(known, _)| known == id);
            if appeared && !self.stopped.contains(id) && state.assignment(id).is_none() {
                let _ = state.owner_publish(&Request::Apply {
                    display_id: id.clone(),
                    package_id: self.current_package.clone(),
                });
                if self.session_locked {
                    state.set_system_pause(id, PauseReason::SessionLocked, true);
                }
            }
            if state.assignment(id).is_none() {
                self.stopped.insert(id.clone());
            } else {
                self.stopped.remove(id);
            }
        }
        // Host supervision: a covered assigned display is a connected host; an assigned display
        // that lost its surface is a host failure with bounded retry and a circuit breaker.
        let _ = state.hosts_mut().due_launches(now);
        self.tickets
            .retain(|id, _| mapping.iter().any(|(display, _)| display == id));
        for (id, display) in &mapping {
            let Some(assignment) = state.assignment(id).map(|a| a.id) else {
                self.tickets.remove(id);
                continue;
            };
            if self
                .tickets
                .get(id)
                .is_some_and(|ticket| ticket.assignment() != assignment)
            {
                // The assignment was replaced (stop then apply): its old ticket is stale.
                self.tickets.remove(id);
            }
            match (display.covered, self.tickets.get(id).copied()) {
                (true, None) => {
                    if state.hosts().state(assignment) == Some(HostState::AwaitingLaunch)
                        && let Ok(ticket) = state.hosts_mut().attach_local(assignment)
                    {
                        self.tickets.insert(id.clone(), ticket);
                    }
                }
                (false, Some(ticket)) => {
                    let _ = state.hosts_mut().disconnected(ticket, now);
                    self.tickets.remove(id);
                }
                _ => {}
            }
        }
        drop(state);
        self.displays = mapping
            .into_iter()
            .map(|(id, display)| (id, display.monitor))
            .collect();
    }

    /// Displays the host must not attach or present: no assignment (stopped by a client) or a
    /// host whose restart circuit breaker opened.
    pub(crate) fn excluded(&self) -> Vec<MonitorId> {
        let Some(state) = self.state() else {
            return Vec::new();
        };
        self.displays
            .iter()
            .filter(|(id, _)| match state.assignment(id) {
                None => true,
                Some(assignment) => state.hosts().state(assignment.id) == Some(HostState::Disabled),
            })
            .map(|(_, monitor)| *monitor)
            .collect()
    }

    /// Displays whose assignment has any pause reason; their surfaces keep the last frame.
    pub(crate) fn paused(&self) -> Vec<MonitorId> {
        let Some(state) = self.state() else {
            return Vec::new();
        };
        self.displays
            .iter()
            .filter(|(id, _)| state.assignment(id).is_some_and(|a| a.paused()))
            .map(|(_, monitor)| *monitor)
            .collect()
    }

    /// How many displays have an assignment.
    pub(crate) fn assignment_count(&self) -> usize {
        self.state().map_or(0, |state| state.assignments().count())
    }

    /// Every pause reason on any assignment, by its wire name.
    pub(crate) fn pause_reasons(&self) -> std::collections::BTreeSet<&'static str> {
        let Some(state) = self.state() else {
            return std::collections::BTreeSet::new();
        };
        state
            .assignments()
            .flat_map(|(_, assignment)| {
                PauseReason::ALL
                    .into_iter()
                    .filter(move |reason| assignment.pause.contains(*reason))
                    .map(PauseReason::name)
            })
            .collect()
    }

    /// True when at least one display is assigned and every assigned display carries the user
    /// pause reason: the Pause button shows "Resume".
    pub(crate) fn user_paused(&self) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let mut any = false;
        for (_, assignment) in state.assignments() {
            any = true;
            if !assignment.pause.contains(PauseReason::User) {
                return false;
            }
        }
        any
    }

    /// The Pause/Resume button: the user reason on every assigned display.
    pub(crate) fn set_user_paused(&self, paused: bool) {
        let Some(mut state) = self.state() else {
            return;
        };
        let targets: Vec<(String, bool)> = state
            .assignments()
            .map(|(id, a)| (id.to_owned(), a.pause.contains(PauseReason::User)))
            .collect();
        for (display_id, current) in targets {
            if current == paused {
                continue;
            }
            let request = if paused {
                Request::Pause { display_id }
            } else {
                Request::Resume { display_id }
            };
            let _ = state.owner_publish(&request);
        }
    }

    /// Session lock is a controller-owned pause reason on every assigned display.
    pub(crate) fn set_session_locked(&mut self, locked: bool) {
        self.session_locked = locked;
        let Some(mut state) = self.commands.state() else {
            return;
        };
        let ids: Vec<String> = state.assignments().map(|(id, _)| id.to_owned()).collect();
        for id in ids {
            state.set_system_pause(&id, PauseReason::SessionLocked, locked);
        }
    }

    /// Reads what clients asked for since the last poll.
    pub(crate) fn poll(&mut self) -> Directives {
        let Some(mut state) = self.commands.state() else {
            return Directives::default();
        };
        let mut directives = Directives {
            quit: state.quit_requested(),
            ..Directives::default()
        };
        while let Some(scope) = state.take_refresh() {
            directives.refreshes.push(scope);
        }
        directives.next = state.feed_mut().take_next();
        // Coalesced notifications whose 250 ms window passed are published from here too, so a
        // subscriber never waits on a client read to see them.
        state.feed_mut().flush(Instant::now());
        directives.scene = state
            .assignments()
            .map(|(_, assignment)| assignment.package_id.as_str())
            .find(|package| *package != self.current_package)
            .map(str::to_owned);
        directives
    }

    /// The owner's wake function: the pipe thread calls it after a request the loop must act on.
    pub(crate) fn set_waker(&self, waker: ascii_ipc::commands::Waker) {
        self.commands.set_waker(waker);
    }

    /// APP-001: publishes the scenes the daemon can apply (`scenes.list`).
    pub(crate) fn publish_scenes(&self, scenes: Vec<SceneEntry>) {
        if let Some(mut state) = self.state() {
            state.feed_mut().publish_scenes(scenes);
        }
    }

    /// APP-001: the settings watcher applied (or rejected) a settings revision.
    pub(crate) fn settings_reloaded(
        &self,
        revision: u64,
        applied: bool,
        reason: Option<&str>,
        effective: serde_json::Value,
    ) {
        if let Some(mut state) = self.state() {
            state.feed_mut().notify(
                Topic::Settings,
                serde_json::json!({
                    "revision": revision,
                    "applied": applied,
                    "reason": reason,
                    "effective": effective,
                }),
                Instant::now(),
            );
        }
    }

    /// APP-001: the installed library changed (a `rescan-library` refresh found a different set).
    pub(crate) fn library_changed(&self, payload: serde_json::Value) {
        if let Some(mut state) = self.state() {
            state
                .feed_mut()
                .notify(Topic::Library, payload, Instant::now());
        }
    }

    /// Whether a playlist is active; the tray offers Next only then.
    pub(crate) fn playlist_active(&self) -> bool {
        self.state()
            .is_some_and(|state| state.feed().playlist_active())
    }

    /// The tray's Next: the same hook a client's `playlist.next` uses.
    pub(crate) fn request_next(&self) -> bool {
        self.state()
            .is_some_and(|mut state| state.feed_mut().request_next())
    }

    /// Whether a client wants the live-frame mirror right now.
    pub(crate) fn snapshot_wanted(&self) -> bool {
        self.state()
            .is_some_and(|state| state.feed().snapshot_wanted(Instant::now()))
    }

    /// Mirrors the last presented frame of `monitor` for `wallpaper.snapshot`.
    pub(crate) fn publish_snapshot(&self, monitor: MonitorId, snapshot: CellSnapshot) {
        let Some(display_id) = self
            .displays
            .iter()
            .find(|(_, candidate)| *candidate == monitor)
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        if let Some(mut state) = self.state() {
            state.feed_mut().publish_snapshot(&display_id, snapshot);
        }
    }

    /// Drops mirrored frames once no client asked for one recently.
    pub(crate) fn release_snapshots(&self) {
        if let Some(mut state) = self.state() {
            state.feed_mut().release_snapshots(Instant::now());
        }
    }

    /// Whether a coalesced notification waits for its window (the loop then wakes in time).
    pub(crate) fn notifications_pending(&self) -> bool {
        self.state().is_some_and(|state| state.feed().has_pending())
    }

    /// The shared scene now shows `package` (from the UI picker or a client apply): every
    /// assigned display reports it.
    pub(crate) fn scene_applied(&mut self, package: &str) {
        self.current_package = package.to_owned();
        self.reassign_all(package);
    }

    /// A client-requested scene could not be shown: the displays keep reporting the scene that
    /// is actually on screen.
    pub(crate) fn scene_rejected(&mut self) {
        let current = self.current_package.clone();
        self.reassign_all(&current);
    }

    fn reassign_all(&self, package: &str) {
        let Some(mut state) = self.state() else {
            return;
        };
        let stale: Vec<String> = state
            .assignments()
            .filter(|(_, assignment)| assignment.package_id != package)
            .map(|(id, _)| id.to_owned())
            .collect();
        for display_id in stale {
            let _ = state.owner_publish(&Request::Apply {
                display_id,
                package_id: package.to_owned(),
            });
        }
    }

    /// Publishes live host facts; unchanged facts are not re-published.
    pub(crate) fn publish_report(&mut self, live: &[LiveDisplay], facts: &LiveFacts) {
        let excluded = self.excluded();
        let displays = self
            .displays
            .iter()
            .filter_map(|(id, monitor)| {
                let display = live.iter().find(|d| d.monitor == *monitor)?;
                Some(HostDisplay {
                    display_id: id.clone(),
                    left_px: display.left,
                    top_px: display.top,
                    width_px: display.width,
                    height_px: display.height,
                    surface: if excluded.contains(monitor) {
                        "stopped"
                    } else if display.covered {
                        "attached"
                    } else {
                        "pending"
                    },
                })
            })
            .collect();
        let state_of = |on: bool, yes: &'static str, no: &'static str| if on { yes } else { no };
        let report = HostReport {
            adapter: "windows-desktop-host",
            support_tier: "supported",
            health: facts.health,
            displays,
            workers: vec![
                HostComponent {
                    name: "presenter",
                    state: facts.health,
                },
                HostComponent {
                    name: "scene",
                    state: facts.scene,
                },
                HostComponent {
                    name: "pointer_observer",
                    state: state_of(facts.observer_running, "running", "stopped"),
                },
                HostComponent {
                    name: "control_endpoint",
                    state: if self.service.is_none() {
                        "unavailable"
                    } else if self.reachable() {
                        "running"
                    } else {
                        "launcher_only"
                    },
                },
            ],
            permissions: vec![
                HostComponent {
                    name: "pointer_observation",
                    state: state_of(facts.pointer_observation, "granted", "denied"),
                },
                HostComponent {
                    name: "static_wallpaper_restore",
                    state: state_of(self.static_wallpaper_restore, "granted", "denied"),
                },
                HostComponent {
                    name: "interactive_session",
                    state: state_of(self.session_locked, "locked", "unlocked"),
                },
                HostComponent {
                    name: "reaction_scope",
                    state: facts.reaction_scope,
                },
            ]
            .into_iter()
            .chain(
                facts
                    .consent
                    .iter()
                    .map(|&(name, state)| HostComponent { name, state }),
            )
            .collect(),
        };
        if self.last_report.as_ref() != Some(&report) {
            if let Some(mut state) = self.state() {
                state.set_host_report(report.clone());
            }
            self.last_report = Some(report);
        }
    }

    /// Persists lifecycle events under `directory` with bounded rotation.
    pub(crate) fn set_event_log_dir(&mut self, directory: &std::path::Path) {
        self.event_file = Some(RotatingLogFile::new(
            directory,
            RotatingLogFile::DEFAULT_FILE_BYTES,
            RotatingLogFile::DEFAULT_ROTATIONS,
        ));
        if self.service.is_none() {
            self.record(EventId::ControlUnavailable, ErrorCategory::Io, None);
        }
    }

    /// Records a structured lifecycle event stamped with the controller revision. It carries no
    /// free text: titles, paths and frame contents cannot be logged through it.
    pub(crate) fn record(
        &mut self,
        id: EventId,
        category: ErrorCategory,
        duration_ms: Option<u64>,
    ) {
        let revision = self.state().map_or(0, |state| state.revision());
        let now_ms = unix_ms();
        self.events.record(
            now_ms,
            LogEvent {
                id,
                category,
                duration_ms,
                revision,
                generation: 0,
            },
        );
    }

    /// Appends events recorded since the last flush to the rotating file. Best effort: a full
    /// or unwritable profile must not stop the wallpaper.
    pub(crate) fn flush_events(&mut self) {
        let lines = self.events.take_unflushed();
        if let Some(file) = &self.event_file {
            let _ = file.append(&lines);
        }
    }

    /// Records whether the user consented to restoring the static wallpaper on exit.
    pub(crate) fn set_static_wallpaper_restore(&mut self, granted: bool) {
        self.static_wallpaper_restore = granted;
    }

    #[cfg(test)]
    pub(crate) fn commands(&self) -> &Arc<ControllerCommands> {
        &self.commands
    }

    /// A display ID's monitor, for tests.
    #[cfg(test)]
    pub(crate) fn monitor(&self, display_id: &str) -> Option<MonitorId> {
        self.displays
            .iter()
            .find(|(id, _)| id == display_id)
            .map(|(_, monitor)| *monitor)
    }
}

/// Wall-clock milliseconds since the Unix epoch; persisted crash history and event lines use it
/// so they stay comparable across launches.
pub(crate) fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    /// A second launch asks the running desktop to quit over the same authenticated IPC the CLI
    /// uses, after discovering and pinning it as this executable.
    fn request_running_instance_quit(application: &str) -> Result<(), super::IpcError> {
        let trusted = ascii_ipc::TrustedController::new(
            std::env::current_exe().map_err(|_| super::IpcError::InvalidExecutable)?,
        )?;
        let rendezvous = ascii_ipc::ControllerRendezvous::discover(application, &trusted)?;
        let mut client =
            ascii_ipc::Client::connect_within(&rendezvous, std::time::Duration::from_secs(2))?;
        let request = client.session().request(
            format!("desktop-relaunch-quit-{}", std::process::id()),
            0,
            ascii_ipc::Operation::ControllerQuit,
            None,
            serde_json::Value::Null,
        );
        match client.execute(&request, |_| {})? {
            Ok(Outcome::Succeeded { .. } | Outcome::SucceededWithoutResult { .. }) => Ok(()),
            _ => Err(super::IpcError::InvalidFrame),
        }
    }

    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use ascii_core::{ID_BYTES, MonitorId};
    use ascii_ipc::{Client, ControllerRendezvous, Operation, Outcome, TrustedController};
    use serde_json::{Value, json};

    use super::{DesktopControl, LiveDisplay, LiveFacts, StartError};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn namespace() -> String {
        format!(
            "desktop-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn packages() -> Vec<String> {
        ["scene.particles", "scene.matrix"]
            .map(str::to_owned)
            .to_vec()
    }

    fn monitor(n: u8) -> MonitorId {
        MonitorId::new([n; ID_BYTES]).unwrap()
    }

    fn display(n: u8, covered: bool) -> LiveDisplay {
        LiveDisplay {
            monitor: monitor(n),
            left: i32::from(n) * 1920,
            top: 0,
            width: 1920,
            height: 1080,
            covered,
        }
    }

    /// A separately started client: discovers the controller exactly like the CLI does.
    struct Remote(ControllerRendezvous);

    impl Remote {
        fn discover(application: &str) -> Self {
            let trusted = TrustedController::new(std::env::current_exe().unwrap()).unwrap();
            Self(ControllerRendezvous::discover(application, &trusted).unwrap())
        }

        fn send(&self, operation: Operation, display: Option<&str>, payload: Value) -> Value {
            self.try_send(operation, display, payload)
                .unwrap_or_else(|error| panic!("{operation:?} failed: {error}"))
        }

        fn try_send(
            &self,
            operation: Operation,
            display: Option<&str>,
            payload: Value,
        ) -> Result<Value, String> {
            let status = self.status();
            let scoped = matches!(
                operation,
                Operation::WallpaperPause | Operation::WallpaperResume | Operation::WallpaperStop
            );
            let generation = display.filter(|_| scoped).map_or(0, |display| {
                status["assignments"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|a| a["display_id"] == display)
                    .map_or(0, |a| a["generation"].as_u64().unwrap())
            });
            let mutation = !matches!(
                operation,
                Operation::WallpaperStatus | Operation::DisplaysList | Operation::ControllerQuit
            );
            let mut client = Client::connect_within(&self.0, Duration::from_secs(2)).unwrap();
            let request = client.session().request(
                format!("t{}", NEXT.fetch_add(1, Ordering::Relaxed)),
                generation,
                operation,
                mutation.then(|| status["revision"].as_u64().unwrap()),
                payload,
            );
            match client.execute(&request, |_| {}).unwrap() {
                Ok(Outcome::Succeeded { result, .. }) => Ok(result),
                other => Err(format!("{other:?}")),
            }
        }

        fn status(&self) -> Value {
            let mut client = Client::connect_within(&self.0, Duration::from_secs(2)).unwrap();
            let request = client.session().request(
                format!("s{}", NEXT.fetch_add(1, Ordering::Relaxed)),
                0,
                Operation::WallpaperStatus,
                None,
                json!({}),
            );
            match client.execute(&request, |_| {}).unwrap() {
                Ok(Outcome::Succeeded { result, .. }) => result,
                other => panic!("status failed: {other:?}"),
            }
        }
    }

    fn assignment<'a>(status: &'a Value, display: &str) -> Option<&'a Value> {
        status["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["display_id"] == display)
    }

    #[test]
    fn the_desktop_controller_is_single_instance() {
        let application = namespace();
        let _first =
            DesktopControl::start_in(&application, &packages(), "scene.particles").unwrap();
        assert!(matches!(
            DesktopControl::start_in(&application, &packages(), "scene.particles"),
            Err(StartError::AlreadyRunning)
        ));
    }

    #[test]
    fn cli_commands_reach_the_live_display_state() {
        let application = namespace();
        let mut control =
            DesktopControl::start_in(&application, &packages(), "scene.particles").unwrap();
        assert!(control.reachable());
        let now = Instant::now();
        control.sync_displays(&[display(1, true), display(2, true)], now);
        let remote = Remote::discover(&application);
        assert_eq!(
            remote.send(Operation::DisplaysList, None, json!({}))["displays"],
            json!(["display-1", "display-2"])
        );
        let status = remote.status();
        for id in ["display-1", "display-2"] {
            let entry = assignment(&status, id).unwrap();
            assert_eq!(entry["package_id"], "scene.particles");
            assert_eq!(entry["host"], "connected", "{entry}");
            assert_eq!(entry["effective_state"], "running");
        }

        // Per-display pause gates that display only.
        remote.send(
            Operation::WallpaperPause,
            Some("display-1"),
            json!({ "display_id": "display-1" }),
        );
        assert_eq!(control.paused(), vec![monitor(1)]);
        assert!(!control.user_paused(), "display-2 still runs");

        // Session lock is a controller-owned reason a client resume cannot clear.
        control.set_session_locked(true);
        remote.send(
            Operation::WallpaperResume,
            Some("display-1"),
            json!({ "display_id": "display-1" }),
        );
        let status = remote.status();
        assert_eq!(
            assignment(&status, "display-1").unwrap()["pause_reasons"],
            json!(["session_locked"])
        );
        control.set_session_locked(false);
        assert!(control.paused().is_empty());

        // Stop detaches display-2 and keeps it stopped across topology refreshes.
        remote.send(
            Operation::WallpaperStop,
            Some("display-2"),
            json!({ "display_id": "display-2" }),
        );
        assert_eq!(control.excluded(), vec![monitor(2)]);
        control.sync_displays(&[display(1, true), display(2, false)], now);
        assert_eq!(control.excluded(), vec![monitor(2)]);
        assert!(assignment(&remote.status(), "display-2").is_none());

        // Applying a scene to it re-covers it and switches the shared scene.
        remote.send(
            Operation::WallpaperApply,
            Some("display-2"),
            json!({ "display_id": "display-2", "package_id": "scene.matrix" }),
        );
        assert!(control.excluded().is_empty());
        let directives = control.poll();
        assert_eq!(directives.scene.as_deref(), Some("scene.matrix"));
        control.scene_applied("scene.matrix");
        let status = remote.status();
        for id in ["display-1", "display-2"] {
            assert_eq!(
                assignment(&status, id).unwrap()["package_id"],
                "scene.matrix"
            );
        }
        assert_eq!(control.poll().scene, None);

        // The UI Pause button is the user reason on every display.
        control.set_user_paused(true);
        assert!(control.user_paused());
        assert_eq!(control.paused().len(), 2);
        control.set_user_paused(false);

        // Refresh and quit are delivered to the UI loop.
        remote.send(
            Operation::DesktopRefresh,
            None,
            json!({ "scope": "redraw" }),
        );
        remote.send(Operation::ControllerQuit, None, json!({}));
        let directives = control.poll();
        assert!(directives.quit);
        assert_eq!(
            directives.refreshes,
            vec![ascii_runtime::refresh::RefreshScope::Redraw]
        );
    }

    #[test]
    fn a_published_library_scene_is_applied_and_an_unpublished_package_changes_nothing() {
        // INT-007: the desktop publishes the built-ins plus the library scenes that passed the
        // compatibility and activation checks; nothing else can be applied.
        let application = namespace();
        let mut offered = packages();
        offered.push("org.asciiwall.library.event-horizon".to_owned());
        let mut control =
            DesktopControl::start_in(&application, &offered, "scene.particles").unwrap();
        control.sync_displays(&[display(1, true)], Instant::now());
        let remote = Remote::discover(&application);
        // An installed but incompatible package was never published: the controller refuses it
        // and the loop is never asked to switch.
        let refused = remote.try_send(
            Operation::WallpaperApply,
            Some("display-1"),
            json!({ "display_id": "display-1", "package_id": "example.future" }),
        );
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(control.poll().scene, None);
        assert_eq!(
            assignment(&remote.status(), "display-1").unwrap()["package_id"],
            "scene.particles"
        );
        remote.send(
            Operation::WallpaperApply,
            Some("display-1"),
            json!({
                "display_id": "display-1",
                "package_id": "org.asciiwall.library.event-horizon"
            }),
        );
        assert_eq!(
            control.poll().scene.as_deref(),
            Some("org.asciiwall.library.event-horizon")
        );
        control.scene_applied("org.asciiwall.library.event-horizon");
        assert_eq!(
            assignment(&remote.status(), "display-1").unwrap()["package_id"],
            "org.asciiwall.library.event-horizon"
        );
    }

    #[test]
    fn a_rejected_client_scene_reports_the_scene_on_screen() {
        let application = namespace();
        let mut control =
            DesktopControl::start_in(&application, &packages(), "scene.particles").unwrap();
        control.sync_displays(&[display(1, true)], Instant::now());
        let remote = Remote::discover(&application);
        remote.send(
            Operation::WallpaperApply,
            Some("display-1"),
            json!({ "display_id": "display-1", "package_id": "scene.matrix" }),
        );
        assert_eq!(control.poll().scene.as_deref(), Some("scene.matrix"));
        control.scene_rejected();
        assert_eq!(
            assignment(&remote.status(), "display-1").unwrap()["package_id"],
            "scene.particles"
        );
    }

    #[test]
    fn repeated_surface_loss_disables_only_that_display() {
        let application = namespace();
        let mut control =
            DesktopControl::start_in(&application, &packages(), "scene.particles").unwrap();
        let start = Instant::now();
        control.sync_displays(&[display(1, true), display(2, true)], start);
        let mut now = start;
        for _ in 0..4 {
            now += Duration::from_secs(5);
            control.sync_displays(&[display(1, true), display(2, false)], now);
            now += Duration::from_secs(5);
            control.sync_displays(&[display(1, true), display(2, true)], now);
        }
        assert_eq!(
            control.excluded(),
            vec![monitor(2)],
            "circuit breaker opened"
        );
        let state = control.commands().state().unwrap();
        let first = state.assignment("display-1").unwrap().id;
        let second = state.assignment("display-2").unwrap().id;
        assert_eq!(
            state.hosts().state(first),
            Some(ascii_ipc::HostState::Connected)
        );
        assert_eq!(
            state.hosts().state(second),
            Some(ascii_ipc::HostState::Disabled)
        );
    }

    #[test]
    fn new_and_replugged_displays_get_stable_ids_and_the_shared_scene() {
        let application = namespace();
        let mut control =
            DesktopControl::start_in(&application, &packages(), "scene.particles").unwrap();
        let now = Instant::now();
        control.sync_displays(&[display(2, true)], now);
        control.sync_displays(&[display(1, false), display(2, true)], now);
        assert_eq!(control.monitor("display-1"), Some(monitor(2)));
        assert_eq!(control.monitor("display-2"), Some(monitor(1)));
        // Unplug and replug: the same identity keeps its ID and is assigned again.
        control.sync_displays(&[display(2, true)], now);
        control.sync_displays(&[display(1, true), display(2, true)], now);
        assert_eq!(control.monitor("display-2"), Some(monitor(1)));
        let state = control.commands().state().unwrap();
        assert!(state.assignment("display-2").is_some());
    }

    #[test]
    fn live_facts_are_reported_by_wallpaper_status() {
        let application = namespace();
        let mut control =
            DesktopControl::start_in(&application, &packages(), "scene.particles").unwrap();
        let live = [display(1, true), display(2, false)];
        control.sync_displays(&live, Instant::now());
        control.publish_report(
            &live,
            &LiveFacts {
                health: "healthy",
                scene: "particles",
                pointer_observation: false,
                observer_running: false,
                reaction_scope: "desktop-only",
                consent: [
                    ("pointer-position", "consent.not-requested"),
                    ("pointer-buttons", "consent.not-requested"),
                    ("window-rectangles", "consent.not-requested"),
                ],
            },
        );
        let report = Remote::discover(&application).status()["host_report"].clone();
        assert_eq!(report["health"], "healthy");
        assert_eq!(report["displays"][0]["surface"], "attached");
        assert_eq!(report["displays"][1]["surface"], "pending");
        let permissions = report["permissions"].to_string();
        assert!(permissions.contains("pointer_observation"), "{permissions}");
        assert!(permissions.contains("reaction_scope"), "{permissions}");
        assert!(
            permissions.contains("consent.not-requested"),
            "{permissions}"
        );
        assert!(report["workers"].to_string().contains("control_endpoint"));
    }

    #[test]
    fn a_relaunch_quits_the_running_instance_over_ipc() {
        let application = namespace();
        let mut control =
            DesktopControl::start_in(&application, &packages(), "scene.particles").unwrap();
        assert!(!control.poll().quit);
        request_running_instance_quit(&application).unwrap();
        assert!(control.poll().quit);
    }

    #[test]
    fn lifecycle_events_persist_to_the_rotating_log() {
        let application = namespace();
        let mut control =
            DesktopControl::start_in(&application, &packages(), "scene.particles").unwrap();
        let dir = std::env::temp_dir().join(format!("asciiwall-daemon-events-{application}"));
        let _ = std::fs::remove_dir_all(&dir);
        control.set_event_log_dir(&dir);
        control.record(
            ascii_runtime::diagnostics::EventId::HostStarted,
            ascii_runtime::diagnostics::ErrorCategory::None,
            Some(12),
        );
        control.flush_events();
        let text = std::fs::read_to_string(dir.join("events.log")).unwrap();
        assert!(text.contains("id=host.started"), "{text}");
        assert!(text.contains("dur_ms=12"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
