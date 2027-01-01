// Desktop startup adapter (PWR-004, REL-003).
//
// Windows side of `ascii_runtime::startup`:
//
// - `RunKeyStore` registers the opt-in per-user startup entry under
//   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` through the injectable registry port
//   (`ascii_runtime::install::RegistryPort`). It never touches `HKLM` or a service, so no
//   administrator rights are needed or used. Tests bind the port to a private application hive.
// - `GuardFile` persists the crash-loop guard as a small bounded file in the data root
//   (`%LOCALAPPDATA%\AsciiWall\startup-guard.json`, or the portable data root), replaced atomically.
// - `LaunchOptions` parses `asciiwall-daemon` arguments. The management commands
//   (`--enable-autostart`, `--disable-autostart`, `--remove-autostart`) run before any font, scene,
//   decoder, or host is loaded, so they work even when the current wallpaper is broken. Portable
//   copies refuse them: a portable launch never changes sign-in startup.
// - `--inspect-package <file>` (the `.asciiwall` association) inspects and optionally imports a
//   package; it never applies or activates it and never runs package hooks.
// - `HostCrashRecord` (QA-001) persists `ascii_runtime::recovery::CrashHistory` with a run marker.
//   It records fatal errors after attach as they happen and accounts for abandoned markers on the
//   next launch. Repeated crashes suppress autoload through `decide_startup` until the user repairs.
// - `wait_for_desktop_ready` holds an autostart launch until the shell's taskbar and desktop
//   windows exist, with a bounded backoff, and gives up quietly instead of retrying forever.

use std::{
    error::Error,
    ffi::OsString,
    fmt, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use ascii_runtime::install::engine::STARTUP_GUARD_FILE;
#[cfg(test)]
use ascii_runtime::install::measure_usage;
use ascii_runtime::install::portable::{self, StorageMode};
#[cfg(test)]
use ascii_runtime::install::portable::{StorageLimits, StorageReport};
use ascii_runtime::install::{APP_ID, RegistryAutostartStore};
use ascii_runtime::recovery::{
    CrashHistory, CrashHistoryStore, CrashPolicy, StartupDecision, decide_startup,
};
use ascii_runtime::startup::{
    AssignmentId, AttachBackoff, AutostartController, AutostartEntry, AutostartError,
    AutostartStatus, AutostartStore, MAX_GUARD_RECORD_BYTES, StartupGuard,
};
use ascii_runtime::storage::{DirectoryInputs, StorageRoots};

use super::install_windows::HkcuRegistry;

/// Name of the per-user startup entry.
pub(crate) const AUTOSTART_ENTRY_NAME: &str = ascii_runtime::install::surfaces::AUTOSTART_NAME;
/// Argument the startup entry passes so the launch waits for the desktop.
pub(crate) const AUTOSTART_FLAG: &str = ascii_runtime::install::surfaces::AUTOSTART_ARGUMENT;
/// Argument that opens safe mode without loading the last wallpaper.
pub(crate) const SAFE_MODE_FLAG: &str = "--safe-mode";
const ENABLE_FLAG: &str = "--enable-autostart";
const DISABLE_FLAG: &str = "--disable-autostart";
const REMOVE_FLAG: &str = "--remove-autostart";
/// Opt-in consent to re-apply the captured static wallpaper after detach (WND-002).
const RESTORE_STATIC_WALLPAPER_FLAG: &str = "--restore-static-wallpaper";
/// Explicit writable data root (portable mode).
const DATA_ROOT_FLAG: &str = "--data-root";
/// Inspect (and optionally import) a package; used by the `.asciiwall` association.
const INSPECT_PACKAGE_FLAG: &str = ascii_runtime::install::surfaces::INSPECT_ARGUMENT;
/// Run without a notification-area icon (relaunch and the CLI still work).
const NO_TRAY_FLAG: &str = "--no-tray";
/// APP-001 measurement harness: render into the daemon's own cloaked windows.
const MEASURE_SURFACE_FLAG: &str = "--measure-surface";
/// Measurement state: `animating`, `paused`, `covered`, `battery`, `static`, `resuming` or
/// `switching`.
const MEASURE_STATE_FLAG: &str = "--measure-state";
/// Scene package a measurement run plays.
const MEASURE_SCENE_FLAG: &str = "--measure-scene";
/// A measurement run exits gracefully after this many seconds.
const MEASURE_SECONDS_FLAG: &str = "--measure-seconds";
/// Time between hide/show changes (`resuming`) or scene switches (`switching`).
const MEASURE_CYCLE_FLAG: &str = "--measure-cycle-ms";
/// Outputs a measurement run draws; ones the machine does not have are simulated.
const MEASURE_OUTPUTS_FLAG: &str = "--measure-outputs";
const USAGE: &str = "usage: asciiwall-daemon [--data-root <folder>] [--safe-mode] [--autostart] [--restore-static-wallpaper] [--no-tray] [licensed-font-file.ttf]\n       asciiwall-daemon --data-root <folder> --measure-surface cloaked [--measure-state animating|paused|covered|battery|static|resuming|switching] [--measure-scene <package>] [--measure-seconds <n>] [--measure-cycle-ms <n>] [--measure-outputs <n>]\n       asciiwall-daemon [--data-root <folder>] --inspect-package <package.asciiwall>\n       asciiwall-daemon --enable-autostart | --disable-autostart | --remove-autostart";

/// This app has one shared scene and no persisted per-monitor assignment, so the "last wallpaper"
/// is the built-in default scene.
// The assignment identity is a persisted storage key, not an executable name: renaming it
// would reset every crash-loop guard on upgrade, so it keeps its pre-APP-001 spelling.
pub(crate) const DEFAULT_ASSIGNMENT: &str = "asciiwall-desktop:default-scene@1";

/// Management commands that never load a scene.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupCommand {
    Enable,
    Disable,
    /// Uninstall cleanup: remove the startup entry and the guard file.
    Remove,
}

