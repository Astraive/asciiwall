//! Per-user install, upgrade, uninstall and portable-mode lifecycle (REL-003, REL-007, QA-124 EC-120).
//!
//! Every test runs against a temporary directory, the in-memory registry and a mock process table:
//! nothing here reads or writes the real user registry, desktop or startup entries.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ascii_runtime::install::engine::{RECORD_FILE, STARTUP_GUARD_FILE};
use ascii_runtime::install::payload::{
    Architecture, CLI_EXE, DAEMON_EXE, INVENTORY_FILE, LEGACY_DESKTOP_EXE, PayloadError,
    PayloadTrust, SETUP_EXE, SIGNATURE_FILE, verify_payload, write_inventory,
};
use ascii_runtime::install::portable::{self, StorageMode, StorageReport, measure_usage};
use ascii_runtime::install::registry::RUN_KEY;
use ascii_runtime::install::surfaces::{
    AUTOSTART_NAME, UNINSTALL_KEY, autostart_command, open_command,
};
use ascii_runtime::install::{
    Consent, InstallError, InstallOptions, InstallRecord, MemoryRegistry, OwnedProcess,
    ProcessError, ProcessPort, RegistryPort, RegistryValue, StopOutcome, UninstallRequest,
    ValueOutcome, install, uninstall,
};
use ascii_runtime::local_data::UninstallChoices;
use ascii_runtime::storage::{DirectoryInputs, StorageRoots};

const EXTENSION_KEY: &str = r"Software\Classes\.asciiwall";
const OPEN_KEY: &str = r"Software\Classes\AsciiWall.Package\shell\open\command";

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "asciiwall-install-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fake_pe(machine: u16, filler: &str) -> Vec<u8> {
    let mut bytes = vec![0_u8; 64];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[0x3C..0x40].copy_from_slice(&64_u32.to_le_bytes());
    bytes.extend_from_slice(b"PE\0\0");
    bytes.extend_from_slice(&machine.to_le_bytes());
    bytes.extend_from_slice(filler.as_bytes());
    bytes
}

fn arch() -> Architecture {
    Architecture::current().unwrap_or(Architecture::X86_64)
}

fn make_payload(dir: &Path, version: &str) {
    fs::create_dir_all(dir.join("notices")).unwrap();
    let machine = arch().pe_machine();
    for name in [DAEMON_EXE, CLI_EXE, SETUP_EXE] {
        fs::write(
            dir.join(name),
            fake_pe(machine, &format!("{name} {version}")),
        )
        .unwrap();
    }
    fs::write(
        dir.join("notices").join("NOTICE.txt"),
        b"third-party notices",
    )
    .unwrap();
    fs::write(dir.join("portable.marker"), b"data-root = data\n").unwrap();
    write_inventory(dir, arch(), false, Some(version)).unwrap();
}

#[derive(Default)]
struct MockProcess {
    image: PathBuf,
    alive: bool,
    closes_on_request: bool,
    killable: bool,
    close_requests: u32,
}

#[derive(Default)]
struct MockProcesses(BTreeMap<u32, MockProcess>);

impl MockProcesses {
    fn spawn(&mut self, pid: u32, image: PathBuf, closes_on_request: bool, killable: bool) {
        self.0.insert(
            pid,
            MockProcess {
                image,
                alive: true,
                closes_on_request,
                killable,
                close_requests: 0,
            },
        );
    }

    fn alive(&self, pid: u32) -> bool {
        self.0.get(&pid).is_some_and(|p| p.alive)
    }
}

impl ProcessPort for MockProcesses {
    fn owned_processes(&mut self, root: &Path) -> Result<Vec<OwnedProcess>, ProcessError> {
        Ok(self
            .0
            .iter()
            .filter(|(_, p)| p.alive && p.image.starts_with(root))
            .map(|(pid, p)| OwnedProcess {
                pid: *pid,
                image: p.image.clone(),
            })
            .collect())
    }

    fn request_close(&mut self, pid: u32) -> Result<bool, ProcessError> {
        let process = self
            .0
            .get_mut(&pid)
            .ok_or_else(|| ProcessError("gone".into()))?;
        process.close_requests += 1;
        if process.closes_on_request {
            process.alive = false;
        }
        Ok(process.closes_on_request)
    }

