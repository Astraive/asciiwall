# Local library index

Status: implemented in `crates/ascii-library/src/index.rs` (LIBAPP-001) and `variants.rs` (LIBAPP-002). This is the
draft local index; it does not change the package format.

## What it is

`Library` keeps rebuildable search metadata over package trees that `ascii-package`
has already committed under `<library>/packages/<sha256>/`. It is not authority over
package bytes: the index never writes, renames or deletes anything under `packages/`.
No network, account, backend or catalog host is involved; installed inventory is never
sent anywhere, and the index never scans the user's home folder or records cursor or
window-title history.

`Library::install_receipt(&mut self, receipt: ImportReceipt) -> Result<LibraryEntry, Error>`
accepts only a receipt for a committed tree whose bytes verify against it
(`ascii_package::verify_installed`). Receipts pointing into `.staging`, receipts whose
location is not `packages/<archive sha256>`, receipts that differ from the committed
one and trees that were never committed are refused. Import is not Apply: indexing
changes no assignment.

## Schema

Index schema version: `1` (`INDEX_SCHEMA_VERSION`), independent of the package
manifest, scene and receipt versions. File: `<library>/.index/library-index.json`,
at most 16 MiB and 20,000 entries.

```json
{ "schema_version": 1, "entries": [ { "id": "...", "version": "...",
  "archive_sha256": "...", "location": "packages/<sha256>",
  "ownership": "managed-copy", "original_path": null, "source_missing": false,
  "source_kind": "scene", "tags": [], "validity": "safety-valid",
  "compatibility": { "evaluated": true, "stored": "...", "activation": "...", "reasons": [] },
  "trust": "unverified", "provenance_claimed": false, "last_used_day": null } ] }
```

Package types (`ImportTrust`, `CompatibilitySummary`) are reused, not duplicated.
Stored validity, activation compatibility and trust are separate fields: an
unsupported package stays listed and inspectable, and a safety-valid package without a
verified publisher is labelled `unverified`. A package ID or asset hash is never an
author trust assertion. `last_used_day` is a coarse day number supplied by the caller;
the library reads no clock.

## Atomic file storage boundary

- One entry per immutable `(id, version)`. An identical receipt replays idempotently
  (no write, no re-hash). The same ID and version with a different archive hash is
  `identity_conflict`; the existing entry is neither overwritten nor hidden.
- Every mutation takes `.index/index.lock` (create-new, stale after 60 s, 10 s default
  timeout, typed `index_locked`), re-reads the file under the lock, then writes a
  temporary file in the same folder, `sync_all`, and renames it over the index. Writers
  in several threads or processes serialize without losing each other's entries.
- A failed or cancelled write leaves the previous index byte-identical and package trees
  untouched; a stray temporary file from a crash is ignored.
- A missing index (crash between tree commit and index update) or a corrupt one (set
  aside as `library-index.json.corrupt`) is rebuilt from the committed trees on open.
  Rebuild keeps tags, ownership and last-use data for unchanged identities, skips and
  reports damaged trees, and only reads package bytes. An index from a newer schema is
  refused and left untouched.

## Ownership and missing sources

`managed-copy` entries own the immutable tree. `referenced-original` entries record a
user-chosen original path; removing such an entry never touches the original.
`Library::refresh_sources` flags missing managed trees or originals (`source_missing`);
missing media is surfaced, never silently refetched or deleted.

## Queries

`Library::search(&LibraryQuery)` filters by text (name, ID, tag), tags, source kind,
activation state and ownership, optionally hides missing sources, and sorts by name,
ID, source kind or last use. `get(id, version)` returns an exact pin; there is no
"latest" lookup. UI and CLI consume these queries directly.

## Version and variant lifecycle (LIBAPP-002)

Ownership semantics for UI and CLI. Implemented in `crates/ascii-library/src/variants.rs`.

- **Versions coexist.** Each immutable `(id, version, archive hash)` is its own entry and
  tree. Importing a newer version or refreshing a catalog never changes a pin or running
  artwork; there is no "latest" lookup.
- **Pins are exact.** `Library::assign(slot, id, version, variant)` stores the installed
  ID, version and archive hash for a named slot. Reassigning is the same call; clearing is
  `detach`. The activation owner (WPH-002) keeps authority over what is running and can
  register a narrow query with `set_activation_guard` (`(id, version, hash)` to reasons) so
  the package layer never depends on Apply.
