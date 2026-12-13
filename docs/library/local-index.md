# Local library index

Status: implemented in `crates/ascii-library/src/index.rs` (LIBAPP-001). This is the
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

## Limitations

- Indexing a receipt for an already rebuilt entry ignores new tags/ownership options;
  use `set_tags`.
- Removing entries or packages, and blocking deletion of in-use packages, belong to a
  later ticket. SQLite is not used; revisit only if measured scale warrants it.
- Evidence is Windows plus portable tests; macOS and Linux runs are deferred.