    fn wait_exit(&mut self, pid: u32, _timeout: Duration) -> Result<bool, ProcessError> {
        Ok(!self.alive(pid))
    }

    fn terminate(&mut self, pid: u32) -> Result<(), ProcessError> {
        let process = self
            .0
            .get_mut(&pid)
            .ok_or_else(|| ProcessError("gone".into()))?;
        if process.killable {
            process.alive = false;
        }
        Ok(())
    }
}

fn options() -> InstallOptions {
    InstallOptions {
        stop_timeout: Duration::from_millis(10),
        self_pid: Some(1),
    }
}

fn string(text: &str) -> Option<RegistryValue> {
    Some(RegistryValue::string(text))
}

fn installed_roots(scratch: &Path) -> StorageRoots {
    StorageRoots::resolve(
        "AsciiWall",
        &DirectoryInputs::Windows {
            roaming_app_data: scratch.join("Roaming"),
            local_app_data: scratch.join("Local"),
        },
    )
    .unwrap()
}

#[test]
fn payload_verification_rejects_tampering_architecture_and_unsigned_release() {
    let scratch = Scratch::new("payload");
    let dir = scratch.0.join("payload");
    make_payload(&dir, "1.0.0");
    let verified = verify_payload(&dir, arch(), None).unwrap();
    assert_eq!(verified.trust, PayloadTrust::UnsignedDevelopment);
    assert_eq!(verified.version(), "1.0.0");
    assert!(
        verified
            .installable_files()
            .all(|file| file.path != "portable.marker"),
        "the portable marker is never installed"
    );

    // Tampered bytes after staging.
    fs::write(dir.join(CLI_EXE), fake_pe(arch().pe_machine(), "tampered")).unwrap();
    assert_eq!(
        verify_payload(&dir, arch(), None),
        Err(PayloadError::DigestMismatch(CLI_EXE.into()))
    );

    // Architecture mismatch, re-inventoried so only the machine type is wrong.
    let other = if arch() == Architecture::X86_64 {
        Architecture::Aarch64
    } else {
        Architecture::X86_64
    };
    fs::write(dir.join(CLI_EXE), fake_pe(other.pe_machine(), "foreign")).unwrap();
    write_inventory(&dir, arch(), false, Some("1.0.0")).unwrap();
    assert_eq!(
        verify_payload(&dir, arch(), None),
        Err(PayloadError::ArchitectureMismatch(CLI_EXE.into()))
    );
    assert_eq!(
        verify_payload(&dir, other, None),
        Err(PayloadError::WrongPayloadArchitecture)
    );

    // First-run downloads, unsafe paths and missing helpers are refused.
    make_payload(&dir, "1.0.0");
    let inventory = fs::read_to_string(dir.join(INVENTORY_FILE)).unwrap();
    fs::write(
        dir.join(INVENTORY_FILE),
        inventory.replace(
            "\"downloads_at_first_run\": false",
            "\"downloads_at_first_run\": true",
        ),
    )
    .unwrap();
    assert_eq!(
        verify_payload(&dir, arch(), None),
        Err(PayloadError::FirstRunDownload)
    );
    fs::write(
        dir.join(INVENTORY_FILE),
        inventory.replace(
            "\"path\": \"asciiwall.exe\"",
            "\"path\": \"../asciiwall.exe\"",
        ),
    )
    .unwrap();
    assert!(matches!(
        verify_payload(&dir, arch(), None),
        Err(PayloadError::UnsafePath(_))
    ));
    fs::remove_file(dir.join(SETUP_EXE)).unwrap();
    write_inventory(&dir, arch(), false, Some("1.0.0")).unwrap();
    assert_eq!(
        verify_payload(&dir, arch(), None),
        Err(PayloadError::MissingRequired(SETUP_EXE.into()))
    );
}