/// What a measurement run simulates (APP-001 harness). Every state is driven through the same
/// code paths as a real one: the user pause, the hidden-display gate and the battery policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MeasureState {
    #[default]
    Animating,
    /// The user pause reason is set at startup.
    Paused,
    /// Every display is reported covered.
    Covered,
    /// The power source is reported as battery.
    Battery,
    /// Battery power with `power.on-battery = static`: the wallpaper stays visible as a still.
    Static,
    /// Every display is hidden and shown again, once per cycle.
    Resuming,
    /// The next built-in scene is applied once per cycle.
    Switching,
}

/// A measurement run: isolated data root, cloaked surfaces, no tray, private controller name.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MeasureOptions {
    pub(crate) state: MeasureState,
    pub(crate) scene: Option<String>,
    pub(crate) seconds: Option<u64>,
    pub(crate) cycle: Option<Duration>,
    pub(crate) outputs: Option<usize>,
}

/// Most outputs a measurement run may ask for.
const MAX_MEASURE_OUTPUTS: usize = 4;

/// Parsed `asciiwall-daemon` arguments.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct LaunchOptions {
    pub(crate) command: Option<StartupCommand>,
    pub(crate) autostart: bool,
    pub(crate) safe_mode: bool,
    /// Consent for re-applying the captured static wallpaper; denied unless the flag is given.
    pub(crate) restore_static_wallpaper: bool,
    pub(crate) font: Option<PathBuf>,
    /// Explicit writable data root; selects portable storage.
    pub(crate) data_root: Option<PathBuf>,
    /// Package to inspect instead of starting the wallpaper.
    pub(crate) inspect_package: Option<PathBuf>,
    /// Run without a notification-area icon.
    pub(crate) no_tray: bool,
    /// APP-001 measurement run; requires `--data-root`.
    pub(crate) measure: Option<MeasureOptions>,
}

impl LaunchOptions {
    pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, io::Error> {
        let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
        let mut options = Self::default();
        let mut measure_surface = false;
        let mut measure = PartialMeasure::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let command = match arg.to_str() {
                Some(ENABLE_FLAG) => Some(StartupCommand::Enable),
                Some(DISABLE_FLAG) => Some(StartupCommand::Disable),
                Some(REMOVE_FLAG) => Some(StartupCommand::Remove),
                Some(AUTOSTART_FLAG) => {
                    options.autostart = true;
                    None
                }
                Some(SAFE_MODE_FLAG) => {
                    options.safe_mode = true;
                    None
                }
                Some(RESTORE_STATIC_WALLPAPER_FLAG) if !options.restore_static_wallpaper => {
                    options.restore_static_wallpaper = true;
                    None
                }
                Some(DATA_ROOT_FLAG) if options.data_root.is_none() => {
                    options.data_root = Some(PathBuf::from(args.next().ok_or_else(usage)?));
                    None
                }
                Some(INSPECT_PACKAGE_FLAG) if options.inspect_package.is_none() => {
                    options.inspect_package = Some(PathBuf::from(args.next().ok_or_else(usage)?));
                    None
                }
                Some(NO_TRAY_FLAG) if !options.no_tray => {
                    options.no_tray = true;
                    None
                }
                Some(MEASURE_SURFACE_FLAG) if !measure_surface => {
                    if args.next().as_deref() != Some(std::ffi::OsStr::new("cloaked")) {
                        return Err(usage());
                    }
                    measure_surface = true;
                    None
                }
                Some(MEASURE_STATE_FLAG) if measure.state.is_none() => {
                    measure.state = Some(match args.next().ok_or_else(usage)?.to_str() {
                        Some("animating") => MeasureState::Animating,
                        Some("paused") => MeasureState::Paused,
                        Some("covered") => MeasureState::Covered,
                        Some("battery") => MeasureState::Battery,
                        Some("static") => MeasureState::Static,
                        Some("resuming") => MeasureState::Resuming,
                        Some("switching") => MeasureState::Switching,
                        _ => return Err(usage()),
                    });
                    None
                }
                Some(MEASURE_SCENE_FLAG) if measure.scene.is_none() => {
                    let scene = args.next().ok_or_else(usage)?;
                    let scene = scene
                        .to_str()
                        .filter(|scene| {
                            !scene.is_empty()
                                && scene.len() <= 128
                                && scene.bytes().all(|b| {
                                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
                                })
                        })
                        .ok_or_else(usage)?;
                    measure.scene = Some(scene.to_owned());
                    None
                }
                Some(MEASURE_SECONDS_FLAG) if measure.seconds.is_none() => {
                    let seconds = args
                        .next()
                        .and_then(|value| value.to_str()?.parse::<u64>().ok())
                        .filter(|seconds| (1..=86_400).contains(seconds))
                        .ok_or_else(usage)?;
                    measure.seconds = Some(seconds);
                    None
                }
                Some(MEASURE_CYCLE_FLAG) if measure.cycle.is_none() => {
                    let cycle = args
                        .next()
                        .and_then(|value| value.to_str()?.parse::<u64>().ok())
                        .filter(|cycle| (50..=600_000).contains(cycle))
                        .ok_or_else(usage)?;
                    measure.cycle = Some(Duration::from_millis(cycle));
                    None
                }
                Some(MEASURE_OUTPUTS_FLAG) if measure.outputs.is_none() => {
                    let outputs = args
                        .next()
                        .and_then(|value| value.to_str()?.parse::<usize>().ok())
                        .filter(|outputs| (1..=MAX_MEASURE_OUTPUTS).contains(outputs))
                        .ok_or_else(usage)?;
                    measure.outputs = Some(outputs);
                    None
                }
                Some(flag) if flag.starts_with("--") => return Err(usage()),
                _ if options.font.is_none() => {
                    options.font = Some(PathBuf::from(arg));
                    None
                }
                _ => return Err(usage()),
            };
            if let Some(command) = command
                && options.command.replace(command).is_some()
            {
                return Err(usage());
            }
        }
        let launch_flags = options.autostart
            || options.safe_mode
            || options.restore_static_wallpaper
            || options.font.is_some();
        if options.command.is_some()
            && (launch_flags || options.data_root.is_some() || options.inspect_package.is_some())
        {
            return Err(usage());
        }
        if options.inspect_package.is_some() && launch_flags {
            return Err(usage());
        }
        let measure_flags = measure.state.is_some()
            || measure.scene.is_some()
            || measure.seconds.is_some()
            || measure.cycle.is_some()
            || measure.outputs.is_some();
        if measure_flags && !measure_surface {
            return Err(usage());
        }
        if measure_surface {
            // A measurement run is isolated: its own data root, no autostart, no static
            // wallpaper restore, no safe-mode prompt, no management command and no package
            // inspection.
            if options.data_root.is_none()
                || options.command.is_some()
                || options.inspect_package.is_some()
                || options.autostart
                || options.safe_mode
                || options.restore_static_wallpaper
            {
                return Err(usage());
            }
            let state = measure.state.unwrap_or_default();
            // Only a state that changes while it runs has a cycle.
            if measure.cycle.is_some()
                && !matches!(state, MeasureState::Resuming | MeasureState::Switching)
            {
                return Err(usage());
            }
            options.measure = Some(MeasureOptions {
                state,
                scene: measure.scene,
                seconds: measure.seconds,
                cycle: measure.cycle,
                outputs: measure.outputs,
            });
        }
        Ok(options)
    }
}

