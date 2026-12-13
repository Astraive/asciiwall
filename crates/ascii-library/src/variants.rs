//! Local variants, exact version pins and safe deletion (LIBAPP-002).
//!
//! Immutable package versions coexist in the index; this module adds the mutable
//! user layer next to it, in `<library>/.index/overlay.json`:
//!
//! * [`Variant`]: a user override of one exact installed `(id, version, hash)`. It
//!   stores overlay key/values and provenance, never package bytes, and cannot carry
//!   capabilities or permissions. Creating or editing one never touches the base
//!   entry, its tree or its hash.
//! * [`Assignment`]: a named slot pinned to an exact `(id, version, hash)` (and
//!   optionally one variant). Nothing here resolves "latest"; catalog refresh and
//!   import never change a pin.
//!
//! Every mutation takes the index lock, re-reads index and overlay from disk and
//! persists both before the lock is released, so a dependency check and the change it
//! guards are atomic against concurrent import, assign and variant edits (threads or
//! processes). The overlay file is user data: it is never rebuilt or discarded; a
//! corrupt one is refused with [`ErrorCode::OverlayCorrupt`].

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use ascii_package::ImportTrust;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, ErrorCode},
    index::{Entries, Library, LibraryEntry, Ownership, err, io_err, is_digest, not_found},
};

/// Overlay file name inside the index folder.
pub const OVERLAY_FILE: &str = "overlay.json";
/// Current overlay schema version.
pub const OVERLAY_SCHEMA_VERSION: u32 = 1;
/// Overlay file size limit.
pub const MAX_OVERLAY_BYTES: usize = 16 * 1024 * 1024;
/// Maximum local variants.
pub const MAX_VARIANTS: usize = 2_000;
/// Maximum pinned assignment slots.
pub const MAX_ASSIGNMENTS: usize = 2_000;
/// Maximum overlay keys per variant.
pub const MAX_OVERLAY_ENTRIES: usize = 64;
/// Maximum bytes of one overlay value.
pub const MAX_OVERLAY_VALUE_BYTES: usize = 1024;
/// Backups kept per variant (oldest dropped first).
pub const MAX_VARIANT_BACKUPS: usize = 8;
const MAX_NAME_BYTES: usize = 128;
const MAX_ID_BYTES: usize = 64;
const MAX_TREE_DEPTH: usize = 32;

/// Origin facts copied from the base entry when a variant is created.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VariantProvenance {
    pub base_source_kind: String,
    pub base_source_origin: String,
    pub base_trust: ImportTrust,
}

/// One earlier overlay state, kept so an edit can be rolled back.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VariantBackup {
    pub revision: u32,
    pub overlay: BTreeMap<String, String>,
}

/// A user override of one exact installed package version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    pub id: String,
    pub name: String,
    pub base_id: String,
    pub base_version: String,
    pub base_sha256: String,
    pub provenance: VariantProvenance,
    pub overlay: BTreeMap<String, String>,
    pub revision: u32,
    pub backups: Vec<VariantBackup>,
}

/// A slot pinned to an exact installed identity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub slot: String,
    pub id: String,
    pub version: String,
    pub archive_sha256: String,
    pub variant: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Overlay {
    schema_version: u32,
    variants: BTreeMap<String, Variant>,
    assignments: BTreeMap<String, Assignment>,
}

impl Overlay {
    pub(crate) fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| io_err("serialize"))?;
        if bytes.len() > MAX_OVERLAY_BYTES {
            return Err(err(
                ErrorCode::IndexTooLarge,
                "$",
                "overlay would exceed its size limit",
            ));
        }
        Ok(bytes)
    }
}

/// Which files a mutation changed.
#[derive(Clone, Copy)]
pub(crate) struct Changes {
    pub(crate) index: bool,
    pub(crate) overlay: bool,
}

const NONE: Changes = Changes {
    index: false,
    overlay: false,
};
const OVERLAY_ONLY: Changes = Changes {
    index: false,
    overlay: true,
};

fn corrupt(message: &'static str) -> Error {
    err(ErrorCode::OverlayCorrupt, "overlay", message)
}

