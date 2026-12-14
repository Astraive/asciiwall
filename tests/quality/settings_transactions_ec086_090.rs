//! QA-118: scenario evidence for settings and transaction edge cases EC-086 through EC-090.
//!
//! Every fixture is generated from source constants or written to a unique temporary directory
//! by the test; no personal media or third-party data is used. Each executed scenario prints one
//! `QA-118 receipt` line carrying the SHA-256 of its exact fixture description/bytes and the
//! observed outcome, so a run can be turned into an evidence record with `scripts/evidence.py`.
//! EC-088 runs against the persisted preset store and inheritance resolver (`ascii_config`
//! `PresetStore`, `decode_presets`, `PresetLibrary`).
//! Run: `cargo test -p ascii-runtime --test settings_transactions_ec086_090 -- --nocapture`.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ascii_config::{
    ConfigError, Registry, SettingChange, SettingKey, SettingValue, SettingsController,
    conversion_descriptors,
};
use ascii_runtime::clock::MonoTime;
use ascii_runtime::local_data::{DataCategory, ResetError, UninstallChoices, UninstallPlan};
use ascii_runtime::storage::{
    AtomicWriteStage, DirectoryInputs, ParsedToml, Storage, StorageError, StorageRoots,
};
use ascii_runtime::transition::{
    Event, Generations, MAX_ACTIVE_STATES, Scene, SceneId, Tick, TransitionConfig,
    TransitionController, TransitionError,
};
use sha2::{Digest, Sha256};
use toml::Value as TomlValue;

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ascii-qa118-{}-{sequence}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temporary test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
        out
    })
}

