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

`decide_fallback` returns `NotOffered`, `ConsentRequired` or `ShowStatic` (labelled `StaticFallbackNotLive`). A validated static image fallback is offered only when activation is not `Live`, and displayed only after explicit `FallbackConsent::Given`. Fallback display is never Apply and never reported as live success.

## Migration policy

Never mutate imported immutable bytes or rewrite a published version in place. Migrate into a new local derived variant, retain source hash/provenance, and validate the output. Preserve license and attribution files. Back up user overrides separately from package contents.

Migration cannot invent missing source media, reconstruct editable glyphs from baked video, or grant permissions. A destructive conversion requires an explanation and explicit action.

### Event Horizon v1 to v2

Scene `1.2` adds the `event-horizon-v2` node and the feature `scene-event-horizon-v2` (SCN-013). It is a new node kind, not a reinterpretation: a scene 1.1 package with `event-horizon` keeps rendering the v1 generator byte-for-byte, and a 1.1 document can be raised to 1.2 without changing its nodes. Moving a package to v2 is an explicit new package version: change `scene_version` to `1.2`, replace the node with `event-horizon-v2` and its thirteen parameters (there is no exact parameter mapping; v1's `disk_extent` in shadow radii and its two colours give way to `disk_inner`/`disk_outer` in gravitational radii and a blackbody `temperature`), declare `scene-event-horizon-v2` in `engine.features_required`, and regenerate previews and receipts. A host that supports only scene 1.1 or lacks the v2 feature reports `scene-version-unsupported` and/or `feature-unknown` and offers only the static fallback with consent; it never runs v1 in place of v2.

## Version conflict and rollback

Same ID/version/hash is the same package. Same ID/version/different hash is an integrity/provenance conflict. Different versions coexist until the user removes them. Assignments pin an exact installed version/hash; a catalog refresh never silently changes running artwork.

Rolling back the engine may make a package or config unsupported. Read-only inspection and static export should remain possible where safe, but never pretend an old parser understands a newer binary format.

## Format-freeze gate

Freeze v1 only after at least one valid example of each source kind, malformed-package fixtures, deterministic pack tests, Windows/macOS/Linux path tests, clean-machine import, and library catalog verification agree. This document set supplies draft schemas/examples; implementation conformance remains future work.
