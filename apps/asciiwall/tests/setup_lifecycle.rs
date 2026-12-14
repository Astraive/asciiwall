//! End-to-end per-user install and uninstall of the real `asciiwall-setup.exe` (REL-003, REL-007,
//! QA-124 EC-120).
//!
//! The built setup and desktop executables are staged as a payload in a temporary folder. Every
//! registry write goes to a private hive file (`--registry-hive`), profile folders are redirected
//! with `LOCALAPPDATA`/`APPDATA`/`TEMP`, and the "running app" is a copy of the system command
//! interpreter started from the install root. Nothing touches the real user registry, desktop,
//! wallpaper, associations or startup entries.

#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use ascii_runtime::install::payload::{Architecture, write_inventory};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, KEY_ALL_ACCESS, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW, RegLoadAppKeyW,
    RegSetKeyValueW,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const EXTENSION_KEY: &str = r"Software\Classes\.asciiwall";
const OPEN_KEY: &str = r"Software\Classes\AsciiWall.Package\shell\open\command";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\AsciiWall";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A private hive opened only by the test, between setup runs.
struct Hive(HKEY);

impl Hive {
    fn open(path: &Path) -> Self {
        let file = wide(path.to_str().unwrap());
        let mut key: HKEY = std::ptr::null_mut();
        let status = unsafe { RegLoadAppKeyW(file.as_ptr(), &mut key, KEY_ALL_ACCESS, 0, 0) };
        assert_eq!(status, ERROR_SUCCESS, "load app hive");
        Self(key)
    }

    fn get(&self, key: &str, name: &str) -> Option<String> {
        let (key, name) = (wide(key), wide(name));
        let mut buffer = vec![0_u16; 4096];
        let mut bytes = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                self.0,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let units = bytes as usize / 2;
        let end = buffer[..units]
            .iter()
            .position(|u| *u == 0)
            .unwrap_or(units);
        Some(String::from_utf16(&buffer[..end]).unwrap())
    }

    fn set(&self, key: &str, name: &str, value: &str) {
        let (key, name, data) = (wide(key), wide(name), wide(value));
        let status = unsafe {
            RegSetKeyValueW(
                self.0,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
    }
}

impl Drop for Hive {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "asciiwall-setup-e2e-{name}-{}-{nanos}",
            std::process::id()
        ));
        for sub in ["payload/notices", "Local", "Roaming", "Temp"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        Self { dir }
    }

    fn payload(&self) -> PathBuf {
        self.dir.join("payload")
    }

    fn root(&self) -> PathBuf {
        self.dir.join("Local").join("Programs").join("AsciiWall")
    }

    fn hive(&self) -> PathBuf {
        self.dir.join("user-hive.dat")
    }

    fn stage(&self) {
        let payload = self.payload();
        fs::copy(
            env!("CARGO_BIN_EXE_asciiwall-setup"),
            payload.join("asciiwall-setup.exe"),
        )
        .unwrap();
        fs::copy(
            env!("CARGO_BIN_EXE_asciiwall-desktop"),
            payload.join("asciiwall-desktop.exe"),
        )
        .unwrap();
        // The CLI is built by another package; a copy of the command interpreter stands in for it
        // (a real PE for this architecture that can be kept running as the "active app").
        fs::copy(system32().join("cmd.exe"), payload.join("asciiwall.exe")).unwrap();
        fs::write(
            payload.join("notices").join("NOTICE.txt"),
            b"third-party notices",
        )
        .unwrap();
        fs::write(payload.join("portable.marker"), b"data-root = data\n").unwrap();
        let arch = Architecture::current().unwrap();
        write_inventory(&payload, arch, false, Some("9.9.9-test")).unwrap();
    }

