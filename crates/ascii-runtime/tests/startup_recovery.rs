//! PWR-004: crash-loop guard, safe-mode startup, per-user autostart, and wallpaper ownership.
//!
//! Integration scenario from the test plan: simulate repeated startup attach failures and an
//! external wallpaper revision before teardown. Expected: bounded retry and suppression, no unowned
//! write, and no forced restoration.

use std::{collections::BTreeMap, time::Duration};

use ascii_runtime::{
    shutdown::{
        ShutdownMode, StaticWallpaperHost, WallpaperError, WallpaperExitOutcome,
        WallpaperKeepReason, WallpaperOwnership, WallpaperRevision,
    },
    startup::{
        AssignmentId, AttachBackoff, AutostartController, AutostartEntry, AutostartError,
        AutostartStatus, AutostartStore, CrashLoopPolicy, LaunchDecision, LaunchRequest,
        SafeModeReason, StartupGuard, StartupScope,
    },
};

/// In-memory per-user (or machine) startup mechanism.
#[derive(Debug)]
struct MemoryStore {
    scope: StartupScope,
    entries: BTreeMap<String, String>,
    writes: usize,
}

impl MemoryStore {
    fn per_user() -> Self {
        Self {
            scope: StartupScope::CurrentUser,
            entries: BTreeMap::new(),
            writes: 0,
        }
    }
}

impl AutostartStore for MemoryStore {
    fn scope(&self) -> StartupScope {
        self.scope
    }

    fn read(&self, name: &str) -> Result<Option<String>, AutostartError> {
        Ok(self.entries.get(name).cloned())
    }

    fn write(&mut self, name: &str, command: &str) -> Result<(), AutostartError> {
        self.writes += 1;
        self.entries.insert(name.to_owned(), command.to_owned());
        Ok(())
    }

    fn delete(&mut self, name: &str) -> Result<bool, AutostartError> {
        Ok(self.entries.remove(name).is_some())
    }
}

/// The host side of one simulated launch: persist the guard, try to attach with bounded backoff,
/// and report the outcome. Returns the decision and how many attach attempts ran.
fn launch(
    record: Option<&str>,
    request: LaunchRequest,
    current: Option<&AssignmentId>,
    attach_succeeds: bool,
) -> (LaunchDecision, u32, String) {
    let policy = CrashLoopPolicy::DEFAULT;
    let mut guard = StartupGuard::load(record);
    let decision = guard.decide(request, current, policy);
    // Persisted before loading so a crash during restore counts as a failure next time.
    let mut persisted = guard.to_record();
    let mut attempts = 0;
    if let LaunchDecision::Restore(_) = &decision {
        let mut backoff =
            AttachBackoff::new(Duration::from_millis(250), Duration::from_secs(4), 5).unwrap();
        let mut attached = false;
        while backoff.next_delay().is_some() {
            attempts += 1;
            if attach_succeeds {
                attached = true;
                break;
            }
        }
        if attached {
            guard.record_success();
        } else {
            guard.record_failure(policy);
        }
        persisted = guard.to_record();
    }
    (decision, attempts, persisted)
}

fn assignment(text: &str) -> AssignmentId {
    AssignmentId::new(text).unwrap()
}

#[test]
fn repeated_attach_failures_are_bounded_then_suppressed_into_safe_mode() {
    let wallpaper = assignment("scene:broken@3");
    let mut record: Option<String> = None;
    let mut total_attempts = 0;
    for launch_index in 0..3 {
        let (decision, attempts, persisted) = launch(
            record.as_deref(),
            LaunchRequest::Normal,
            Some(&wallpaper),
            false,
        );
        assert_eq!(
            decision,
            LaunchDecision::Restore(wallpaper.clone()),
            "launch {launch_index}"
        );
        assert_eq!(attempts, 5, "attach retries are bounded per launch");
        total_attempts += attempts;
        record = Some(persisted);
    }
    assert_eq!(total_attempts, 15);
    // Every later launch, including autostart at login, opens safe mode without loading.
    for _ in 0..4 {
        let (decision, attempts, persisted) = launch(
            record.as_deref(),
            LaunchRequest::Normal,
            Some(&wallpaper),
            true,
        );
        assert_eq!(
            decision,
            LaunchDecision::SafeMode(SafeModeReason::CrashLoopSuppressed { failures: 3 })
        );
        assert_eq!(attempts, 0, "safe mode loads no last wallpaper");
        record = Some(persisted);
    }
    assert!(StartupGuard::load(record.as_deref()).is_suppressed());
}

