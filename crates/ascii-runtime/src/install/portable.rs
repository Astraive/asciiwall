//! Portable mode and storage-limit reporting (REL-003).
//!
//! A portable copy is selected by `portable.marker` next to the executable. The marker names the
//! writable data root explicitly (`data-root = data`, relative to the executable's folder, or an
//! absolute path), or the user passes `--data-root`. Portable mode keeps every storage class under
//! that root and makes no registry, association, autostart or profile change merely because the
//! executable was started, for example from a USB drive.
//!
//! [`StorageReport`] measures what the media library, cache and logs use (bounded walk, links not
//! followed), compares the configured budgets with the free space of the data volume, and renders
//! the line the desktop app shows.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::payload::PORTABLE_MARKER;
use crate::storage::{StorageError, StorageRoots};

/// Upper bound on the marker file.
pub const MAX_MARKER_BYTES: u64 = 4096;
/// Default cache budget (`storage.cache-budget-mib` default).
pub const DEFAULT_CACHE_BUDGET_BYTES: u64 = 2048 * 1024 * 1024;
/// Default log budget (`storage.log-budget-mib` default).
pub const DEFAULT_LOG_BUDGET_BYTES: u64 = 20 * 1024 * 1024;
/// Upper bound on directory entries visited by one measurement.
pub const MAX_MEASURED_ENTRIES: usize = 200_000;
/// Upper bound on directory depth visited by one measurement.
pub const MAX_MEASURED_DEPTH: usize = 32;

/// Where the app keeps its data.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageMode {
    /// Per-user profile folders (installed copy).
    Installed,
    /// One explicit writable root (portable copy).
    Portable,
}

/// Typed portable-mode failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PortableError {
    /// The marker is oversized, not UTF-8 or malformed.
    MalformedMarker(String),
    /// The marker selects portable mode but names no data root.
    MissingDataRoot,
    /// The data root cannot be created or written.
    NotWritable(String),
    /// Storage roots could not be resolved.
    Storage(String),
}

impl fmt::Display for PortableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedMarker(detail) => write!(formatter, "portable.marker: {detail}"),
            Self::MissingDataRoot => formatter.write_str(
                "portable mode needs an explicit data root: add `data-root = <folder>` to \
                 portable.marker or pass --data-root",
            ),
            Self::NotWritable(detail) => {
                write!(formatter, "portable data root is not writable: {detail}")
            }
            Self::Storage(detail) => write!(formatter, "portable storage: {detail}"),
        }
    }
}

impl std::error::Error for PortableError {}

impl From<StorageError> for PortableError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error.to_string())
    }
}

/// Parses `portable.marker` text: `key = value` lines, `#` comments. Returns the `data-root` value.
///
/// # Errors
///
/// Returns [`PortableError::MalformedMarker`] for unknown keys, duplicates or malformed lines.
pub fn parse_marker(text: &str) -> Result<Option<String>, PortableError> {
    let mut data_root = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(PortableError::MalformedMarker(format!(
                "line {line:?} has no '='"
            )));
        };
        match key.trim() {
            "data-root" => {
                let value = value.trim().trim_matches('"');
                if value.is_empty() || value.chars().any(char::is_control) {
                    return Err(PortableError::MalformedMarker("data-root is empty".into()));
                }
                if data_root.replace(value.to_owned()).is_some() {
                    return Err(PortableError::MalformedMarker("data-root repeated".into()));
                }
            }
            other => {
                return Err(PortableError::MalformedMarker(format!(
                    "unknown key {other:?}"
                )));
            }
        }
    }
    Ok(data_root)
}

