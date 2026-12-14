// Desktop startup adapter (PWR-004).
//
// Windows side of `ascii_runtime::startup`:
//
// - `RunKeyStore` registers the opt-in per-user startup entry under
//   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. It never touches `HKLM` or a service, so
//   no administrator rights are needed or used.
// - `GuardFile` persists the crash-loop guard as a small bounded file in
//   `%LOCALAPPDATA%\AsciiWall\startup-guard.json`, replaced atomically.
// - `LaunchOptions` parses `asciiwall-desktop` arguments. The management commands
//   (`--enable-autostart`, `--disable-autostart`, `--remove-autostart`) run before any font, scene,
//   decoder, or host is loaded, so they work even when the current wallpaper is broken.
// - `HostCrashRecord` (QA-001) persists `ascii_runtime::recovery::CrashHistory` with a run marker,
//   so a desktop process that dies after attaching counts as a host crash on the next launch and
//   repeated crashes suppress autoload through `decide_startup` until the user repairs.
// - `wait_for_desktop_ready` holds an autostart launch until the shell's taskbar and desktop
//   windows exist, with a bounded backoff, and gives up quietly instead of retrying forever.

use std::{
    error::Error,
    ffi::OsString,
    fmt, fs, io,
    path::{Path, PathBuf},
    ptr::null_mut,
    time::Duration,
};

use ascii_runtime::recovery::{
    CrashHistory, CrashHistoryStore, CrashPolicy, StartupDecision, decide_startup,
};
use ascii_runtime::startup::{
    AssignmentId, AttachBackoff, AutostartController, AutostartEntry, AutostartError,
    AutostartStatus, AutostartStore, MAX_GUARD_RECORD_BYTES, StartupGuard, StartupScope,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR,
    },
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
        RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW,
    },
};

/// Name of the per-user startup entry.
pub(crate) const AUTOSTART_ENTRY_NAME: &str = "AsciiWall";
/// Per-user startup key used by the Windows shell.
pub(crate) const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Argument the startup entry passes so the launch waits for the desktop.
pub(crate) const AUTOSTART_FLAG: &str = "--autostart";
/// Argument that opens safe mode without loading the last wallpaper.
pub(crate) const SAFE_MODE_FLAG: &str = "--safe-mode";
const ENABLE_FLAG: &str = "--enable-autostart";
const DISABLE_FLAG: &str = "--disable-autostart";
const REMOVE_FLAG: &str = "--remove-autostart";
/// Opt-in consent to re-apply the captured static wallpaper after detach (WND-002).
const RESTORE_STATIC_WALLPAPER_FLAG: &str = "--restore-static-wallpaper";
const USAGE: &str = "usage: asciiwall-desktop [--safe-mode] [--autostart] [--restore-static-wallpaper] [licensed-font-file.ttf]\n       asciiwall-desktop --enable-autostart | --disable-autostart | --remove-autostart";
const MAX_COMMAND_UNITS: usize = ascii_runtime::startup::MAX_AUTOSTART_COMMAND_BYTES;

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
}