#[test]
fn crashes_during_restore_count_as_failures() {
    let wallpaper = assignment("scene:crashy@1");
    let policy = CrashLoopPolicy::DEFAULT;
    let mut record: Option<String> = None;
    for _ in 0..3 {
        let mut guard = StartupGuard::load(record.as_deref());
        let decision = guard.decide(LaunchRequest::Normal, Some(&wallpaper), policy);
        assert!(matches!(decision, LaunchDecision::Restore(_)));
        // Persist, then "crash": neither success nor failure is recorded.
        record = Some(guard.to_record());
    }
    let mut guard = StartupGuard::load(record.as_deref());
    assert_eq!(
        guard.decide(LaunchRequest::Normal, Some(&wallpaper), policy),
        LaunchDecision::SafeMode(SafeModeReason::CrashLoopSuppressed { failures: 3 })
    );
}

#[test]
fn suppression_persists_until_user_repairs_or_changes_assignment() {
    let policy = CrashLoopPolicy::new(2).unwrap();
    let broken = assignment("scene:broken@1");
    let mut guard = StartupGuard::new();
    for _ in 0..2 {
        guard.decide(LaunchRequest::Normal, Some(&broken), policy);
        guard.record_failure(policy);
    }
    assert!(guard.is_suppressed());
    // Repeated launches and reloads never clear it on their own.
    for _ in 0..10 {
        guard = StartupGuard::load(Some(&guard.to_record()));
        assert!(matches!(
            guard.decide(LaunchRequest::Normal, Some(&broken), policy),
            LaunchDecision::SafeMode(SafeModeReason::CrashLoopSuppressed { .. })
        ));
    }
    // Explicit repair restores normal startup.
    guard.user_repaired();
    assert_eq!(
        guard.decide(LaunchRequest::Normal, Some(&broken), policy),
        LaunchDecision::Restore(broken.clone())
    );
    guard.record_failure(policy);
    guard.decide(LaunchRequest::Normal, Some(&broken), policy);
    guard.record_failure(policy);
    assert!(guard.is_suppressed());
    // Choosing another wallpaper (or a repaired version) clears suppression too.
    let fixed = assignment("scene:broken@2");
    assert_eq!(
        guard.decide(LaunchRequest::Normal, Some(&fixed), policy),
        LaunchDecision::Restore(fixed)
    );
}

#[test]
fn safe_mode_requests_unreadable_state_and_missing_assignment_load_nothing() {
    let policy = CrashLoopPolicy::DEFAULT;
    let wallpaper = assignment("scene:particles@1");
    let mut guard = StartupGuard::new();
    assert_eq!(
        guard.decide(LaunchRequest::SafeMode, Some(&wallpaper), policy),
        LaunchDecision::SafeMode(SafeModeReason::Requested)
    );
    assert!(!guard.attempt_in_progress());
    assert_eq!(
        guard.decide(LaunchRequest::Normal, None, policy),
        LaunchDecision::SafeMode(SafeModeReason::NoAssignment)
    );
    let mut unreadable = StartupGuard::load(Some("not a guard record"));
    assert_eq!(
        unreadable.decide(LaunchRequest::Normal, Some(&wallpaper), policy),
        LaunchDecision::SafeMode(SafeModeReason::GuardStateUnreadable)
    );
    unreadable.assignment_changed(Some(wallpaper.clone()));
    assert_eq!(
        unreadable.decide(LaunchRequest::Normal, Some(&wallpaper), policy),
        LaunchDecision::Restore(wallpaper)
    );
}

