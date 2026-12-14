# Package compatibility and migrations

## Independent versions

Track application SemVer, package-format version, scene version, clip binary version, catalog schema, settings/config version, and IPC version independently. Incrementing the app version does not automatically change every format.

A package can be syntactically valid but incompatible with the installed engine, disabled codec build, unavailable font feature, or current desktop capabilities. The library stores these states separately and explains them before Apply.

## Compatibility algorithm

Validate format first; compare engine minimum using a SemVer parser; resolve source-implied and declared engine features; validate scene/clip versions; confirm supported codecs and budgets; compute required/optional platform capabilities; then derive effective settings and fallbacks.

Unknown required feature means no activation. Unknown optional visual extension is not silently executed; v1's closed schema rejects unknown fields. A package using a new node kind must use the appropriate updated format/feature declaration, even if its metadata says it works on an old engine. The first such extension is scene version `1.1` with the `event-horizon` node and engine feature `scene-event-horizon-v1` (SCN-012): the node implies the feature, the manifest must also declare it, and a host lacking either the feature or scene 1.1 reports `feature-unknown` / `scene-version-unsupported` instead of activating. See [scene schema](scene-schema.md#scene-11-extension-event-horizon-scn-012). Scene `1.2` adds `event-horizon-v2` with feature `scene-event-horizon-v2` (SCN-013) under the same rules; see [Event Horizon v1 to v2](#event-horizon-v1-to-v2).

## Fallbacks

An optional static fallback can be displayed with user consent when live activation is incompatible. Import for storage is allowed independently from activation. Do not silently substitute a completely different wallpaper and call it success.

Missing pointer/window access should make optional effects pass through, not reject the entire scene. A package that truly requires interaction should say so and may be preview-only on a limited host.

## Implemented query (`ascii-package::compatibility`)

`evaluate_compatibility(facts, host, trust)` is a pure function over `PackageFacts` (derived from a validated manifest/scene by `PackageFacts::from_manifest`) and a `HostProfile` snapshot of what this build actually has enabled. It returns three distinct states plus typed reasons:

- **Stored validity**: `Valid` (package format understood) or `MetadataOnly` (newer package format; read-only metadata, no export, no fallback).
- **Activation**: `Live`, `PreviewOnly` (only when every failure is missing pointer interaction and the host opted in) or `Blocked`. Only `Live` can Apply.
- **Trust**: supplied by the caller's verification layer and echoed; a package cannot declare or raise it.

Reasons are evaluated in the documented order and have stable codes: `engine-version-invalid`, `engine-too-old`, `feature-unknown` (union of declared and source/scene-implied features), `package-format-unsupported`, `scene-version-unsupported`, `clip-version-unsupported`, `codec-disabled`, `font-unavailable`, `budget-exceeded`, `capability-required-unavailable`. Non-blocking notes are `optional-effect-pass-through` and `setting-capped`; a capped setting such as `grid.columns` is reported, never overwritten.

Limits: SemVer is parsed strictly (2.0.0 precedence, build metadata ignored). Package format, scene and clip binary versions are `major.minor` and supported per major up to a highest minor; anything newer is refused and `clip_parser_invocable` is false so no older parser sees a newer binary. Catalog schema, config and IPC versions are recorded in `HostProfile` but never compared with package versions. A capability missing from the host snapshot is `Unknown`, which is not support. Catalog freshness is not an input, so expired catalog metadata cannot disable installed artwork. Nothing is claimed about any platform: the host snapshot is supplied by the adapter that measured it, and macOS/Linux adapters are not part of this implementation.

### Engine host profile and desktop activation (INT-007)

`ascii_scene::engine_host_profile(app_version, HostSupport)` builds the `HostProfile` of what this build really executes. Its features are `scene-v1` plus every scene-registry extension feature whose node kind `activate_from_scene` maps to a generator (`ACTIVATABLE_EXTENSION_KINDS`: `event-horizon` gives `scene-event-horizon-v1`, `event-horizon-v2` gives `scene-event-horizon-v2`). `advertised_features_are_exactly_the_activatable_extensions` compares that list with `SCENE_EXTENSION_DESCRIPTORS`, so a new extension node cannot be advertised before it has an activation path, and `every_advertised_extension_really_activates_a_generator` activates each advertised kind. Scene document versions are probed from the shared validator (currently `1.0..=1.3`), package formats are the parser's, and source features, codecs, package fonts and capability feeds are added only by the host that plays them: the desktop's live path plays procedural scenes, so it adds none and an image, video or clip package stays blocked.