pub(crate) fn load_overlay(dir: &Path) -> Result<Overlay, Error> {
    let path = dir.join(OVERLAY_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Overlay {
                schema_version: OVERLAY_SCHEMA_VERSION,
                ..Overlay::default()
            });
        }
        Err(_) => return Err(io_err("overlay")),
    };
    if !meta.is_file() || meta.len() > MAX_OVERLAY_BYTES as u64 {
        return Err(corrupt("overlay file is not a bounded regular file"));
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .and_then(|f| f.take(MAX_OVERLAY_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| io_err("overlay"))?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| corrupt("overlay is not valid JSON"))?;
    if value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|v| v > u64::from(OVERLAY_SCHEMA_VERSION))
    {
        return Err(err(
            ErrorCode::IndexVersion,
            "$.schema_version",
            "overlay was written by a newer schema",
        ));
    }
    let overlay: Overlay =
        serde_json::from_value(value).map_err(|_| corrupt("overlay does not match its schema"))?;
    if overlay.schema_version != OVERLAY_SCHEMA_VERSION
        || overlay.variants.len() > MAX_VARIANTS
        || overlay.assignments.len() > MAX_ASSIGNMENTS
    {
        return Err(corrupt("overlay version or size is out of range"));
    }
    for (key, variant) in &overlay.variants {
        if key != &variant.id
            || !valid_name(&variant.id, MAX_ID_BYTES)
            || !is_digest(&variant.base_sha256)
            || check_overlay_map(&variant.overlay).is_err()
        {
            return Err(corrupt("a variant record is malformed"));
        }
    }
    for (key, a) in &overlay.assignments {
        if key != &a.slot || !valid_name(&a.slot, MAX_ID_BYTES) || !is_digest(&a.archive_sha256) {
            return Err(corrupt("an assignment record is malformed"));
        }
        let variant_ok = a.variant.as_ref().is_none_or(|v| {
            overlay.variants.get(v).is_some_and(|var| {
                var.base_id == a.id
                    && var.base_version == a.version
                    && var.base_sha256 == a.archive_sha256
            })
        });
        if !variant_ok {
            return Err(corrupt("an assignment references a missing variant"));
        }
    }
    Ok(overlay)
}

fn valid_name(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn variant_err(message: &'static str) -> Error {
    err(ErrorCode::VariantInvalid, "$.overlay", message)
}

/// Overlay states carry presentation tweaks only: bounded, and never permissions.
fn check_overlay_map(map: &BTreeMap<String, String>) -> Result<(), Error> {
    if map.len() > MAX_OVERLAY_ENTRIES {
        return Err(variant_err("too many overlay keys"));
    }
    for (key, value) in map {
        if !valid_name(key, MAX_ID_BYTES) {
            return Err(variant_err(
                "overlay keys are 1-64 bytes of a-z, 0-9, - _ . :",
            ));
        }
        let lower = key.to_ascii_lowercase();
        if lower.starts_with("permission") || lower.starts_with("capabilit") {
            return Err(variant_err(
                "a variant cannot grant permissions or capabilities",
            ));
        }
        if value.len() > MAX_OVERLAY_VALUE_BYTES {
            return Err(variant_err("overlay value is too long"));
        }
    }
    Ok(())
}

/// Asks the activation owner (WPH-002) which running state uses an exact identity.
/// Arguments: `(id, version, archive_sha256)`; returns human-readable reasons.
/// Kept as a narrow query so the package layer never depends on Apply.
pub type ActivationGuard = Arc<dyn Fn(&str, &str, &str) -> Vec<String> + Send + Sync>;

/// Something that blocks removal of an exact version.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Dependency {
    /// A slot is pinned to this identity (directly or through one of its variants).
    Assignment {
        slot: String,
        variant: Option<String>,
    },
    /// A local variant derives from this identity.
    Variant { variant: String },
    /// The activation owner reports the identity in use.
    External { reason: String },
}

/// Independent removal choices. Defaults keep every variant and delete the managed tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemoveOptions {
    /// Delete the app-owned immutable tree under `packages/`.
    pub delete_managed_tree: bool,
    /// Also delete local variants derived from the entry (and their backups).
    pub remove_variants: bool,
}

impl Default for RemoveOptions {
    fn default() -> Self {
        Self {
            delete_managed_tree: true,
            remove_variants: false,
        }
    }
}