#[test]
fn autostart_enable_disable_remove_work_with_a_corrupt_scene_and_no_privileged_service() {
    // A corrupt current scene: restoring it fails, and the guard is suppressed.
    let corrupt_scene: &[u8] = b"{ \"scene\": \xff not a scene";
    assert!(serde_json::from_slice::<serde_json::Value>(corrupt_scene).is_err());
    let broken = assignment("scene:corrupt@1");
    let policy = CrashLoopPolicy::new(1).unwrap();
    let mut guard = StartupGuard::new();
    guard.decide(LaunchRequest::Normal, Some(&broken), policy);
    guard.record_failure(policy);
    assert!(guard.is_suppressed());

    // Autostart management never consults the scene, guard, or host.
    let entry = AutostartEntry::new(
        "AsciiWall",
        "\"C:\\AsciiWall\\asciiwall-daemon.exe\" --autostart",
    )
    .unwrap();
    let mut controller = AutostartController::new(MemoryStore::per_user(), entry).unwrap();
    assert_eq!(controller.status().unwrap(), AutostartStatus::Disabled);
    controller.enable().unwrap();
    assert_eq!(controller.status().unwrap(), AutostartStatus::Enabled);
    controller.enable().unwrap();
    assert_eq!(controller.store().entries.len(), 1, "enable is idempotent");
    assert!(controller.disable().unwrap());
    assert!(!controller.disable().unwrap(), "disable is idempotent");
    controller.enable().unwrap();
    assert!(controller.remove().unwrap());
    assert_eq!(controller.status().unwrap(), AutostartStatus::Disabled);
    assert!(
        controller.into_store().entries.is_empty(),
        "no orphan startup entry"
    );

    // A stale entry from a moved install is reported and still removable.
    let mut store = MemoryStore::per_user();
    store
        .entries
        .insert("AsciiWall".into(), "\"D:\\old\\asciiwall.exe\"".into());
    let entry = AutostartEntry::new("AsciiWall", "\"C:\\new\\asciiwall.exe\" --autostart").unwrap();
    let mut controller = AutostartController::new(store, entry).unwrap();
    assert!(matches!(
        controller.status().unwrap(),
        AutostartStatus::Mismatched(_)
    ));
    assert!(controller.remove().unwrap());

    // Machine-wide or service startup is refused before any write.
    let machine = MemoryStore {
        scope: StartupScope::Machine,
        ..MemoryStore::per_user()
    };
    let entry = AutostartEntry::new("AsciiWall", "asciiwall-daemon.exe --autostart").unwrap();
    assert_eq!(
        AutostartController::new(machine, entry).unwrap_err(),
        AutostartError::PrivilegedScope
    );
}

#[test]
fn autostart_entry_naming_asciiwall_desktop_migrates_to_the_daemon_and_nothing_else_does() {
    let legacy = "\"C:\\AsciiWall\\asciiwall-desktop.exe\" --autostart";
    let current = "\"C:\\AsciiWall\\asciiwall-daemon.exe\" --autostart";
    let entry = || AutostartEntry::new("AsciiWall", current).unwrap();

    // This installation's pre-rename entry is rewritten and verified.
    let mut store = MemoryStore::per_user();
    store.entries.insert("AsciiWall".into(), legacy.into());
    let mut controller = AutostartController::new(store, entry()).unwrap();
    assert!(controller.migrate_from(legacy).unwrap());
    assert_eq!(controller.status().unwrap(), AutostartStatus::Enabled);
    assert!(!controller.migrate_from(legacy).unwrap(), "idempotent");

    // Disabled stays disabled: migration never enables startup.
    let mut controller = AutostartController::new(MemoryStore::per_user(), entry()).unwrap();
    assert!(!controller.migrate_from(legacy).unwrap());
    assert_eq!(controller.status().unwrap(), AutostartStatus::Disabled);

    // Another install's or a user's own command is left untouched.
    let foreign = "\"D:\\Other\\asciiwall-desktop.exe\" --autostart";
    let mut store = MemoryStore::per_user();
    store.entries.insert("AsciiWall".into(), foreign.into());
    let mut controller = AutostartController::new(store, entry()).unwrap();
    assert!(!controller.migrate_from(legacy).unwrap());
    assert_eq!(
        controller.status().unwrap(),
        AutostartStatus::Mismatched(foreign.into())
    );
}

/// Records every static-wallpaper read and write.
struct FakeWallpaper {
    current: WallpaperRevision,
    observations: usize,
    writes: Vec<WallpaperRevision>,
    unavailable: bool,
}

impl FakeWallpaper {
    fn showing(value: &str) -> Self {
        Self {
            current: revision(value),
            observations: 0,
            writes: Vec::new(),
            unavailable: false,
        }
    }
}

impl StaticWallpaperHost for FakeWallpaper {
    fn observe(&mut self) -> Result<WallpaperRevision, WallpaperError> {
        self.observations += 1;
        if self.unavailable {
            return Err(WallpaperError::Unavailable);
        }
        Ok(self.current.clone())
    }

    fn write(&mut self, value: &WallpaperRevision) -> Result<(), WallpaperError> {
        self.writes.push(value.clone());
        self.current = value.clone();
        Ok(())
    }
}

fn revision(value: &str) -> WallpaperRevision {
    WallpaperRevision::new(value).unwrap()
}