fn sha256(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    hex(&digest.finalize())
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-118 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

const MS: u64 = 1_000_000;

fn t(ms: u64) -> MonoTime {
    MonoTime::from_nanos(ms * MS)
}

fn scene(id: u64, bytes: u64, decoders: u32) -> Scene {
    Scene {
        id: SceneId(id),
        generations: Generations {
            atlas: id,
            device: 1,
            surface: id,
        },
        bytes,
        decoders,
    }
}

/// EC-086 (P0): many Apply requests while a transition is running retain at most two scenes,
/// cancel every obsolete preparing job, never commit a superseded candidate, and return to the
/// single-scene baseline.
#[test]
fn ec_086_many_apply_requests_mid_transition_are_bounded_and_cancel_obsolete_jobs() {
    const APPLIES: u64 = 200;
    let mut config = TransitionConfig::new(10_000, 100);
    config.duration_ms = 1000;
    let mut controller = TransitionController::new(config).expect("valid transition config");
    let first = controller.begin_apply();
    controller
        .cut_in(first, scene(1, 100, 1))
        .expect("first show");
    controller.candidate_presented(first).unwrap();
    controller.take_commit(first).unwrap();
    let baseline = controller.counters();
    assert_eq!(baseline.scenes, 1);

    // Start a real transition, then hammer Apply while it is still running.
    let mut now = 0;
    let running = controller.begin_apply();
    controller
        .candidate_ready(running, scene(2, 100, 1))
        .expect("transition admitted");
    let mut released_scenes = 0usize;
    let mut stale_rejections = 0u64;
    let mut obsolete = Vec::new();
    for i in 0..APPLIES {
        now += 3; // far below the 1000 ms duration: the transition never finishes in the loop
        let _ = controller.tick(t(now));
        let ticket = controller.begin_apply();
        // Every other request is immediately obsoleted by a newer Apply (newest wins).
        if i % 2 == 0 {
            obsolete.push(ticket);
            continue;
        }
        let admission = controller
            .candidate_ready(ticket, scene(10 + i, 100, 1))
            .expect("newest candidate is admitted");
        released_scenes += admission.released.len();
        assert!(controller.active_states() <= MAX_ACTIVE_STATES);
        assert!(controller.counters().scenes <= 2);
    }
    // The pending obsolete jobs were superseded by the next Apply; offering them is Stale.
    for ticket in &obsolete[..obsolete.len() - 1] {
        let rejected = controller
            .candidate_ready(*ticket, scene(9999, 100, 1))
            .expect_err("a superseded ticket is rejected");
        assert_eq!(rejected.error, TransitionError::Stale);
        stale_rejections += 1;
    }
    let cancelled = controller
        .events()
        .iter()
        .filter(|event| matches!(event, Event::Cancelled(_)))
        .count();
    assert!(cancelled > 0, "obsolete preparing jobs must be cancelled");
    assert!(stale_rejections > 0);
    assert!(controller.peak_active_states() <= MAX_ACTIVE_STATES);
    assert!(controller.peak().scenes <= 2);
    assert!(
        released_scenes > 0,
        "replaced scenes are released, not retained"
    );
    // The committed assignment never moved to an unpresented candidate.
    assert_eq!(controller.committed(), Some(SceneId(1)));

    // Let the final transition finish: retained resources return to at most two scenes and then
    // exactly one (the displayed one).
    let _ = controller.tick(t(now + 10_000));
    assert!(matches!(controller.tick(t(now + 20_000)), Tick::Idle));
    assert_eq!(controller.counters().scenes, 1);
    assert_eq!(controller.counters().decoders, 1);

    let fixture = format!(
        "QA-118 EC-086 fixture v1: applies={APPLIES} duration_ms=1000 overlap_budget=10000 output=100 \
         first_scene=1:100:1 running_scene=2:100:1 cadence_ms=3 alternate_obsolete=true"
    );
    receipt(
        "EC-086",
        &sha256(&[fixture.as_bytes()]),
        &format!(
            "peak_active_states={} cancelled={cancelled} stale_rejected={stale_rejections} final_scenes=1",
            controller.peak_active_states()
        ),
    );
}

fn controller_registry() -> Arc<Registry> {
    Arc::new(Registry::new(conversion_descriptors().expect("descriptors")).expect("registry"))
}

fn gamma() -> SettingKey {
    SettingKey::new("conversion.gamma").expect("valid key")
}

fn number(value: f64) -> SettingValue {
    SettingValue::number(value).expect("finite number")
}

/// EC-087 (P1): a CLI-like writer and a UI-like writer holding the same stale revision get a
/// Conflict (or external-modification) error, never a silent lost update.
#[test]
fn ec_087_stale_cli_ui_revision_conflicts_rather_than_losing_the_update() {
    let directory = TempDir::new();
    let path = directory.path().join("settings.toml");
    let ui = SettingsController::open(&path, controller_registry()).unwrap();
    let cli = SettingsController::open(&path, controller_registry()).unwrap();
    assert_eq!(ui.snapshot().unwrap().revision(), 0);
    assert_eq!(cli.snapshot().unwrap().revision(), 0);

    let ui_write = ui
        .apply_batch(0, &[(gamma(), SettingChange::Set(number(1.25)))])
        .expect("first writer wins");
    assert_eq!(ui_write.revision(), 1);
    let disk_after_ui = fs::read(&path).unwrap();

    // Same controller, stale expected revision: typed Conflict carrying the current revision.
    let same = ui.apply_batch(0, &[(gamma(), SettingChange::Set(number(1.5)))]);
    assert!(matches!(
        same,
        Err(ConfigError::Conflict {
            expected: 0,
            current: 1
        })
    ));
    // Second process-like controller that never saw the UI write: rejected, not lost.
    let other = cli.apply_batch(0, &[(gamma(), SettingChange::Set(number(1.5)))]);
    let other_error = other.expect_err("stale writer must not succeed");
    assert!(
        matches!(
            other_error,
            ConfigError::Conflict { .. } | ConfigError::ExternalModification { .. }
        ),
        "unexpected error: {other_error:?}"
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        disk_after_ui,
        "no lost update on disk"
    );
    let reopened = SettingsController::open(&path, controller_registry()).unwrap();
    let snapshot = reopened.snapshot().unwrap();
    assert_eq!(snapshot.revision(), 1);
    assert_eq!(snapshot.overrides().get(&gamma()), Some(&number(1.25)));

    let fixture = "QA-118 EC-087 fixture v1: key=conversion.gamma ui=1.25@rev0 cli=1.5@rev0 registry=conversion";
    receipt(
        "EC-087",
        &sha256(&[fixture.as_bytes(), &disk_after_ui]),
        &format!("same-controller=Conflict(0,1) second-controller={other_error:?}"),
    );
}

/// A preset file entry with one valid portable value.
fn preset_entry(id: &str, parent: Option<&str>, gamma: f64) -> String {
    let parent = parent.map_or_else(String::new, |parent| format!("parent = \"{parent}\"\n"));
    format!(
        "[[preset]]\nid = \"{id}\"\nname = \"{id}\"\nversion = 1\n{parent}[preset.portable]\n\"conversion.gamma\" = {gamma:?}\n\n"
    )
}

fn preset_file(entries: &[String]) -> String {
    format!("schema_version = 1\n\n{}", entries.concat())
}

/// EC-088 (P1): preset inheritance cycles and depth overflow are rejected before settings
/// resolution, through the persisted preset store, bulk loading and incremental edits. The
/// rejected file is never rewritten and the resolved settings stay what they were.
#[test]
fn ec_088_preset_inheritance_cycle_or_depth_overflow_is_rejected_before_resolution() {
    use ascii_config::{
        Constraints, MAX_INHERITANCE_DEPTH, Preset, PresetError, PresetFileError, PresetLibrary,
        PresetStore, SettingLayers, SettingSource, decode_presets, resolve_settings,
    };
    let registry = controller_registry();
    assert_eq!(MAX_INHERITANCE_DEPTH, 4);

    // A chain of exactly four presets resolves; child values override ancestors.
    let chain4 = preset_file(&[
        preset_entry("p1", None, 1.1),
        preset_entry("p2", Some("p1"), 1.2),
        preset_entry("p3", Some("p2"), 1.3),
        preset_entry("p4", Some("p3"), 1.4),
    ]);
    let library = decode_presets(&registry, chain4.as_bytes()).expect("depth 4 accepted");
    assert_eq!(library.chain("p4").unwrap(), ["p1", "p2", "p3", "p4"]);
    let mut layers = SettingLayers::default();
    library.apply_to_layers("p4", &mut layers).unwrap();
    let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let baseline_gamma = resolved
        .get(&gamma())
        .map(|value| value.effective().clone());
    assert_eq!(baseline_gamma, Some(number(1.4)));

    // A fifth level, a two-preset cycle and a self-cycle are rejected by the file loader.
    // Each bad file also carries an unknown setting key: the graph error wins, proving the
    // graph is checked before any value is validated or resolved.
    let bad_value = "[[preset]]\nid = \"zz\"\nname = \"zz\"\nversion = 1\n[preset.portable]\n\"unknown.key\" = 1.0\n";
    let depth5 = preset_file(&[
        preset_entry("p1", None, 1.1),
        preset_entry("p2", Some("p1"), 1.2),
        preset_entry("p3", Some("p2"), 1.3),
        preset_entry("p4", Some("p3"), 1.4),
        preset_entry("p5", Some("p4"), 1.5),
        bad_value.to_owned(),
    ]);
    let cycle2 = preset_file(&[
        preset_entry("a", Some("b"), 1.1),
        preset_entry("b", Some("a"), 1.2),
        bad_value.to_owned(),
    ]);
    let self_cycle = preset_file(&[preset_entry("s", Some("s"), 1.1), bad_value.to_owned()]);
    let mut outcomes = Vec::new();
    for (name, text, expected) in [
        ("depth-5", &depth5, "preset.inheritance_too_deep"),
        ("cycle-a-b", &cycle2, "preset.inheritance_cycle"),
        ("self-cycle", &self_cycle, "preset.inheritance_cycle"),
    ] {
        let error = decode_presets(&registry, text.as_bytes()).expect_err(name);
        assert_eq!(error.code(), expected, "{name}: {error:?}");
        outcomes.push(format!("{name}={}", error.code()));
    }
    // Without the graph defect, the same unknown key is a value error.
    let only_bad_value = preset_file(&[bad_value.to_owned()]);
    assert_eq!(
        decode_presets(&registry, only_bad_value.as_bytes())
            .unwrap_err()
            .code(),
        "preset.invalid_value"
    );

    // The persisted store refuses the file and leaves it byte-for-byte untouched.
    let directory = TempDir::new();
    let store = PresetStore::in_dir(directory.path());
    fs::write(store.path(), cycle2.as_bytes()).unwrap();
    assert!(matches!(
        store.load(&registry),
        Err(PresetFileError::Preset(PresetError::Cycle(_)))
    ));
    assert_eq!(fs::read(store.path()).unwrap(), cycle2.as_bytes());
    // A valid library round-trips through the store.
    store.save(&library).unwrap();
    let reloaded = store.load(&registry).unwrap();
    assert_eq!(
        reloaded.flatten("p4").unwrap(),
        library.flatten("p4").unwrap()
    );

    // Incremental edits: re-parenting the root onto its descendant (cycle) or adding a fifth
    // level (depth) is rejected and the library is unchanged.
    let mut editable = library.clone();
    let mut cyclic = Preset::new("p1", "p1", 2).unwrap().with_parent("p4");
    cyclic.set_portable(gamma(), number(2.0));
    assert!(matches!(
        editable.insert(&registry, cyclic),
        Err(PresetError::Cycle(_))
    ));
    let deep = Preset::new("p5", "p5", 1).unwrap().with_parent("p4");
    assert!(matches!(
        editable.insert(&registry, deep),
        Err(PresetError::TooDeep(_))
    ));
    assert_eq!(editable.len(), 4);
    assert_eq!(editable.chain("p4").unwrap(), library.chain("p4").unwrap());
    assert!(matches!(
        PresetLibrary::check_graph(&[Preset::new("x", "x", 1).unwrap().with_parent("x")]),
        Err(PresetError::Cycle(_))
    ));

    // Resolution never ran on the rejected graphs: the applied layers still resolve to the
    // valid chain's value.
    let after = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    assert_eq!(
        after.get(&gamma()).map(|value| value.effective().clone()),
        baseline_gamma
    );
    assert!(layers.values(SettingSource::Preset).contains_key(&gamma()));

    receipt(
        "EC-088",
        &sha256(&[
            chain4.as_bytes(),
            depth5.as_bytes(),
            cycle2.as_bytes(),
            self_cycle.as_bytes(),
        ]),
        &format!(
            "graph-rejected-before-value-validation-and-resolution:{};store-file-untouched;edit-cycle-and-depth-rejected;depth-4-resolves",
            outcomes.join(",")
        ),
    );
}

fn windows_storage(base: &Path) -> Storage {
    let roots = StorageRoots::resolve(
        "org.astraive.asciiwall",
        &DirectoryInputs::Windows {
            roaming_app_data: base.join("roaming"),
            local_app_data: base.join("local"),
        },
    )
    .expect("resolve roots");
    Storage::new(roots)
}

fn table(_: &TomlValue) -> Result<(), &'static str> {
    Ok(())
}

