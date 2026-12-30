//! App-owned private staging directories beneath a trusted library root.
//!
//! Confinement strategy (see `docs/package/import-and-validation.md`):
//!
//! * Windows: every directory the importer creates is opened immediately with
//!   `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS` and a share mode
//!   that omits `FILE_SHARE_DELETE`. The handle is verified to be a plain
//!   directory (not a junction or symlink) and is then held for the life of the
//!   staging directory, so no other process can rename, delete or replace that
//!   component (or any ancestor of it) while files are written beneath it. Files
//!   are created with `create_new` plus `FILE_FLAG_OPEN_REPARSE_POINT`, so a
//!   pre-planted link at the final name is refused rather than followed. This is
//!   handle-pinned rather than handle-relative (`NtCreateFile` with a root
//!   handle); the limitation is reported through [`Confinement`].
//! * Other platforms: components are checked with `symlink_metadata` and files
//!   use exclusive creation, but there is no handle pinning. The result is
//!   reported as [`Confinement::TrustedInputOnly`] and must not be described as
//!   race-safe. macOS and Linux behavior is deferred.
use std::{
    collections::HashMap,
    fmt, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const STAGING_DIR: &str = ".staging";
const OWNER_SUFFIX: &str = ".owner";
const OWNER_MAGIC: &str = "asciiwall-staging-v1";

/// Strength of the confinement actually provided on this platform.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confinement {
    /// Directory handles are pinned (no delete/rename sharing) and links refused.
    PinnedHandles,
    /// No proven race resistance: safe only for trusted input.
    TrustedInputOnly,
}

impl Confinement {
    /// Stable description of the primitive in use, for evidence records.
    pub const fn primitive(self) -> &'static str {
        match self {
            Self::PinnedHandles => {
                "windows: FILE_FLAG_OPEN_REPARSE_POINT + create_new, directory handles held without FILE_SHARE_DELETE"
            }
            Self::TrustedInputOnly => {
                "unsupported: symlink_metadata component checks + exclusive create only; trusted-input-only"
            }
        }
    }
}

/// Confinement level provided by this build's platform.
pub const fn platform_confinement() -> Confinement {
    if cfg!(windows) {
        Confinement::PinnedHandles
    } else {
        Confinement::TrustedInputOnly
    }
}

/// Failure creating, using or removing a staging directory.
#[derive(Debug)]
pub enum StagingError {
    /// The library root is missing, not a directory, or is a link.
    UntrustedRoot(String),
    /// A component was a link/reparse point or was substituted by the filesystem.
    Substitution(String),
    /// The storage is full.
    DiskFull,
    /// Ownership of a staging directory could not be verified.
    NotOwned(String),
    Io(io::Error),
}

impl fmt::Display for StagingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UntrustedRoot(m) => write!(f, "untrusted library root: {m}"),
            Self::Substitution(m) => write!(f, "staging component substituted: {m}"),
            Self::DiskFull => f.write_str("storage full while staging"),
            Self::NotOwned(m) => write!(f, "staging directory not owned by the app: {m}"),
            Self::Io(e) => write!(f, "staging i/o error: {e}"),
        }
    }
}

impl std::error::Error for StagingError {}

impl From<io::Error> for StagingError {
    fn from(error: io::Error) -> Self {
        if is_disk_full(&error) {
            Self::DiskFull
        } else {
            Self::Io(error)
        }
    }
}

pub(crate) fn is_disk_full(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::StorageFull
        || matches!(error.raw_os_error(), Some(28 | 39 | 112))
}

