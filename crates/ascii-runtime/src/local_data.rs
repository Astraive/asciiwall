//! Local data boundaries: where data lives, what is never persisted, and what uninstall removes.
//!
//! Imported originals stay where the user keeps them unless a managed copy is explicitly
//! requested. Library scans are limited to folders the user picked and never cover a home
//! directory or its ancestors. Cursor trajectories and window titles are never persisted.
//! Uninstall always removes app-owned executables and startup entries, offers separate choices for
//! settings, managed library and cache, and never deletes a referenced original.

use std::{
    fmt,
    path::{Component, Path, PathBuf},
};

use crate::storage::StorageRoots;

/// Category of locally stored data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataCategory {
    /// Per-user settings.
    Settings,
    /// Immutable imported packages and explicit managed copies.
    ManagedLibrary,
    /// User-authored variants and projects.
    UserVariants,
    /// Derived, regenerable caches (thumbnails, baked frames, catalog responses).
    DerivedCache,
    /// Redacted local diagnostics.
    RedactedLogs,
    /// Files the user imported by reference; never owned by the application.
    ReferencedOriginal,
}

impl DataCategory {
    /// Whether the application owns (and may delete) this category.
    pub fn app_owned(self) -> bool {
        !matches!(self, Self::ReferencedOriginal)
    }
}

/// Typed local-data boundary failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalDataError {
    /// A scan root is a home directory, an ancestor of one, or a filesystem root.
    ScanRootTooBroad,
    /// A scan root is not absolute.
    ScanRootNotAbsolute,
    /// The record field may not be persisted.
    ForbiddenPersistedField(String),
}

impl fmt::Display for LocalDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ScanRootTooBroad => f.write_str("scan root covers a home directory"),
            Self::ScanRootNotAbsolute => f.write_str("scan root must be absolute"),
            Self::ForbiddenPersistedField(name) => {
                write!(f, "field `{name}` may not be persisted")
            }
        }
    }
}

impl std::error::Error for LocalDataError {}

/// Explicit user request to copy an original into the managed library.
#[derive(Debug)]
pub struct ManagedCopyRequest(());

impl ManagedCopyRequest {
    /// Created only by the import dialog when the user ticks "copy into library".
    pub fn from_user_choice() -> Self {
        Self(())
    }
}

/// How an imported original is placed.
#[derive(Debug, Default)]
pub enum ImportPlacement {
    /// The original stays in place and is referenced (default).
    #[default]
    Reference,
    /// The original is copied into the managed library at the user's explicit request.
    ManagedCopy(ManagedCopyRequest),
}

impl ImportPlacement {
    /// Category of the original after import.
    pub fn original_category(&self) -> DataCategory {
        match self {
            Self::Reference => DataCategory::ReferencedOriginal,
            Self::ManagedCopy(_) => DataCategory::ManagedLibrary,
        }
    }
}

/// Checks that a library scan root is a specific user-picked folder.
///
/// Refuses relative roots, filesystem roots, any home directory, and any ancestor of a home
/// directory, so no recursive home indexing is possible.
pub fn check_scan_root(root: &Path, home_dirs: &[&Path]) -> Result<(), LocalDataError> {
    if !root.is_absolute() {
        return Err(LocalDataError::ScanRootNotAbsolute);
    }
    let root = normalize(root);
    let normal_components = root
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal_components == 0 {
        return Err(LocalDataError::ScanRootTooBroad);
    }
    for home in home_dirs {
        let home = normalize(home);
        if path_starts_with(&home, &root) {
            return Err(LocalDataError::ScanRootTooBroad);
        }
    }
    Ok(())
}

/// Field names that are never persisted (settings, logs, caches or exports).
const FORBIDDEN_PERSISTED_FIELDS: [&str; 8] = [
    "cursor_trajectory",
    "cursor_history",
    "pointer_path",
    "window_title",
    "window_titles",
    "foreground_title",
    "home_index",
    "indexed_home_files",
];