fn parsed(text: &str) -> ParsedToml {
    ParsedToml::from_toml(text.as_bytes()).expect("parse TOML")
}

fn list(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// EC-089 (P0): interrupted or disk-full config writes and migrations keep the old config and
/// its backup atomically intact.
#[test]
fn ec_089_interrupted_or_disk_full_config_write_and_migration_keep_old_config_and_backup() {
    let stages = [
        AtomicWriteStage::TemporaryCreated,
        AtomicWriteStage::TemporarySynced,
        AtomicWriteStage::BackupTemporarySynced,
        AtomicWriteStage::BackupReplaced,
        AtomicWriteStage::TargetReplaced,
        AtomicWriteStage::ParentDirectorySync,
    ];
    let v1 = "theme = \"one\"\n";
    let v2 = "theme = \"two\"\n";
    let v3 = "theme = \"three\"\n";
    let mut observed = String::new();
    for stage in stages {
        let directory = TempDir::new();
        let storage = windows_storage(directory.path());
        storage.save_config(None, &parsed(v1), table).unwrap();
        let current = storage.load_config(table).unwrap().unwrap();
        storage
            .save_config(Some(current.as_bytes()), &parsed(v2), table)
            .unwrap();
        let config_path = storage.config_path();
        let backup_path = storage.config_backup_path();
        let current = storage.load_config(table).unwrap().unwrap();
        let before_backup = fs::read(&backup_path).unwrap();
        assert_eq!(before_backup, v1.as_bytes());

        let result = storage.save_config_with_hook(
            Some(current.as_bytes()),
            &parsed(v3),
            table,
            |reached| {
                if reached == stage {
                    Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "injected disk full",
                    ))
                } else {
                    Ok(())
                }
            },
        );
        match result {
            Err(error) => assert!(
                matches!(
                    error,
                    StorageError::Io(_) | StorageError::RecoveryRollbackFailed { .. }
                ),
                "{stage:?}: {error:?}"
            ),
            // The parent-directory sync boundary is not reached on hosts that cannot sync
            // directories (Windows); the write must then have completed in full.
            Ok(()) => {
                assert_eq!(stage, AtomicWriteStage::ParentDirectorySync);
                assert_eq!(fs::read(&config_path).unwrap(), v3.as_bytes());
            }
        }
        // Main config is exactly the old or exactly the new document, never torn.
        let main = fs::read(&config_path).unwrap();
        let main_is_old = main == v2.as_bytes();
        assert!(main_is_old || main == v3.as_bytes(), "{stage:?}: torn main");
        // The backup survives and is a complete, parseable earlier version.
        let backup = fs::read(&backup_path).unwrap();
        assert!(
            backup == v1.as_bytes() || backup == v2.as_bytes(),
            "{stage:?}: backup damaged"
        );
        assert!(storage.load_config(table).unwrap().is_some());
        // No owned temporary file is left behind.
        let leftovers: Vec<String> = list(config_path.parent().unwrap())
            .into_iter()
            .filter(|name| {
                name != "settings.toml"
                    && name != "settings.toml.last-good"
                    && name != ".ascii-runtime-storage.lock"
            })
            .collect();
        assert!(leftovers.is_empty(), "{stage:?}: leftovers {leftovers:?}");
        let _ = write!(
            observed,
            "{stage:?}={} ",
            if main_is_old { "old" } else { "new" }
        );
    }

    // Interrupted migration: a legacy v1 config whose backup slot cannot be written (a
    // non-empty directory occupies it) must open as an error and leave the legacy bytes intact.
    let directory = TempDir::new();
    let path = directory.path().join("settings.toml");
    let legacy = b"schema_version = 1\nrevision = 3\nsettings = { \"conversion.gamma\" = 1.25 }\n";
    fs::write(&path, legacy).unwrap();
    let blocker = directory.path().join("settings.toml.bak");
    fs::create_dir_all(&blocker).unwrap();
    fs::write(blocker.join("keep"), b"keep").unwrap();
    let opened = SettingsController::open(&path, controller_registry());
    assert!(
        opened.is_err(),
        "migration must fail when its backup cannot be written"
    );
    assert_eq!(fs::read(&path).unwrap(), legacy, "legacy config survives");
    assert_eq!(fs::read(blocker.join("keep")).unwrap(), b"keep");
    // Once the obstruction is gone the same file migrates and the backup holds the legacy bytes.
    fs::remove_dir_all(&blocker).unwrap();
    let migrated = SettingsController::open(&path, controller_registry()).unwrap();
    let snapshot = migrated.snapshot().unwrap();
    assert_eq!(snapshot.revision(), 4);
    assert_eq!(snapshot.overrides().get(&gamma()), Some(&number(1.25)));
    assert_eq!(
        fs::read(directory.path().join("settings.toml.bak")).unwrap(),
        legacy
    );

    let fixture = format!(
        "QA-118 EC-089 fixture v1: v1={v1:?} v2={v2:?} v3={v3:?} stages={stages:?} legacy_migration="
    );
    receipt(
        "EC-089",
        &sha256(&[fixture.as_bytes(), legacy]),
        &format!(
            "disk-full per stage: {}; migration-blocked-backup keeps legacy bytes",
            observed.trim()
        ),
    );
}

