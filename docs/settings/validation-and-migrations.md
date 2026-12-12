# Configuration validation and migrations

## Validation pipeline

Parse with byte/depth limits; reject duplicate keys and non-finite numbers; check version; validate known keys/types/ranges; enforce cross-field invariants; resolve assets/fonts; apply capability/resource constraints; prepare resources; commit atomically. A malformed value must not reach a native API or GPU allocation.

Reject unknown configuration keys unless they occur inside an explicitly namespaced extension field supported by that format. Stable v1 packages have no arbitrary extension execution. UI typo correction can be offered, but the stored file is not silently reinterpreted.

## Failures and recovery

Keep the last valid saved configuration and an explicit migration backup. Write to a same-directory temporary file, flush as appropriate, then atomically replace. Preserve restrictive local permissions. Disk-full errors keep the old file and show an actionable message.

A supported-schema document whose recognized settings fail type, range, or cross-field validation may start with registry defaults in `RepairRequired`; that state permits only explicit repair. Future-schema, oversized, limit-exceeding, or otherwise unclassifiable documents open read-only and preserve their original bytes. Safe mode must not delete library entries. On startup, validate the last wallpaper before enabling it; repeated failures suppress automatic restore.

## Versioning

Use a configuration schema version separate from app version, package format, catalog schema, clip binary version, and IPC protocol. Each migration transforms one version to the next with tests and a reversible backup. An older app opening a newer config should refuse destructive writes and offer read-only/fallback mode.

Migrate portable settings separately from machine-specific assignments. Never convert absent permission fields into granted consent. Removed controls produce an explanation in migration diagnostics; a security-relevant control is not silently mapped to a weaker alternative.

## Cross-field examples

A 1024-by-1024 grid satisfies individual dimensions but may violate the user's cell budget. A loop end of 1000 ms with a start of 2000 ms is invalid. A custom character set consisting only of control characters is invalid even when it fits the string length. A manual scale of 1.25 does not apply when automatic scale is selected. A coverage threshold pair of 0.9/0.98 is inverted and rejected.

## Concurrent writers

The controller owns active configuration. CLI and UI changes use a revision precondition. A stale write returns a conflict with the current revision rather than silently replacing other changes. Batch edits validate as a transaction and either apply entirely or not at all.

## Tests

Property-test range boundaries, overflow, nesting, duplicate keys, invalid UTF-8, unsupported versions, lost disk space, interrupted writes, stale revisions, and rollback. Golden migration fixtures include old defaults and explicit user overrides so upgrades do not erase intentional customization.

## CFG-001 implementation boundary

`ascii-config` owns typed descriptors, P/A/O/S layer authority, requested/effective resolution, validation, immutable snapshots, revisioned batch updates, and schema migration. `Registry::empty()` remains the foundation constructor; the crate does not assemble all domain descriptors into an application registry. Domain modules supply their source-owned defaults and validation helpers.

CFG-007 adds the exact 17 `Effects` and `Transition` v1/P descriptors plus resolver constraints for caller-supplied bloom availability and accessibility policy. Unsupported bloom and reduced-motion suppression preserve requests while exposing effective fallbacks and reasons; when flash suppression alone applies, only the requested `glitch` transition mode falls back to `fade`, while other transition modes remain unchanged. These are resolver results, not native enforcement. The `settings_resolution` integration suite exercises all 17 keys through `SettingsController` set/reopen/reset, stale-revision rejection, synthetic v1 override migration and absent-default migration; resolver cases exercise package provenance through capability and motion fallbacks, and compose controller assignment overrides above a separately supplied package layer to verify reset reveals a distinct package value. `SettingsController` does not ingest package values. This is controller/resolver evidence only: the application registry is not composed from domain descriptor modules, and no renderer, transition runner, settings UI, or platform capability inspector currently consumes these values. Deterministic glitch scheduling, bounded trail storage, forced-termination behavior, and native requested/effective receipts remain unimplemented or unverified.

The consumer chooses the path to `settings.toml`. Schema 2 uses the closed envelope `schema_version`, `revision`, and an inline `settings = { ... }` table with quoted dotted scalar keys. The decoder also accepts `[settings]` table input. It rejects unknown root fields and setting keys, invalid UTF-8, duplicate keys, non-finite numbers, unsupported older versions, and invalid scalar structures. The limits are 256 KiB, 16 levels of nesting, and 4,096 setting entries in addition to the two envelope assignments. There is no extension namespace.

The `SettingsController` compares the expected revision and current bytes and serializes durable writes under a per-file OS lock. It syncs a same-directory temporary file, atomically publishes it, and syncs the parent directory where supported. On Unix, reads open the final main/backup path with `O_NOFOLLOW`, then tighten permissions through that same open file handle; symlink inputs are rejected without changing their targets. Unix first publication uses a native no-replace operation where supported, then a no-replace hard-link fallback; it fails if neither operation is available. On Windows, first publication applies a restrictive DACL before publishing the file, and replacement uses `ReplaceFileW` to preserve the existing DACL. The controller publishes no candidate snapshot on a failed write. A failure after replacement either restores the old bytes or reports an indeterminate commit. `.bak` retains the previous valid bytes; explicit repair archives the replaced bytes without changing that backup.

