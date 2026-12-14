//! `asciiwall reset cache|factory` (QA-118 EC-090): user-facing cache clear and factory reset.
//!
//! The reset is planned by the shared local-data policy ([`UninstallPlan`]) and executed by its
//! no-follow executor ([`UninstallPlan::execute`]). Referenced originals recorded in the library
//! index (`Ownership::ReferencedOriginal`) are passed to both, so a reset never deletes a user
//! original, even one stored inside a root being cleared. Without `--confirm` the command only
//! previews the plan and exits with the permission status; nothing is deleted.

use std::path::PathBuf;

use ascii_library::{Library, Ownership};
use ascii_package::LibraryRoot;
use ascii_runtime::local_data::{ResetError, UninstallChoices, UninstallPlan};
use ascii_runtime::storage::StorageRoots;
use serde_json::{Value, json};

use crate::diagnostic::CliError;
use crate::package::Report;

/// What to reset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// Derived caches, catalog responses, staging and redacted logs.
    Cache,
    /// Settings plus everything [`Scope::Cache`] removes; the managed library only on request.
    Factory { include_library: bool },
}

/// Referenced originals recorded in the library index. A library whose index had to be
/// rebuilt from package bytes has lost that user metadata, so the reset is refused rather
/// than guessed.
fn referenced_originals(roots: &StorageRoots) -> Result<Vec<PathBuf>, CliError> {
    if !roots.library.is_dir() {
        return Ok(Vec::new());
    }
    let root = LibraryRoot::open(&roots.library)
        .map_err(|_| CliError::io("the library folder could not be opened"))?;
    let library = Library::open(root).map_err(|_| {
        CliError::conflict(
            "reset.library-unreadable",
            "the library index could not be read, so referenced originals are unknown; nothing was reset",
        )
    })?;
    if library.rebuilt_on_open() {
        return Err(CliError::conflict(
            "reset.library-rebuilt",
            "the library index had to be rebuilt, so referenced originals are unknown; nothing was reset",
        ));
    }
    Ok(library
        .entries()
        .into_iter()
        .filter(|entry| entry.ownership == Ownership::ReferencedOriginal)
        .filter_map(|entry| entry.original_path.map(PathBuf::from))
        .collect())
}

fn choices(scope: Scope) -> UninstallChoices {
    match scope {
        Scope::Cache => UninstallChoices {
            remove_cache: true,
            ..UninstallChoices::default()
        },
        Scope::Factory { include_library } => UninstallChoices {
            remove_settings: true,
            remove_managed_library: include_library,
            remove_cache: true,
        },
    }
}

fn plan_json(plan: &UninstallPlan) -> Value {
    json!({
        "removals": plan.removals.iter().map(|removal| json!({
            "category": format!("{:?}", removal.category),
            "root": root_label(&removal.path),
        })).collect::<Vec<_>>(),
        "protected": plan.protected.iter().map(|protected| root_label(&protected.path)).collect::<Vec<_>>(),
    })
}

/// A storage root is named by its last component only; diagnostics never print local paths.
fn root_label(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Plans and (with `confirm`) executes the reset.
pub(crate) fn run(roots: &StorageRoots, scope: Scope, confirm: bool) -> Result<Report, CliError> {
    let command = match scope {
        Scope::Cache => "reset.cache",
        Scope::Factory { .. } => "reset.factory",
    };
    let originals = referenced_originals(roots)?;
    let plan = UninstallPlan::build(roots, choices(scope), &originals);
    if !confirm {
        let mut error = CliError::permission(
            "reset needs --confirm; the plan was previewed and nothing was deleted",
        );
        error.result = Some(json!({
            "plan": plan_json(&plan),
            "referenced_originals": originals.len(),
            "confirmed": false,
        }));
        return Err(error);
    }
    let report = plan.execute(&originals).map_err(|error| match error {
        ResetError::StalePlan { .. } | ResetError::OriginalChanged(_) => CliError::conflict(
            "reset.original-protected",
            "the reset would have touched a referenced original and was stopped",
        ),
        ResetError::Io { .. } => {
            CliError::io("app data could not be fully removed; referenced originals are intact")
        }
    })?;
    let human = format!(
        "{}: removed {} app-owned folder(s), {} item(s); kept {} referenced original(s)\n",
        command,
        report.removed_roots.len(),
        report.removed_entries,
        report.kept_originals.len()
    );
    Ok(Report {
        command,
        human,
        json: json!({
            "plan": plan_json(&plan),
            "removed_roots": report.removed_roots.iter().map(|path| root_label(path)).collect::<Vec<_>>(),
            "removed_entries": report.removed_entries,
            "cleared_protected_roots": report.cleared_protected_roots.len(),
            "kept_originals": report.kept_originals.len(),
            "confirmed": true,
        }),
    })
}