/// What happened to the managed tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TreeDisposition {
    Deleted,
    /// The caller chose to keep it.
    Kept,
    /// Nothing was there to delete.
    Absent,
    /// Another entry still uses the same tree.
    Shared,
    /// Deletion failed after the entry was removed; a rebuild re-indexes the tree.
    DeleteFailed,
}

/// Result of a completed removal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemovalReport {
    pub entry: LibraryEntry,
    pub variants_removed: Vec<String>,
    pub tree: TreeDisposition,
    path_to_delete: Option<PathBuf>,
}

/// Removal either completes or refuses with the exact dependency list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoveOutcome {
    Removed(Box<RemovalReport>),
    /// Nothing changed. Reassign or detach the listed users, then retry.
    Refused {
        dependencies: Vec<Dependency>,
    },
}

/// What the user can do about an absent source. Nothing is fetched automatically.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepairAction {
    /// The user's original moved: point the entry at it again.
    RelocateOriginal,
    /// The managed tree is gone: import the package again from a file the user supplies.
    ReimportPackage,
}

/// An entry whose source is absent, with the repair the UI/CLI should offer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissingSource {
    pub id: String,
    pub version: String,
    pub repair: RepairAction,
}

fn same_identity_variant(v: &Variant, entry: &LibraryEntry) -> bool {
    v.base_id == entry.id
        && v.base_version == entry.version
        && v.base_sha256 == entry.archive_sha256
}

fn dependencies_of(
    overlay: &Overlay,
    entry: &LibraryEntry,
    guard: Option<&ActivationGuard>,
    ignore_variants: bool,
) -> Vec<Dependency> {
    let mut deps = Vec::new();
    for a in overlay.assignments.values() {
        if a.id == entry.id
            && a.version == entry.version
            && a.archive_sha256 == entry.archive_sha256
        {
            deps.push(Dependency::Assignment {
                slot: a.slot.clone(),
                variant: a.variant.clone(),
            });
        }
    }
    if !ignore_variants {
        for v in overlay.variants.values() {
            if same_identity_variant(v, entry) {
                deps.push(Dependency::Variant {
                    variant: v.id.clone(),
                });
            }
        }
    }
    if let Some(guard) = guard {
        for reason in guard(&entry.id, &entry.version, &entry.archive_sha256) {
            deps.push(Dependency::External { reason });
        }
    }
    deps
}

