# Static catalog schema and trust model

## Backend-free distribution

A catalog is a static JSON file plus a detached signature, distributed with release assets or static hosting. The app does not require a hosted API, user account, database server, analytics endpoint, or search backend. Search/filter runs locally after an explicit catalog download.

Online catalog access is optional and off by default. Local packages and cached metadata continue working with the network blocked. Hosting a public static file still uses external infrastructure; 'no backend' does not mean downloads occur without a network host.

## Catalog schema

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "urn:asciiwall:schema:catalog:1.0",
  "title": "AsciiWall draft static catalog 1.0",
  "type": "object",
  "properties": {
    "catalog_version": {
      "const": "1.0"
    },
    "catalog_id": {
      "type": "string",
      "minLength": 1,
      "maxLength": 120
    },
    "sequence": {
      "type": "integer",
      "minimum": 1
    },
    "published_at": {
      "type": "string",
      "format": "date-time"
    },
    "expires_at": {
      "type": "string",
      "format": "date-time"
    },
    "entries": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "id": {
            "type": "string",
            "minLength": 1,
            "maxLength": 120
          },
          "version": {
            "type": "string",
            "minLength": 1,
            "maxLength": 80
          },
          "name": {
            "type": "string",
            "minLength": 1,
            "maxLength": 120
          },
          "summary": {
            "type": "string",
            "minLength": 1,
            "maxLength": 300
          },
          "source_kind": {
            "enum": [
              "scene",
              "image",
              "video",
              "ascii-clip",
              "rendered-video"
            ]
          },
          "license": {
            "type": "string",
            "minLength": 1,
            "maxLength": 120
          },
          "authors": {
            "type": "array",
            "items": {
              "type": "string",
              "minLength": 1,
              "maxLength": 120
            },
            "maxItems": 16,
            "minItems": 1
          },
          "tags": {
            "type": "array",
            "items": {
              "type": "string",
              "minLength": 1,
              "maxLength": 40
            },
            "maxItems": 16,
            "minItems": 0
          },
          "engine_min_version": {
            "type": "string",
            "minLength": 1,
            "maxLength": 80
          },
          "features_required": {
            "type": "array",
            "items": {
              "type": "string",
              "minLength": 1,
              "maxLength": 80
            },
            "maxItems": 32,
            "minItems": 0
          },
          "capabilities_required": {
            "type": "array",
            "items": {
              "type": "string",
              "minLength": 1,
              "maxLength": 80
            },
            "maxItems": 16,
            "minItems": 0
          },
          "capabilities_optional": {
            "type": "array",
            "items": {
              "type": "string",
              "minLength": 1,
              "maxLength": 80
            },
            "maxItems": 16,
            "minItems": 0
          },
          "package": {
            "type": "object",
            "properties": {
              "url": {
                "type": "string",
                "pattern": "^https://",
                "maxLength": 2048
              },
              "sha256": {
                "type": "string",
                "pattern": "^[a-f0-9]{64}$"
              },
              "size": {
                "type": "integer",
                "minimum": 1,
                "maximum": 1073741824
              }
            },
            "required": [
              "url",
              "sha256",
              "size"
            ],
            "additionalProperties": false
          },
          "preview": {
            "type": "object",
            "properties": {
              "url": {
                "type": "string",
                "pattern": "^https://",
                "maxLength": 2048
              },
              "sha256": {
                "type": "string",
                "pattern": "^[a-f0-9]{64}$"
              },
              "size": {
                "type": "integer",
                "minimum": 1,
                "maximum": 1073741824
              }
            },
            "required": [
              "url",
              "sha256",
              "size"
            ],
            "additionalProperties": false
          }
        },
        "required": [
          "id",
          "version",
          "name",
          "summary",
          "source_kind",
          "license",
          "authors",
          "tags",
          "engine_min_version",
          "features_required",
          "capabilities_required",
          "capabilities_optional",
          "package"
        ],
        "additionalProperties": false
      },
      "maxItems": 10000,
      "minItems": 0
    }
  },
  "required": [
    "catalog_version",
    "catalog_id",
    "sequence",
    "published_at",
    "expires_at",
    "entries"
  ],
  "additionalProperties": false
}
```

## Illustrative catalog

The URL below deliberately uses `example.invalid`; the hash and size are illustrative placeholders for an unpublished archive. It is schema-valid but is not a real download or a verified release receipt. Production catalogs must derive every package/preview hash and size from actual final artifacts.

```json
{
  "catalog_version": "1.0",
  "catalog_id": "org.asciiwall.community",
  "sequence": 1,
  "published_at": "2026-11-11T00:00:00Z",
  "expires_at": "2026-12-11T00:00:00Z",
  "entries": [
    {
      "id": "org.asciiwall.examples.matrix-rain",
      "version": "1.0.0",
      "name": "Matrix Rain - Documentation Fixture",
      "summary": "A proposed built-in rain scene with optional passive click ripples; not a published wallpaper.",
      "source_kind": "scene",
      "license": "CC0-1.0",
      "authors": [
        "AsciiWall documentation example"
      ],
      "tags": [
        "procedural",
        "rain",
        "monochrome"
      ],
      "engine_min_version": "0.1.0",
      "features_required": [
        "scene-v1"
      ],
      "capabilities_required": [],
      "capabilities_optional": [
        "pointer-buttons",
        "pointer-position"
      ],
      "package": {
        "url": "https://example.invalid/asciiwall/matrix-rain-1.0.0.asciiwall",
        "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "size": 4096
      }
    }
  ]
}
```

## Semantic checks

Bound the catalog file to 16 MiB before parsing. Validate timestamps as real UTC instants with expiration after publication; check unique ID/version pairs; parse SemVer; validate tag/ID syntax using package rules; validate package source-kind/feature consistency. Remote metadata is not proof the actual package matches; revalidate its manifest after download.

Restrict downloads to administrator/user-approved HTTPS origins. Validate every redirect, forbid URL userinfo, local/private-network targets for the built-in remote catalog, and enforce size/time budgets. A catalog cannot add arbitrary endpoints, executable update channels, or local paths. Do not fetch previews automatically before network consent.

## Signature profile

Proposed v1 detached envelope: fixed scheme `ed25519`, a trusted `key_id`, and a Base64-encoded 64-byte signature. Sign the exact UTF-8 catalog bytes prefixed by the ASCII domain separator `asciiwall-catalog-v1` followed by one zero byte. Do not reserialize JSON before verification. Parse an envelope with strict byte/field limits and verify using a reviewed implementation with strict validation. [S60](../research/source-register.md#s60)

Trusted public keys arrive with a signed application release or an explicit user trust action, never from an unsigned catalog that vouches for itself. Store the highest accepted sequence for each trusted catalog to detect ordinary rollback. Define key rotation/revocation before public launch; it requires authenticated trust-root updates, not just a new key name in the same catalog.

This simple signed catalog is not a full TUF implementation and does not solve every compromise/freeze attack. [S44](../research/source-register.md#s44) An offline client cannot prove its cached catalog is current. Expired metadata may remain browsable with a warning; new remote installation is blocked until a fresh trusted catalog or explicit advanced recovery action. Installed local artwork remains usable.

## Implemented verifier (LIBAPP-004)

`ascii-library::verify_catalog(bytes, &Envelope, &TrustStore) -> Result<TrustedCatalog, Error>` implements the signature profile and semantic checks above as a pure, offline verifier. Verification has no network, clock or filesystem dependency; downloading is LIBAPP-005 and trust-state persistence/recovery is LIBAPP-006 ([persisted state](../security/catalog-key-operations.md#persisted-trust-state-libapp-006)). Only the verifier exists: no downloader, no installer and no catalog client are implemented, and verification never installs or changes active artwork.

**Order of checks.** (1) catalog bytes at most 16 MiB (inclusive; checked before anything else); (2) envelope fields; (3) trusted `key_id` lookup; (4) strict Ed25519 (`verify_strict`) over `asciiwall-catalog-v1\0 || exact bytes`, never reserialized; (5) only then UTF-8, JSON depth, parsing and schema/semantic validation; (6) rollback check against the accepted sequence held in the in-memory `TrustStore`.

**Implementation-choice limits (the schema does not define them).** Envelope document at most 1024 bytes; fields `scheme` (fixed `ed25519`), `key_id` (1..=64 bytes of `[a-z0-9._-]`) and `signature` (canonical padded standard Base64 of exactly 64 bytes); unknown or duplicate envelope fields reject. Catalog JSON depth at most 8. Duplicate and unknown JSON keys reject at every level. Weak (small-order) trust keys are refused when added to a `TrustStore`.

**Semantics enforced beyond the JSON Schema.** Timestamps are strict `YYYY-MM-DDTHH:MM:SS[.f]Z` real UTC instants (no offsets, no leap seconds); `expires_at` must be after `published_at`. At most 10,000 entries (inclusive). Entry `id` uses package ID syntax, `version` and `engine_min_version` parse as SemVer, tags and features/capabilities follow the manifest patterns and must be unique, and a capability cannot be both required and optional. `(id, version)` is unique ignoring SemVer build metadata. Source/feature consistency (an implementation choice, since no feature registry exists yet): `scene-v1` must be in `features_required` exactly when `source_kind` is `scene`. URLs must be `https://` with a host, no userinfo, whitespace, control characters or backslashes, and at most 2048 bytes; private-network and redirect policy remain the downloader's duty. Text fields reject control characters. Error values carry a stable code, a JSON-path location and a fixed message; untrusted text is never echoed.