/// Detects portable mode for an executable in `exe_dir`. `explicit_root` (from `--data-root`)
/// overrides the marker's value. Returns `None` for an installed copy without `--data-root`.
///
/// # Errors
///
/// Returns [`PortableError`] for a malformed marker or a marker without any data root.
pub fn detect(
    exe_dir: &Path,
    explicit_root: Option<&Path>,
) -> Result<Option<PathBuf>, PortableError> {
    let marker = exe_dir.join(PORTABLE_MARKER);
    let marker_root = match fs::symlink_metadata(&marker) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_MARKER_BYTES => {
            let text = fs::read_to_string(&marker)
                .map_err(|e| PortableError::MalformedMarker(e.to_string()))?;
            Some(parse_marker(&text)?)
        }
        Ok(_) => {
            return Err(PortableError::MalformedMarker(
                "not a small regular file".into(),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(PortableError::MalformedMarker(error.to_string())),
    };
    let chosen = match (explicit_root, marker_root) {
        (Some(root), _) => Some(root.to_path_buf()),
        (None, Some(Some(value))) => Some(PathBuf::from(value)),
        (None, Some(None)) => return Err(PortableError::MissingDataRoot),
        (None, None) => None,
    };
    Ok(chosen.map(|root| {
        if root.is_absolute() {
            root
        } else {
            exe_dir.join(root)
        }
    }))
}

/// Creates `root` and proves it is writable with a probe file that is removed again.
///
/// # Errors
///
/// Returns [`PortableError::NotWritable`].
pub fn ensure_writable(root: &Path) -> Result<(), PortableError> {
    let fail =
        |error: io::Error| PortableError::NotWritable(format!("{}: {error}", root.display()));
    fs::create_dir_all(root).map_err(fail)?;
    let probe = root.join(format!(".write-probe-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
        .map_err(fail)?;
    file.write_all(b"probe").map_err(fail)?;
    drop(file);
    fs::remove_file(&probe).map_err(fail)
}

/// Storage roots for a portable data root, with every class beneath it.
///
/// # Errors
///
/// Returns [`PortableError::Storage`] for a relative root.
pub fn portable_roots(root: &Path) -> Result<StorageRoots, PortableError> {
    Ok(StorageRoots::portable(root)?)
}

/// Bytes used per storage class.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct StorageUsage {
    /// Managed media library.
    pub library_bytes: u64,
    /// Derived cache, catalog responses and staging.
    pub cache_bytes: u64,
    /// Logs.
    pub log_bytes: u64,
    /// Whether the walk hit its entry or depth bound (totals are lower bounds).
    pub truncated: bool,
}

/// Configured budgets.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct StorageLimits {
    /// Cache budget.
    pub cache_budget_bytes: u64,
    /// Log budget.
    pub log_budget_bytes: u64,
}

impl Default for StorageLimits {
    fn default() -> Self {
        Self {
            cache_budget_bytes: DEFAULT_CACHE_BUDGET_BYTES,
            log_budget_bytes: DEFAULT_LOG_BUDGET_BYTES,
        }
    }
}

fn walk(path: &Path, depth: usize, visited: &mut usize, truncated: &mut bool) -> u64 {
    if depth > MAX_MEASURED_DEPTH {
        *truncated = true;
        return 0;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0_u64;
    for entry in entries.flatten() {
        *visited += 1;
        if *visited > MAX_MEASURED_ENTRIES {
            *truncated = true;
            return total;
        }
        // `file_type` does not follow links, so a junction or symlink is never descended.
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                total = total.saturating_add(walk(&entry.path(), depth + 1, visited, truncated));
            }
            Ok(kind) if kind.is_file() => {
                total = total.saturating_add(entry.metadata().map_or(0, |meta| meta.len()));
            }
            _ => {}
        }
    }
    total
}

/// Measures the library, cache and log classes of `roots` with a bounded walk.
#[must_use]
pub fn measure_usage(roots: &StorageRoots) -> StorageUsage {
    let mut visited = 0;
    let mut truncated = false;
    let mut size = |path: &Path| walk(path, 0, &mut visited, &mut truncated);
    let library_bytes = size(&roots.library);
    let cache_bytes = size(&roots.cache)
        .saturating_add(size(&roots.catalog))
        .saturating_add(size(&roots.staging));
    let log_bytes = size(&roots.logs);
    StorageUsage {
        library_bytes,
        cache_bytes,
        log_bytes,
        truncated,
    }
}

/// What the app shows about its storage.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct StorageReport {
    /// Installed or portable.
    pub mode: StorageMode,
    /// Data root shown to the user.
    pub data_root: PathBuf,
    /// Measured usage.
    pub usage: StorageUsage,
    /// Configured budgets.
    pub limits: StorageLimits,
    /// Free bytes on the data volume, when the platform reports it.
    pub free_bytes: Option<u64>,
}

