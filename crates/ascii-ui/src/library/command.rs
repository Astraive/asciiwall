//! Commands the Library page emits for the controller (UIX-004).
//!
//! There is no activation command here. Importing, opening in the editor, resolving a conflict
//! or removing content never applies a wallpaper: Apply stays the editor's separate, explicit
//! [`crate::editor::UiCommand::ApplyAssignment`]. No command carries a file path, so nothing on
//! this page can name, move or delete a user's original file.

use super::MediaKind;

/// Exact immutable identity: `(id, version, sha256)`.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ContentPin {
    pub id: String,
    pub version: String,
    /// Lowercase hex SHA-256 of the archive or source bytes, as reported by the service.
    pub sha256: String,
}

impl ContentPin {
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        version: impl Into<String>,
        sha256: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            version: version.into(),
            sha256: sha256.into(),
        }
    }

    /// First 12 hex characters, for prompts that compare two hashes.
    #[must_use]
    pub fn short_hash(&self) -> &str {
        self.sha256.get(..12).unwrap_or(&self.sha256)
    }
}

/// How a dropped image or video is added to the library.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MediaImportMode {
    /// Keep a reference to the user's original file. The original is never moved or deleted.
    #[default]
    Reference,
    /// Copy the bytes into managed storage. The original is left untouched.
    LocalCopy,
}

/// Storage classes the controller manages. Only [`StorageClass::DerivedCache`] is ever removed
/// by cache cleanup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageClass {
    /// Rebuildable previews, thumbnails and conversion caches.
    DerivedCache,
    /// The user's original photographs and videos (referenced, never owned).
    UserOriginal,
    /// Managed copies of imported personal sources.
    ImportedSourceCopy,
    /// Immutable installed package trees, including previous versions.
    ManagedPackage,
    /// Local variants and their backups.
    LocalVariant,
    /// Files the user exported.
    Export,
}

impl StorageClass {
    pub const ALL: [Self; 6] = [
        Self::DerivedCache,
        Self::UserOriginal,
        Self::ImportedSourceCopy,
        Self::ManagedPackage,
        Self::LocalVariant,
        Self::Export,
    ];

    /// Whether cache cleanup may remove this class.
    #[must_use]
    pub const fn removed_by_cache_cleanup(self) -> bool {
        matches!(self, Self::DerivedCache)
    }
}

/// The cache-cleanup command: removes rebuildable derived data and names everything it must
/// preserve.
#[must_use]
pub fn cache_cleanup() -> LibraryCommand {
    let (remove, preserve) = StorageClass::ALL
        .into_iter()
        .partition(|class| class.removed_by_cache_cleanup());
    LibraryCommand::ClearCache { remove, preserve }
}

/// Library-page commands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryCommand {
    /// Read the local library index. Local only; never a catalog refresh.
    LoadLocalIndex,
    /// Store a local favorite flag. Local only.
    SetFavorite { pin: ContentPin, favorite: bool },
    /// Explicit refresh of the separately enabled static catalog.
    RefreshCatalog { ticket: u64 },
    /// Inspect one dropped file through the restricted validation service. The service decides
    /// its type from content, not from its extension.
    InspectFile { ticket: u64, file_token: u64 },
    /// Retire an in-flight inspection; its late receipt is ignored.
    CancelInspection { ticket: u64 },
    /// Add an inspected image or video as a personal source.
    StoreMedia {
        ticket: u64,
        file_token: u64,
        kind: MediaKind,
        mode: MediaImportMode,
    },
    /// Install an inspected archive as immutable package content.
    InstallPackage {
        ticket: u64,
        file_token: u64,
        expected: ContentPin,
    },
    /// Keep a same-ID/version archive with different bytes as an explicit local variant.
    CreateLocalVariant {
        ticket: u64,
        file_token: u64,
        conflicts_with: ContentPin,
        incoming: ContentPin,
    },
    /// Open stored content in the editor as a draft. Never applies it.
    OpenInEditor { pin: ContentPin },
    /// Stop the assignment on one output so its content can be removed.
    StopAssignment { output: String },
    /// Open the replacement chooser for one output's assignment.
    ChooseReplacement { output: String },
    /// Remove one exact library entry. `delete_managed_copy` is only ever set after the separate
    /// "Delete managed copy" confirmation, and never applies to a referenced original.
    RemoveEntry {
        ticket: u64,
        pin: ContentPin,
        delete_managed_copy: bool,
    },
    /// Clear rebuildable caches only.
    ClearCache {
        remove: Vec<StorageClass>,
        preserve: Vec<StorageClass>,
    },
}