**Trust versus freshness.** `verify_catalog` decides cryptographic trust and rollback (`Rollback` when `sequence` is lower than the accepted sequence for that `catalog_id`; an equal sequence is accepted). `TrustedCatalog::freshness(now)` is a separate decision (`Fresh`, `Expired`, `NotYetPublished`) taking the caller's clock; `allows_remote_install` is true only when fresh. Expired metadata stays browsable.

**Metadata is not proof.** `CatalogEntry::check_manifest_agreement` compares the signed entry with the actual downloaded `ascii_package::Manifest` (id, version, name, summary, license, source kind, engine minimum, authors, tags, features, capabilities); any difference returns `manifest_mismatch` and must block remote installation. The `example.invalid` and repeated-`a` hash entry of the illustrative catalog is flagged by `is_documentation_placeholder` and excluded from `Catalog::installable_entries`.

**Limitations.** The signature authenticates the chosen bytes, not artwork quality, legal rights or absence of decoder bugs. This is not TUF. `verify_catalog` alone has no key rotation, revocation or trust-root updates; SEC-008 adds them in `verify_catalog_with_root` (threshold-signed trust roots, separate root and catalog key roles, revocation, allowed catalog IDs and origins, sequence-reuse and lifetime limits). See [catalog key operations](../security/catalog-key-operations.md). Tests use generated test-only keys; no signing evidence from a production key exists.