/// EC-090 (P0): factory reset and cache clear never delete a referenced user original, even
/// when the original sits inside a root the user asked to clear. The real reset executor
/// (`UninstallPlan::execute`, also behind `asciiwall reset`) runs against a temporary tree.
#[test]
fn ec_090_factory_reset_and_cache_clear_never_delete_referenced_originals() {
    let directory = TempDir::new();
    let base = directory.path();
    let roots = StorageRoots::resolve(
        "org.astraive.asciiwall",
        &DirectoryInputs::Windows {
            roaming_app_data: base.join("roaming"),
            local_app_data: base.join("local"),
        },
    )
    .expect("resolve roots");
    roots.create_all().expect("create roots");

    let outside = base.join("pictures").join("holiday.bin");
    let in_cache = roots.cache.join("user-kept").join("scan.bin");
    let in_library = roots.library.join("imported-by-reference").join("clip.bin");
    let derived = roots.cache.join("thumbnails").join("derived.bin");
    let derived_catalog = roots.catalog.join("response.json");
    let settings = roots.config.join("settings.toml");
    let originals = [
        (outside.clone(), b"outside-original".to_vec()),
        (in_cache.clone(), b"original-inside-cache-root".to_vec()),
        (in_library.clone(), b"original-inside-library-root".to_vec()),
    ];
    for (path, bytes) in &originals {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    for path in [&derived, &derived_catalog, &settings] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"app-owned").unwrap();
    }
    let referenced: Vec<PathBuf> = originals.iter().map(|(path, _)| path.clone()).collect();

    let reset = UninstallChoices {
        remove_settings: true,
        remove_managed_library: true,
        remove_cache: true,
    };
    let cache_only = UninstallChoices {
        remove_cache: true,
        ..UninstallChoices::default()
    };
    let mut outcomes = Vec::new();
    for (name, choices) in [("cache-clear", cache_only), ("factory-reset", reset)] {
        let plan = UninstallPlan::build(&roots, choices, &referenced);
        for original in &referenced {
            assert!(!plan.deletes(original), "{name}: plan deletes {original:?}");
        }
        assert!(
            plan.removals
                .iter()
                .all(|removal| removal.category != DataCategory::ReferencedOriginal)
        );
        // Execute through the real reset executor.
        let report = plan.execute(&referenced).expect("reset executes");
        for (path, bytes) in &originals {
            assert_eq!(
                &fs::read(path).unwrap(),
                bytes,
                "{name}: original lost {path:?}"
            );
        }
        assert_eq!(report.kept_originals.len(), originals.len(), "{name}");
        assert!(
            plan.protected
                .iter()
                .any(|protected| protected.original == in_cache),
            "{name}: cache root holding a referenced original must be kept"
        );
        // The protected cache root is cleared around the original, not skipped.
        assert!(!derived.exists(), "{name}: derived cache entry survived");
        assert!(
            !derived_catalog.exists(),
            "{name}: catalog response survived"
        );
        assert!(
            report.cleared_protected_roots.contains(&roots.cache),
            "{name}"
        );
        if name == "factory-reset" {
            assert!(!settings.exists(), "factory reset kept settings");
        }
        outcomes.push(format!(
            "{name}:removed_roots={},removed_entries={},cleared_protected={},kept_originals={}",
            report.removed_roots.len(),
            report.removed_entries,
            report.cleared_protected_roots.len(),
            report.kept_originals.len()
        ));
        // Recreate app-owned data for the next round.
        for path in [&derived, &derived_catalog, &settings] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"app-owned").unwrap();
        }
    }

    // A junction inside a cleared root that points at the user's pictures folder is removed
    // as a link; its target is never followed.
    let junction = roots.logs.join("pictures-link");
    let target = outside.parent().unwrap();
    fs::create_dir_all(&roots.logs).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(junction.to_string_lossy().replace('/', "\\"))
        .arg(target.to_string_lossy().replace('/', "\\"))
        .output()
        .is_ok_and(|output| output.status.success());
    if made {
        let plan = UninstallPlan::build(&roots, cache_only, &referenced);
        plan.execute(&referenced).expect("reset with junction");
        assert!(!junction.exists(), "junction survived");
        assert_eq!(
            fs::read(&outside).unwrap(),
            originals[0].1,
            "junction followed"
        );
        outcomes.push("junction-removed-as-link-target-intact".to_owned());
    }

    // A plan built without knowing the originals is refused before anything is deleted.
    for path in [&derived, &derived_catalog, &settings] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"app-owned").unwrap();
    }
    let stale = UninstallPlan::build(&roots, reset, &[]);
    let error = stale.execute(&referenced).expect_err("stale plan executed");
    assert!(matches!(error, ResetError::StalePlan { .. }), "{error:?}");
    assert!(
        settings.exists() && derived.exists(),
        "stale plan deleted data"
    );
    for (path, bytes) in &originals {
        assert_eq!(&fs::read(path).unwrap(), bytes);
    }
    outcomes.push("stale-plan-refused-nothing-deleted".to_owned());

    let fixture = format!(
        "QA-118 EC-090 fixture v1: originals={:?} choices=cache-only,all roots=Windows-synthetic",
        originals
            .iter()
            .map(|(_, bytes)| bytes.len())
            .collect::<Vec<_>>()
    );
    receipt(
        "EC-090",
        &sha256(&[fixture.as_bytes(), originals[1].1.as_slice()]),
        &format!(
            "reset executor (UninstallPlan::execute) on real temp tree; all 3 referenced originals intact; {}",
            outcomes.join(";")
        ),
    );
}