The Windows desktop uses this profile in two places:

- **Import.** The `.asciiwall` association handler (`asciiwall-desktop --inspect-package <file>`) imports with `ImportOptions::host` set, so the stored receipt carries an evaluated compatibility summary. The library's `org.asciiwall.library.event-horizon` 2.0.0 (features `scene-v1`, `scene-event-horizon-v2`) evaluates as `stored: valid`, `activation: live`; a package that also declares an unknown feature is `feature-unknown` and blocked.
- **Startup.** `library_scenes::scan` inspects at most 64 installed trees of the managed library. A package is offered only if its tree re-verifies against its import receipt, its manifest names a scene source that passes the shared validator again, the compatibility query reports `stored: valid, activation: live` against this host, its output node activates into a generator, and its id is a plain package id outside the built-in `scene.` namespace. Of two versions only the newest is offered. Anything else is not offered and the controls show one bounded line saying why (for example `example.future 1.0.0 is not offered: not compatible (feature-unknown)`). Safe mode scans nothing.

Offered library scenes are published to the desktop controller next to the built-ins, so `asciiwall wallpaper apply <package-id>` (and the gallery and editor pages) can apply them; a package that was not offered was never published, so the controller refuses it and the running scene does not change. A library scene plays its activated output node through `ascii_scene::LiveSource::Package` on every display's `LiveOutput`: the generator of its kind, with the document's own parameters and seed, re-laid out per monitor like a built-in. The last applied library scene is restored at the next launch while it is still offered. Packages imported while the desktop runs are offered from the next launch.

Verified by `cargo test -p ascii-scene --test host_profile`, `cargo test -p ascii-render --test package_live` (the package node renders cell for cell like its hand-configured generator, keeps its source through re-layout and scene switches, and every activatable node kind plays on its built-in family), and `cargo test -p asciiwall-windows --bin asciiwall-desktop` (`library_scene_tests`, `library_choice_tests`, and the controller test `a_published_library_scene_is_applied_and_an_unpublished_package_changes_nothing`). Offscreen: `cargo run -p ascii-render --example live_scene_gallery -- --out <dir> --scenes none --outputs 1920x1080@100 --seconds 3 --package-scene <low-power.json> --package-scene <scene.json>` with the library's `presets/low-power.json` and `scene.json` renders both on a 212 × 67 live grid with a round shadow and a continuous photon ring (inspected visually). Not verified: applying a library scene in a manual run of the desktop on a named Windows host.

`decide_fallback` returns `NotOffered`, `ConsentRequired` or `ShowStatic` (labelled `StaticFallbackNotLive`). A validated static image fallback is offered only when activation is not `Live`, and displayed only after explicit `FallbackConsent::Given`. Fallback display is never Apply and never reported as live success.

## Migration policy

Never mutate imported immutable bytes or rewrite a published version in place. Migrate into a new local derived variant, retain source hash/provenance, and validate the output. Preserve license and attribution files. Back up user overrides separately from package contents.

Migration cannot invent missing source media, reconstruct editable glyphs from baked video, or grant permissions. A destructive conversion requires an explanation and explicit action.

### Event Horizon v1 to v2

