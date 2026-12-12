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

`ascii-config` owns typed descriptors, P/A/O/S layer authority, requested/effective resolution, validation, immutable snapshots, revisioned batch updates, and schema migration. `Registry::empty()` is the foundation default. CFG-009 supplies the source-owned Privacy descriptor fragment through `privacy_descriptors()`; other domain descriptors remain assigned to CFG-004–CFG-016. This fragment is not a populated application registry, and the proposed 172-key registry is not implemented by this crate.

## CFG-009 privacy descriptor boundary

`privacy_descriptors()` exposes the ten exact Privacy descriptors from the settings reference: all are scope A and phase v1, with source-defined defaults, enums, invalidation classes, and capabilities. Package and preset sources are rejected by the common resolver for these application-policy keys. Consent controls are independent. Each observer descriptor also declares its fail-closed unavailable fallback (`false` for consent booleans, `desktop-only` for interaction scope); the shared resolver rejects a caller-supplied unsafe fallback while retaining the requested value when the safe fallback is applied. The capability owner MUST supply an `Unavailable` constraint when its capability is missing; the registry does not probe capabilities itself.

Native button-observation consumers MUST enforce `privacy.button-observation` as master consent and also require the applicable granular right-click, middle-click, or wheel opt-in. This crate does not bind or implement those consumers.

`privacy.crash-upload` is reserved false in v1 and the resolver rejects true requests or an effective true fallback. `privacy.network-enabled` is only a saved opt-in policy value; its default remains false and resolving it does not add network behavior or enable an optional downloader. The `explicit-full` diagnostics enum does not itself provide the separately required fresh export confirmation. There is no settings UI, native observation consumer, online service, deployed-schema migration evidence, or support claim in CFG-009.

The CFG-009 integration tests include generated, explicitly synthetic schema-1 documents for each privacy key: absent values, explicit defaults and valid alternate requests (crash upload has no valid alternate). They exercise migration, backup, reopen, stale reset and reset persistence through `SettingsController`, and reject grant attempts from package and preset resolver layers. These fixtures are not evidence of a deployed historical schema or of native enforcement.

The consumer chooses the path to `settings.toml`. Schema 2 uses the closed envelope `schema_version`, `revision`, and an inline `settings = { ... }` table with quoted dotted scalar keys. The decoder also accepts `[settings]` table input. It rejects unknown root fields and setting keys, invalid UTF-8, duplicate keys, non-finite numbers, unsupported older versions, and invalid scalar structures. The limits are 256 KiB, 16 levels of nesting, and 4,096 setting entries in addition to the two envelope assignments. There is no extension namespace.

The `SettingsController` compares the expected revision and current bytes and serializes durable writes under a per-file OS lock. It syncs a same-directory temporary file, atomically publishes it, and syncs the parent directory where supported. On Unix, reads open the final main/backup path with `O_NOFOLLOW`, then tighten permissions through that same open file handle; symlink inputs are rejected without changing their targets. Unix first publication uses a native no-replace operation where supported, then a no-replace hard-link fallback; it fails if neither operation is available. On Windows, first publication applies a restrictive DACL before publishing the file, and replacement uses `ReplaceFileW` to preserve the existing DACL. The controller publishes no candidate snapshot on a failed write. A failure after replacement either restores the old bytes or reports an indeterminate commit. `.bak` retains the previous valid bytes; explicit repair archives the replaced bytes without changing that backup.

A bounded recovery scan permits explicit repair of malformed current-schema TOML or missing/invalid revisions only when it recognizes every setting key and can confirm the schema. Explicit repair resets settings and advances the stored revision, treating an absent or invalid revision as zero. Unknown keys, future schemas, invalid UTF-8, limit breaches, and unknown schemas stay read-only. Repair does not touch library content.

No desktop or CLI consumer is wired, including startup restore and CLI `--config`. The `RestoreFailureState` API validates the candidate and suppresses retries; the host would need to persist that state and report activation or resource-preparation failures. The separate COR-008 generic storage API remains unchanged. It uses `.last-good` and a different lock; consumers must not use both APIs to write the same file.

The focused suites (`cargo test --locked -p ascii-config`) exercise authority, endpoint and overflow validation, requested/effective constraints, parser bounds, synthetic migration and override preservation, concurrent revisions, batch rollback, repair and backup restore, and injected storage failures. A Windows-only subprocess test uses a per-store, test-only pause at the main replacement boundary: once after the temporary file is synced but before replacement, and once after `ReplaceFileW` succeeds but before the parent-directory sync stage. The parent terminates only that helper child, then checks the exact old or complete new bytes and successfully reopens the configuration. This covers those two controlled process-termination points only; it does not establish power-loss/reboot or storage-device-cache durability, nor termination at other points in the transaction. Synthetic fixtures do not establish deployed historical-schema compatibility. Windows ACL regressions cover specific first-write and raced-publication paths, not broader native ACL acceptance. These gaps and the domain and consumer work above remain open; this implementation does not establish full CFG-001 or M1 acceptance.

On Windows, a separate consumer-level subprocess test opens a controller at revision 0, waits while the parent commits revision 1, then attempts its stale revision-0 update. The test requires a conflict reporting current revision 1 and reopens the file to verify the winner's exact setting and revision; this checks cross-process stale-write rejection, not simultaneous-writer scheduling.