impl LaunchOptions {
    pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, io::Error> {
        let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
        let mut options = Self::default();
        for arg in args {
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
        if options.command.is_some()
            && (options.autostart
                || options.safe_mode
                || options.restore_static_wallpaper
                || options.font.is_some())
        {
            return Err(usage());
        }
        Ok(options)
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn registry_error(code: WIN32_ERROR) -> AutostartError {
    match code {
        ERROR_ACCESS_DENIED => AutostartError::Denied,
        _ => AutostartError::Unknown(format!("Win32 error {code}")),
    }
}

struct OwnedKey(HKEY);

impl Drop for OwnedKey {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

/// Per-user startup entries in a `HKCU` subkey (the shell's `Run` key in production).
#[derive(Debug)]
pub(crate) struct RunKeyStore {
    subkey: String,
}

impl RunKeyStore {
    pub(crate) fn current_user_run() -> Self {
        Self::at(RUN_SUBKEY)
    }

    pub(crate) fn at(subkey: &str) -> Self {
        Self {
            subkey: subkey.to_owned(),
        }
    }

    fn open(&self, access: u32) -> Result<OwnedKey, AutostartError> {
        let subkey = wide(&self.subkey);
        let mut key: HKEY = null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                access,
                std::ptr::null(),
                &mut key,
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(registry_error(status));
        }
        Ok(OwnedKey(key))
    }
}

impl AutostartStore for RunKeyStore {
    fn scope(&self) -> StartupScope {
        StartupScope::CurrentUser
    }

    fn read(&self, name: &str) -> Result<Option<String>, AutostartError> {
        let key = self.open(KEY_QUERY_VALUE)?;
        let name = wide(name);
        let mut buffer = vec![0_u16; MAX_COMMAND_UNITS + 1];
        let mut bytes = u32::try_from(buffer.len() * 2).unwrap_or(u32::MAX);
        let status = unsafe {
            RegGetValueW(
                key.0,
                std::ptr::null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        match status {
            ERROR_SUCCESS => {
                let units = (bytes as usize / 2).min(buffer.len());
                let text = &buffer[..units];
                let end = text
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(text.len());
                String::from_utf16(&text[..end])
                    .map(Some)
                    .map_err(|_| AutostartError::Unknown("startup entry is not UTF-16".into()))
            }
            ERROR_FILE_NOT_FOUND => Ok(None),
            // Oversized or wrong-typed values are not ours; report them as foreign text.
            ERROR_MORE_DATA => Ok(Some(String::from("<oversized startup entry>"))),
            other => Err(registry_error(other)),
        }
    }

    fn write(&mut self, name: &str, command: &str) -> Result<(), AutostartError> {
        let key = self.open(KEY_SET_VALUE)?;
        let name = wide(name);
        let data = wide(command);
        let bytes = u32::try_from(data.len() * 2)
            .map_err(|_| AutostartError::Unknown("startup command too long".into()))?;
        let status =
            unsafe { RegSetValueExW(key.0, name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), bytes) };
        if status != ERROR_SUCCESS {
            return Err(registry_error(status));
        }
        Ok(())
    }

    fn delete(&mut self, name: &str) -> Result<bool, AutostartError> {
        let key = self.open(KEY_SET_VALUE)?;
        let name = wide(name);
        match unsafe { RegDeleteValueW(key.0, name.as_ptr()) } {
            ERROR_SUCCESS => Ok(true),
            ERROR_FILE_NOT_FOUND => Ok(false),
            other => Err(registry_error(other)),
        }
    }
}

/// The startup command for this executable: quoted path plus `--autostart`.
pub(crate) fn autostart_entry(executable: &Path) -> Result<AutostartEntry, Box<dyn Error>> {
    let path = executable.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "executable path is not UTF-8")
    })?;
    if path.contains('"') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "executable path contains a quote",
        )
        .into());
    }
    Ok(AutostartEntry::new(
        AUTOSTART_ENTRY_NAME,
        format!("\"{path}\" {AUTOSTART_FLAG}"),
    )?)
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

    /// `%LOCALAPPDATA%\AsciiWall\startup-guard.json`, or `None` without a local profile.
    pub(crate) fn default_location() -> Option<Self> {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(Self::at(
            PathBuf::from(base)
                .join("AsciiWall")
                .join("startup-guard.json"),
        ))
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

/// Production wiring for [`run_command`].
pub(crate) fn run_command_for_current_user(
    command: StartupCommand,
) -> Result<CommandReport, Box<dyn Error>> {
    let entry = autostart_entry(&std::env::current_exe()?)?;
    run_command(
        command,
        RunKeyStore::current_user_run(),
        entry,
        GuardFile::default_location().as_ref(),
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

/// QA-001: the desktop's runtime crash history. [`GuardFile`] counts restores that never attach;
/// this counts host processes that attached and then died without a clean exit.
#[derive(Debug)]
pub(crate) struct HostCrashRecord {
    store: Option<CrashHistoryStore>,
    history: CrashHistory,
    /// Whether the previous run ended without a clean exit.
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

    /// Persists the run marker before the wallpaper loads.
    pub(crate) fn begin_run(&mut self, now_ms: u64) {
        self.history.begin_run(now_ms);
        self.save();
    }

    /// The desktop exited through its own shutdown path.
    pub(crate) fn end_run(&mut self) {
        self.history.end_run();
        self.save();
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
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;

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

    struct TestKey(String);

    impl Drop for TestKey {
        fn drop(&mut self) {
            let subkey = wide(&self.0);
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, subkey.as_ptr()) };
            unsafe {
                windows_sys::Win32::System::Registry::RegDeleteKeyW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                )
            };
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
        // An isolated HKCU subkey stands in for the shell's Run key: same API, no login side effect.
        let key = TestKey(format!(
            r"Software\AsciiWall-PWR004-Test-{}",
            scratch("key").file_name().unwrap().to_string_lossy()
        ));
        let directory = scratch("guard");
        fs::create_dir_all(&directory).unwrap();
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
            RunKeyStore::at(&key.0),
            entry.clone(),
            Some(&guard_file),
        )
        .unwrap();
        assert!(report.0.contains("start when you sign in"));
        assert_eq!(
            RunKeyStore::at(&key.0)
                .read(AUTOSTART_ENTRY_NAME)
                .unwrap()
                .as_deref(),
            Some(entry.command())
        );
        run_command(
            StartupCommand::Disable,
            RunKeyStore::at(&key.0),
            entry.clone(),
            Some(&guard_file),
        )
        .unwrap();
        assert_eq!(
            RunKeyStore::at(&key.0).read(AUTOSTART_ENTRY_NAME).unwrap(),
            None
        );
        run_command(
            StartupCommand::Enable,
            RunKeyStore::at(&key.0),
            entry.clone(),
            Some(&guard_file),
        )
        .unwrap();
        run_command(
            StartupCommand::Remove,
            RunKeyStore::at(&key.0),
            entry,
            Some(&guard_file),
        )
        .unwrap();
        assert_eq!(
            RunKeyStore::at(&key.0).read(AUTOSTART_ENTRY_NAME).unwrap(),
            None
        );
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
    fn host_crashes_persist_across_launches_and_suppress_autoload_until_repair() {
        use ascii_runtime::recovery::SafeModeReason as CrashReason;
        let dir = std::env::temp_dir().join(format!(
            "asciiwall-host-crash-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let policy = CrashPolicy::default();
        // A clean run is not a crash.
        let mut record = HostCrashRecord::open(Some(&dir), 1_000, policy);
        assert!(!record.previous_run_crashed());
        record.begin_run(1_000);
        record.end_run();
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
}