fn mib(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}

impl StorageReport {
    /// Bytes the cache and logs may still grow by under their budgets.
    #[must_use]
    pub fn remaining_allowance(&self) -> u64 {
        self.limits
            .cache_budget_bytes
            .saturating_sub(self.usage.cache_bytes)
            .saturating_add(
                self.limits
                    .log_budget_bytes
                    .saturating_sub(self.usage.log_bytes),
            )
    }

    /// Whether the media/cache limit exceeds the free space left on the data volume.
    #[must_use]
    pub fn limit_exceeds_free_space(&self) -> bool {
        self.free_bytes
            .is_some_and(|free| self.remaining_allowance() > free)
    }

    /// The text shown in the app (two lines, plus a warning line when the limit cannot fit).
    #[must_use]
    pub fn summary(&self) -> String {
        let mode = match self.mode {
            StorageMode::Installed => "Data",
            StorageMode::Portable => "Portable data",
        };
        let free = self.free_bytes.map_or_else(
            || "free space unknown".to_owned(),
            |free| format!("{} free", mib(free)),
        );
        let approx = if self.usage.truncated {
            "at least "
        } else {
            ""
        };
        let mut text = format!(
            "{mode}: {}\r\nMedia {approx}{}, cache {approx}{} of {} limit, logs {} of {}; {free}",
            self.data_root.display(),
            mib(self.usage.library_bytes),
            mib(self.usage.cache_bytes),
            mib(self.limits.cache_budget_bytes),
            mib(self.usage.log_bytes),
            mib(self.limits.log_budget_bytes),
        );
        if self.limit_exceeds_free_space() {
            text.push_str("\r\nWarning: the media/cache limit is larger than the free disk space.");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_parsing_requires_known_keys() {
        assert_eq!(
            parse_marker("# c\n\ndata-root = data\n")
                .unwrap()
                .as_deref(),
            Some("data")
        );
        assert_eq!(parse_marker("# only a comment\n").unwrap(), None);
        assert!(parse_marker("data-root=\n").is_err());
        assert!(parse_marker("data-root=a\ndata-root=b\n").is_err());
        assert!(parse_marker("autostart = yes\n").is_err());
        assert!(parse_marker("garbage\n").is_err());
    }

    #[test]
    fn summary_warns_only_when_the_allowance_exceeds_free_space() {
        let mut report = StorageReport {
            mode: StorageMode::Portable,
            data_root: PathBuf::from("E:/AsciiWall/data"),
            usage: StorageUsage {
                library_bytes: 3 * 1024 * 1024,
                cache_bytes: 1024 * 1024 * 1024,
                log_bytes: 0,
                truncated: false,
            },
            limits: StorageLimits::default(),
            free_bytes: Some(4 * 1024 * 1024 * 1024),
        };
        assert!(!report.limit_exceeds_free_space());
        assert!(
            report
                .summary()
                .starts_with("Portable data: E:/AsciiWall/data")
        );
        assert!(report.summary().contains("cache 1.0 GiB of 2.0 GiB limit"));
        report.free_bytes = Some(512 * 1024 * 1024);
        assert!(report.limit_exceeds_free_space());
        assert!(report.summary().contains("Warning"));
        report.free_bytes = None;
        assert!(!report.limit_exceeds_free_space());
        assert!(report.summary().contains("free space unknown"));
    }
}