Scene `1.2` adds the `event-horizon-v2` node and the feature `scene-event-horizon-v2` (SCN-013). It is a new node kind, not a reinterpretation: a scene 1.1 package with `event-horizon` keeps rendering the v1 generator byte-for-byte, and a 1.1 document can be raised to 1.2 without changing its nodes. Moving a package to v2 is an explicit new package version: change `scene_version` to `1.2`, replace the node with `event-horizon-v2` and its thirteen parameters (there is no exact parameter mapping; v1's `disk_extent` in shadow radii and its two colours give way to `disk_inner`/`disk_outer` in gravitational radii and a blackbody `temperature`), declare `scene-event-horizon-v2` in `engine.features_required`, and regenerate previews and receipts. A host that supports only scene 1.1 or lacks the v2 feature reports `scene-version-unsupported` and/or `feature-unknown` and offers only the static fallback with consent; it never runs v1 in place of v2.

### Scene 1.2 to 1.3 (responsive layout)

Scene `1.3` (MON-004) adds only an optional top-level `layout` object (`fit`, `anchor`, ordered media-query `breakpoints` with numeric `<node-id>.<param>` overrides), and needs no engine feature. A 1.2 document is raised to 1.3 by changing `scene_version` alone and then renders byte-for-byte as before. Layout is opt-in on top of that. Older hosts report `scene-version-unsupported` for 1.3 and never drop `layout` silently, so a package that must still install on them keeps shipping a 1.2 variant. Field rules are in [scene schema](scene-schema.md#scene-13-declarative-responsive-layout-mon-004).

## Version conflict and rollback

Same ID/version/hash is the same package. Same ID/version/different hash is an integrity/provenance conflict. Different versions coexist until the user removes them. Assignments pin an exact installed version/hash; a catalog refresh never silently changes running artwork.

Rolling back the engine may make a package or config unsupported. Read-only inspection and static export should remain possible where safe, but never pretend an old parser understands a newer binary format.

### Implementation status (PKG-011)

`ascii_package::migrate_installed` implements this policy for the draft format. The registry (`MigrationRegistry::draft()`) lists supported versions per independent axis (package format `1.0`; scenes `1.0` to `1.3`; no clip version, since the draft defines none) and defines **no historical transforms**. The only pathway is the identity derivation of a supported installed package into a new local variant:

- the base tree is only read, after `verify_installed`; the variant gets version `<base>-migrated.<base-sha12>`, a manifest `provenance` with the exact base id, version, archive SHA-256 and a change note, and is installed through the normal importer, so it appears only after full validation;
- assets and license files keep their bytes and hashes; the receipt lists unchanged and changed files and the derived license inventory;
- user overrides are backed up to `<library>/migrations/backups/<base-sha>/` before anything else and carried over beside the receipt, never inside the package;
- a failed or cancelled run leaves no variant, keeps the base and the override backup, and reports whether the base still verifies; the migration never touches assignments or the caller's exact pin;
- an unsupported version (newer, older with no transform, or malformed) returns `migrate.unsupported` naming the axis and found/supported versions; `BakedToEditable` returns `migrate.destructive`. Neither rewrites a version string or fabricates data.

Real transforms are added only with fixtures for a defined source format. Evidence: `cargo test -p ascii-package --test package_migrations -- --nocapture`.

## Format-freeze gate

Freeze v1 only after at least one valid example of each source kind, malformed-package fixtures, deterministic pack tests, Windows/macOS/Linux path tests, clean-machine import, and library catalog verification agree. This document set supplies draft schemas/examples; implementation conformance remains future work.

### Freeze-gate status (PKG-012)

The v1 freeze is **not granted**; the format stays draft. Evidence gathered so far, by gate item:

| Gate item | Status | Evidence |
|---|---|---|
| Valid example of each source kind | Met for the portable importer: scene, image, ascii-clip install and re-verify with the in-process decoders. Video and rendered-video are accepted only with a scripted stand-in worker because no native video decoder exists. | `crates/ascii-package/tests/package_conformance.rs`, matrix `tests/fixtures/conformance/matrix.json` |
| Malformed-package fixtures | Met for all 25 published negative rows: expected typed code, stage and no side effects are asserted per case. | same test; actual results in `docs/package/conformance-evidence/windows-x86_64.json` |
| Deterministic pack tests | Met for scene, image and ascii-clip (byte-identical archives, pinned digests). Video kinds are not packed: `pack` validates with the default importer, which cannot decode video. | `packer_is_deterministic_and_the_importer_agrees_for_portable_kinds` |
| Windows path tests | Met on Windows 11 x64 (this run). | evidence file |
| macOS and Linux path tests | Not run. Deferred by user decision; the freeze cannot be granted without them. | none |
| Clean-machine import | Not run on a separate machine. In-process import from archive bytes alone, with no creator paths or network use, passes. | `pack_is_byte_reproducible_and_validated_for_each_source_kind` |
| Library catalog verification against final artifacts | Partial. `cargo test -p ascii-library --test catalog_trust` (27 tests, Windows) verifies signed-catalog agreement with the documentation manifest bytes using test-only keys. No catalog has been verified against final release archives. | `crates/ascii-library/tests/catalog_trust.rs` |
| Independent validator agreement | Importer accepts every packer output; importer and packer share crate code, so this is not a second implementation. | conformance test |

Observed behavior that the gate records rather than hides:

- An unknown required engine feature does not reject the archive at import. It is stored import-only and the compatibility report blocks activation.
- The importer does not run capability inference. A click node without a declared `pointer-buttons` capability installs, and `validate_scene_semantics` rejects it with `InvalidCapability` before activation.
- Resolved: the documentation manifest example (and `crates/ascii-package/tests/fixtures/manifest.json`) now declares both `pointer-buttons` and `pointer-position`, the capabilities its click-ripple node consumes, so it passes `validate_scene_semantics` as published. The scene and license fixture hashes are unchanged.

