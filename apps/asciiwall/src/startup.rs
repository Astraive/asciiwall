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
// - `LaunchOptions` parses `asciiwall-desktop` arguments. The management commands
//   (`--enable-autostart`, `--disable-autostart`, `--remove-autostart`) run before any font, scene,
//   decoder, or host is loaded, so they work even when the current wallpaper is broken. Portable
//   copies refuse them: a portable launch never changes sign-in startup.
// - `--inspect-package <file>` (the `.asciiwall` association) inspects and optionally imports a
//   package; it never applies or activates it and never runs package hooks.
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
use ascii_runtime::install::portable::{self, StorageLimits, StorageMode, StorageReport};
use ascii_runtime::install::{APP_ID, RegistryAutostartStore, measure_usage};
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
const USAGE: &str = "usage: asciiwall-desktop [--data-root <folder>] [--safe-mode] [--autostart] [--restore-static-wallpaper] [licensed-font-file.ttf]\n       asciiwall-desktop [--data-root <folder>] --inspect-package <package.asciiwall>\n       asciiwall-desktop --enable-autostart | --disable-autostart | --remove-autostart";

/// This app has one shared scene and no persisted per-monitor assignment, so the "last wallpaper"
/// is the built-in default scene.
pub(crate) const DEFAULT_ASSIGNMENT: &str = "asciiwall-desktop:default-scene@1";

/// Management commands that never load a scene.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupCommand {
    Enable,
    Disable,
    /// Uninstall cleanup: remove the startup entry and the guard file.
    Remove,
}

/// Parsed `asciiwall-desktop` arguments.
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
}

impl LaunchOptions {
    pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, io::Error> {
        let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
        let mut options = Self::default();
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
        Ok(options)
    }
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
    /// Folder shown to the user.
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

/// Backoff for waiting on the shell after sign-in: about 16 s in total at most.
pub(crate) fn desktop_ready_backoff() -> AttachBackoff {
    AttachBackoff::new(Duration::from_millis(250), Duration::from_secs(4), 7)
        .unwrap_or_else(|_| unreachable!("constant backoff bounds are valid"))
}

/// Waits until `ready` reports the desktop is up, sleeping with `sleep` between probes. Returns
/// whether the desktop became ready within the backoff budget.
pub(crate) fn wait_for_desktop_ready(
    mut backoff: AttachBackoff,
    mut ready: impl FnMut() -> bool,
    mut sleep: impl FnMut(Duration),
) -> bool {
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
        let mut calls = 0;
        assert!(wait_for_desktop_ready(
            desktop_ready_backoff(),
            || {
                calls += 1;
                calls == 3
            },
            |_| {}
        ));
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
            r"C:\Program Files\AsciiWall\asciiwall-desktop.exe",
        ))
        .unwrap();
        assert_eq!(
            entry.command(),
            "\"C:\\Program Files\\AsciiWall\\asciiwall-desktop.exe\" --autostart"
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
        let exe = directory.join("asciiwall-desktop.exe");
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
