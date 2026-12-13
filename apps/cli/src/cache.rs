//! `asciiwall cache clear` (CLI-005): derived data only, leased entries retained.
//!
//! Only the cache root's managed derived files are eligible. Packages, projects, the library and
//! user sources live under other storage roots and are never opened. Entries pinned by an active
//! decoder or GPU lease are skipped by the cache's own exclusive-lock eviction, so a pinned file
//! survives and is reported as retained.

use ascii_runtime::cache::{CacheError, DerivedCache};
use ascii_runtime::storage::StorageRoots;
use serde_json::json;

use crate::diagnostic::CliError;
use crate::package::Report;

/// Clears every unpinned derived entry under the cache root.
pub(crate) fn clear(roots: &StorageRoots) -> Result<Report, CliError> {
    if !roots.cache.is_dir() {
        return Ok(report(0, 0, 0, 0));
    }
    // Open with an unbounded budget so opening never evicts, measure, then evict to zero.
    let cache = DerivedCache::open(&roots.cache, u64::MAX).map_err(cache_error)?;
    let before = cache.snapshot().map_err(cache_error)?;
    let outcome = cache.set_budget_bytes(0);
    let after = cache.snapshot().map_err(cache_error)?;
    match outcome {
        Ok(()) | Err(CacheError::BudgetPinned { .. } | CacheError::FileCountPinned { .. }) => {}
        Err(error) => return Err(cache_error(error)),
    }
    Ok(report(
        before.used_bytes.saturating_sub(after.used_bytes),
        after.used_bytes,
        after.entries as u64,
        after.active_leases,
    ))
}

fn report(removed_bytes: u64, retained_bytes: u64, retained_entries: u64, leases: u64) -> Report {
    let human = if retained_bytes == 0 {
        format!("cache cleared: {removed_bytes} bytes of derived data removed\n")
    } else {
        format!(
            "cache partially cleared: {removed_bytes} bytes removed; {retained_bytes} bytes retained because they are in use\n"
        )
    };
    Report {
        command: "cache.clear",
        human,
        json: json!({
            "removed_bytes": removed_bytes,
            "retained_bytes": retained_bytes,
            "retained_entries": retained_entries,
            "active_leases": leases,
            "complete": retained_bytes == 0,
            "scope": "derived-cache-only",
        }),
    }
}

fn cache_error(error: CacheError) -> CliError {
    match error {
        CacheError::Io(_) => CliError::io("the derived cache could not be read or cleared"),
        _ => CliError::dynamic(
            12,
            "cache.in-use",
            "conflict",
            "the derived cache is in use and could not be cleared; retained entries were left intact",
        ),
    }
}