#[test]
fn release_key_requires_a_valid_detached_inventory_signature() {
    use ed25519_dalek::{Signer, SigningKey};
    let scratch = Scratch::new("signed");
    let dir = scratch.0.join("payload");
    make_payload(&dir, "1.0.0");
    let signing = SigningKey::from_bytes(&[42_u8; 32]);
    let public = signing.verifying_key().to_bytes();
    assert_eq!(
        verify_payload(&dir, arch(), Some(&public)),
        Err(PayloadError::SignatureMissing)
    );
    let inventory = fs::read(dir.join(INVENTORY_FILE)).unwrap();
    fs::write(
        dir.join(SIGNATURE_FILE),
        signing.sign(&inventory).to_bytes(),
    )
    .unwrap();
    assert_eq!(
        verify_payload(&dir, arch(), Some(&public)).unwrap().trust,
        PayloadTrust::ReleaseSigned
    );
    // A different key, or an inventory edited after signing, fails.
    let other = SigningKey::from_bytes(&[43_u8; 32])
        .verifying_key()
        .to_bytes();
    assert_eq!(
        verify_payload(&dir, arch(), Some(&other)),
        Err(PayloadError::SignatureInvalid)
    );
    let mut edited = inventory.clone();
    edited.push(b' ');
    fs::write(dir.join(INVENTORY_FILE), edited).unwrap();
    assert_eq!(
        verify_payload(&dir, arch(), Some(&public)),
        Err(PayloadError::SignatureInvalid)
    );
}

#[test]
fn install_without_consent_writes_only_the_uninstall_entry() {
    let scratch = Scratch::new("noconsent");
    let payload_dir = scratch.0.join("payload");
    make_payload(&payload_dir, "1.0.0");
    let payload = verify_payload(&payload_dir, arch(), None).unwrap();
    let root = scratch.0.join("Programs").join("AsciiWall");
    let mut registry = MemoryRegistry::new();
    let report = install(
        &payload,
        &root,
        Consent::default(),
        &mut registry,
        &mut MockProcesses::default(),
        &options(),
    )
    .unwrap();
    assert!(!report.upgraded && !report.associations_changed);
    for name in [DAEMON_EXE, CLI_EXE, SETUP_EXE, RECORD_FILE] {
        assert!(root.join(name).is_file(), "{name} missing");
    }
    assert!(root.join("notices").join("NOTICE.txt").is_file());
    assert!(
        !root.join("portable.marker").exists(),
        "installed copy is not portable"
    );
    assert_eq!(
        registry.get(UNINSTALL_KEY, "DisplayName").unwrap(),
        string("AsciiWall")
    );
    assert_eq!(
        registry.get(UNINSTALL_KEY, "UninstallString").unwrap(),
        string(&format!("\"{}\" uninstall", root.join(SETUP_EXE).display()))
    );
    assert_eq!(registry.get(EXTENSION_KEY, "").unwrap(), None);
    assert_eq!(registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(), None);
    assert!(
        !fs::read_dir(&scratch.0)
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains("staging"))
    );
}

#[test]
fn consented_association_and_autostart_record_and_restore_what_they_replaced() {
    let scratch = Scratch::new("consent");
    let payload_dir = scratch.0.join("payload");
    make_payload(&payload_dir, "1.0.0");
    let payload = verify_payload(&payload_dir, arch(), None).unwrap();
    let root = scratch.0.join("Programs").join("AsciiWall");
    let mut registry = MemoryRegistry::new();
    // Another application owned `.asciiwall` before.
    registry
        .set(EXTENSION_KEY, "", &RegistryValue::string("Other.App"))
        .unwrap();
    let report = install(
        &payload,
        &root,
        Consent::from_user_choices(true, true),
        &mut registry,
        &mut MockProcesses::default(),
        &options(),
    )
    .unwrap();
    assert!(report.associations_changed);
    assert_eq!(
        registry.get(EXTENSION_KEY, "").unwrap(),
        string("AsciiWall.Package")
    );
    let desktop = root.join(DAEMON_EXE);
    assert_eq!(
        registry.get(OPEN_KEY, "").unwrap(),
        string(&format!(
            "\"{}\" --inspect-package \"%1\"",
            desktop.display()
        ))
    );
    assert_eq!(
        registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(),
        string(&format!("\"{}\" --autostart", desktop.display()))
    );
    let record = InstallRecord::load(&root).unwrap();
    assert!(record.consent.association() && record.consent.autostart());
    let extension = record
        .registry
        .iter()
        .find(|value| value.key == EXTENSION_KEY && value.name.is_empty())
        .unwrap();
    assert_eq!(extension.previous, string("Other.App"));

    let report = uninstall(
        &UninstallRequest {
            root: root.clone(),
            choices: UninstallChoices::default(),
            storage: None,
            referenced_originals: Vec::new(),
            self_exe: None,
            retire_dir: None,
            self_pid: Some(1),
            stop_timeout: Duration::from_millis(10),
        },
        &mut registry,
        &mut MockProcesses::default(),
    )
    .unwrap();
    assert!(report.root_removed && report.associations_changed && !report.wallpaper_modified);
    assert_eq!(
        registry.get(EXTENSION_KEY, "").unwrap(),
        string("Other.App")
    );
    assert_eq!(registry.get(OPEN_KEY, "").unwrap(), None);
    assert!(!registry.key_exists(r"Software\Classes\AsciiWall.Package"));
    assert!(!registry.key_exists(UNINSTALL_KEY));
    assert_eq!(registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(), None);
}

