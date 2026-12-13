//! QA-124: supporting automated coverage for UX and accessibility edge cases EC-116 to EC-120.
//!
//! Only the storage-boundary layer exists today: `ascii_runtime::local_data` decides what a
//! managed-entry delete or an uninstall may remove. There is no gallery, editor draft or uninstaller
//! implementation on `main`, so EC-116, EC-117, EC-118 and EC-120 are recorded as NOT RUN (see
//! `tests/platform/ux_accessibility.md`); EC-119 is a plan-level pass against a real temporary
//! tree. Fixtures are synthetic bytes written to a unique temporary directory. Run:
//! `cargo test -p ascii-runtime --test ux_accessibility -- --nocapture`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use ascii_runtime::local_data::{
    DataCategory, ImportPlacement, UNINSTALL_PROMPTS, UninstallChoices, UninstallPlan,
};
use ascii_runtime::storage::{DirectoryInputs, StorageRoots};
use sha2::{Digest, Sha256};

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ascii-qa124-{}-{sequence}", std::process::id()));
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

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").expect("writing to a String cannot fail");
            out
        })
}

fn roots(base: &Path) -> StorageRoots {
    let roots = StorageRoots::resolve(
        "org.astraive.asciiwall",
        &DirectoryInputs::Windows {
            roaming_app_data: base.join("roaming"),
            local_app_data: base.join("local"),
        },
    )
    .expect("resolve roots");
    roots.create_all().expect("create roots");
    roots
}

/// EC-119 (P0): deleting a managed library entry that references original media removes only the
/// managed entry; the referenced original is byte-identical afterwards. The entry delete is the
/// `remove_managed_library` plan executed on a real tree (no gallery delete action exists yet).
#[test]
fn ec_119_deleting_managed_entry_leaves_referenced_original_untouched() {
    let directory = TempDir::new();
    let base = directory.path();
    let roots = roots(base);

    let original = base.join("pictures").join("holiday.bin");
    let original_bytes = b"synthetic-original-media-bytes".to_vec();
    fs::create_dir_all(original.parent().unwrap()).unwrap();
    fs::write(&original, &original_bytes).unwrap();

    let entry = roots.library.join("entry-1");
    fs::create_dir_all(&entry).unwrap();
    let entry_manifest = entry.join("entry.json");
    let manifest = format!("{{\"references\":\"{}\"}}", original.display());
    fs::write(&entry_manifest, manifest.as_bytes()).unwrap();

    assert_eq!(
        ImportPlacement::Reference.original_category(),
        DataCategory::ReferencedOriginal
    );
    assert!(!DataCategory::ReferencedOriginal.app_owned());

    let choices = UninstallChoices {
        remove_managed_library: true,
        ..UninstallChoices::default()
    };
    let plan = UninstallPlan::build(&roots, choices, std::slice::from_ref(&original));
    assert!(plan.deletes(&entry_manifest));
    assert!(!plan.deletes(&original));
    for removal in &plan.removals {
        assert_ne!(removal.category, DataCategory::ReferencedOriginal);
        if removal.path.exists() {
            fs::remove_dir_all(&removal.path).unwrap();
        }
    }
    assert!(!entry_manifest.exists(), "managed entry is removed");
    assert_eq!(fs::read(&original).unwrap(), original_bytes);

    println!(
        "QA-124 receipt ec=EC-119 fixture_sha256={} result=pass outcome=managed entry removed; referenced original byte-identical (plan-level: no gallery delete action exists)",
        sha256(&[original_bytes.as_slice(), manifest.as_bytes()].concat())
    );
}

/// Supporting check for EC-120 (recorded NOT RUN): the data-retention choice is explicit and
/// defaults to keep, startup/executable removal is always planned, and nothing app-owned is
/// removed without its own choice. This does not exercise a real uninstaller or autostart entry.
#[test]
fn ec_120_support_uninstall_plan_requires_explicit_retention_choices() {
    let directory = TempDir::new();
    let roots = roots(directory.path());
    let defaults = UninstallPlan::build(&roots, UninstallChoices::default(), &[]);
    assert!(defaults.remove_executables_and_startup);
    assert!(defaults.removals.is_empty());
    assert_eq!(UNINSTALL_PROMPTS.len(), 3);
}
