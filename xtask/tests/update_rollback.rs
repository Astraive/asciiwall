use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use xtask::update::*;

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("asciiwall-rel007-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
    fn path(&self, n: &str) -> PathBuf {
        self.0.join(n)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const OLD: &[u8] = b"old executable v1";
const NEW: &[u8] = b"new executable v2";

fn setup(tag: &str) -> (Dir, PathBuf, PathBuf) {
    let d = Dir::new(tag);
    let exe = d.path("asciiwall.exe");
    let cand = d.path("download.exe");
    fs::write(&exe, OLD).unwrap();
    fs::write(&cand, NEW).unwrap();
    (d, exe, cand)
}

fn assert_clean_old(exe: &Path) {
    assert_eq!(fs::read(exe).unwrap(), OLD);
}

fn crash(exe: &Path, cand: &Path, step: Step) {
    let err = apply_update(
        exe,
        cand,
        &sha(NEW),
        SignatureState::Verified,
        Some(Fault::CrashAt(step)),
    )
    .unwrap_err();
    assert_eq!(err, UpdateError::Interrupted(step));
}

#[test]
fn successful_update_keeps_recoverable_previous() {
    let (_d, exe, cand) = setup("ok");
    let r = apply_update(&exe, &cand, &sha(NEW), SignatureState::Verified, None).unwrap();
    assert_eq!(fs::read(&exe).unwrap(), NEW);
    assert_eq!(fs::read(&r.previous_path).unwrap(), OLD);
    assert_eq!(r.old_sha256, sha(OLD));
    assert!(!Layout::new(&exe).journal.exists());
    assert!(!Layout::new(&exe).staged.exists());
}

#[test]
fn invalid_signature_or_digest_never_touches_install() {
    let (_d, exe, cand) = setup("badsig");
    for s in [SignatureState::Missing, SignatureState::Invalid] {
        assert_eq!(
            apply_update(&exe, &cand, &sha(NEW), s, None),
            Err(UpdateError::SignatureNotVerified(s))
        );
    }
    let err =
        apply_update(&exe, &cand, &sha(b"other"), SignatureState::Verified, None).unwrap_err();
    assert!(matches!(err, UpdateError::DigestMismatch { .. }));
    assert!(matches!(
        apply_update(&exe, &cand, "XYZ", SignatureState::Verified, None),
        Err(UpdateError::InvalidDigest(_))
    ));
    assert_clean_old(&exe);
    let l = Layout::new(&exe);
    assert!(!l.staged.exists() && !l.previous.exists() && !l.journal.exists());
}

#[test]
fn disk_full_leaves_old_install_and_no_partial_stage() {
    let (_d, exe, cand) = setup("full");
    let err = apply_update(
        &exe,
        &cand,
        &sha(NEW),
        SignatureState::Verified,
        Some(Fault::DiskFullWritingStaged),
    )
    .unwrap_err();
    assert_eq!(err, UpdateError::DiskFull);
    assert_clean_old(&exe);
    assert!(!Layout::new(&exe).staged.exists());
    apply_update(&exe, &cand, &sha(NEW), SignatureState::Verified, None).unwrap();
    assert_eq!(fs::read(&exe).unwrap(), NEW);
}

#[test]
fn crash_at_every_step_recovers_to_whole_old_or_new() {
    for (step, expect_new) in [
        (Step::WriteStaged, false),
        (Step::AfterBackup, false),
        (Step::BeforeSwap, false),
        (Step::AfterSwap, true),
    ] {
        let (_d, exe, cand) = setup(&format!("crash-{step:?}"));
        crash(&exe, &cand, step);
        let on_disk = fs::read(&exe).unwrap();
        assert!(
            on_disk == OLD || on_disk == NEW,
            "torn executable at {step:?}"
        );
        recover_interrupted(&exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap() == NEW, expect_new, "step {step:?}");
        let l = Layout::new(&exe);
        assert!(!l.journal.exists() && !l.staged.exists() && !l.previous_tmp.exists());
        assert_eq!(
            recover_interrupted(&exe).unwrap(),
            Recovery::NothingToRecover
        );
    }
}

#[test]
fn update_refused_while_journal_pending() {
    let (_d, exe, cand) = setup("pending");
    crash(&exe, &cand, Step::BeforeSwap);
    assert_eq!(
        apply_update(&exe, &cand, &sha(NEW), SignatureState::Verified, None),
        Err(UpdateError::RecoveryRequired)
    );
}

#[test]
fn damaged_install_is_restored_from_verified_previous() {
    let (_d, exe, cand) = setup("torn");
    crash(&exe, &cand, Step::BeforeSwap);
    fs::write(&exe, b"garbage torn").unwrap();
    assert_eq!(
        recover_interrupted(&exe).unwrap(),
        Recovery::RestoredFromPrevious
    );
    assert_clean_old(&exe);

    let (_d2, exe2, cand2) = setup("torn2");
    crash(&exe2, &cand2, Step::BeforeSwap);
    fs::write(&exe2, b"garbage").unwrap();
    fs::write(Layout::new(&exe2).previous, b"garbage too").unwrap();
    assert!(matches!(
        recover_interrupted(&exe2),
        Err(UpdateError::Unrecoverable(_))
    ));
}

#[test]
fn rollback_restores_verified_previous_and_is_reversible() {
    let (_d, exe, cand) = setup("rb");
    apply_update(&exe, &cand, &sha(NEW), SignatureState::Verified, None).unwrap();
    rollback_binary(&exe, &sha(OLD)).unwrap();
    assert_eq!(fs::read(&exe).unwrap(), OLD);
    assert_eq!(fs::read(Layout::new(&exe).previous).unwrap(), NEW);
    assert_eq!(
        rollback_binary(&exe, &sha(b"zzz")),
        Err(UpdateError::PreviousCorrupt)
    );
    assert_eq!(fs::read(&exe).unwrap(), OLD);
}

#[test]
fn rollback_without_previous_is_an_explicit_error() {
    let (_d, exe, _c) = setup("rbnone");
    assert_eq!(
        rollback_binary(&exe, &sha(OLD)),
        Err(UpdateError::NoPreviousExecutable)
    );
}

#[test]
fn newer_config_and_packages_are_read_only_never_rewritten() {
    assert_eq!(config_access(3, 3), Access::ReadWrite);
    assert_eq!(config_access(3, 1), Access::ReadWrite);
    assert!(matches!(config_access(3, 4), Access::ReadOnly { .. }));
    assert!(matches!(config_access(3, 0), Access::Reject(_)));
    let plan = plan_downgrade(2, 3, 5, 5);
    assert!(plan.restore_binary && !plan.rewrites_data);
    assert!(matches!(plan.config, Access::ReadOnly { .. }));
    assert_eq!(plan.packages, Access::ReadWrite);
}

#[test]
fn executable_update_and_rollback_leave_config_and_library_byte_identical() {
    let (d, exe, cand) = setup("data");
    let cfg = d.path("config.toml");
    let lib = d.path("library");
    fs::create_dir_all(&lib).unwrap();
    fs::write(&cfg, b"format_version = 9\n").unwrap();
    fs::write(lib.join("pkg.aswpkg"), b"immutable package").unwrap();
    let _ = apply_update(&exe, &cand, &sha(NEW), SignatureState::Missing, None);
    let _ = apply_update(
        &exe,
        &cand,
        &sha(NEW),
        SignatureState::Verified,
        Some(Fault::DiskFullWritingStaged),
    );
    apply_update(&exe, &cand, &sha(NEW), SignatureState::Verified, None).unwrap();
    rollback_binary(&exe, &sha(OLD)).unwrap();
    assert_eq!(fs::read(&cfg).unwrap(), b"format_version = 9\n");
    assert_eq!(
        fs::read(lib.join("pkg.aswpkg")).unwrap(),
        b"immutable package"
    );
}

fn entry(n: &str, v: &str) -> StartupEntry {
    StartupEntry {
        name: n.into(),
        value: v.into(),
    }
}

fn record() -> InstallRecord {
    InstallRecord {
        owned_entries: vec![
            entry("AsciiWall", "asciiwall.exe --autostart"),
            entry(".aswpkg", "asciiwall.exe open"),
        ],
        applied_wallpaper: Some("wp-A".into()),
    }
}

#[test]
fn uninstall_removes_only_owned_entries_and_respects_external_changes() {
    let host = HostState {
        entries: vec![
            entry("AsciiWall", "asciiwall.exe --autostart"),
            entry(".aswpkg", "other-app.exe open"),
            entry("Unrelated", "x.exe"),
        ],
        current_wallpaper: Some("wp-B".into()),
        live_owned_processes: vec![10, 11],
        app_crashed: false,
    };
    let plan = plan_uninstall(&record(), &host);
    assert_eq!(plan.remove_entries, vec!["AsciiWall"]);
    assert_eq!(plan.leave_entries, vec![".aswpkg"]);
    assert!(!plan.restore_wallpaper);
    assert_eq!(plan.stop_processes, vec![10, 11]);
    assert_eq!(
        plan.prompts,
        vec![DataClass::Settings, DataClass::Cache, DataClass::Library]
    );
    assert!(!plan.delete_originals);
}

#[test]
fn uninstall_after_crash_handles_missing_entries_and_restores_unchanged_wallpaper() {
    let host = HostState {
        entries: vec![],
        current_wallpaper: Some("wp-A".into()),
        live_owned_processes: vec![],
        app_crashed: true,
    };
    let plan = plan_uninstall(&record(), &host);
    assert!(plan.remove_entries.is_empty() && plan.leave_entries.is_empty());
    assert!(plan.restore_wallpaper);
}

#[test]
fn data_deletion_never_removes_originals_or_outside_paths() {
    let d = Dir::new("del");
    let root = d.path("appdata");
    let library = root.join("library");
    fs::create_dir_all(&library).unwrap();
    fs::write(library.join("managed.bin"), b"x").unwrap();
    let originals_dir = d.path("Videos");
    fs::create_dir_all(&originals_dir).unwrap();
    let original = originals_dir.join("mine.mp4");
    fs::write(&original, b"user media").unwrap();

    let mut refs = BTreeSet::new();
    refs.insert(original.clone());
    assert!(matches!(
        delete_owned_data(&originals_dir, &root, &refs),
        Err(DeleteError::OutsideOwnedRoot(_))
    ));
    let inside = library.join("linked.mp4");
    fs::write(&inside, b"referenced in place").unwrap();
    refs.insert(inside.clone());
    assert!(matches!(
        delete_owned_data(&library, &root, &refs),
        Err(DeleteError::ProtectedOriginal(_))
    ));
    assert!(inside.exists() && original.exists());
    refs.remove(&inside);
    fs::remove_file(&inside).unwrap();
    delete_owned_data(&library, &root, &refs).unwrap();
    assert!(!library.exists());
    assert!(original.exists());
}