#[derive(Default)]
struct PartialMeasure {
    state: Option<MeasureState>,
    scene: Option<String>,
    seconds: Option<u64>,
    cycle: Option<Duration>,
    outputs: Option<usize>,
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Per-user startup entries through the injectable registry port (`HKCU\...\Run` in production,
/// a private application hive in tests).
pub(crate) type RunKeyStore = RegistryAutostartStore<HkcuRegistry>;

/// The production store: the signed-in user's `Run` key.
pub(crate) fn current_user_run() -> RunKeyStore {
    RegistryAutostartStore::new(HkcuRegistry::current_user())
}

/// The startup command for this executable: quoted path plus `--autostart` (the same value the
/// installer writes, so either side recognises the other's entry as AsciiWall's).
pub(crate) fn autostart_entry(executable: &Path) -> Result<AutostartEntry, Box<dyn Error>> {
    let command =
        ascii_runtime::install::surfaces::autostart_command(executable).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "executable path is not UTF-8 or contains a quote",
            )
        })?;
    Ok(AutostartEntry::new(AUTOSTART_ENTRY_NAME, command)?)
}

/// Where this copy keeps its data.
#[derive(Clone, Debug)]
pub(crate) struct StorageLocation {
    pub(crate) mode: StorageMode,
    pub(crate) roots: StorageRoots,
    /// Folder shown to the user (the settings app reports storage; the daemon has no page).
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "read by the storage report the settings app shows"
        )
    )]
    pub(crate) shown_root: PathBuf,
}

/// Resolves portable (marker next to the executable, or `--data-root`) or installed storage. A
/// portable root must be writable; nothing in the user profile is used for it.
pub(crate) fn resolve_storage(
    executable: &Path,
    explicit_root: Option<&Path>,
) -> Result<StorageLocation, Box<dyn Error>> {
    let exe_dir = executable
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "executable has no folder"))?;
    match portable::detect(exe_dir, explicit_root)? {
        Some(root) => {
            portable::ensure_writable(&root)?;
            Ok(StorageLocation {
                mode: StorageMode::Portable,
                roots: portable::portable_roots(&root)?,
                shown_root: root,
            })
        }
        None => {
            let roots = StorageRoots::resolve(APP_ID, &DirectoryInputs::current()?)?;
            Ok(StorageLocation {
                mode: StorageMode::Installed,
                shown_root: roots.data.clone(),
                roots,
            })
        }
    }
}

/// Measures the storage classes and the free space of the data volume for display.
#[cfg(test)]
pub(crate) fn storage_report(location: &StorageLocation) -> StorageReport {
    StorageReport {
        mode: location.mode,
        data_root: location.shown_root.clone(),
        usage: measure_usage(&location.roots),
        limits: StorageLimits::default(),
        free_bytes: super::install_windows::free_space(&location.shown_root),
    }
}

