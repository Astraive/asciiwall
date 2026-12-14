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

/// Why [`UninstallPlan::execute`] stopped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResetError {
    /// A planned removal now contains or lies inside a referenced original (the plan is
    /// stale). Nothing was deleted.
    StalePlan {
        /// The removal root that would have deleted the original.
        root: PathBuf,
        /// The original it covers.
        original: PathBuf,
    },
    /// A filesystem operation failed; earlier deletions are kept, originals were never
    /// touched.
    Io {
        /// The path being removed.
        path: PathBuf,
        /// The failure kind.
        kind: std::io::ErrorKind,
    },
    /// A referenced original present before the reset is missing or changed afterwards.
    OriginalChanged(PathBuf),
}

impl fmt::Display for ResetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StalePlan { .. } => {
                f.write_str("reset plan would delete a referenced original; nothing was deleted")
            }
            Self::Io { kind, .. } => write!(f, "reset could not remove app data: {kind:?}"),
            Self::OriginalChanged(_) => f.write_str("a referenced original changed during reset"),
        }
    }
}

impl std::error::Error for ResetError {}

/// What [`UninstallPlan::execute`] did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResetReport {
    /// Whole app-owned roots that were deleted.
    pub removed_roots: Vec<PathBuf>,
    /// Files, links and folders removed (inside removed and protected roots).
    pub removed_entries: u64,
    /// Protected roots that were cleared around the originals they hold.
    pub cleared_protected_roots: Vec<PathBuf>,
    /// Referenced originals verified present and unchanged after the reset.
    pub kept_originals: Vec<PathBuf>,
}

impl UninstallPlan {
    /// Executes the plan: deletes every planned app-owned root and clears each protected
    /// root except the referenced originals inside it (and the folders leading to them).
    ///
    /// Safety rules:
    /// * Every removal is re-checked against `referenced_originals` before anything is
    ///   deleted; a stale plan fails with [`ResetError::StalePlan`] and deletes nothing.
    /// * Links (symlinks, junctions) are removed as links and never followed, so nothing
    ///   outside the planned roots can be reached.
    /// * Each original's size and modification time are captured before and verified after.
    ///
    /// # Errors
    ///
    /// [`ResetError::StalePlan`], [`ResetError::Io`], [`ResetError::OriginalChanged`].
    pub fn execute(&self, referenced_originals: &[PathBuf]) -> Result<ResetReport, ResetError> {
        let originals: Vec<(PathBuf, PathBuf)> = referenced_originals
            .iter()
            .map(|original| (original.clone(), normalize(original)))
            .collect();
        for removal in &self.removals {
            let root = normalize(&removal.path);
            if let Some((original, _)) = originals.iter().find(|(_, normalized)| {
                path_starts_with(normalized, &root) || path_starts_with(&root, normalized)
            }) {
                return Err(ResetError::StalePlan {
                    root: removal.path.clone(),
                    original: original.clone(),
                });
            }
        }
        let before: Vec<(PathBuf, Option<Fingerprint>)> = originals
            .iter()
            .map(|(original, _)| (original.clone(), fingerprint(original)))
            .collect();

        let mut report = ResetReport::default();
        for removal in &self.removals {
            match std::fs::symlink_metadata(&removal.path) {
                Ok(_) => {
                    report.removed_entries += remove_no_follow(&removal.path)?;
                    report.removed_roots.push(removal.path.clone());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_failure(&removal.path, &error)),
            }
        }
        for protected in &self.protected {
            let keep: Vec<PathBuf> = originals
                .iter()
                .map(|(_, normalized)| normalized.clone())
                .collect();
            match std::fs::symlink_metadata(&protected.path) {
                Ok(meta) if meta.is_dir() && !is_link(&meta) => {
                    report.removed_entries += clear_around(&protected.path, &keep)?;
                    report.cleared_protected_roots.push(protected.path.clone());
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_failure(&protected.path, &error)),
            }
        }
        for (original, fingerprint_before) in before {
            if fingerprint_before.is_some() {
                if fingerprint(&original) != fingerprint_before {
                    return Err(ResetError::OriginalChanged(original));
                }
                report.kept_originals.push(original);
            }
        }
        Ok(report)
    }
}

/// Size and modification time of an original, captured before and verified after a reset.
type Fingerprint = (u64, Option<std::time::SystemTime>);

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()))
}

fn io_failure(path: &Path, error: &std::io::Error) -> ResetError {
    ResetError::Io {
        path: path.to_path_buf(),
        kind: error.kind(),
    }
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT: junctions and other reparse points.
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

/// Removes a link itself (never its target).
fn remove_link(path: &Path) -> Result<(), ResetError> {
    std::fs::remove_dir(path)
        .or_else(|_| std::fs::remove_file(path))
        .map_err(|error| io_failure(path, &error))
}

/// Recursively removes `path` without following links. Returns the entries removed.
fn remove_no_follow(path: &Path) -> Result<u64, ResetError> {
    let meta = std::fs::symlink_metadata(path).map_err(|error| io_failure(path, &error))?;
    if is_link(&meta) {
        remove_link(path)?;
        return Ok(1);
    }
    if !meta.is_dir() {
        std::fs::remove_file(path).map_err(|error| io_failure(path, &error))?;
        return Ok(1);
    }
    let mut removed = 0;
    for entry in std::fs::read_dir(path).map_err(|error| io_failure(path, &error))? {
        let entry = entry.map_err(|error| io_failure(path, &error))?;
        removed += remove_no_follow(&entry.path())?;
    }
    std::fs::remove_dir(path).map_err(|error| io_failure(path, &error))?;
    Ok(removed + 1)
}

/// Removes everything inside `dir` except the normalized `keep` paths and the folders that
/// lead to them. Never removes `dir` itself and never follows links.
fn clear_around(dir: &Path, keep: &[PathBuf]) -> Result<u64, ResetError> {
    let mut removed = 0;
    for entry in std::fs::read_dir(dir).map_err(|error| io_failure(dir, &error))? {
        let entry = entry.map_err(|error| io_failure(dir, &error))?;
        let path = entry.path();
        let normalized = normalize(&path);
        if keep.contains(&normalized) {
            continue;
        }
        let leads_to_original = keep
            .iter()
            .any(|original| path_starts_with(original, &normalized));
        let meta = std::fs::symlink_metadata(&path).map_err(|error| io_failure(&path, &error))?;
        if leads_to_original && meta.is_dir() && !is_link(&meta) {
            removed += clear_around(&path, keep)?;
        } else if !leads_to_original {
            removed += remove_no_follow(&path)?;
        }
        // A link that leads to an original is kept as is (never followed, never removed).
    }
    Ok(removed)
}
