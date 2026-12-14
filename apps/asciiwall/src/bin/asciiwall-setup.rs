//! `asciiwall-setup`: per-user installer and uninstaller (REL-003, REL-007).
//!
//! ```text
//! asciiwall-setup [install] [--payload <dir>] [--root <dir>] [--associate] [--autostart]
//!                 [--quiet] [--report <file>] [--registry-hive <file>] [--stop-timeout-ms <n>]
//! asciiwall-setup uninstall [--root <dir>] [--remove-settings] [--remove-library]
//!                 [--remove-cache] [--quiet] [--report <file>] [--registry-hive <file>]
//!                 [--stop-timeout-ms <n>]
//! ```
//!
//! Installs into `%LOCALAPPDATA%\Programs\AsciiWall` for the current user only; it never needs or
//! requests administrator rights (the executable embeds an `asInvoker` manifest). The
//! `.asciiwall` association and the sign-in entry are written only after the user says yes in a
//! prompt (default *no*) or passes `--associate` / `--autostart`. Uninstall closes running AsciiWall
//! processes, removes only entries that still hold what the installer wrote, and asks separately
//! about settings, the managed library and caches (default keep). `--registry-hive` writes to a
//! private registry hive file instead of the user's registry (for clean-room testing).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "../install_windows.rs"]
mod install_windows;

#[cfg(windows)]
mod setup {
    use std::error::Error;
    use std::ffi::OsString;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use ascii_runtime::install::engine::{DEFAULT_STOP_TIMEOUT, RECORD_FILE};
    use ascii_runtime::install::payload::{Architecture, PayloadTrust};
    use ascii_runtime::install::{
        APP_ID, Consent, InstallOptions, UninstallRequest, VerifiedPayload, install, uninstall,
        verify_payload,
    };
    use ascii_runtime::local_data::{UNINSTALL_PROMPTS, UninstallChoices};
    use ascii_runtime::storage::{DirectoryInputs, StorageRoots};
    use serde_json::json;

    use super::install_windows::{HkcuRegistry, WindowsProcessPort, notify_association_change};

    const USAGE: &str = "usage: asciiwall-setup [install] [--payload <dir>] [--root <dir>] \
        [--associate] [--autostart] [--quiet] [--report <file>] [--registry-hive <file>] \
        [--stop-timeout-ms <n>]\n       asciiwall-setup uninstall [--root <dir>] \
        [--remove-settings] [--remove-library] [--remove-cache] [--quiet] [--report <file>] \
        [--registry-hive <file>] [--stop-timeout-ms <n>]";