/// Bounded crash-loop guard persistence.
#[derive(Debug)]
pub(crate) struct GuardFile {
    path: PathBuf,
}

impl GuardFile {
    pub(crate) fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// `startup-guard.json` in the data root (`%LOCALAPPDATA%\AsciiWall` when installed, the
    /// portable data root otherwise).
    pub(crate) fn for_storage(location: &StorageLocation) -> Self {
        Self::at(location.roots.data.join(STARTUP_GUARD_FILE))
    }

    /// Loads the guard. A missing file is a fresh guard; an unreadable one opens safe mode.
    pub(crate) fn load(&self) -> StartupGuard {
        match fs::metadata(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return StartupGuard::new(),
            Err(_) => return StartupGuard::unreadable(),
            Ok(metadata) if metadata.len() > MAX_GUARD_RECORD_BYTES as u64 => {
                return StartupGuard::unreadable();
            }
            Ok(_) => {}
        }
        match fs::read_to_string(&self.path) {
            Ok(text) => StartupGuard::load(Some(&text)),
            Err(_) => StartupGuard::unreadable(),
        }
    }

    /// Replaces the record atomically.
    pub(crate) fn save(&self, guard: &StartupGuard) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let staging = self.path.with_extension("json.tmp");
        fs::write(&staging, guard.to_record())?;
        fs::rename(&staging, &self.path)
    }

    /// Deletes the record; missing is success.
    pub(crate) fn remove(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// Result of a management command, for the message shown to the user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CommandReport(pub(crate) String);

impl fmt::Display for CommandReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Runs a management command against `store` and `guard_file`; never loads a scene.
pub(crate) fn run_command<S: AutostartStore>(
    command: StartupCommand,
    store: S,
    entry: AutostartEntry,
    guard_file: Option<&GuardFile>,
) -> Result<CommandReport, Box<dyn Error>> {
    let mut controller = AutostartController::new(store, entry)?;
    Ok(CommandReport(match command {
        StartupCommand::Enable => {
            controller.enable()?;
            "AsciiWall will start when you sign in. Turn this off with --disable-autostart.".into()
        }
        StartupCommand::Disable => {
            controller.disable()?;
            match controller.status()? {
                AutostartStatus::Disabled => {
                    "AsciiWall will no longer start when you sign in.".into()
                }
                _ => return Err(AutostartError::VerificationFailed.into()),
            }
        }
        StartupCommand::Remove => {
            controller.remove()?;
            if let Some(guard_file) = guard_file {
                guard_file.remove()?;
            }
            "AsciiWall startup entry and startup state were removed.".into()
        }
    }))
}

/// Production wiring for [`run_command`]. Portable copies refuse: a launch from a portable folder
/// (for example a USB drive) never changes sign-in startup.
pub(crate) fn run_command_for_current_user(
    command: StartupCommand,
    location: &StorageLocation,
) -> Result<CommandReport, Box<dyn Error>> {
    if location.mode == StorageMode::Portable {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This is a portable copy of AsciiWall: it never changes sign-in startup. Install \
             AsciiWall with asciiwall-setup.exe to start it when you sign in.",
        )
        .into());
    }
    let entry = autostart_entry(&std::env::current_exe()?)?;
    run_command(
        command,
        current_user_run(),
        entry,
        Some(&GuardFile::for_storage(location)),
    )
}

/// APP-001 upgrade: rewrites this installation's sign-in entry from the pre-rename
/// `asciiwall-desktop.exe` to this executable. Portable copies never touch sign-in startup, and
/// a failure only leaves the old entry for the user (or the next installer run) to repair.
pub(crate) fn migrate_legacy_autostart(executable: &Path, location: &StorageLocation) -> bool {
    if location.mode == StorageMode::Portable {
        return false;
    }
    let Some(legacy) = executable
        .parent()
        .map(|dir| dir.join(ascii_runtime::install::payload::LEGACY_DESKTOP_EXE))
        .and_then(|legacy| ascii_runtime::install::surfaces::autostart_command(&legacy))
    else {
        return false;
    };
    migrate_autostart_in(current_user_run(), executable, &legacy)
}

fn migrate_autostart_in<S: AutostartStore>(store: S, executable: &Path, legacy: &str) -> bool {
    autostart_entry(executable)
        .ok()
        .and_then(|entry| AutostartController::new(store, entry).ok())
        .is_some_and(|mut controller| controller.migrate_from(legacy).unwrap_or(false))
}

/// Upper bound of `startup.delay-ms` (the registry's own maximum).
const MAX_STARTUP_DELAY: Duration = Duration::from_millis(15_000);

/// Backoff for waiting on the shell after sign-in: about 16 s in total at most.
pub(crate) fn desktop_ready_backoff() -> AttachBackoff {
    AttachBackoff::new(Duration::from_millis(250), Duration::from_secs(4), 7)
        .unwrap_or_else(|_| unreachable!("constant backoff bounds are valid"))
}