- **Variants are overlays.** `create_variant` / `update_variant` store bounded key/value
  overrides plus provenance (base ID, version, hash, source kind/origin, trust) in
  `<library>/.index/overlay.json`, separate from package bytes. Overlay keys starting with
  `permission` or `capabilit` are refused: a variant never grants anything. Edits keep up to
  8 backups per variant (`restore_variant_backup`); package updates, removals of other
  versions and index rebuilds never prune or migrate them. The overlay is user data: it is
  never rebuilt, and a corrupt file is refused (`overlay_corrupt`), not discarded.
- **Safe removal.** `remove_entry(id, version, &RemoveOptions)` checks, under the same lock
  that guards the change, every assignment (direct or through a variant), every derived
  variant and the activation owner. With any dependency it changes nothing and returns
  `Refused { dependencies }`, an actionable list; reassign or detach, then retry. The
  choices are separate: `delete_managed_tree` (default on) and `remove_variants` (default
  off; variants still block while a slot uses them). Only the app-owned
  `packages/<sha256>` tree is deleted, after verifying it holds no link or junction
  (`unsafe_deletion` otherwise), after the index record is durable, and never when another
  entry shares it. A referenced original and sibling content are never touched.
- **Atomicity.** Assign, variant edits, import and removal all take the index lock and
  re-read index and overlay from disk, so a concurrent Apply and delete either leave the
  pin with its entry (delete refused) or no pin (assign fails `entry_not_found`). The index
  is written before the overlay. A failure between them keeps the tree, so a rebuild
  restores the entry; a crash after the index write but before tree deletion leaves an
  orphan tree that a rebuild re-indexes.
- **Missing media.** `missing_sources()` lists entries whose original or managed tree is
  absent with a repair action (`relocate_original`, or re-import from a file the user
  supplies). Nothing is downloaded or created automatically, and pins are kept.
- Migration transforms remain PKG-011; nothing migrates in place.

## Limitations

- Indexing a receipt for an already rebuilt entry ignores new tags/ownership options;
  use `set_tags`.
- The activation owner's slot model is not implemented here; `Assignment` slots are
  opaque names. SQLite is not used; revisit only if measured scale warrants it.

## Index rebuild and recovery (LIBAPP-003)

Implemented in `crates/ascii-library/src/rebuild.rs`. `Library::rebuild()` (and the automatic
rebuild on open when the index is missing or corrupt) is the deterministic recovery procedure:

1. Take `.index/index.lock`. Package trees are never written, renamed or deleted.
2. List only `<library>/packages/` without following links. Names that are not a 64-hex digest
   and links or junctions (including digest-named ones) are ignored without being read and
   counted as `ignored_unrelated`. `<library>/.staging` entries are only counted
   (`ignored_staging`); incomplete staging is never indexed, completed or removed.
3. Verify each tree against its receipt with `ascii_package::verify_installed`; the directory
   name is not trusted. Damaged trees, bad receipts and index capacity overflow are skipped
   (`damaged`); a second tree with the same ID and version is `conflicting`.
4. If the set of committed trees changed while scanning (a concurrent install), the scan is
   repeated (bounded) so the new package is not lost; anything committed later is picked up by
   the next rebuild or open.
5. Build the replacement index fully in memory and swap it in with the existing atomic
   temp-file, `sync_all`, rename. A cancel, disk-full or injected fault keeps the previous
   index byte-identical.

Overrides, variants, provenance and exact assignment pins live in the separate
`.index/overlay.json` overlay, which a rebuild never reads, rewrites or resets. Tags,
ownership and last-use data are search metadata: kept for unchanged identities while the
process holds them, otherwise reset to defaults after a cold rebuild. Packages that were
indexed before but whose tree is gone are reported `missing`; nothing is downloaded to replace
them.

`RebuildReport` carries counters plus `items`: one `RebuildItem { status, path, code }` per
location (at most 1,000 lines; counters stay exact). `status` is `Recovered`, `Skipped`,
`Conflicted` or `Missing`; `path` is `packages/<sha256>` or `<id>@<version>`, `code` is a
stable error code. No absolute paths, package text or HTML appear in the report.

Schema migration: the index schema is `INDEX_SCHEMA_VERSION = 1`. A newer schema is refused
and left untouched (never rebuilt over). A future schema bump adds a migration step before
the rebuild fallback; since the index is derivable from the trees, an older index may always
be discarded and rebuilt.