#[test]
fn install_refuses_a_foreign_folder_and_rolls_back_a_failed_registry_write() {
    let scratch = Scratch::new("rollback");
    let payload_dir = scratch.0.join("payload");
    make_payload(&payload_dir, "1.0.0");
    let payload = verify_payload(&payload_dir, arch(), None).unwrap();

    let foreign = scratch.0.join("Documents");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(foreign.join("thesis.docx"), b"user data").unwrap();
    let mut registry = MemoryRegistry::new();
    assert_eq!(
        install(
            &payload,
            &foreign,
            Consent::default(),
            &mut registry,
            &mut MockProcesses::default(),
            &options()
        ),
        Err(InstallError::RootNotEmpty(foreign.clone()))
    );
    assert_eq!(fs::read(foreign.join("thesis.docx")).unwrap(), b"user data");
    assert_eq!(registry.key_count(), 0);

    let root = scratch.0.join("Programs").join("AsciiWall");
    registry
        .set(EXTENSION_KEY, "", &RegistryValue::string("Other.App"))
        .unwrap();
    // Fail the 12th write: after the uninstall entry and part of the association.
    registry.fail_on_write(12);
    let error = install(
        &payload,
        &root,
        Consent::from_user_choices(true, true),
        &mut registry,
        &mut MockProcesses::default(),
        &options(),
    )
    .unwrap_err();
    assert!(matches!(error, InstallError::Registry(_)), "{error:?}");
    assert!(!root.exists(), "failed fresh install leaves no folder");
    assert_eq!(
        registry.get(EXTENSION_KEY, "").unwrap(),
        string("Other.App")
    );
    assert_eq!(registry.get(UNINSTALL_KEY, "DisplayName").unwrap(), None);
    assert_eq!(registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(), None);
}

#[test]
fn upgrade_stops_the_running_app_keeps_ownership_and_drops_withdrawn_consent() {
    let scratch = Scratch::new("upgrade");
    let root = scratch.0.join("Programs").join("AsciiWall");
    let v1 = scratch.0.join("v1");
    make_payload(&v1, "1.0.0");
    let mut registry = MemoryRegistry::new();
    let mut processes = MockProcesses::default();
    install(
        &verify_payload(&v1, arch(), None).unwrap(),
        &root,
        Consent::from_user_choices(true, true),
        &mut registry,
        &mut processes,
        &options(),
    )
    .unwrap();
    processes.spawn(500, root.join(DAEMON_EXE), true, true);
    processes.spawn(
        501,
        scratch.0.join("elsewhere").join(DAEMON_EXE),
        true,
        true,
    );

    let v2 = scratch.0.join("v2");
    make_payload(&v2, "2.0.0");
    let report = install(
        &verify_payload(&v2, arch(), None).unwrap(),
        &root,
        Consent::from_user_choices(false, true),
        &mut registry,
        &mut processes,
        &options(),
    )
    .unwrap();
    assert!(report.upgraded);
    assert_eq!(report.stopped.len(), 1);
    assert_eq!(report.stopped[0].outcome, StopOutcome::Closed);
    assert!(
        processes.alive(501),
        "a copy outside the install root is not ours"
    );
    assert!(fs::read(root.join(CLI_EXE)).unwrap().ends_with(b"2.0.0"));
    assert_eq!(
        registry.get(UNINSTALL_KEY, "DisplayVersion").unwrap(),
        string("2.0.0")
    );
    assert_eq!(
        registry.get(EXTENSION_KEY, "").unwrap(),
        None,
        "withdrawn association removed"
    );
    assert!(registry.get(RUN_KEY, AUTOSTART_NAME).unwrap().is_some());
    assert!(!InstallRecord::load(&root).unwrap().consent.association());
}