#[test]
fn untouched_os_wallpaper_is_never_read_or_rewritten() {
    for mode in [
        ShutdownMode::Normal,
        ShutdownMode::Logout,
        ShutdownMode::ControllerLost,
    ] {
        let mut ownership = WallpaperOwnership::new();
        ownership.set_restore_consent(true);
        let mut host = FakeWallpaper::showing("C:\\Users\\me\\beach.jpg");
        assert_eq!(
            ownership.finish_on_exit(mode, &mut host).unwrap(),
            WallpaperExitOutcome::Kept(WallpaperKeepReason::NeverChanged)
        );
        assert_eq!(host.observations, 0);
        assert!(host.writes.is_empty());
    }
}

#[test]
fn external_wallpaper_change_before_teardown_survives_normal_exit() {
    let mut ownership = WallpaperOwnership::new();
    ownership.record_change(
        revision("C:\\Users\\me\\beach.jpg"),
        revision("asciiwall-fallback.png"),
    );
    ownership.set_restore_consent(true);
    let mut host = FakeWallpaper::showing("asciiwall-fallback.png");
    // The user picks a newer wallpaper while AsciiWall is running.
    host.current = revision("C:\\Users\\me\\mountains.jpg");
    assert_eq!(
        ownership
            .finish_on_exit(ShutdownMode::Normal, &mut host)
            .unwrap(),
        WallpaperExitOutcome::Kept(WallpaperKeepReason::ExternalChange)
    );
    assert!(host.writes.is_empty(), "no unowned write");
    assert_eq!(host.current, revision("C:\\Users\\me\\mountains.jpg"));
    assert!(
        !ownership.changed(),
        "ownership is forgotten after an external change"
    );
}

#[test]
fn restoration_needs_prior_change_consent_unchanged_setting_and_normal_exit() {
    let prior = revision("C:\\Users\\me\\beach.jpg");
    let written = revision("asciiwall-fallback.png");

    let mut no_consent = WallpaperOwnership::new();
    no_consent.record_change(prior.clone(), written.clone());
    let mut host = FakeWallpaper::showing("asciiwall-fallback.png");
    assert_eq!(
        no_consent
            .finish_on_exit(ShutdownMode::Normal, &mut host)
            .unwrap(),
        WallpaperExitOutcome::Kept(WallpaperKeepReason::NoRestoreConsent)
    );
    assert!(host.writes.is_empty());

    for mode in [ShutdownMode::Logout, ShutdownMode::ControllerLost] {
        let mut ownership = WallpaperOwnership::new();
        ownership.record_change(prior.clone(), written.clone());
        ownership.set_restore_consent(true);
        let mut host = FakeWallpaper::showing("asciiwall-fallback.png");
        assert_eq!(
            ownership.finish_on_exit(mode, &mut host).unwrap(),
            WallpaperExitOutcome::Kept(WallpaperKeepReason::ImmediateSafetyPath)
        );
        assert_eq!(host.observations, 0, "logout never waits on wallpaper work");
        assert!(host.writes.is_empty());
    }

    let mut unobservable = WallpaperOwnership::new();
    unobservable.record_change(prior.clone(), written.clone());
    unobservable.set_restore_consent(true);
    let mut host = FakeWallpaper::showing("asciiwall-fallback.png");
    host.unavailable = true;
    assert_eq!(
        unobservable
            .finish_on_exit(ShutdownMode::Normal, &mut host)
            .unwrap(),
        WallpaperExitOutcome::Kept(WallpaperKeepReason::ObservationUnavailable)
    );
    assert!(host.writes.is_empty());

    // Repeated changes keep the user's original choice as the restore target.
    let mut owned = WallpaperOwnership::new();
    owned.record_change(prior.clone(), revision("asciiwall-a.png"));
    owned.record_change(revision("asciiwall-a.png"), written.clone());
    owned.set_restore_consent(true);
    let mut host = FakeWallpaper::showing("asciiwall-fallback.png");
    assert_eq!(
        owned
            .finish_on_exit(ShutdownMode::Normal, &mut host)
            .unwrap(),
        WallpaperExitOutcome::Restored(prior.clone())
    );
    assert_eq!(host.writes, [prior]);
    // A second exit pass never writes again.
    assert_eq!(
        owned
            .finish_on_exit(ShutdownMode::Normal, &mut host)
            .unwrap(),
        WallpaperExitOutcome::Kept(WallpaperKeepReason::NeverChanged)
    );
    assert_eq!(host.writes.len(), 1);
}