    fn setup(&self, exe: &Path, args: &[&str]) -> (bool, serde_json::Value) {
        let report = self.dir.join("report.json");
        let _ = fs::remove_file(&report);
        let status = Command::new(exe)
            .args(args)
            .arg("--quiet")
            .arg("--report")
            .arg(&report)
            .arg("--registry-hive")
            .arg(self.hive())
            .env("LOCALAPPDATA", self.dir.join("Local"))
            .env("APPDATA", self.dir.join("Roaming"))
            .env("TEMP", self.dir.join("Temp"))
            .env("TMP", self.dir.join("Temp"))
            .status()
            .unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(&report).expect("setup writes a report")).unwrap();
        (status.success(), value)
    }

    fn start_owned_app(&self) -> Child {
        Command::new(self.root().join("asciiwall.exe"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn system32() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
        .join("System32")
}

fn install(sandbox: &Sandbox, extra: &[&str]) -> serde_json::Value {
    let payload = sandbox.payload();
    let root = sandbox.root();
    let mut args = vec![
        "install",
        "--payload",
        payload.to_str().unwrap(),
        "--root",
        root.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    let (ok, report) = sandbox.setup(&payload.join("asciiwall-setup.exe"), &args);
    assert!(ok, "install failed: {report}");
    report
}

#[test]
fn per_user_install_writes_consented_surfaces_into_the_users_hive_only() {
    let sandbox = Sandbox::new("install");
    sandbox.stage();
    {
        // Another application already handles `.asciiwall`.
        Hive::open(&sandbox.hive()).set(EXTENSION_KEY, "", "Other.App");
    }
    let report = install(&sandbox, &["--associate", "--autostart"]);
    assert_eq!(report["ok"], true);
    assert_eq!(report["result"]["report"]["consent"]["association"], true);
    let root = sandbox.root();
    for name in [
        "asciiwall-setup.exe",
        "asciiwall-desktop.exe",
        "asciiwall.exe",
        "install-record.json",
    ] {
        assert!(root.join(name).is_file(), "{name} not installed");
    }
    assert!(root.join("notices").join("NOTICE.txt").is_file());
    assert!(!root.join("portable.marker").exists());

    let hive = Hive::open(&sandbox.hive());
    let desktop = root.join("asciiwall-desktop.exe");
    assert_eq!(
        hive.get(RUN_KEY, "AsciiWall"),
        Some(format!("\"{}\" --autostart", desktop.display()))
    );
    assert_eq!(
        hive.get(EXTENSION_KEY, "").as_deref(),
        Some("AsciiWall.Package")
    );
    assert_eq!(
        hive.get(OPEN_KEY, ""),
        Some(format!(
            "\"{}\" --inspect-package \"%1\"",
            desktop.display()
        ))
    );
    assert_eq!(
        hive.get(UNINSTALL_KEY, "DisplayVersion").as_deref(),
        Some("9.9.9-test")
    );
    assert_eq!(
        hive.get(UNINSTALL_KEY, "UninstallString"),
        Some(format!(
            "\"{}\" uninstall",
            root.join("asciiwall-setup.exe").display()
        ))
    );
}

#[test]
fn quiet_install_without_flags_grants_no_association_or_autostart() {
    let sandbox = Sandbox::new("noconsent");
    sandbox.stage();
    install(&sandbox, &[]);
    let hive = Hive::open(&sandbox.hive());
    assert_eq!(hive.get(RUN_KEY, "AsciiWall"), None);
    assert_eq!(hive.get(EXTENSION_KEY, ""), None);
    assert_eq!(
        hive.get(UNINSTALL_KEY, "DisplayName").as_deref(),
        Some("AsciiWall")
    );
}

#[test]
fn tampered_payload_is_refused_before_anything_is_written() {
    let sandbox = Sandbox::new("tampered");
    sandbox.stage();
    fs::write(
        sandbox.payload().join("notices").join("NOTICE.txt"),
        b"edited",
    )
    .unwrap();
    let payload = sandbox.payload();
    let root = sandbox.root();
    let (ok, report) = sandbox.setup(
        &payload.join("asciiwall-setup.exe"),
        &[
            "install",
            "--payload",
            payload.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ],
    );
    assert!(!ok);
    assert!(
        report["error"].as_str().unwrap().contains("SHA-256"),
        "{report}"
    );
    assert!(!root.exists());
}

fn seed_user_data(sandbox: &Sandbox) {
    let local = sandbox.dir.join("Local").join("AsciiWall");
    fs::create_dir_all(local.join("cache")).unwrap();
    fs::write(local.join("cache").join("frames.bin"), b"cache").unwrap();
    fs::write(local.join("startup-guard.json"), b"{}").unwrap();
    let roaming = sandbox.dir.join("Roaming").join("AsciiWall");
    fs::create_dir_all(&roaming).unwrap();
    fs::write(roaming.join("settings.toml"), b"x = 1").unwrap();
}

fn assert_removed_and_data_choice_respected(sandbox: &Sandbox, report: &serde_json::Value) {
    let root = sandbox.root();
    assert!(!root.exists(), "install root removed: {report}");
    let retired = report["result"]["report"]["retired_self"].as_str().unwrap();
    assert!(Path::new(retired).starts_with(sandbox.dir.join("Temp")));
    assert_eq!(report["result"]["report"]["wallpaper_modified"], false);
    let hive = Hive::open(&sandbox.hive());
    assert_eq!(hive.get(RUN_KEY, "AsciiWall"), None);
    assert_eq!(
        hive.get(EXTENSION_KEY, "").as_deref(),
        Some("Other.App"),
        "previous handler restored"
    );
    assert_eq!(hive.get(OPEN_KEY, ""), None);
    assert_eq!(hive.get(UNINSTALL_KEY, "DisplayName"), None);
    let local = sandbox.dir.join("Local").join("AsciiWall");
    assert!(!local.join("cache").exists(), "cache removed on request");
    assert!(
        !local.join("startup-guard.json").exists(),
        "startup state removed"
    );
    assert!(
        sandbox
            .dir
            .join("Roaming")
            .join("AsciiWall")
            .join("settings.toml")
            .is_file(),
        "settings kept unless the user asks"
    );
}

#[test]
fn uninstall_while_the_app_is_running_stops_it_and_removes_only_owned_surfaces() {
    let sandbox = Sandbox::new("active");
    sandbox.stage();
    Hive::open(&sandbox.hive()).set(EXTENSION_KEY, "", "Other.App");
    install(&sandbox, &["--associate", "--autostart"]);
    seed_user_data(&sandbox);
    let mut app = sandbox.start_owned_app();
    let pid = app.id();

    let root = sandbox.root();
    let (ok, report) = sandbox.setup(
        &root.join("asciiwall-setup.exe"),
        &["uninstall", "--remove-cache", "--stop-timeout-ms", "500"],
    );
    assert!(ok, "uninstall failed: {report}");
    let stopped = report["result"]["report"]["stopped"].as_array().unwrap();
    assert!(
        stopped
            .iter()
            .any(|p| p["pid"] == pid && p["outcome"] == "terminated"),
        "{report}"
    );
    assert!(app.wait().is_ok(), "the running app was stopped");
    assert_removed_and_data_choice_respected(&sandbox, &report);
}

#[test]
fn uninstall_after_a_crash_with_a_foreign_startup_entry_leaves_that_entry() {
    let sandbox = Sandbox::new("crashed");
    sandbox.stage();
    Hive::open(&sandbox.hive()).set(EXTENSION_KEY, "", "Other.App");
    install(&sandbox, &["--associate", "--autostart"]);
    seed_user_data(&sandbox);
    // The app crashed (killed), and another program took over the startup entry name since.
    let mut app = sandbox.start_owned_app();
    app.kill().unwrap();
    app.wait().unwrap();
    Hive::open(&sandbox.hive()).set(RUN_KEY, "AsciiWall", "\"C:\\Other\\other.exe\"");

    let root = sandbox.root();
    let (ok, report) = sandbox.setup(
        &root.join("asciiwall-setup.exe"),
        &["uninstall", "--remove-cache", "--stop-timeout-ms", "500"],
    );
    assert!(ok, "uninstall failed: {report}");
    assert!(
        report["result"]["report"]["stopped"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let hive = Hive::open(&sandbox.hive());
    assert_eq!(
        hive.get(RUN_KEY, "AsciiWall").as_deref(),
        Some("\"C:\\Other\\other.exe\"")
    );
    drop(hive);
    assert!(!root.exists());
    assert_eq!(
        Hive::open(&sandbox.hive())
            .get(EXTENSION_KEY, "")
            .as_deref(),
        Some("Other.App")
    );
}