/// Rewrites a fresh install into the layout a pre-APP-001 release left: the daemon still named
/// `asciiwall-desktop.exe`, and every owned registry value (record and live registry) naming it.
fn downgrade_to_legacy_layout(root: &Path, registry: &mut MemoryRegistry) {
    fs::rename(root.join(DAEMON_EXE), root.join(LEGACY_DESKTOP_EXE)).unwrap();
    let text = fs::read_to_string(root.join(RECORD_FILE))
        .unwrap()
        .replace(DAEMON_EXE, LEGACY_DESKTOP_EXE);
    fs::write(root.join(RECORD_FILE), &text).unwrap();
    for value in InstallRecord::load(root).unwrap().registry {
        registry.set(&value.key, &value.name, &value.value).unwrap();
    }
    assert_eq!(
        registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(),
        string(&autostart_command(&root.join(LEGACY_DESKTOP_EXE)).unwrap())
    );
}

#[test]
fn upgrade_from_asciiwall_desktop_migrates_autostart_and_association_to_the_daemon() {
    let scratch = Scratch::new("legacy-upgrade");
    let root = scratch.0.join("Programs").join("AsciiWall");
    let v1 = scratch.0.join("v1");
    make_payload(&v1, "1.0.0");
    let mut registry = MemoryRegistry::new();
    let mut processes = MockProcesses::default();
    install(
        &verify_payload(&v1, arch(), None).unwrap(),
        &root,
        Consent::from_user_choices(true, true),
        &mut registry,
        &mut processes,
        &options(),
    )
    .unwrap();
    downgrade_to_legacy_layout(&root, &mut registry);
    // The old desktop process is still running from the install root.
    processes.spawn(600, root.join(LEGACY_DESKTOP_EXE), true, true);

    let v2 = scratch.0.join("v2");
    make_payload(&v2, "2.0.0");
    let report = install(
        &verify_payload(&v2, arch(), None).unwrap(),
        &root,
        Consent::from_user_choices(true, true),
        &mut registry,
        &mut processes,
        &options(),
    )
    .unwrap();
    assert!(report.upgraded && report.associations_changed);
    assert_eq!(report.stopped.len(), 1, "the legacy process was stopped");
    assert!(!processes.alive(600));
    assert!(root.join(DAEMON_EXE).is_file());
    assert!(!root.join(LEGACY_DESKTOP_EXE).exists());
    let daemon = root.join(DAEMON_EXE);
    assert_eq!(
        registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(),
        string(&autostart_command(&daemon).unwrap()),
        "sign-in entry now starts the daemon"
    );
    assert_eq!(
        registry.get(OPEN_KEY, "").unwrap(),
        string(&open_command(&daemon).unwrap()),
        ".asciiwall now opens through the daemon"
    );
    // Nothing was recorded as foreign: the legacy values were ours, so uninstall removes all.
    let record = InstallRecord::load(&root).unwrap();
    assert!(record.registry.iter().all(|value| value.previous.is_none()));
    let report = uninstall(
        &UninstallRequest {
            root: root.clone(),
            choices: UninstallChoices::default(),
            storage: None,
            referenced_originals: Vec::new(),
            self_exe: None,
            retire_dir: None,
            self_pid: Some(1),
            stop_timeout: Duration::from_millis(10),
        },
        &mut registry,
        &mut processes,
    )
    .unwrap();
    assert!(
        report
            .registry
            .iter()
            .all(|value| value.outcome == ValueOutcome::Removed)
    );
    assert_eq!(registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(), None);
    assert_eq!(registry.get(EXTENSION_KEY, "").unwrap(), None);
}