/// Waits `initial_delay` (`startup.delay-ms`, so sign-in settles first), then until `ready`
/// reports the desktop is up, sleeping with `sleep` between probes. Returns whether the desktop
/// became ready within the backoff budget.
pub(crate) fn wait_for_desktop_ready(
    initial_delay: Duration,
    mut backoff: AttachBackoff,
    mut ready: impl FnMut() -> bool,
    mut sleep: impl FnMut(Duration),
) -> bool {
    if !initial_delay.is_zero() {
        sleep(initial_delay.min(MAX_STARTUP_DELAY));
    }
    if ready() {
        return true;
    }
    while let Some(delay) = backoff.next_delay() {
        sleep(delay);
        if ready() {
            return true;
        }
    }
    false
}

/// Whether the shell's taskbar and desktop windows exist.
pub(crate) fn shell_desktop_ready() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    let tray = wide("Shell_TrayWnd");
    let desktop = wide("Progman");
    unsafe {
        !FindWindowW(tray.as_ptr(), std::ptr::null()).is_null()
            && !FindWindowW(desktop.as_ptr(), std::ptr::null()).is_null()
    }
}

/// The default assignment identity.
pub(crate) fn default_assignment() -> AssignmentId {
    AssignmentId::new(DEFAULT_ASSIGNMENT)
        .unwrap_or_else(|_| unreachable!("constant assignment identity is valid"))
}

/// QA-001: the desktop's runtime crash history. [`GuardFile`] counts restores that never attach;
/// this counts fatal errors and abandoned runs after attach.
#[derive(Debug)]
pub(crate) struct HostCrashRecord {
    store: Option<CrashHistoryStore>,
    history: CrashHistory,
    policy: CrashPolicy,
    /// Whether this launch recovered an abandoned run marker.
    previous_run_crashed: bool,
}

impl HostCrashRecord {
    /// Opens the record in `directory` (the per-user data root; `None` keeps it in memory) and
    /// accounts for a previous run that never ended cleanly. An unreadable record fails safe.
    pub(crate) fn open(directory: Option<&Path>, now_ms: u64, policy: CrashPolicy) -> Self {
        let store = directory.map(CrashHistoryStore::in_dir);
        let mut history = store.as_ref().map_or_else(CrashHistory::default, |store| {
            store.load().unwrap_or_else(|_| CrashHistory::unreadable())
        });
        let previous_run_crashed = history.recover_unclean_exit(now_ms, policy);
        let mut record = Self {
            store,
            history,
            policy,
            previous_run_crashed,
        };
        record.save();
        record
    }

    /// The startup decision for this launch (`--safe-mode` or a suppressed crash loop).
    pub(crate) fn decision(&self, safe_mode_requested: bool) -> StartupDecision {
        decide_startup(safe_mode_requested, &self.history)
    }

    pub(crate) fn previous_run_crashed(&self) -> bool {
        self.previous_run_crashed
    }

    /// Recent crashes inside the policy window.
    pub(crate) fn recent_crashes(&self) -> usize {
        self.history.crashes_ms().len()
    }

    /// The user chose to start the wallpaper from safe mode.
    pub(crate) fn repair(&mut self) {
        self.history.repair();
        self.save();
    }

    /// Persists the run marker once the wallpaper host has attached.
    pub(crate) fn begin_run(&mut self, now_ms: u64) {
        self.history.begin_run(now_ms);
        self.save();
    }

    /// Finalizes an attached run. A fatal error and the cleared marker are saved together so
    /// reopening the record cannot count the same crash again. Returns false if no host attached.
    pub(crate) fn finish_run(&mut self, failed_at_ms: Option<u64>) -> bool {
        if self.history.running_since_ms().is_none() {
            return false;
        }
        if let Some(now_ms) = failed_at_ms {
            self.history.record_crash(now_ms, self.policy);
        }
        self.history.end_run();
        self.save();
        true
    }