A bounded recovery scan permits explicit repair of malformed current-schema TOML or missing/invalid revisions only when it recognizes every setting key and can confirm the schema. Explicit repair resets settings and advances the stored revision, treating an absent or invalid revision as zero. Unknown keys, future schemas, invalid UTF-8, limit breaches, and unknown schemas stay read-only. Repair does not touch library content.

No desktop or CLI consumer is wired, including startup restore and CLI `--config`. The `RestoreFailureState` API validates the candidate and suppresses retries; the host would need to persist that state and report activation or resource-preparation failures. The separate COR-008 generic storage API remains unchanged. It uses `.last-good` and a different lock; consumers must not use both APIs to write the same file.

The focused suites (`cargo test --locked -p ascii-config`) exercise authority, endpoint and overflow validation, requested/effective constraints, parser bounds, synthetic migration and override preservation, concurrent revisions, batch rollback, repair and backup restore, and injected storage failures. The `cargo test --locked -p ascii-config --test settings_resolution` integration suite additionally covers the real CFG-007 controller persistence/reopen/reset path for every owned key, v1 migration of every key and omitted defaults, stale revisions, rollback preserving an existing file after an invalid mixed batch, package requested/effective provenance under capability and reduced-motion fallback, and composition of a controller override snapshot above a distinct caller-supplied package value followed by reset. This composition exercises the resolver consumer API; the controller itself does not load packages. The resolver's flash-suppression case also verifies requested-dependent `glitch` transition fallback without changing other modes. A Windows-only subprocess test uses a per-store, test-only pause at the main replacement boundary: once after the temporary file is synced but before replacement, and once after `ReplaceFileW` succeeds but before the parent-directory sync stage. The parent terminates only that helper child, then checks the exact old or complete new bytes and successfully reopens the configuration. This covers those two controlled process-termination points only; it does not establish power-loss/reboot or storage-device-cache durability, nor termination at other points in the transaction. Synthetic fixtures do not establish deployed historical-schema compatibility. Windows ACL regressions cover specific first-write and raced-publication paths, not broader native ACL acceptance. These gaps and the domain and consumer work above remain open; this implementation does not establish full CFG-001 or M1 acceptance.

On Windows, a separate consumer-level subprocess test opens a controller at revision 0, waits while the parent commits revision 1, then attempts its stale revision-0 update. The test requires a conflict reporting current revision 1 and reopens the file to verify the winner's exact setting and revision; this checks cross-process stale-write rejection, not simultaneous-writer scheduling.

## CFG-004 implementation boundary

`ascii-config::grid_font_descriptors()` declares the 15 CFG-004 grid/font/charset v1 defaults, types, ranges, scopes, phases, and invalidation classes. When registered, settings resolution rejects empty or unsupported `charset.custom` values and font identifiers containing path separators, colons, control characters, or Unicode format characters (using pinned `unicode-general-category` 1.1.0) in both requested and effective settings. Duplicate glyphs remain in the request; the separate custom-glyph helper deduplicates printable ASCII, block, and Braille scalars while preserving first occurrence. Font identifier syntax is not font authorization: the separate font-face helper checks caller-supplied approved built-in IDs or a declared package font asset and is not automatically invoked by the registry.

The format-character restriction also excludes ZWJ and ZWNJ, which can occur in legitimate identifiers in some scripts. It does not prevent all Unicode confusables or normalize canonically equivalent names; approved inventory matching remains exact.

`resolve_grid` accepts caller-provided source and font metrics, derives zero rows by rounding up, checks positive cell advance, and rejects dimensions exceeding any of the supplied format, engine, user, or device cell caps. It does not integrate these checks into settings transactions, obtain trusted metrics, or select effective fallback values.

No application registry, approved font inventory, package rights/notices or export substitution, representation-specific control gating, or UI controls/provenance are supplied here. Font inventory and grid-metric semantic helpers are not bound to descriptors; callers must not treat descriptors alone as authorization to prepare resources. Focused Windows unit tests cover glyph validity and font identifier syntax; end-to-end behavior remains draft.

## CFG-005 implementation boundary

When a registry includes the CFG-005 conversion/color descriptors, the resolver requires eight hexadecimal RGBA digits after `#` for color defaults, layer inputs, and policy fallbacks. When both matcher weights are registered, at least one must be positive in both the requested and effective pairs. Invalid input fails before an effective snapshot is returned; precedence or policy cannot make an invalid request valid.

The focused regression suite is `cargo test --locked -p ascii-config --test conversion_settings`. Application registry adoption, converter behavior and presenter/representation applicability, native settings controls, and per-key migration and persistence evidence remain unverified or unimplemented.

`conversion_settings` exercises the metadata table, every numeric endpoint and near-boundary out-of-range values, integer bounds, all enum members, invalid enum/type values, non-finite numbers, exact RGBA syntax, portable-only application-layer rejection, and the matcher-weight invariant. It also exercises these invariants through `SettingsController::apply_batch`: invalid matcher and malformed RGBA edits are rejected without changing revision or publishing valid companion edits, and corrected batches subsequently commit with retained requests. Existing resolver cases cover invalid effective matcher pairs after policy constraints. These are registry/resolver/controller tests, not converter, UI, application-registry, or migration evidence. On Windows, `cargo test --locked --offline --target x86_64-pc-windows-msvc -p ascii-config --test conversion_settings` passed 11/11 tests at 341c9a82af090ab7eff03f153f347517895a18ef.