#[test]
fn uninstall_of_a_damaged_legacy_install_removes_values_naming_asciiwall_desktop() {
    let scratch = Scratch::new("legacy-crashed");
    let root = scratch.0.join("AsciiWall");
    let payload_dir = scratch.0.join("payload");
    make_payload(&payload_dir, "1.0.0");
    let mut registry = MemoryRegistry::new();
    install(
        &verify_payload(&payload_dir, arch(), None).unwrap(),
        &root,
        Consent::from_user_choices(true, true),
        &mut registry,
        &mut MockProcesses::default(),
        &options(),
    )
    .unwrap();
    downgrade_to_legacy_layout(&root, &mut registry);
    fs::write(root.join(RECORD_FILE), b"{\"schema_version\": 1").unwrap();
    let report = uninstall(
        &UninstallRequest {
            root: root.clone(),
            choices: UninstallChoices::default(),
            storage: None,
            referenced_originals: Vec::new(),
            self_exe: None,
            retire_dir: None,
            self_pid: Some(1),
            stop_timeout: Duration::from_millis(10),
        },
        &mut registry,
        &mut MockProcesses::default(),
    )
    .unwrap();
    assert!(report.record_reconstructed);
    assert_eq!(registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(), None);
    assert_eq!(registry.get(OPEN_KEY, "").unwrap(), None);
    assert!(!root.join(LEGACY_DESKTOP_EXE).exists());
}

#[test]
fn uninstall_of_an_active_app_stops_it_and_keeps_foreign_entries_and_originals() {
    let scratch = Scratch::new("active");
    let root = scratch.0.join("Programs").join("AsciiWall");
    let payload_dir = scratch.0.join("payload");
    make_payload(&payload_dir, "1.0.0");
    let mut registry = MemoryRegistry::new();
    install(
        &verify_payload(&payload_dir, arch(), None).unwrap(),
        &root,
        Consent::from_user_choices(true, true),
        &mut registry,
        &mut MockProcesses::default(),
        &options(),
    )
    .unwrap();

    // Another app took over the startup entry name since; a user file sits in the root.
    registry
        .set(
            RUN_KEY,
            AUTOSTART_NAME,
            &RegistryValue::string("\"C:\\Other\\other.exe\""),
        )
        .unwrap();
    fs::write(root.join("my-notes.txt"), b"keep me").unwrap();

    let storage = installed_roots(&scratch.0);
    storage.create_all().unwrap();
    fs::write(storage.config.join("settings.toml"), b"x = 1").unwrap();
    fs::write(storage.cache.join("frame.bin"), b"cache").unwrap();
    fs::write(storage.data.join(STARTUP_GUARD_FILE), b"{}").unwrap();
    let original = storage.library.join("imports").join("holiday.png");
    fs::create_dir_all(original.parent().unwrap()).unwrap();
    fs::write(&original, b"original media").unwrap();

    // The desktop app ignores the close request (hung); its worker closes normally.
    let mut processes = MockProcesses::default();
    processes.spawn(700, root.join(DAEMON_EXE), false, true);
    processes.spawn(701, root.join("ascii-media-video-worker.exe"), true, true);
    let report = uninstall(
        &UninstallRequest {
            root: root.clone(),
            choices: UninstallChoices {
                remove_settings: false,
                remove_managed_library: true,
                remove_cache: true,
            },
            storage: Some(storage.clone()),
            referenced_originals: vec![original.clone()],
            self_exe: None,
            retire_dir: None,
            self_pid: Some(1),
            stop_timeout: Duration::from_millis(10),
        },
        &mut registry,
        &mut processes,
    )
    .unwrap();

    let outcomes: BTreeMap<u32, StopOutcome> =
        report.stopped.iter().map(|p| (p.pid, p.outcome)).collect();
    assert_eq!(outcomes[&700], StopOutcome::Terminated);
    assert_eq!(outcomes[&701], StopOutcome::Closed);
    assert!(!processes.alive(700) && !processes.alive(701));
    // Foreign startup entry left; everything else of ours removed.
    assert_eq!(
        registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(),
        string("\"C:\\Other\\other.exe\"")
    );
    assert!(report.registry.iter().any(|value| value.name == AUTOSTART_NAME
        && value.outcome == ValueOutcome::LeftForeign));
    assert_eq!(registry.get(EXTENSION_KEY, "").unwrap(), None);
    assert!(!registry.key_exists(UNINSTALL_KEY));
    // Data: settings kept (not chosen), cache removed, library protected by the original.
    assert!(storage.config.join("settings.toml").is_file());
    assert!(!storage.cache.exists());
    assert_eq!(fs::read(&original).unwrap(), b"original media");
    assert!(report.data_protected.contains(&storage.library));
    assert!(
        !storage.data.join(STARTUP_GUARD_FILE).exists(),
        "startup state removed"
    );
    // Installed files gone, the user's file kept, so the root stays.
    assert!(!root.join(DAEMON_EXE).exists() && !root.join(RECORD_FILE).exists());
    assert_eq!(report.foreign_files_kept, vec![root.join("my-notes.txt")]);
    assert!(!report.root_removed);
}