fn is_link(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// A fresh private staging directory. Dropping it removes the (verified) tree.
#[derive(Debug)]
pub struct StagingDir {
    root: PathBuf,
    owner: PathBuf,
    id: String,
    /// Pinned handles for every directory created, keyed by relative path ("" = root).
    pinned: HashMap<String, fs::File>,
    // Held only to keep the parent chain pinned.
    _parents: Vec<fs::File>,
    live: bool,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn open_pinned_dir(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE (no DELETE): the directory cannot be
        // renamed, removed or replaced while this handle lives.
        options.share_mode(1 | 2);
        // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
        options.custom_flags(0x0200_0000 | 0x0020_0000);
    }
    options.open(path)
}

fn verify_plain_dir(handle: &fs::File, what: &str) -> Result<(), StagingError> {
    let meta = handle.metadata()?;
    if is_link(&meta) || !meta.is_dir() {
        return Err(StagingError::Substitution(what.to_owned()));
    }
    Ok(())
}

impl StagingDir {
    /// Creates `<library_root>/.staging/<fresh id>` and its ownership marker.
    pub fn create(library_root: &Path) -> Result<Self, StagingError> {
        let meta = fs::symlink_metadata(library_root)
            .map_err(|e| StagingError::UntrustedRoot(e.to_string()))?;
        if !meta.is_dir() {
            return Err(StagingError::UntrustedRoot("not a directory".into()));
        }
        let library = open_pinned_dir(library_root)?;
        let area = library_root.join(STAGING_DIR);
        match fs::create_dir(&area) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let area_handle = open_pinned_dir(&area)?;
        verify_plain_dir(&area_handle, STAGING_DIR)?;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let id = format!(
            "s{:x}-{:x}-{:x}",
            std::process::id(),
            nanos,
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let owner = area.join(format!("{id}{OWNER_SUFFIX}"));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&owner)?;
        file.write_all(format!("{OWNER_MAGIC}\n{id}\n").as_bytes())?;
        drop(file);

        let root = area.join(&id);
        if let Err(e) = fs::create_dir(&root) {
            let _ = fs::remove_file(&owner);
            return Err(e.into());
        }
        let root_handle = match open_pinned_dir(&root)
            .map_err(StagingError::from)
            .and_then(|h| {
                verify_plain_dir(&h, "staging root")?;
                Ok(h)
            }) {
            Ok(h) => h,
            Err(e) => {
                let _ = fs::remove_dir(&root);
                let _ = fs::remove_file(&owner);
                return Err(e);
            }
        };
        let mut pinned = HashMap::new();
        pinned.insert(String::new(), root_handle);
        Ok(Self {
            root,
            owner,
            id,
            pinned,
            _parents: vec![library, area_handle],
            live: true,
        })
    }

    /// Opaque identifier of this staging directory.
    pub fn id(&self) -> &str {
        &self.id
    }

    pub const fn confinement(&self) -> Confinement {
        platform_confinement()
    }

    /// Creates every missing directory of validated portable path `rel`.
    pub(crate) fn create_dirs(&mut self, rel: &str) -> Result<(), StagingError> {
        let mut prefix = String::new();
        for component in rel.split('/').filter(|c| !c.is_empty()) {
            let parent = prefix.clone();
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            if self.pinned.contains_key(&prefix) {
                continue;
            }
            let path = self.root.join(&prefix);
            debug_assert!(self.pinned.contains_key(&parent));
            // Any pre-existing entry was not created by us: refuse, never reuse.
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(StagingError::Substitution(prefix));
                }
                Err(e) => return Err(e.into()),
            }
            let handle = open_pinned_dir(&path)?;
            verify_plain_dir(&handle, &prefix)?;
            self.pinned.insert(prefix.clone(), handle);
        }
        Ok(())
    }

    /// Exclusively creates the file at validated portable path `rel`.
    pub(crate) fn create_file(&mut self, rel: &str) -> Result<fs::File, StagingError> {
        if let Some((parent, _)) = rel.rsplit_once('/') {
            self.create_dirs(parent)?;
        }
        let path = self.root.join(rel);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
        }
        let file = options.open(&path)?;
        let meta = file.metadata()?;
        if is_link(&meta) || !meta.is_file() {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(StagingError::Substitution(rel.to_owned()));
        }
        Ok(file)
    }

    /// Opens a previously staged file read-only.
    pub(crate) fn open_file(&self, rel: &str) -> Result<fs::File, StagingError> {
        let path = self.root.join(rel);
        let file = fs::File::open(&path)?;
        let meta = file.metadata()?;
        if is_link(&meta) || !meta.is_file() {
            return Err(StagingError::Substitution(rel.to_owned()));
        }
        Ok(file)
    }

    /// Reads a staged file fully (bounded by `limit`).
    pub(crate) fn read_file(&self, rel: &str, limit: u64) -> Result<Vec<u8>, StagingError> {
        let mut out = Vec::new();
        self.open_file(rel)?.take(limit).read_to_end(&mut out)?;
        Ok(out)
    }

    fn verify_owned(&self) -> Result<(), StagingError> {
        verify_owner_marker(&self.owner, &self.id)
    }

    /// Atomically renames the staging tree to `dest` (the commit linearization point).
    ///
    /// Ownership is verified first and every directory handle is released (a pinned
    /// directory cannot be renamed on Windows). The rename never replaces a non-empty
    /// directory, so an existing install at `dest` is never overwritten. On failure the
    /// tree is left in place and is still discarded by [`Self::discard`] or `Drop`.
    pub(crate) fn commit_rename(&mut self, dest: &Path) -> Result<(), StagingError> {
        self.verify_owned()?;
        self.pinned.clear();
        fs::rename(&self.root, dest)?;
        self.live = false;
        // A leftover marker without a tree is harmless and removed by recovery.
        let _ = fs::remove_file(&self.owner);
        Ok(())
    }

    /// Removes this staging tree after verifying ownership.
    pub fn discard(mut self) -> Result<(), StagingError> {
        self.remove()
    }

    fn remove(&mut self) -> Result<(), StagingError> {
        if !self.live {
            return Ok(());
        }
        self.verify_owned()?;
        self.pinned.clear();
        remove_tree(&self.root)?;
        fs::remove_file(&self.owner)?;
        self.live = false;
        Ok(())
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

fn verify_owner_marker(owner: &Path, id: &str) -> Result<(), StagingError> {
    let meta = fs::symlink_metadata(owner).map_err(|e| StagingError::NotOwned(e.to_string()))?;
    if is_link(&meta) || !meta.is_file() || meta.len() > 256 {
        return Err(StagingError::NotOwned("marker is not a plain file".into()));
    }
    let text = fs::read_to_string(owner).map_err(|e| StagingError::NotOwned(e.to_string()))?;
    if text != format!("{OWNER_MAGIC}\n{id}\n") {
        return Err(StagingError::NotOwned("marker content mismatch".into()));
    }
    Ok(())
}

/// Removes a directory tree without following links (std never traverses
/// symlinks or junctions in `remove_dir_all`; a link is removed itself).
fn remove_tree(root: &Path) -> Result<(), StagingError> {
    let meta = fs::symlink_metadata(root)?;
    if is_link(&meta) {
        return Err(StagingError::Substitution(
            "staging root replaced by a link".into(),
        ));
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Removes abandoned staging directories under `library_root` that carry a valid
/// ownership marker. Directories without a verifiable marker are never touched.
/// Returns the number of staging directories removed.
///
/// Call only when no import is running against this library.
pub fn cleanup_abandoned_staging(library_root: &Path) -> Result<usize, StagingError> {
    let area = library_root.join(STAGING_DIR);
    let meta = match fs::symlink_metadata(&area) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    if is_link(&meta) || !meta.is_dir() {
        return Err(StagingError::Substitution(STAGING_DIR.into()));
    }
    let mut removed = 0;
    for entry in fs::read_dir(&area)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name.strip_suffix(OWNER_SUFFIX) else {
            continue;
        };
        if verify_owner_marker(&entry.path(), id).is_err() {
            continue;
        }
        let dir = area.join(id);
        match fs::symlink_metadata(&dir) {
            Ok(m) if !is_link(&m) && m.is_dir() => remove_tree(&dir)?,
            Ok(m) if is_link(&m) => {
                // Remove only the link itself, never its target.
                if fs::remove_dir(&dir).is_err() {
                    fs::remove_file(&dir)?;
                }
            }
            _ => {}
        }
        fs::remove_file(entry.path())?;
        removed += 1;
    }
    Ok(removed)
}