    /// Release public key (64 hex digits) compiled in by the protected release build. Without it
    /// the installer accepts only unsigned development payloads and says so.
    const RELEASE_PUBLIC_KEY: Option<&str> = option_env!("ASCIIWALL_RELEASE_PUBLIC_KEY");

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum Action {
        Install,
        Uninstall,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct Options {
        pub(crate) action: Action,
        pub(crate) payload: Option<PathBuf>,
        pub(crate) root: Option<PathBuf>,
        pub(crate) associate: bool,
        pub(crate) autostart: bool,
        pub(crate) remove_settings: bool,
        pub(crate) remove_library: bool,
        pub(crate) remove_cache: bool,
        pub(crate) quiet: bool,
        pub(crate) report: Option<PathBuf>,
        pub(crate) registry_hive: Option<PathBuf>,
        pub(crate) stop_timeout: Duration,
    }

    fn usage() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, USAGE)
    }

    impl Options {
        pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> io::Result<Self> {
            let mut args = args.into_iter().peekable();
            let action = match args.peek().and_then(|arg| arg.to_str()) {
                Some("uninstall") => {
                    args.next();
                    Action::Uninstall
                }
                Some("install") => {
                    args.next();
                    Action::Install
                }
                _ => Action::Install,
            };
            let mut options = Self {
                action,
                payload: None,
                root: None,
                associate: false,
                autostart: false,
                remove_settings: false,
                remove_library: false,
                remove_cache: false,
                quiet: false,
                report: None,
                registry_hive: None,
                stop_timeout: DEFAULT_STOP_TIMEOUT,
            };
            let mut seen = std::collections::BTreeSet::new();
            while let Some(arg) = args.next() {
                let flag = arg.to_str().ok_or_else(usage)?.to_owned();
                if !seen.insert(flag.clone()) {
                    return Err(usage());
                }
                let mut value = || args.next().map(PathBuf::from).ok_or_else(usage);
                match (flag.as_str(), action) {
                    ("--root", _) => options.root = Some(value()?),
                    ("--quiet", _) => options.quiet = true,
                    ("--report", _) => options.report = Some(value()?),
                    ("--registry-hive", _) => options.registry_hive = Some(value()?),
                    ("--stop-timeout-ms", _) => {
                        let millis: u64 = value()?
                            .to_str()
                            .and_then(|text| text.parse().ok())
                            .filter(|millis| *millis <= 120_000)
                            .ok_or_else(usage)?;
                        options.stop_timeout = Duration::from_millis(millis);
                    }
                    ("--payload", Action::Install) => options.payload = Some(value()?),
                    ("--associate", Action::Install) => options.associate = true,
                    ("--autostart", Action::Install) => options.autostart = true,
                    ("--remove-settings", Action::Uninstall) => options.remove_settings = true,
                    ("--remove-library", Action::Uninstall) => options.remove_library = true,
                    ("--remove-cache", Action::Uninstall) => options.remove_cache = true,
                    _ => return Err(usage()),
                }
            }
            for path in [&options.payload, &options.root, &options.registry_hive]
                .into_iter()
                .flatten()
            {
                if !path.is_absolute() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "folders and files must be absolute paths",
                    ));
                }
            }
            Ok(options)
        }
    }

    pub(crate) fn parse_release_key(text: &str) -> Option<[u8; 32]> {
        let text = text.trim();
        if text.len() != 64 {
            return None;
        }
        let mut key = [0_u8; 32];
        for (index, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
        }
        Some(key)
    }

    fn release_key() -> Result<Option<[u8; 32]>, Box<dyn Error>> {
        match RELEASE_PUBLIC_KEY {
            None => Ok(None),
            Some(text) => parse_release_key(text)
                .map(Some)
                .ok_or_else(|| "the compiled-in release public key is malformed".into()),
        }
    }

    fn default_root() -> Result<PathBuf, Box<dyn Error>> {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or("LOCALAPPDATA is not set; pass --root")?;
        Ok(local.join("Programs").join(APP_ID))
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn message(text: &str, flags: u32) -> i32 {
        use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
        let title = wide("AsciiWall Setup");
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                wide(text).as_ptr(),
                title.as_ptr(),
                flags,
            )
        }
    }

    /// A Yes/No question whose default button is No.
    fn ask(text: &str) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO,
        };
        message(text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES
    }

    pub(crate) fn show_info(text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK};
        message(text, MB_OK | MB_ICONINFORMATION);
    }

    pub(crate) fn show_error(text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK};
        message(text, MB_OK | MB_ICONERROR);
    }

    fn registry(options: &Options) -> io::Result<HkcuRegistry> {
        match &options.registry_hive {
            Some(path) => HkcuRegistry::app_hive(path),
            None => Ok(HkcuRegistry::current_user()),
        }
    }

    fn trust_label(payload: &VerifiedPayload) -> &'static str {
        match (payload.trust, payload.inventory.signed) {
            (PayloadTrust::ReleaseSigned, true) => "This is a signed release.",
            (PayloadTrust::ReleaseSigned, false) => {
                "The package inventory is signed; the programs carry no Authenticode signature."
            }
            (PayloadTrust::UnsignedDevelopment, _) => {
                "This is an UNSIGNED DEVELOPMENT build, not a release."
            }
        }
    }

    /// Runs the parsed command; returns the JSON report and the message for the user.
    pub(crate) fn execute(
        options: &Options,
    ) -> Result<(serde_json::Value, String), Box<dyn Error>> {
        let exe = std::env::current_exe()?;
        let exe_dir = exe.parent().ok_or("setup has no folder")?.to_path_buf();
        match options.action {
            Action::Install => run_install(options, &exe_dir),
            Action::Uninstall => run_uninstall(options, &exe, &exe_dir),
        }
    }

    fn run_install(
        options: &Options,
        exe_dir: &Path,
    ) -> Result<(serde_json::Value, String), Box<dyn Error>> {
        let architecture = Architecture::current().ok_or("unsupported CPU architecture")?;
        let payload_dir = options
            .payload
            .clone()
            .unwrap_or_else(|| exe_dir.to_path_buf());
        let root = match &options.root {
            Some(root) => root.clone(),
            None => default_root()?,
        };
        let payload = verify_payload(&payload_dir, architecture, release_key()?.as_ref())?;
        let (associate, autostart) = if options.quiet {
            (options.associate, options.autostart)
        } else {
            if !ask(&format!(
                "Install AsciiWall {} for your account only into\n{}?\n\nNo administrator rights \
                 are needed. {}",
                payload.version(),
                root.display(),
                trust_label(&payload)
            )) {
                return Ok((
                    json!({ "action": "install", "cancelled": true }),
                    String::new(),
                ));
            }
            let associate = options.associate
                || ask(
                    "Open .asciiwall packages with AsciiWall?\n\nOpening a package only shows \
                     what it contains and lets you import it. It is never applied or run \
                     automatically. You can undo this by uninstalling.",
                );
            let autostart = options.autostart
                || ask(
                    "Start AsciiWall when you sign in to Windows?\n\nYou can turn this off later \
                     with \"asciiwall-desktop --disable-autostart\".",
                );
            (associate, autostart)
        };
        let consent = Consent::from_user_choices(associate, autostart);
        let mut registry = registry(options)?;
        let report = install(
            &payload,
            &root,
            consent,
            &mut registry,
            &mut WindowsProcessPort,
            &InstallOptions {
                stop_timeout: options.stop_timeout,
                self_pid: Some(std::process::id()),
            },
        )?;
        if report.associations_changed && options.registry_hive.is_none() {
            notify_association_change();
        }
        let text = format!(
            "AsciiWall {} is installed in {}.{}{}",
            payload.version(),
            root.display(),
            if associate {
                "\n.asciiwall packages open in AsciiWall."
            } else {
                ""
            },
            if autostart {
                "\nAsciiWall starts when you sign in."
            } else {
                ""
            },
        );
        Ok((json!({ "action": "install", "report": report }), text))
    }

    fn installed_roots() -> Option<StorageRoots> {
        StorageRoots::resolve(APP_ID, &DirectoryInputs::current().ok()?).ok()
    }

    /// Referenced originals recorded in the managed library. When the index cannot be read the
    /// whole library is treated as protected rather than guessed at.
    fn referenced_originals(roots: &StorageRoots) -> Vec<PathBuf> {
        if !roots.library.is_dir() {
            return Vec::new();
        }
        let opened = ascii_package::LibraryRoot::open(&roots.library)
            .ok()
            .and_then(|root| ascii_library::Library::open(root).ok());
        match opened {
            Some(library) => library
                .entries()
                .into_iter()
                .filter_map(|entry| entry.original_path.map(PathBuf::from))
                .collect(),
            None => vec![roots.library.clone()],
        }
    }

    fn run_uninstall(
        options: &Options,
        exe: &Path,
        exe_dir: &Path,
    ) -> Result<(serde_json::Value, String), Box<dyn Error>> {
        let root = match &options.root {
            Some(root) => root.clone(),
            None if exe_dir.join(RECORD_FILE).is_file() => exe_dir.to_path_buf(),
            None => default_root()?,
        };
        let choices = if options.quiet {
            UninstallChoices {
                remove_settings: options.remove_settings,
                remove_managed_library: options.remove_library,
                remove_cache: options.remove_cache,
            }
        } else {
            if !ask(&format!(
                "Remove AsciiWall from {}?\n\nRunning AsciiWall windows and wallpaper surfaces \
                 will be closed first. Your own media files are never deleted.",
                root.display()
            )) {
                return Ok((
                    json!({ "action": "uninstall", "cancelled": true }),
                    String::new(),
                ));
            }
            let mut answers = UNINSTALL_PROMPTS
                .iter()
                .map(|(question, _)| ask(&format!("{question}\n\nChoose No to keep it.")));
            UninstallChoices {
                remove_settings: options.remove_settings || answers.next().unwrap_or(false),
                remove_managed_library: options.remove_library || answers.next().unwrap_or(false),
                remove_cache: options.remove_cache || answers.next().unwrap_or(false),
            }
        };
        let storage = installed_roots();
        let originals = storage
            .as_ref()
            .map(referenced_originals)
            .unwrap_or_default();
        let mut registry = registry(options)?;
        let report = uninstall(
            &UninstallRequest {
                root: root.clone(),
                choices,
                storage,
                referenced_originals: originals,
                self_exe: Some(exe.to_path_buf()),
                retire_dir: Some(std::env::temp_dir()),
                self_pid: Some(std::process::id()),
                stop_timeout: options.stop_timeout,
            },
            &mut registry,
            &mut WindowsProcessPort,
        )?;
        if report.associations_changed && options.registry_hive.is_none() {
            notify_association_change();
        }
        let mut text = String::from("AsciiWall was removed.");
        if !report.data_protected.is_empty() {
            text.push_str(
                "\nSome library folders were kept because they contain your original media.",
            );
        }
        if !report.foreign_files_kept.is_empty() {
            text.push_str(&format!(
                "\n{} file(s) you added to {} were kept.",
                report.foreign_files_kept.len(),
                root.display()
            ));
        }
        Ok((json!({ "action": "uninstall", "report": report }), text))
    }

    fn write_report(path: &Path, value: &serde_json::Value) {
        if let Ok(mut text) = serde_json::to_string_pretty(value) {
            text.push('\n');
            let _ = std::fs::write(path, text);
        }
    }

    pub(crate) fn run() -> i32 {
        let options = match Options::parse(std::env::args_os().skip(1)) {
            Ok(options) => options,
            Err(error) => {
                show_error(&error.to_string());
                return 2;
            }
        };
        match execute(&options) {
            Ok((value, text)) => {
                if let Some(path) = &options.report {
                    write_report(path, &json!({ "ok": true, "result": value }));
                }
                if !options.quiet && !text.is_empty() {
                    show_info(&text);
                }
                0
            }
            Err(error) => {
                if let Some(path) = &options.report {
                    write_report(path, &json!({ "ok": false, "error": error.to_string() }));
                }
                if !options.quiet {
                    show_error(&format!("AsciiWall Setup failed: {error}"));
                }
                1
            }
        }
    }

    #[cfg(test)]
    mod setup_tests {
        use super::*;
        use ascii_runtime::install::payload::SETUP_EXE;

        fn args(values: &[&str]) -> Vec<OsString> {
            values.iter().map(OsString::from).collect()
        }

        #[test]
        fn consent_flags_default_to_no_and_are_action_specific() {
            let options = Options::parse(args(&[])).unwrap();
            assert_eq!(options.action, Action::Install);
            assert!(!options.associate && !options.autostart && !options.quiet);
            let options = Options::parse(args(&[
                "install",
                "--associate",
                "--quiet",
                "--root",
                r"C:\x",
            ]))
            .unwrap();
            assert!(options.associate && !options.autostart && options.quiet);
            let options = Options::parse(args(&["uninstall", "--remove-cache"])).unwrap();
            assert_eq!(options.action, Action::Uninstall);
            assert!(options.remove_cache && !options.remove_settings && !options.remove_library);
            assert!(Options::parse(args(&["uninstall", "--associate"])).is_err());
            assert!(Options::parse(args(&["install", "--remove-cache"])).is_err());
            assert!(Options::parse(args(&["--quiet", "--quiet"])).is_err());
            assert!(Options::parse(args(&["--root", "relative"])).is_err());
            assert!(Options::parse(args(&["--stop-timeout-ms", "999999"])).is_err());
            assert!(Options::parse(args(&["--root"])).is_err());
        }

        #[test]
        fn release_key_parsing_is_strict() {
            assert_eq!(parse_release_key(&"ab".repeat(32)), Some([0xab; 32]));
            assert_eq!(parse_release_key("abc"), None);
            assert_eq!(parse_release_key(&"zz".repeat(32)), None);
        }

        #[test]
        fn setup_name_is_the_installed_uninstaller() {
            assert_eq!(SETUP_EXE, "asciiwall-setup.exe");
        }
    }
}

#[cfg(windows)]
fn main() {
    std::process::exit(setup::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("asciiwall-setup is a Windows-only installer");
}