#[test]
fn uninstall_aborts_without_changes_when_an_owned_process_survives() {
    let scratch = Scratch::new("stuck");
    let root = scratch.0.join("AsciiWall");
    let payload_dir = scratch.0.join("payload");
    make_payload(&payload_dir, "1.0.0");
    let mut registry = MemoryRegistry::new();
    install(
        &verify_payload(&payload_dir, arch(), None).unwrap(),
        &root,
        Consent::from_user_choices(false, true),
        &mut registry,
        &mut MockProcesses::default(),
        &options(),
    )
    .unwrap();
    let mut processes = MockProcesses::default();
    processes.spawn(900, root.join(DAEMON_EXE), false, false);
    let error = uninstall(
        &UninstallRequest {
            root: root.clone(),
            choices: UninstallChoices {
                remove_settings: true,
                remove_managed_library: true,
                remove_cache: true,
            },
            storage: None,
            referenced_originals: Vec::new(),
            self_exe: None,
            retire_dir: None,
            self_pid: Some(1),
            stop_timeout: Duration::from_millis(10),
        },
        &mut registry,
        &mut processes,
    )
    .unwrap_err();
    assert_eq!(error, InstallError::ProcessStillRunning(900));
    assert!(root.join(DAEMON_EXE).is_file());
    assert!(registry.get(RUN_KEY, AUTOSTART_NAME).unwrap().is_some());
}

#[test]
fn uninstall_after_a_crash_with_a_damaged_record_removes_only_exact_matches() {
    let scratch = Scratch::new("crashed");
    let root = scratch.0.join("AsciiWall");
    let payload_dir = scratch.0.join("payload");
    make_payload(&payload_dir, "1.0.0");
    let mut registry = MemoryRegistry::new();
    install(
        &verify_payload(&payload_dir, arch(), None).unwrap(),
        &root,
        Consent::from_user_choices(true, true),
        &mut registry,
        &mut MockProcesses::default(),
        &options(),
    )
    .unwrap();
    // Crash mid-write: a torn record and a stale temporary; no process remains.
    fs::write(
        root.join(RECORD_FILE),
        b"{\"schema_version\": 1, \"files\": [",
    )
    .unwrap();
    fs::write(root.join(format!("{RECORD_FILE}.tmp")), b"partial").unwrap();
    // An unrelated application's association to the same extension must survive.
    registry
        .set(EXTENSION_KEY, "", &RegistryValue::string("Other.App"))
        .unwrap();
    let report = uninstall(
        &UninstallRequest {
            root: root.clone(),
            choices: UninstallChoices::default(),
            storage: None,
            referenced_originals: Vec::new(),
            self_exe: None,
            retire_dir: None,
            self_pid: Some(1),
            stop_timeout: Duration::from_millis(10),
        },
        &mut registry,
        &mut MockProcesses::default(),
    )
    .unwrap();
    assert!(report.record_reconstructed);
    assert!(report.stopped.is_empty());
    assert_eq!(
        registry.get(EXTENSION_KEY, "").unwrap(),
        string("Other.App")
    );
    assert_eq!(registry.get(OPEN_KEY, "").unwrap(), None);
    assert_eq!(registry.get(RUN_KEY, AUTOSTART_NAME).unwrap(), None);
    assert_eq!(
        registry.get(UNINSTALL_KEY, "UninstallString").unwrap(),
        None
    );
    // Notices were not in the reconstructed list, so they are kept rather than guessed at.
    assert!(!root.join(DAEMON_EXE).exists());
    assert_eq!(
        report.foreign_files_kept,
        vec![root.join("notices").join("NOTICE.txt")]
    );
}

