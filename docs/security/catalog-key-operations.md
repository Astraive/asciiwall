# Catalog key operations and compromise recovery

Status: SEC-008 review of catalog trust. It builds on the LIBAPP-004 verifier ([catalog and index schema](../library/catalog-and-index-schema.md#implemented-verifier-libapp-004)). The trust-root layer is `ascii_library::TrustRoot`, `verify_catalog_with_root` and `CatalogTrustState` (`crates/ascii-library/src/trust_root.rs`). The rehearsal is [`tests/security/catalog_rotation.rs`](../../tests/security/catalog_rotation.rs). No production catalog, key, host or key ceremony exists yet. Production key generation and custody are release work (REL-001) and must follow this document; nothing here claims they have happened.

Background: [supply chain, signatures, and updates](supply-chain-and-updates.md#catalog-trust) and the [threat model](threat-model.md).

## Review of the catalog verifier

`verify_catalog` (LIBAPP-004) checks one catalog against a flat set of trusted keys. SEC-008 reviewed it against the catalog-trust requirements and found:

| Requirement | LIBAPP-004 `verify_catalog` | Added by SEC-008 `verify_catalog_with_root` |
|---|---|---|
| Exact-byte signatures | Strict Ed25519 over `asciiwall-catalog-v1\0` + exact bytes, checked before parsing; reserialised or extended bytes fail (`signature_invalid`). | Reused unchanged. |
| Independently trusted keys | Keys come from the caller's `TrustStore`; unknown key IDs fail (`unknown_key`). | Keys come only from the active catalog keys of an authenticated `TrustRoot`. Root keys cannot sign catalogs (`wrong_key_role`), and revoked keys are refused (`revoked_key`). |
| Weak/unknown keys | Only `ed25519`; small-order keys refused on `add_key`. | The same rules apply to every root and catalog key in a trust root, plus 32-byte key decoding. One key ID or public key cannot appear twice or hold two roles (`trust_root_invalid`). |
| Package hashes | Entries carry SHA-256 and size; `check_manifest_agreement` compares the downloaded manifest. | `RemoteFile::verify_bytes` checks downloaded bytes against the signed size and SHA-256 (`size_mismatch`, `hash_mismatch`) before archive parsing. |
| Monotonic sequence | Lower sequence is `rollback`; an equal sequence is accepted. | An equal sequence with different bytes is `sequence_reuse`. Identical bytes are an idempotent re-read. |
| Expiration | `freshness`/`allows_remote_install`; expired metadata stays browsable. | Catalog validity window at most 31 days (`lifetime_too_long`). `RootedCatalog::authorize_install` refuses stale metadata (`metadata_not_fresh`). Trust roots expire (`root_expired`), at most 400 days after issue. |
| Unauthorized origins | Any `https://` host. | Package and preview URLs must use an origin (`https://host[:port]`) listed in the trust root (`unauthorized_origin`). Catalog IDs must be listed (`unauthorized_catalog`). |
| No executable code | Closed schema; declarative package metadata. | Executable, installer and script URL extensions are refused (`executable_url`). Trust roots have a closed schema, so an `updater_url` field is malformed. |
| No mutation | Pure verifier. | Pure verifier; the caller commits `CatalogTrustState` only after success. |

Check order in `verify_catalog_with_root`: trust-root validity, envelope fields, revoked and wrong-role keys, then `verify_catalog` with a store holding only the root's active catalog keys and the accepted sequences, then catalog ID, sequence reuse, lifetime, origins and executable URLs.

Verification never touches installed packages. A failed refresh leaves the previous `CatalogTrustState` and every installed wallpaper unchanged and usable, and the client shows the stable error code. Installing is a further step: `authorize_install`, download, `verify_bytes`, `check_manifest_agreement`, then normal package import (which applies the SEC-007 executable-asset policy).

## Trust roots

A trust root (`trust_root_version` `1.0`) is a closed JSON document:

```json
{
  "trust_root_version": "1.0",
  "namespace": "org.asciiwall.production",
  "version": 1,
  "issued_at": "2026-11-11T00:00:00Z",
  "expires_at": "2027-11-11T00:00:00Z",
  "catalog_ids": ["org.asciiwall.community"],
  "root_keys": [{ "key_id": "root-a", "scheme": "ed25519", "public_key": "<Base64 of 32 bytes>" }],
  "root_threshold": 2,
  "catalog_keys": [{ "key_id": "catalog-2026", "scheme": "ed25519", "public_key": "<Base64 of 32 bytes>" }],
  "revoked_key_ids": [],
  "allowed_origins": ["https://downloads.asciiwall.example"]
}
```

It is signed by a detached list `{"signatures": [envelope, ...]}`. Each envelope uses the LIBAPP-004 envelope format, signed over `asciiwall-trust-root-v1\0` + the exact root bytes. The separate domain means a catalog signature can never pass as a root approval, or the reverse. Limits: 64 KiB root, 16 KiB signature list, 16 signatures, 16 keys per role, 256 revoked IDs, 16 origins, 16 catalog IDs.

- `TrustRoot::load_pinned(bytes, signatures, expected_namespace, now)` accepts the root compiled into the signed application, or a rotation this client already accepted and persisted. The root needs a threshold of its own root keys and must be valid at `now`. The catalog host never supplies the first root.
- `TrustRoot::verify_rotation(next_bytes, signatures, now)` accepts the next version only. See [rotation](#rotation).

## Key roles and ownership

| Role | Holders | Storage | Signs | Threshold (proposed production) |
|---|---|---|---|---|
| Root | Named maintainers approved under [GOVERNANCE.md](../../GOVERNANCE.md), one key each | Offline: hardware token or air-gapped machine; never in CI, never on a catalog host | Trust-root documents only (key sets, revocations, catalog IDs, origins) | 2 of 3 or stronger |
| Catalog | Catalog-publishing workflow | Online, only in the protected catalog-publishing environment; separate from release-signing secrets | Catalogs only (one envelope per catalog) | One key per catalog; rotated at least yearly |
| Application release/update | Release workflow ([CI and release](../delivery/ci-and-release.md)) | Restricted signing environment | Application binaries and release manifests | Defined by REL-001 |

Rules:

- Each key has exactly one role and one trust namespace. No key is shared between the catalog and application-release paths.
- Root approvals are deliberate. Each holder reviews the exact trust-root bytes (version, catalog IDs, key IDs, revocations, origins, expiry) before signing, and records the approval with the document's SHA-256 (`TrustRoot::digest`) in the maintainers' decision log.
- Key IDs are labels, not proof. Clients trust only the public key bound to a key ID by an authenticated root.

## Trust namespaces

Production uses `org.asciiwall.production`. Rehearsal, staging and test namespaces are `org.asciiwall.nonproduction.<name>` and use throwaway keys created for that exercise. A client configured for production refuses a nonproduction root (`namespace_mismatch`), and a root cannot rotate into another namespace. Emergency procedures are practised in a nonproduction namespace before they are needed in production.

## Rotation

Planned rotation (catalog key yearly; root keys when a holder changes or a device ages out):

1. Generate the new key on its target storage. Record only the public key and key ID.
2. Draft trust root version `N+1`: same namespace, the new key sets, any revocations, and an expiry at most 400 days out.
3. Collect signatures from a threshold of the **current** root keys *and* a threshold of the **new** root keys. `verify_rotation` requires both, plus the exact next version, the same namespace and an unexpired successor. Root keys revoked by the successor count toward neither threshold.
4. Publish the new root next to the catalog and embed it in the next application release.
5. Sign the next catalog with the new catalog key. Remove the old catalog key from the root after one catalog lifetime (31 days or less).

Offline clients apply rotations one version at a time. An expired current root can still rotate to an unexpired successor, so long-offline clients recover without any check being weakened.

## Compromise

### Catalog key compromise

An attacker holding a catalog key can sign catalogs until clients learn of the revocation. They still cannot leave the root's catalog IDs or origins, point at executables or updaters, or change installed packages. Package bytes must match the hashes they signed and then pass archive and manifest validation.

1. Stop publishing with the compromised key and take its environment out of service.
2. Root holders approve trust root `N+1`. It revokes the key, enrols a new catalog key and **replaces the catalog ID** (for example `org.asciiwall.community` becomes `org.asciiwall.community.r2`). A new ID is needed because the attacker may have published a catalog at sequence `u64::MAX`. Clients that accepted it would otherwise refuse every honest catalog under the old ID as `rollback`.
3. Publish an honest catalog under the new ID at sequence 1, without anything the attacker added.
4. Publish the affected package IDs, versions and hashes in an advisory, without collecting user data. Users decide whether to remove packages installed from the malicious catalog; the application never deletes local wallpapers automatically.

### Root key compromise

- Below threshold (for example one of three root keys): the remaining holders approve root `N+1`, which revokes the compromised root key and enrols a replacement. The revoked key does not count toward approval of that rotation.
- At or above threshold, or a 1-of-1 root: the namespace is lost. Recovery needs a new application release, shipped through the separate signed application path, that embeds a new root. Clients cannot and must not recover automatically.

## Stale offline metadata, rollback and freeze

- A client that cannot reach the catalog keeps its last accepted state. Once the catalog expires it stays browsable, but `authorize_install` refuses new installs (`metadata_not_fresh`). Installed wallpapers keep working.
- Rollback: a lower sequence for a catalog ID is refused, and so is different content at an accepted sequence. Catalog IDs retired by a rotation are refused (`unauthorized_catalog`).
- Freeze: an attacker or mirror that keeps serving an old but validly signed catalog can delay updates only until it expires (at most 31 days). After that the client reports stale metadata instead of trusting it.
- A client sees revocations only when it receives the newer trust root. Until then a revoked catalog key still verifies on that client; catalog expiry limits the exposure.

## Separation from application updates

Catalog packages and application binaries use different trust paths:

- Catalogs and trust roots are closed schemas with no field that can name a binary, installer or updater. Executable URLs are refused even when signed.
- Catalog and trust-root signatures use their own domains (`asciiwall-catalog-v1\0`, `asciiwall-trust-root-v1\0`). A signature over the same bytes made for an application-update manifest verifies as neither.
- Catalog keys are never application release keys. The application is updated by manual signed downloads under [binary versus library updates](supply-chain-and-updates.md#binary-versus-library-updates); automatic self-update is a separate future security feature.
- Package content stays declarative. After the catalog hash check, manifest validation still refuses executable asset declarations (SEC-007).

## Stated limitations

- **Not full TUF.** This is a signed catalog with threshold root rotation, key roles, revocation, bounded expiry and per-ID sequences. It has no separate snapshot or timestamp roles, delegations, consistent snapshots, catalog-signature thresholds, or protection against mixing several metadata files. Accepted risks are recorded here rather than implied away.
- **Signatures authenticate keys, not safe art.** A valid signature shows that a trusted key approved those bytes. It does not show that the artwork is licensed, appropriate or harmless; packages still go through archive, manifest, media and policy validation.
- **No immediate revocation offline.** An offline client cannot learn about a compromise until it receives a newer trust root. Expiry limits the exposure to one catalog lifetime.
- **Outages never disable checks.** A hosting, DNS, TLS-certificate or signing-service outage is a refresh error (for example `envelope_malformed` for a missing signature document). The verifier has no skip option, operators must not ship one, and installed wallpapers keep working with a precise message.

## Persisted trust state (LIBAPP-006)

`ascii_library::TrustStateStore` keeps the client's trust decisions in one versioned file, `catalog-trust-state.json`, in a directory the caller chooses. Keep that directory apart from catalog caches and package storage: the cache can be replaced or deleted at any time, and the file is what survives. No trust-state code reads a clock (callers pass `now`) or touches installed artwork.

Schema `schema_version` 1 (closed JSON, at most 2 MiB):

| Field | Meaning |
|---|---|
| `generation` | Commit counter. A write succeeds only if the file on disk still holds the generation the caller loaded. |
| `namespace` | Trust namespace; a file for another namespace is refused (`namespace_mismatch`). |
| `root_chain` | Rotations accepted after the application's pinned root, at most 8: each link holds the root bytes, its signature list and the `accepted_at` time it was verified at. |
| `accepted` | Per catalog ID, the highest accepted `sequence` and the SHA-256 of those exact bytes (at most 64 IDs). |
| `receipts`, `next_receipt_id` | Append-only audit log of advanced recovery actions (at most 256). |

Trust enters only from the application's pinned root (signed application release) or from a rotation approved by the root in force. `load(pinned)` re-derives the root by replaying the chain with `verify_rotation`, so a hand-edited or forged chain is `trust_state_corrupt`, never trusted. A newer application release that embeds a later root supersedes stored links at or below its version. A catalog cannot introduce a key: an unknown key ID is `unknown_key`, a reused key ID with another private key is `signature_invalid`, and a new key ID never changes any accepted sequence.

Rules enforced by the store:

- **Atomic writes.** Write a temporary file, `sync_all`, then rename over the old file. A crash leaves either the old or the new state; a leftover `.tmp` is ignored and replaced. Memory changes only after the write succeeded.
- **Rollback floor.** `commit_catalog` refuses a lower sequence (`rollback`) and different bytes at an accepted sequence (`sequence_reuse`); identical bytes are an idempotent no-op. Rotation keeps every accepted sequence.
- **No stale overwrite.** A snapshot loaded before another commit, or after the file was deleted, cannot write (`trust_state_conflict`), so a stale copy cannot lower the floor.
- **No silent reset.** Missing file means first run only. A corrupt, oversized or unknown-field file is `trust_state_corrupt`, a newer schema is `trust_state_version`, an I/O failure is `trust_state_io`; none is replaced automatically.

### Status

`CatalogStatus` is reported separately from signature trust: `fresh`, `stale` (past half of the validity window: refresh due, installs still allowed), `expired` (browsable with a warning; new remote installs blocked, `metadata_not_fresh`), `not_yet_published` (clock suspect; installs blocked), and for rejected or revoked metadata `rollback`, `revoked` and `unverified` (neither browsable nor installable). A key the current root revokes turns an already-cached catalog `revoked`. Warnings are fixed strings, never catalog text.

### Advanced recovery

Recovery is explicit, user-visible, scoped and receipted. `record_recovery` stores a `RecoveryReceipt` with a reason (8..=256 bytes, printable), one catalog ID the root authorizes, the root version and a window of at most 24 hours:

- `expired_metadata_install`: allow new installs from an already verified but expired catalog (offline or failed refresh).
- `clock_untrusted`: the same, and also for a verified catalog dated in the future.

A receipt only lets `LoadedTrust::authorize_install` accept a catalog that has already passed every signature, origin, hash, sequence and revocation check. It never disables signature or TLS validation, lowers the rollback floor, re-enables a revoked key or marks metadata current (`status` still says `expired`). There is deliberately no rollback-floor override: a frozen catalog ID is recovered by an authenticated root rotation to a new catalog ID, as in [Compromise](#catalog-key-compromise).

`reset_corrupt` is the one action that loses state: if the file is unreadable the floor is unknowable, so the damaged file is kept as `catalog-trust-state.json.corrupt`, a fresh state at the pinned root is written, and a `state_reset` receipt records the reason. It is never automatic, refuses a readable file, and refuses a newer-schema file (never a downgrade). After a reset, clients accept any validly signed sequence again, so operators should publish a new catalog ID after an incident.

Installed artwork is never changed by refresh, revocation, expiry, rotation or recovery: pinned wallpapers are not removed, disabled or replaced. An advisory may name affected hashes, but an offline client cannot prove currentness or learn of a revocation before it receives a newer root.

### Residual limits and emergency recovery

- This is not TUF: no snapshot or timestamp roles, delegations or consistent snapshots; freeze and offline-revocation exposure are bounded only by the 31-day catalog lifetime.
- The state file is trusted against accidental damage and replay, not a local attacker who can write it; deleting it while no process holds a snapshot looks like a first run. Protect it with the user profile's permissions.
- Root compromise at or above threshold needs a new signed application release embedding a new root; the client cannot recover on its own.
- Back up `catalog-trust-state.json` with the profile. To restore after loss, restore the backup (the floor and receipts return) rather than using `reset_corrupt`. If no backup exists, use `reset_corrupt`, then publish under a new catalog ID if rollback is a concern.
- Production private keys never appear in fixtures or code; tests use fixed-seed nonproduction keys in `org.asciiwall.nonproduction.*`. Release signing belongs to REL-001.

Evidence: `cargo test -p ascii-library --test catalog_trust lifecycle` and `... recovery` (Windows 11 x64), covering restart and cache deletion, key rotation, injected keys, forged and unauthorized rotations, freshness states, interrupted and failed writes, stale snapshots, receipts and corrupt-file reset. The manual "release rehearsal" step needs a published catalog host and human root holders, so it was not run; the automated nonproduction rehearsal above stands in for it, and macOS and Linux are out of scope (deferred by user decision).

## Recovery rehearsal record

Procedure: the SEC-008 test-plan scenario, automated with throwaway keys from fixed seeds in `org.asciiwall.nonproduction.rehearsal`. It uses no network access and no production secrets; "denied network" means no signature document arrives.

Command (Windows 11 x64, from the repository root), run on the SEC-008 branch with 7 of 7 tests passing:

```text
cargo test -p ascii-library --test catalog_rotation
```

| Step | Expected | Observed |
|---|---|---|
| Pinned root: below threshold, one key signing twice, catalog key as approver, mislabelled signer, production namespace, expired, issued in the future | Refused | `threshold_not_met`, `wrong_key_role`, `namespace_mismatch`, `root_expired`, `timestamp_order` |
| Root keys: RSA scheme, small-order key, short key, bad key ID, one ID or public key in two roles, revoked key still listed, bad thresholds, origin with a path or `http`, `updater_url` field, over-long lifetime, unknown namespace | Refused | `unsupported_scheme`, `invalid_trust_key`, `invalid_key_id`, `trust_root_invalid`, `invalid_url`, `trust_root_malformed`, `lifetime_too_long`, `invalid_namespace` |
| Catalog: reserialised or extended bytes; same bytes signed raw, as a trust root, or as an app update; unknown key; root key; RSA envelope | Refused | `signature_invalid`, `unknown_key`, `wrong_key_role`, `unsupported_scheme` |
| Lower sequence, reused sequence with other bytes, unlisted catalog ID, 90-day validity | Refused; state and library unchanged | `rollback`, `sequence_reuse`, `unauthorized_catalog`, `lifetime_too_long`; no mutation |
| Stale offline catalog and denied network | Installs blocked, installed wallpaper usable | `metadata_not_fresh`, `envelope_malformed`; library intact |
| Foreign origin, other port, foreign preview origin, `.exe`/`.msi`/`.ps1`/`.dll`/`.msixbundle` URLs, tampered or resized archive, unlisted package | Refused | `unauthorized_origin`, `executable_url`, `hash_mismatch`, `size_mismatch`, `not_in_catalog` |
| Before compromise: denied network; attacker signs under a trusted key ID | Refused; library usable | Error; `signature_invalid` |
| Catalog key stolen; attacker catalog at sequence `u64::MAX` accepted; honest catalog frozen out | Shows why the catalog ID must change | Accepted, then honest catalog `rollback` |
| Rotation signed by one old key plus a new key, a stolen catalog key, or a root key the successor revokes; a skipped version; a move to production | Refused | `threshold_not_met`, `root_version_not_sequential`, `namespace_mismatch` |
| Approved root v2 (revoke `catalog-1` and `root-c`, enrol `catalog-2` and `root-d`, new catalog ID) | Accepted | Accepted |
| After rotation: stolen-key catalog, old catalog ID, retired ID on a fresh client | Refused | `revoked_key`, `rollback`, `unauthorized_catalog` |
| Honest catalog under the new ID | Accepted; attacker entry gone; new install works | Accepted; trojan `not_in_catalog`; install succeeded; both wallpapers usable |
| Client still on root v1 | Cannot use the new key; stolen-key catalog stops authorizing installs at expiry | `unknown_key`; `allows_remote_install` false after 8 days |
| Expired root rotating to a fresh successor; expired successor; catalog under an expired root | Accept, refuse, refuse | Accepted, `root_expired`, `root_expired` |

Not run: a production key ceremony, hardware-token custody, a published catalog host, a real network or certificate outage, an application release that embeds a root. These belong to REL-001 and the LIBAPP catalog client work.