/// Refuses persisted record fields that would store cursor trajectories, window titles or a home
/// directory index. Comparison is ASCII case-insensitive and ignores `-`/`.` versus `_`.
pub fn check_persisted_field(name: &str) -> Result<(), LocalDataError> {
    let normalized: String = name
        .chars()
        .map(|c| match c {
            '-' | '.' => '_',
            other => other.to_ascii_lowercase(),
        })
        .collect();
    let leaf = normalized.rsplit('_').next().unwrap_or("");
    let forbidden = FORBIDDEN_PERSISTED_FIELDS
        .iter()
        .any(|field| normalized == *field || normalized.ends_with(&format!("_{field}")))
        || (leaf == "title" && normalized.contains("window"));
    if forbidden {
        Err(LocalDataError::ForbiddenPersistedField(name.to_owned()))
    } else {
        Ok(())
    }
}

/// Separate uninstall choices; every optional removal defaults to keep.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UninstallChoices {
    /// Remove per-user settings.
    pub remove_settings: bool,
    /// Remove the managed library (imported packages, explicit managed copies, user variants).
    pub remove_managed_library: bool,
    /// Remove derived caches and redacted logs.
    pub remove_cache: bool,
}

/// The prompts an uninstaller must show, one per optional category.
pub const UNINSTALL_PROMPTS: [(&str, DataCategory); 3] = [
    ("Remove AsciiWall settings?", DataCategory::Settings),
    (
        "Remove the managed library (imported packages and managed copies)?",
        DataCategory::ManagedLibrary,
    ),
    ("Remove caches and logs?", DataCategory::DerivedCache),
];

/// One directory the uninstaller will delete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Removal {
    /// Directory to delete recursively.
    pub path: PathBuf,
    /// Category it belongs to.
    pub category: DataCategory,
}

/// A directory kept because it contains a referenced original.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProtectedRoot {
    /// Directory that was not deleted.
    pub path: PathBuf,
    /// Original that it contains.
    pub original: PathBuf,
}

/// Uninstall plan: app-owned removals plus roots kept to protect originals.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UninstallPlan {
    /// Always removes app-owned executables and startup entries (performed by the installer).
    pub remove_executables_and_startup: bool,
    /// Data directories to delete.
    pub removals: Vec<Removal>,
    /// Directories kept because a referenced original lies inside.
    pub protected: Vec<ProtectedRoot>,
}

impl UninstallPlan {
    /// Builds a plan from storage roots, the user's separate choices and the referenced originals
    /// recorded in the library. A data root that contains (or is inside) a referenced original is
    /// never deleted.
    pub fn build(
        roots: &StorageRoots,
        choices: UninstallChoices,
        referenced_originals: &[PathBuf],
    ) -> Self {
        let mut candidates: Vec<(&Path, DataCategory)> = Vec::new();
        if choices.remove_settings {
            candidates.push((&roots.config, DataCategory::Settings));
        }
        if choices.remove_managed_library {
            candidates.push((&roots.library, DataCategory::ManagedLibrary));
            candidates.push((&roots.projects, DataCategory::UserVariants));
            candidates.push((&roots.data, DataCategory::ManagedLibrary));
        }
        if choices.remove_cache {
            candidates.push((&roots.cache, DataCategory::DerivedCache));
            candidates.push((&roots.catalog, DataCategory::DerivedCache));
            candidates.push((&roots.staging, DataCategory::DerivedCache));
            candidates.push((&roots.logs, DataCategory::RedactedLogs));
        }
        let mut plan = Self {
            remove_executables_and_startup: true,
            ..Self::default()
        };
        for (path, category) in candidates {
            let normalized = normalize(path);
            let blocking = referenced_originals.iter().find(|original| {
                let original = normalize(original);
                path_starts_with(&original, &normalized) || path_starts_with(&normalized, &original)
            });
            match blocking {
                Some(original) => plan.protected.push(ProtectedRoot {
                    path: path.to_path_buf(),
                    original: original.clone(),
                }),
                None => {
                    if !plan.removals.iter().any(|r| r.path == path) {
                        plan.removals.push(Removal {
                            path: path.to_path_buf(),
                            category,
                        });
                    }
                }
            }
        }
        plan
    }

    /// Whether the plan deletes `path` or anything containing it.
    pub fn deletes(&self, path: &Path) -> bool {
        let path = normalize(path);
        self.removals
            .iter()
            .any(|removal| path_starts_with(&path, &normalize(&removal.path)))
    }
}

/// Lexical normalization: drops `.`, resolves `..`, and case-folds on Windows.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if cfg!(windows) {
        PathBuf::from(out.to_string_lossy().to_lowercase())
    } else {
        out
    }
}

fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    path.starts_with(prefix)
}