/// Refuses a tree that is, or contains, a link: deleting through one could reach
/// content the app does not own.
fn check_owned_tree(path: &Path, depth: usize) -> Result<(), Error> {
    let bad = || {
        err(
            ErrorCode::UnsafeDeletion,
            "tree",
            "managed tree contains a link or is not a plain directory",
        )
    };
    if depth > MAX_TREE_DEPTH {
        return Err(bad());
    }
    let meta = fs::symlink_metadata(path).map_err(|_| io_err("tree"))?;
    if meta.file_type().is_symlink() || is_reparse(&meta) {
        return Err(bad());
    }
    if meta.is_dir() {
        for child in fs::read_dir(path).map_err(|_| io_err("tree"))? {
            check_owned_tree(&child.map_err(|_| io_err("tree"))?.path(), depth + 1)?;
        }
    } else if depth == 0 {
        return Err(bad());
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse(_meta: &fs::Metadata) -> bool {
    false
}

fn variant_missing() -> Error {
    err(
        ErrorCode::VariantNotFound,
        "$.variant",
        "no such variant or backup",
    )
}

fn push_backup(variant: &mut Variant) {
    variant.backups.push(VariantBackup {
        revision: variant.revision,
        overlay: variant.overlay.clone(),
    });
    while variant.backups.len() > MAX_VARIANT_BACKUPS {
        variant.backups.remove(0);
    }
}

impl Library {
    /// Installs (or clears) the activation-owner query consulted before every removal.
    pub fn set_activation_guard(&mut self, guard: Option<ActivationGuard>) {
        self.guard = guard;
    }

    /// Creates a local variant of one exact installed version. The base entry, its
    /// tree and its hash are not touched; no permission is granted.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::EntryNotFound`] for an unknown base, [`ErrorCode::VariantExists`],
    /// [`ErrorCode::VariantInvalid`] and persistence errors.
    pub fn create_variant(
        &mut self,
        base_id: &str,
        base_version: &str,
        variant_id: &str,
        name: &str,
        overlay: BTreeMap<String, String>,
    ) -> Result<Variant, Error> {
        if !valid_name(variant_id, MAX_ID_BYTES) || name.is_empty() || name.len() > MAX_NAME_BYTES {
            return Err(variant_err("variant id or name is malformed"));
        }
        check_overlay_map(&overlay)?;
        let key = (base_id.to_owned(), base_version.to_owned());
        let (variant_id, name) = (variant_id.to_owned(), name.to_owned());
        self.mutate_overlay(
            |entries, state| {
                let base = entries.get(&key).ok_or_else(not_found)?;
                if state.variants.contains_key(&variant_id) {
                    return Err(err(
                        ErrorCode::VariantExists,
                        "$.variant",
                        "a variant with this ID already exists",
                    ));
                }
                if state.variants.len() >= MAX_VARIANTS {
                    return Err(err(ErrorCode::TooManyEntries, "$", "variant limit reached"));
                }
                let variant = Variant {
                    id: variant_id.clone(),
                    name,
                    base_id: base.id.clone(),
                    base_version: base.version.clone(),
                    base_sha256: base.archive_sha256.clone(),
                    provenance: VariantProvenance {
                        base_source_kind: base.source_kind.clone(),
                        base_source_origin: base.source_origin.clone(),
                        base_trust: base.trust,
                    },
                    overlay,
                    revision: 1,
                    backups: Vec::new(),
                };
                state.variants.insert(variant_id, variant.clone());
                Ok((variant, OVERLAY_ONLY))
            },
            |_| {},
        )
    }

    /// Replaces a variant's overlay state, keeping the previous state as a backup.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::VariantNotFound`], [`ErrorCode::VariantInvalid`], persistence errors.
    pub fn update_variant(
        &mut self,
        variant_id: &str,
        overlay: BTreeMap<String, String>,
    ) -> Result<Variant, Error> {
        check_overlay_map(&overlay)?;
        let variant_id = variant_id.to_owned();
        self.mutate_overlay(
            |_, state| {
                let variant = state
                    .variants
                    .get_mut(&variant_id)
                    .ok_or_else(variant_missing)?;
                if variant.overlay == overlay {
                    return Ok((variant.clone(), NONE));
                }
                push_backup(variant);
                variant.overlay = overlay;
                variant.revision += 1;
                Ok((variant.clone(), OVERLAY_ONLY))
            },
            |_| {},
        )
    }

    /// Restores the overlay state recorded in an earlier revision's backup (the
    /// current state becomes a backup in turn). Package updates never prune backups.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::VariantNotFound`] when the variant or revision is unknown.
    pub fn restore_variant_backup(
        &mut self,
        variant_id: &str,
        revision: u32,
    ) -> Result<Variant, Error> {
        let variant_id = variant_id.to_owned();
        self.mutate_overlay(
            |_, state| {
                let variant = state
                    .variants
                    .get_mut(&variant_id)
                    .ok_or_else(variant_missing)?;
                let restored = variant
                    .backups
                    .iter()
                    .find(|b| b.revision == revision)
                    .map(|b| b.overlay.clone())
                    .ok_or_else(variant_missing)?;
                push_backup(variant);
                variant.overlay = restored;
                variant.revision += 1;
                Ok((variant.clone(), OVERLAY_ONLY))
            },
            |_| {},
        )
    }

    /// Deletes a variant record. Refused while a slot is assigned to it.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InUse`] when assigned, [`ErrorCode::VariantNotFound`].
    pub fn delete_variant(&mut self, variant_id: &str) -> Result<(), Error> {
        let variant_id = variant_id.to_owned();
        self.mutate_overlay(
            |_, state| {
                if !state.variants.contains_key(&variant_id) {
                    return Err(variant_missing());
                }
                if state
                    .assignments
                    .values()
                    .any(|a| a.variant.as_deref() == Some(variant_id.as_str()))
                {
                    return Err(err(
                        ErrorCode::InUse,
                        "$.variant",
                        "variant is assigned; reassign or detach the slot first",
                    ));
                }
                state.variants.remove(&variant_id);
                Ok(((), OVERLAY_ONLY))
            },
            |()| {},
        )
    }

    /// One variant, read fresh from disk.
    ///
    /// # Errors
    ///
    /// Persistence errors.
    pub fn variant(&self, variant_id: &str) -> Result<Option<Variant>, Error> {
        Ok(self.read_overlay()?.variants.get(variant_id).cloned())
    }

    /// All variants ordered by ID, read fresh from disk.
    ///
    /// # Errors
    ///
    /// Persistence errors.
    pub fn variants(&self) -> Result<Vec<Variant>, Error> {
        Ok(self.read_overlay()?.variants.values().cloned().collect())
    }

    /// Pins `slot` to the exact installed `(id, version)` and its recorded hash,
    /// optionally through one variant of that exact version. This is also the
    /// explicit reassign: it replaces whatever the slot pointed at.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::EntryNotFound`] if the entry is gone (so a concurrent removal
    /// cannot leave a dangling pin), [`ErrorCode::VariantNotFound`],
    /// [`ErrorCode::AssignmentInvalid`] for a variant of another version.
    pub fn assign(
        &mut self,
        slot: &str,
        id: &str,
        version: &str,
        variant: Option<&str>,
    ) -> Result<Assignment, Error> {
        if !valid_name(slot, MAX_ID_BYTES) {
            return Err(err(
                ErrorCode::AssignmentInvalid,
                "$.slot",
                "slot is 1-64 bytes of a-z, 0-9, - _ . :",
            ));
        }
        let key = (id.to_owned(), version.to_owned());
        let (slot, variant) = (slot.to_owned(), variant.map(str::to_owned));
        self.mutate_overlay(
            |entries, state| {
                let entry = entries.get(&key).ok_or_else(not_found)?;
                if let Some(name) = &variant {
                    let v = state.variants.get(name).ok_or_else(variant_missing)?;
                    if !same_identity_variant(v, entry) {
                        return Err(err(
                            ErrorCode::AssignmentInvalid,
                            "$.variant",
                            "variant derives from a different exact version",
                        ));
                    }
                }
                if !state.assignments.contains_key(&slot)
                    && state.assignments.len() >= MAX_ASSIGNMENTS
                {
                    return Err(err(
                        ErrorCode::TooManyEntries,
                        "$",
                        "assignment limit reached",
                    ));
                }
                let assignment = Assignment {
                    slot: slot.clone(),
                    id: entry.id.clone(),
                    version: entry.version.clone(),
                    archive_sha256: entry.archive_sha256.clone(),
                    variant,
                };
                if state.assignments.get(&slot) == Some(&assignment) {
                    return Ok((assignment, NONE));
                }
                state.assignments.insert(slot, assignment.clone());
                Ok((assignment, OVERLAY_ONLY))
            },
            |_| {},
        )
    }

    /// Clears a slot's pin; returns the previous assignment.
    ///
    /// # Errors
    ///
    /// Persistence errors.
    pub fn detach(&mut self, slot: &str) -> Result<Option<Assignment>, Error> {
        let slot = slot.to_owned();
        self.mutate_overlay(
            |_, state| {
                let removed = state.assignments.remove(&slot);
                let changes = if removed.is_some() {
                    OVERLAY_ONLY
                } else {
                    NONE
                };
                Ok((removed, changes))
            },
            |_| {},
        )
    }

    /// All pinned slots ordered by name, read fresh from disk.
    ///
    /// # Errors
    ///
    /// Persistence errors.
    pub fn assignments(&self) -> Result<Vec<Assignment>, Error> {
        Ok(self.read_overlay()?.assignments.values().cloned().collect())
    }

    /// What blocks removing the exact version, as of the freshest on-disk state.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::EntryNotFound`] and persistence errors.
    pub fn dependencies(&self, id: &str, version: &str) -> Result<Vec<Dependency>, Error> {
        let overlay = self.read_overlay()?;
        let entry = self.get(id, version).ok_or_else(not_found)?;
        Ok(dependencies_of(&overlay, entry, self.guard.as_ref(), false))
    }

    /// Removes one exact version. The dependency check, the index and variant
    /// changes share one lock; the app-owned tree is deleted only after the entry is
    /// durably gone. The user's referenced original is never touched. With any
    /// dependency the call changes nothing and returns [`RemoveOutcome::Refused`].
    ///
    /// # Errors
    ///
    /// [`ErrorCode::EntryNotFound`], [`ErrorCode::UnsafeDeletion`] when the managed
    /// tree is or contains a link (nothing is removed), persistence errors.
    pub fn remove_entry(
        &mut self,
        id: &str,
        version: &str,
        options: &RemoveOptions,
    ) -> Result<RemoveOutcome, Error> {
        let key = (id.to_owned(), version.to_owned());
        let root = self.root.path().to_path_buf();
        let guard = self.guard.clone();
        let options = *options;
        self.mutate_overlay(
            |entries: &mut Entries, state| {
                let entry = entries.get(&key).ok_or_else(not_found)?.clone();
                let deps = dependencies_of(state, &entry, guard.as_ref(), options.remove_variants);
                if !deps.is_empty() {
                    return Ok((RemoveOutcome::Refused { dependencies: deps }, NONE));
                }
                let shared = entries
                    .iter()
                    .any(|(k, e)| k != &key && e.location == entry.location);
                let tree_path = root.join(&entry.location);
                let present = fs::symlink_metadata(&tree_path).is_ok();
                let (tree, path_to_delete) = if !options.delete_managed_tree {
                    (TreeDisposition::Kept, None)
                } else if shared {
                    (TreeDisposition::Shared, None)
                } else if !present {
                    (TreeDisposition::Absent, None)
                } else {
                    check_owned_tree(&tree_path, 0)?;
                    (TreeDisposition::Deleted, Some(tree_path))
                };
                let mut variants_removed = Vec::new();
                if options.remove_variants {
                    state.variants.retain(|name, v| {
                        let derived = same_identity_variant(v, &entry);
                        if derived {
                            variants_removed.push(name.clone());
                        }
                        !derived
                    });
                }
                entries.remove(&key);
                let changes = Changes {
                    index: true,
                    overlay: !variants_removed.is_empty(),
                };
                Ok((
                    RemoveOutcome::Removed(Box::new(RemovalReport {
                        entry,
                        variants_removed,
                        tree,
                        path_to_delete,
                    })),
                    changes,
                ))
            },
            |outcome| {
                if let RemoveOutcome::Removed(report) = outcome
                    && let Some(path) = report.path_to_delete.take()
                    && fs::remove_dir_all(&path).is_err()
                {
                    report.tree = TreeDisposition::DeleteFailed;
                }
            },
        )
    }

    /// Entries whose source is absent (per the last [`Self::refresh_sources`]) with
    /// the repair to offer. Never downloads anything.
    #[must_use]
    pub fn missing_sources(&self) -> Vec<MissingSource> {
        self.entries
            .values()
            .filter(|e| e.source_missing)
            .map(|e| MissingSource {
                id: e.id.clone(),
                version: e.version.clone(),
                repair: match e.ownership {
                    Ownership::ReferencedOriginal => RepairAction::RelocateOriginal,
                    Ownership::ManagedCopy => RepairAction::ReimportPackage,
                },
            })
            .collect()
    }

    /// Points a referenced-original entry at a new user-chosen path (the repair for
    /// [`RepairAction::RelocateOriginal`]). The file must exist; it is not read or
    /// modified.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::EntryNotFound`], [`ErrorCode::ReceiptInvalid`] for a managed copy,
    /// an over-long path or a path that does not exist.
    pub fn relocate_original(
        &mut self,
        id: &str,
        version: &str,
        new_path: &str,
    ) -> Result<LibraryEntry, Error> {
        let key = (id.to_owned(), version.to_owned());
        let new_path = new_path.to_owned();
        self.mutate_overlay(
            |entries, _| {
                let entry = entries.get_mut(&key).ok_or_else(not_found)?;
                if entry.ownership != Ownership::ReferencedOriginal
                    || new_path.is_empty()
                    || new_path.len() > 1024
                    || !Path::new(&new_path).exists()
                {
                    return Err(err(
                        ErrorCode::ReceiptInvalid,
                        "$.original_path",
                        "needs an existing path on a referenced-original entry",
                    ));
                }
                entry.original_path = Some(new_path);
                entry.source_missing = false;
                Ok((
                    entry.clone(),
                    Changes {
                        index: true,
                        overlay: false,
                    },
                ))
            },
            |_| {},
        )
    }
}
