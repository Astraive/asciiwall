//! Seed corpora of the SDK-012 targets, shared by the stable sweeps.
//!
//! The committed corpus of target `name` lives in `fuzz/corpus/<name>/`; libFuzzer reads the
//! same directory through `scripts/run-fuzz-isolated.ps1`. Files whose names start with
//! `regress-` are minimised reproducers of fixed failures; they also have a named test.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// `fuzz/corpus/<target>` from a crate under `crates/`.
#[must_use]
pub fn dir(manifest_dir: &str, target: &str) -> PathBuf {
    Path::new(manifest_dir)
        .join("../../fuzz/corpus")
        .join(target)
}

/// Every file of a target's corpus as `(file name, bytes)`, sorted by name so the sweep order
/// is stable.
///
/// # Panics
/// When the corpus directory is missing or empty: a sweep without seeds proves nothing.
#[must_use]
pub fn load_named(manifest_dir: &str, target: &str) -> Vec<(String, Vec<u8>)> {
    let dir = dir(manifest_dir, target);
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .map(|entry| entry.expect("corpus entry").path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{} has no seeds", dir.display());
    paths
        .iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let bytes =
                std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            (name, bytes)
        })
        .collect()
}

/// Every file of a target's corpus, sorted by name.
#[must_use]
pub fn load(manifest_dir: &str, target: &str) -> Vec<Vec<u8>> {
    load_named(manifest_dir, target)
        .into_iter()
        .map(|(_, bytes)| bytes)
        .collect()
}
