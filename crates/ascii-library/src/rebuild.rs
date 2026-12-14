//! Index rebuild from committed package trees (LIBAPP-003).
//!
//! A rebuild reads only `<library>/packages/<sha256>` (plus a name count of
//! `<library>/.staging`). It never follows links, never walks outside the managed
//! root, never writes or deletes package bytes and never touches the network. The
//! replacement index is built fully in memory and swapped in by the caller with one
//! atomic file replace, so an interrupted rebuild keeps the previous index.

use std::{collections::BTreeSet, fs, path::Path};

use ascii_package::{LibraryRoot, verify_installed};

use crate::index::{
    Entries, MAX_INDEX_ENTRIES, Ownership, PACKAGES_DIR, check_receipt_shape, entry_from_receipt,
    is_digest,
};

const STAGING_DIR: &str = ".staging";
/// Times a scan is repeated when the set of committed trees changed underneath it.
const MAX_RESCANS: usize = 3;
/// Most per-entry report lines kept (counters stay exact past this).
pub const MAX_REPORT_ITEMS: usize = 1_000;

/// What happened to one managed location during a rebuild.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RebuildStatus {
    /// Verified against its receipt and indexed.
    Recovered,
    /// Excluded: damaged tree, unsafe link, bad receipt or index capacity.
    Skipped,
    /// Excluded: same ID and version as an already indexed package with another hash.
    Conflicted,
    /// Known to the previous index but its tree is gone.
    Missing,
}

/// One report line. `path` is a safe library-relative location (`packages/<sha256>`)
/// or `<id>@<version>` for a missing entry; it never carries absolute paths, package
/// text or other private source data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RebuildItem {
    pub status: RebuildStatus,
    pub path: String,
    /// Stable machine-readable reason (`import.installed_corrupt`, `unsafe_link`, ...).
    pub code: &'static str,
}

/// Outcome of rebuilding the index from committed trees.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RebuildReport {
    pub indexed: usize,
    /// Trees whose bytes no longer match their receipt; left untouched and not indexed.
    pub damaged: usize,
    /// Trees whose ID and version collide with an already indexed other hash.
    pub conflicting: usize,
    /// Previously indexed packages whose trees are no longer there.
    pub missing: usize,
    /// Incomplete `.staging` entries seen and ignored (never committed, never removed).
    pub ignored_staging: usize,
    /// Links or non-package names under `packages/` that were ignored without reading.
    pub ignored_unrelated: usize,
    /// Per-location lines, bounded by [`MAX_REPORT_ITEMS`].
    pub items: Vec<RebuildItem>,
}

impl RebuildReport {
    fn push(&mut self, status: RebuildStatus, path: String, code: &'static str) {
        if self.items.len() < MAX_REPORT_ITEMS {
            self.items.push(RebuildItem { status, path, code });
        }
    }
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

enum Slot {
    Tree(String),
    Link(String),
    Other,
}

/// Lists the managed `packages/` folder without following anything.
fn list_packages(packages: &Path) -> Vec<Slot> {
    let mut names: Vec<(String, bool, bool)> = fs::read_dir(packages)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let meta = fs::symlink_metadata(e.path()).ok()?;
                    let link = meta.file_type().is_symlink() || is_reparse(&meta);
                    Some((name, link, meta.is_dir()))
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
        .into_iter()
        .map(|(name, link, dir)| {
            if !is_digest(&name) {
                Slot::Other
            } else if link || !dir {
                Slot::Link(name)
            } else {
                Slot::Tree(name)
            }
        })
        .collect()
}

fn tree_names(slots: &[Slot]) -> BTreeSet<&str> {
    slots
        .iter()
        .filter_map(|s| match s {
            Slot::Tree(n) | Slot::Link(n) => Some(n.as_str()),
            Slot::Other => None,
        })
        .collect()
}

/// Builds entries from every verified committed tree; read-only on package bytes.
/// Retries (bounded) when trees were committed or removed while scanning, so a
/// concurrent install is not lost to a stale listing.
pub(crate) fn scan_committed(root: &LibraryRoot, previous: &Entries) -> (Entries, RebuildReport) {
    let packages = root.path().join(PACKAGES_DIR);
    let mut result = scan_once(root, &packages, previous);
    for _ in 0..MAX_RESCANS {
        let after = list_packages(&packages);
        let now: BTreeSet<String> = tree_names(&after).into_iter().map(str::to_owned).collect();
        if now == result.2 {
            break;
        }
        result = scan_once(root, &packages, previous);
    }
    (result.0, result.1)
}

fn scan_once(
    root: &LibraryRoot,
    packages: &Path,
    previous: &Entries,
) -> (Entries, RebuildReport, BTreeSet<String>) {
    let mut report = RebuildReport::default();
    let mut entries = Entries::new();
    let slots = list_packages(packages);
    let seen: BTreeSet<String> = tree_names(&slots).into_iter().map(str::to_owned).collect();
    report.ignored_staging = fs::read_dir(root.path().join(STAGING_DIR)).map_or(0, |rd| rd.count());
    for slot in &slots {
        let name = match slot {
            Slot::Other => {
                report.ignored_unrelated += 1;
                continue;
            }
            Slot::Link(name) => {
                report.ignored_unrelated += 1;
                report.push(
                    RebuildStatus::Skipped,
                    format!("{PACKAGES_DIR}/{name}"),
                    "unsafe_link",
                );
                continue;
            }
            Slot::Tree(name) => name,
        };
        let path = format!("{PACKAGES_DIR}/{name}");
        let receipt = match verify_installed(root, name) {
            Ok(receipt) => receipt,
            Err(e) => {
                report.damaged += 1;
                report.push(RebuildStatus::Skipped, path, e.code.as_str());
                continue;
            }
        };
        if check_receipt_shape(&receipt).is_err() {
            report.damaged += 1;
            report.push(RebuildStatus::Skipped, path, "receipt_invalid");
            continue;
        }
        if entries.len() >= MAX_INDEX_ENTRIES {
            report.damaged += 1;
            report.push(RebuildStatus::Skipped, path, "index_too_large");
            continue;
        }
        let key = (
            receipt.metadata.id.clone(),
            receipt.metadata.version.clone(),
        );
        if entries.contains_key(&key) {
            report.conflicting += 1;
            report.push(RebuildStatus::Conflicted, path, "identity_conflict");
            continue;
        }
        let kept = previous
            .get(&key)
            .filter(|old| old.archive_sha256 == receipt.archive_sha256);
        let entry = match kept {
            Some(old) => {
                let mut e = entry_from_receipt(
                    &receipt,
                    old.ownership,
                    old.original_path.clone(),
                    old.tags.clone(),
                );
                e.last_used_day = old.last_used_day;
                e
            }
            None => entry_from_receipt(&receipt, Ownership::ManagedCopy, None, Vec::new()),
        };
        entries.insert(key, entry);
        report.indexed += 1;
        report.push(RebuildStatus::Recovered, path, "recovered");
    }
    for (key, old) in previous {
        if !entries.contains_key(key) && !seen.contains(old.archive_sha256.as_str()) {
            report.missing += 1;
            report.push(
                RebuildStatus::Missing,
                format!("{}@{}", key.0, key.1),
                "tree_missing",
            );
        }
    }
    (entries, report, seen)
}