    fn save(&mut self) {
        // Best effort, like the guard: an unwritable profile must not block startup.
        if let Some(store) = &self.store {
            let _ = store.save(&self.history);
        }
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    use ascii_runtime::startup::{CrashLoopPolicy, LaunchDecision, LaunchRequest, SafeModeReason};

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn launch_options_separate_management_commands_from_launches() {
        let options =
            LaunchOptions::parse(args(&["--autostart", "--safe-mode", "font.ttf"])).unwrap();
        assert!(options.autostart && options.safe_mode);
        assert_eq!(options.font, Some(PathBuf::from("font.ttf")));
        assert_eq!(
            LaunchOptions::parse(args(&["--remove-autostart"]))
                .unwrap()
                .command,
            Some(StartupCommand::Remove)
        );
        assert!(LaunchOptions::parse(args(&["--enable-autostart", "font.ttf"])).is_err());
        assert!(
            LaunchOptions::parse(args(&["--enable-autostart", "--disable-autostart"])).is_err()
        );
        assert!(LaunchOptions::parse(args(&["--bogus"])).is_err());
        assert!(LaunchOptions::parse(args(&["a.ttf", "b.ttf"])).is_err());
    }

    #[test]
    fn static_wallpaper_restoration_is_an_explicit_opt_in() {
        assert!(
            !LaunchOptions::parse(args(&["font.ttf"]))
                .unwrap()
                .restore_static_wallpaper
        );
        let options =
            LaunchOptions::parse(args(&["--restore-static-wallpaper", "font.ttf"])).unwrap();
        assert!(options.restore_static_wallpaper);
        assert_eq!(options.font, Some(PathBuf::from("font.ttf")));
        assert!(
            LaunchOptions::parse(args(&[
                "--restore-static-wallpaper",
                "--restore-static-wallpaper"
            ]))
            .is_err()
        );
        assert!(
            LaunchOptions::parse(args(&["--remove-autostart", "--restore-static-wallpaper"]))
                .is_err()
        );
    }

    #[test]
    fn desktop_ready_wait_is_bounded() {
        let mut probes = 0;
        let mut slept = Duration::ZERO;
        let ready = wait_for_desktop_ready(
            Duration::ZERO,
            desktop_ready_backoff(),
            || {
                probes += 1;
                false
            },
            |delay| slept += delay,
        );
        assert!(!ready);
        assert_eq!(probes, 8);
        assert_eq!(slept, desktop_ready_backoff().total_budget());
        assert!(slept <= Duration::from_secs(20));
        // `startup.delay-ms` comes first, before any probe, and is bounded.
        let first = std::cell::Cell::new(None);
        let mut probed_after = None;
        assert!(wait_for_desktop_ready(
            Duration::from_millis(1500),
            desktop_ready_backoff(),
            || {
                probed_after = first.get();
                true
            },
            |delay| {
                if first.get().is_none() {
                    first.set(Some(delay));
                }
            },
        ));
        assert_eq!(probed_after, Some(Duration::from_millis(1500)));
        let mut slept = Duration::ZERO;
        wait_for_desktop_ready(
            Duration::from_secs(3600),
            desktop_ready_backoff(),
            || true,
            |delay| slept += delay,
        );
        assert_eq!(slept, MAX_STARTUP_DELAY);
        let mut calls = 0;
        assert!(wait_for_desktop_ready(
            Duration::ZERO,
            desktop_ready_backoff(),
            || {
                calls += 1;
                calls == 3
            },
            |_| {}
        ));
    }

    #[test]
    fn measurement_flags_require_a_cloaked_surface_and_an_isolated_data_root() {
        let options = LaunchOptions::parse(args(&[
            "--data-root",
            "m",
            "--no-tray",
            "--measure-surface",
            "cloaked",
            "--measure-state",
            "covered",
            "--measure-scene",
            "scene.event-horizon",
            "--measure-seconds",
            "65",
            "--measure-outputs",
            "2",
        ]))
        .unwrap();
        assert!(options.no_tray);
        assert_eq!(
            options.measure,
            Some(MeasureOptions {
                state: MeasureState::Covered,
                scene: Some("scene.event-horizon".into()),
                seconds: Some(65),
                outputs: Some(2),
                ..MeasureOptions::default()
            })
        );
        let parse = |rest: &[&str]| {
            let mut all = vec!["--data-root", "m", "--measure-surface", "cloaked"];
            all.extend_from_slice(rest);
            LaunchOptions::parse(args(&all)).map(|options| options.measure.unwrap())
        };
        let cycling =
            parse(&["--measure-state", "switching", "--measure-cycle-ms", "100"]).unwrap();
        assert_eq!(cycling.state, MeasureState::Switching);
        assert_eq!(cycling.cycle, Some(Duration::from_millis(100)));
        for refused in [
            // Only a changing state has a cycle.
            &["--measure-cycle-ms", "100"][..],
            &["--measure-state", "covered", "--measure-cycle-ms", "100"],
            &["--measure-state", "resuming", "--measure-cycle-ms", "49"],
            &["--measure-outputs", "0"],
            &["--measure-outputs", "5"],
            &["--measure-outputs", "2", "--measure-outputs", "2"],
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
        let defaults =
            LaunchOptions::parse(args(&["--data-root", "m", "--measure-surface", "cloaked"]))
                .unwrap();
        assert_eq!(
            defaults.measure,
            Some(MeasureOptions {
                state: MeasureState::Animating,
                ..MeasureOptions::default()
            })
        );
        // A plain launch is not a measurement and may run without a tray.
        let plain = LaunchOptions::parse(args(&["--no-tray"])).unwrap();
        assert!(plain.no_tray && plain.measure.is_none());

        for refused in [
            // Never on the shared data root, and only the cloaked surface exists.
            &["--measure-surface", "cloaked"][..],
            &["--data-root", "m", "--measure-surface", "worker-w"],
            // State, scene and duration only with a measurement surface.
            &["--data-root", "m", "--measure-state", "paused"],
            &["--data-root", "m", "--measure-seconds", "5"],
            &["--data-root", "m", "--measure-outputs", "2"],
            // Isolation: no autostart, restore, safe mode, inspection or startup command.
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--autostart",
            ],
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--safe-mode",
            ],
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--restore-static-wallpaper",
            ],
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--inspect-package",
                "p",
            ],
            &["--measure-surface", "cloaked", "--enable-autostart"],
            // Bounded, validated values.
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--measure-state",
                "asleep",
            ],
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--measure-seconds",
                "0",
            ],
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--measure-seconds",
                "86401",
            ],
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--measure-scene",
                "../x",
            ],
            &[
                "--data-root",
                "m",
                "--measure-surface",
                "cloaked",
                "--measure-scene",
                "",
            ],
            // Each flag once.
            &["--no-tray", "--no-tray"],
        ] {
            assert!(LaunchOptions::parse(args(refused)).is_err(), "{refused:?}");
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        std::env::temp_dir().join(format!(
            "asciiwall-pwr004-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn hkcu_entry_enable_disable_remove_with_corrupt_guard_and_scene() {
        // A private application hive stands in for the user's registry: the same Win32 registry
        // code writes the real `Software\...\Run` key path, but never the signed-in user's hive.
        let directory = scratch("guard");
        fs::create_dir_all(&directory).unwrap();
        let hive = directory.join("user.dat");
        let store = || RegistryAutostartStore::new(HkcuRegistry::app_hive(&hive).unwrap());
        let guard_file = GuardFile::at(directory.join("startup-guard.json"));
        fs::write(directory.join("startup-guard.json"), b"\xff corrupt").unwrap();
        fs::write(directory.join("scene.toml"), b"[scene\x00 corrupt").unwrap();
        assert!(
            guard_file.load().is_suppressed(),
            "corrupt guard opens safe mode"
        );

        let entry = autostart_entry(Path::new(
            r"C:\Program Files\AsciiWall\asciiwall-daemon.exe",
        ))
        .unwrap();
        assert_eq!(
            entry.command(),
            "\"C:\\Program Files\\AsciiWall\\asciiwall-daemon.exe\" --autostart"
        );
        let report = run_command(
            StartupCommand::Enable,
            store(),
            entry.clone(),
            Some(&guard_file),
        )
        .unwrap();
        assert!(report.0.contains("start when you sign in"));
        assert_eq!(
            store().read(AUTOSTART_ENTRY_NAME).unwrap().as_deref(),
            Some(entry.command())
        );
        run_command(
            StartupCommand::Disable,
            store(),
            entry.clone(),
            Some(&guard_file),
        )
        .unwrap();
        assert_eq!(store().read(AUTOSTART_ENTRY_NAME).unwrap(), None);
        run_command(
            StartupCommand::Enable,
            store(),
            entry.clone(),
            Some(&guard_file),
        )
        .unwrap();
        run_command(StartupCommand::Remove, store(), entry, Some(&guard_file)).unwrap();

        // APP-001: the pre-rename entry of this installation migrates to the daemon; another
        // installation's entry does not.
        let daemon = Path::new(r"C:\Program Files\AsciiWall\asciiwall-daemon.exe");
        let legacy = ascii_runtime::install::surfaces::autostart_command(Path::new(
            r"C:\Program Files\AsciiWall\asciiwall-desktop.exe",
        ))
        .unwrap();
        store().write(AUTOSTART_ENTRY_NAME, &legacy).unwrap();
        assert!(migrate_autostart_in(store(), daemon, &legacy));
        assert_eq!(
            store().read(AUTOSTART_ENTRY_NAME).unwrap().as_deref(),
            Some(autostart_entry(daemon).unwrap().command())
        );
        let other = "\"D:\\Elsewhere\\asciiwall-desktop.exe\" --autostart";
        store().write(AUTOSTART_ENTRY_NAME, other).unwrap();
        assert!(!migrate_autostart_in(store(), daemon, &legacy));
        assert_eq!(
            store().read(AUTOSTART_ENTRY_NAME).unwrap().as_deref(),
            Some(other)
        );
        store().delete(AUTOSTART_ENTRY_NAME).unwrap();
        assert_eq!(store().read(AUTOSTART_ENTRY_NAME).unwrap(), None);
        assert!(
            !directory.join("startup-guard.json").exists(),
            "no leftover startup state"
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn guard_file_survives_crash_between_launches() {
        let directory = scratch("crash");
        let guard_file = GuardFile::at(directory.join("startup-guard.json"));
        let policy = CrashLoopPolicy::DEFAULT;
        let assignment = default_assignment();
        for _ in 0..policy.threshold() {
            let mut guard = guard_file.load();
            assert!(matches!(
                guard.decide(LaunchRequest::Normal, Some(&assignment), policy),
                LaunchDecision::Restore(_)
            ));
            guard_file.save(&guard).unwrap();
            // Process killed before reporting success.
        }
        let mut guard = guard_file.load();
        assert!(matches!(
            guard.decide(LaunchRequest::Normal, Some(&assignment), policy),
            LaunchDecision::SafeMode(SafeModeReason::CrashLoopSuppressed { .. })
        ));
        guard.user_repaired();
        guard_file.save(&guard).unwrap();
        assert!(!guard_file.load().is_suppressed());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn clean_and_pre_attach_exits_do_not_add_host_crashes() {
        let dir = scratch("host-nonfatal");
        let policy = CrashPolicy::default();

        let mut record = HostCrashRecord::open(Some(&dir), 1_000, policy);
        assert!(!record.finish_run(Some(1_020)));

        let mut record = HostCrashRecord::open(Some(&dir), 1_100, policy);
        assert!(!record.previous_run_crashed());
        assert_eq!(record.recent_crashes(), 0);
        record.begin_run(1_110);
        assert!(record.finish_run(None));

        let record = HostCrashRecord::open(Some(&dir), 1_200, policy);
        assert!(!record.previous_run_crashed());
        assert_eq!(record.recent_crashes(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fatal_host_exits_use_failure_times_and_suppress_autoload_until_repair() {
        use ascii_runtime::recovery::SafeModeReason as CrashReason;
        let dir = scratch("host-fatal");
        let policy = CrashPolicy {
            max_crashes: 3,
            window_ms: 100,
        };
        // All three failures fall within the window, but the first attach does not.
        for (attempt, (opened_at, failed_at)) in [(1_000, 1_100), (1_110, 1_140), (1_150, 1_190)]
            .into_iter()
            .enumerate()
        {
            let mut record = HostCrashRecord::open(Some(&dir), opened_at, policy);
            assert!(!record.previous_run_crashed());
            assert_eq!(record.recent_crashes(), attempt);
            assert!(record.decision(false).safe_mode.is_none());
            record.begin_run(opened_at + 1);
            assert!(record.finish_run(Some(failed_at)));
        }

        let mut record = HostCrashRecord::open(Some(&dir), 5_000, policy);
        assert!(!record.previous_run_crashed());
        assert_eq!(record.history.crashes_ms(), &[1_100, 1_140, 1_190]);
        let decision = record.decision(false);
        assert_eq!(decision.safe_mode, Some(CrashReason::CrashLoop));
        assert!(!decision.plan.load_last_wallpaper);

        record.repair();
        let record = HostCrashRecord::open(Some(&dir), 5_010, policy);
        assert_eq!(record.recent_crashes(), 0);
        assert!(record.decision(false).plan.load_last_wallpaper);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn abandoned_host_runs_persist_and_suppress_autoload_until_repair() {
        use ascii_runtime::recovery::SafeModeReason as CrashReason;
        let dir = scratch("host-abandoned");
        let policy = CrashPolicy::default();
        // Three runs killed after attach (the marker stays), then the fourth launch decides.
        for launch in 0..3_u64 {
            let mut record = HostCrashRecord::open(Some(&dir), 2_000 + launch, policy);
            assert_eq!(record.previous_run_crashed(), launch > 0);
            assert!(record.decision(false).safe_mode.is_none());
            record.begin_run(2_000 + launch);
        }
        let record = HostCrashRecord::open(Some(&dir), 2_010, policy);
        assert!(record.previous_run_crashed());
        assert_eq!(record.recent_crashes(), 3);
        let decision = record.decision(false);
        assert_eq!(decision.safe_mode, Some(CrashReason::CrashLoop));
        assert!(!decision.plan.load_last_wallpaper);
        // Relaunching does not bypass the suppression; repair does.
        drop(record);
        let mut record = HostCrashRecord::open(Some(&dir), 2_020, policy);
        assert!(!record.previous_run_crashed());
        assert_eq!(record.recent_crashes(), 3);
        assert_eq!(
            record.decision(false).safe_mode,
            Some(CrashReason::CrashLoop)
        );
        assert_eq!(record.decision(true).safe_mode, Some(CrashReason::CliFlag));
        record.repair();
        let record = HostCrashRecord::open(Some(&dir), 2_030, policy);
        assert!(record.decision(false).safe_mode.is_none());
        // A corrupt record fails safe.
        fs::write(
            dir.join(ascii_runtime::recovery::CRASH_HISTORY_FILE),
            "garbage",
        )
        .unwrap();
        let record = HostCrashRecord::open(Some(&dir), 2_040, policy);
        assert_eq!(
            record.decision(false).safe_mode,
            Some(CrashReason::CrashLoop)
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn data_root_and_package_inspection_options_are_exclusive_with_commands() {
        let options = LaunchOptions::parse(args(&["--data-root", "D:\\data", "font.ttf"])).unwrap();
        assert_eq!(options.data_root, Some(PathBuf::from("D:\\data")));
        let options = LaunchOptions::parse(args(&["--inspect-package", "a.asciiwall"])).unwrap();
        assert_eq!(options.inspect_package, Some(PathBuf::from("a.asciiwall")));
        assert!(LaunchOptions::parse(args(&["--data-root"])).is_err());
        assert!(LaunchOptions::parse(args(&["--inspect-package", "a", "--autostart"])).is_err());
        assert!(LaunchOptions::parse(args(&["--enable-autostart", "--data-root", "x"])).is_err());
        assert!(LaunchOptions::parse(args(&["--data-root", "a", "--data-root", "b"])).is_err());
    }

    #[test]
    fn portable_copy_keeps_state_in_its_root_and_refuses_startup_changes() {
        let directory = scratch("portable");
        fs::create_dir_all(&directory).unwrap();
        let exe = directory.join("asciiwall-daemon.exe");
        fs::write(directory.join("portable.marker"), b"data-root = data\n").unwrap();
        let location = resolve_storage(&exe, None).unwrap();
        assert_eq!(location.mode, StorageMode::Portable);
        assert_eq!(location.shown_root, directory.join("data"));
        assert!(
            GuardFile::for_storage(&location)
                .path
                .starts_with(directory.join("data"))
        );
        let error = run_command_for_current_user(StartupCommand::Enable, &location).unwrap_err();
        assert!(error.to_string().contains("portable copy"), "{error}");
        let report = storage_report(&location);
        assert!(report.summary().starts_with("Portable data:"));
        assert!(report.free_bytes.is_some());
        // An explicit root overrides the marker; a marker without a root is refused.
        let explicit = directory.join("elsewhere");
        assert_eq!(
            resolve_storage(&exe, Some(&explicit)).unwrap().shown_root,
            explicit
        );
        fs::write(directory.join("portable.marker"), b"# no root\n").unwrap();
        assert!(resolve_storage(&exe, None).is_err());
        fs::remove_dir_all(&directory).unwrap();
    }
}