#[test]
fn uninstaller_running_from_the_root_is_retired_so_the_root_can_go() {
    let scratch = Scratch::new("selfexe");
    let root = scratch.0.join("AsciiWall");
    let payload_dir = scratch.0.join("payload");
    make_payload(&payload_dir, "1.0.0");
    let mut registry = MemoryRegistry::new();
    install(
        &verify_payload(&payload_dir, arch(), None).unwrap(),
        &root,
        Consent::default(),
        &mut registry,
        &mut MockProcesses::default(),
        &options(),
    )
    .unwrap();
    let retire = scratch.0.join("temp");
    fs::create_dir_all(&retire).unwrap();
    let report = uninstall(
        &UninstallRequest {
            root: root.clone(),
            choices: UninstallChoices::default(),
            storage: None,
            referenced_originals: Vec::new(),
            self_exe: Some(root.join(SETUP_EXE)),
            retire_dir: Some(retire.clone()),
            self_pid: Some(4242),
            stop_timeout: Duration::from_millis(10),
        },
        &mut registry,
        &mut MockProcesses::default(),
    )
    .unwrap();
    assert!(report.root_removed);
    assert_eq!(
        report.retired_self,
        Some(retire.join("asciiwall-setup-retired-4242.exe"))
    );
}

#[test]
fn portable_mode_uses_an_explicit_writable_root_and_reports_limits() {
    let scratch = Scratch::new("portable");
    let usb = scratch.0.join("usb");
    fs::create_dir_all(&usb).unwrap();
    assert_eq!(
        portable::detect(&usb, None).unwrap(),
        None,
        "no marker: installed copy"
    );
    fs::write(usb.join("portable.marker"), b"# portable\n").unwrap();
    assert_eq!(
        portable::detect(&usb, None),
        Err(portable::PortableError::MissingDataRoot)
    );
    fs::write(usb.join("portable.marker"), b"data-root = data\n").unwrap();
    let root = portable::detect(&usb, None).unwrap().unwrap();
    assert_eq!(root, usb.join("data"));
    let explicit = scratch.0.join("explicit");
    assert_eq!(
        portable::detect(&usb, Some(&explicit)).unwrap(),
        Some(explicit)
    );

    portable::ensure_writable(&root).unwrap();
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0, "probe removed");
    let roots = portable::portable_roots(&root).unwrap();
    for class in [
        &roots.config,
        &roots.data,
        &roots.library,
        &roots.projects,
        &roots.catalog,
        &roots.cache,
        &roots.staging,
        &roots.logs,
        &roots.runtime,
    ] {
        assert!(
            class.starts_with(&root),
            "{} escapes the portable root",
            class.display()
        );
    }
    assert!(portable::portable_roots(Path::new("relative")).is_err());
    roots.create_all().unwrap();
    fs::write(roots.library.join("clip.mp4"), vec![0_u8; 3000]).unwrap();
    fs::write(roots.cache.join("frames.bin"), vec![0_u8; 2000]).unwrap();
    fs::write(roots.logs.join("app.log"), vec![0_u8; 100]).unwrap();
    let usage = measure_usage(&roots);
    assert_eq!(
        (usage.library_bytes, usage.cache_bytes, usage.log_bytes),
        (3000, 2000, 100)
    );
    let report = StorageReport {
        mode: StorageMode::Portable,
        data_root: root.clone(),
        usage,
        limits: Default::default(),
        free_bytes: Some(1024 * 1024),
    };
    assert!(report.limit_exceeds_free_space());
    assert!(report.summary().contains("Portable data"));
}