## Implemented downloader (LIBAPP-005)

`ascii-library::Downloader` (module `download`, cargo feature `online-catalog`, **off by default**) owns the network-to-temporary-file boundary only. Without the feature the crate has no download code and no extra dependency; `cargo build -p ascii-library --no-default-features` is the network-disabled core build. Nothing in the library, packages, decoders or scenes calls the downloader. Tests: `cargo test -p ascii-library --test catalog_download --features online-catalog` (in-memory fixture origin; a typed `TransportError::Tls` stands in for certificate failure) and the `offline_*` test in `catalog_trust`.

- **Consent.** `ConsentPrompt::for_package` / `for_preview` / `for_catalog` carry the destination HTTPS origin, size, claimed authors, license, required features, the signing key as trust basis and the connection-metadata disclosure (`NETWORK_DISCLOSURE`). Only `ConsentPrompt::approve` mints a `Consent`, bound to one exact URL and kind; a downloader call without matching consent makes zero requests and zero DNS lookups. Previews and author links are never fetched automatically.
- **Origin policy.** Only origins in the pinned `TrustRoot` (`allowed_origins`) are contacted, parsed (not prefix-matched), no userinfo. Before every request, every redirect hop and every retry the host is re-resolved and **all** answers must be public (loopback, RFC1918, link-local, CGNAT, multicast, ULA, v4-mapped private are rejected); the transport connects to the validated address. Redirects are limited to three, absolute `https://` or absolute-path only, and an unapproved target is rejected (no approval UI in this slice).
- **Bounds.** Metadata 16 MiB, package at most the declared size and 1 GiB, preview at most 8 MiB (declared sizes above budget refuse before any request); a downloaded preview must also be a PNG or JPEG whose header (read with `inspect_preview`, no decoding) stays within the decoded-image budget of 4096 x 4096 pixels and 8192 per side (`DownloadPolicy::max_preview_decoded_pixels` can only lower it), otherwise it is removed from the cache and rejected with `preview_rejected`; a body is never written past the expected size (chunked overflow stops at the cap); Content-Length must equal the signed size; at most 3 attempts (configurable 1..=5), bounded redirects, per-request connect/read timeouts, an overall deadline and a concurrency limit. `CancelToken` is checked between reads.
- **Verification.** Exact counted size and whole-file SHA-256 against the signed entry before a file is finalized; HTML content types are rejected; mismatches finalize nothing. A verified file is still untrusted: callers must run the package importer (PKG-008) and `check_manifest_agreement`.
- **Resume and cache.** Resume only with a strong ETag, `Range`/`If-Range`, a matching `Content-Range` start and total; otherwise restart from zero. Temporaries are `create_new` `*.part` files removed on every failure/cancel path; finalized files are `<sha256>.bin` (atomic rename) with a `.json` record (origin, trust key, fetch time, size, hash). A verified cache hit needs no request. Failures never touch the trust state, local index or installed packages; refresh never applies or updates pins.

**Limitations (remaining).** No HTTPS client is shipped: `Transport` is a port and the certificate-validating production implementation (which must satisfy the policy in [privacy and network policy](../security/privacy-and-network-policy.md)) is future work, so no real-TLS or firewall-denied run exists. Redirects to an unapproved origin are rejected outright (the strict policy the plan allows); there is no approval UI for them. Per-user temporary-file ACL hardening is not implemented. macOS and Linux are deferred by user decision.
