# Crate boundaries and dependency contracts

| Crate | Owns | Must not own |
| --- | --- | --- |
| `ascii-core` | frame ids, packed colors, grid invariants, timestamps | I/O, native hooks, global singletons |
| `ascii-program` | scene 1.4 program IR, style tables, static limits, opcode and intrinsic tables (data only) | interpreters of package text, JavaScript, Wasm, native code or source strings |
| `ascii-author` | TypeScript and CSS authoring front ends: oxc parsing, the TS subset checker, typed HIR, SDK surface registry, the in-house CSS tokenizer, parser, selectors, cascade and value lowering to style tables (SDK-003), coded diagnostics; linked only by the CLI | runtime execution of source, engine or desktop linkage, any network or file I/O |
| `ascii-convert` | preprocessing, glyph descriptors, matching, temporal state | FFmpeg setup, windows, user permissions |
| `ascii-media` | demux/decode abstraction, orientation/color metadata | wallpaper placement, artwork algorithms |
| `ascii-render` | atlas, GPU resources, render plans, offscreen export | file browsing, arbitrary scripts, policy decisions |
| `ascii-scene` | typed nodes, deterministic simulation, effect ordering | direct OS reads or networking |
| `ascii-runtime` | clocks, queues, budgets, pause reasons, task cancellation | app-specific UI widgets |
| `ascii-platform` | surfaces, monitor topology, permitted event sources | package parsing or source conversion |
| `ascii-package` | manifests, safe archives, compatibility, transactions | shell execution or automatic permission grants |
| `ascii-library` | install registry, static catalog, attribution | core rendering or hidden telemetry |
| `ascii-config` | defaults, schema, validation, provenance | policy bypasses or host detection |
| `ascii-ipc` | versioned messages, authenticated local channel helpers | trust in arbitrary peer-provided paths |
| `ascii-ui` | controls, user flows, accessible feedback | alternate copies of conversion algorithms |

## Public interface design

Use opaque IDs for installed packages, monitors, resources, and running sessions. Avoid exposing raw native handles beyond the narrow unsafe adapter boundary. Native surface handles must carry an owner whose lifetime outlives the GPU surface. Dropping a raw handle while the renderer still refers to it is a correctness failure, not an acceptable recoverable event.

Converters accept borrowed normalized image views and reusable scratch buffers. They return structured errors and cancellation progress. A reusable engine does not call `process::exit`, open dialogs, or log user filenames by default. Resource limits are explicit inputs, not hidden constants scattered across codecs.

Separate `SourceCapabilities` from `PlatformCapabilities`. A Windows host might supply global pointer observation while a baked video still cannot change its character grid. Conversely an editable scene might support a window-collision node but run on a host without window geometry; that node needs a fallback.

## API evolution

Keep internal Rust types flexible before the first stable library release. The package schema and CLI machine-readable output are separate compatibility surfaces with explicit versions. Avoid promising stable Rust ABI between separately compiled plugins. First-party adapters are built together with the engine; external code plugins are not part of the stable package contract.

## Testing boundaries

Each crate has unit tests for its invariants. Contract tests ensure fake and real decoders present consistent timestamps, platform adapters express unavailable data as unavailable, and package validation is identical in UI and CLI. A test-only deterministic clock and PRNG source make scene tests reproducible without patching production algorithms.

## Enforced engine boundaries

These rules are checked by `cargo test --test engine_boundaries` (`tests/contracts/engine_boundaries.rs`):

- The internal dependency graph must match the table above. `ascii-core` has no dependencies, and no crate depends on a platform host, UI or authoring crate (`ascii-platform`, `ascii-ui`, `ascii-author`). A new crate must be added to the table and the contract before it lands.
- `ascii-scene` may additionally depend on `ascii-package` (scene graph validation), `ascii-config` (registered setting scopes) and `ascii-program` (style tables evaluated on the viewport layer, SDK-003); none reaches a host or UI crate.
- `ascii-package` may additionally depend on `ascii-media` (restricted-worker resource validation and install, PKG-007) and `ascii-program` (scene 1.4 program sections, SDK-001).
- `ascii-runtime` may additionally depend on `ascii-scene` to plan responsive per-output grids on the scene viewport layer (MON-004).
- `ascii-library` may additionally depend on `ascii-core` for the shared release-conflict rule (`PackageRelease::conflict_with`, QA-114).
- `ascii-author` depends only on `ascii-program` among workspace crates and is a leaf like the host and UI crates: no crate depends on it, and only `apps/cli` links it. Its exact-pinned oxc stack therefore never reaches an engine crate or the desktop app; `tests/security/offline_privacy.rs` checks the same confinement over `Cargo.lock` (SDK-006).
- `ascii-program` depends only on `ascii-core`. It holds the scene 1.4 program data model as data: no interpreter of package text exists anywhere (SEC-007); the SDK-002 verifier and VM live in the same crate.
- Every `ascii-core` source is scanned for filesystem, process, environment, thread and network I/O, FFI and native handles, platform `cfg` gates, and UI/GPU/codec crates; `unsafe` code is forbidden at the crate root. Media fixtures under `assets/`, `fixtures/` and `crates/` stay at or below 512 KiB, so large artwork lives outside the engine tree.
- `python scripts/feature-subsets.py audit` checks the named feature subsets (core-only, image, video, native-host, catalog, profiling) with `cargo tree`; see [feature subsets](../development.md#named-feature-subsets).
- `ascii-core`, `ascii-convert`, `ascii-scene`, and `ascii-render` never call `process::exit`, read process environment or arguments, or open dialogs. `ascii-media` is exempt only because it owns the isolated video worker child process.
- `ascii_core::context::FrameContext` is the only way time, seed, settings generation, and input/window signals reach rendering. It holds a monotonic instant, a nonzero fixed step, a seed, a settings `Generation`, and an `InputSnapshot` whose signals are `Observation`s, so missing data keeps its `MissingReason` instead of becoming an origin point or empty list. Window observations are bounded by `MAX_WINDOW_SNAPSHOTS`.
- `SourceCapabilities` (what a source can do) and `PlatformCapabilities` (what a host can provide) are separate types sharing only the `Availability` vocabulary. `ResourceId` and `SessionId` join `PackageId` and `MonitorId` as opaque identities; none is a native handle.
- `PresentationTarget` (native wallpaper, preview, offscreen, static fallback) and `PresenterKind` (shared wgpu or shell-native) select only the final presentation step. A shell-native presenter consumes the same conversion, timing, and settings output; it does not fork them.
- Rust API types stay internal and flexible. The package schema and CLI machine-readable output are versioned separately; there is no stable plugin ABI.

`ascii-ui` may depend only on `ascii-config`, `ascii-convert`, `ascii-core`, `ascii-render` and `ascii-scene`. The engine crates are there so the UIX-003 preview can reuse the shared conversion, render-plan and scene code instead of copying it. Host capability records reach the crate as `ascii_ui::capability::HostCapabilities` facts mapped by the application. The UI stays a leaf, never depends on `ascii-platform`, and its preview code cannot request OS observation.

`ascii-render` may depend only on `ascii-core`, `ascii-convert`, `ascii-media` and `ascii-package`. The media crate supplies the encoder capability model and encode types the bounded video export pipeline (VID-013) drives. The package crate owns `.asciiwall` planning, the deterministic archive writer and import validation, which `PackageExportProducer` runs inside the export transaction (VID-014 with PKG-009/PKG-010) instead of keeping a second packer; render never reaches the host crate.

Still open: platform-specific presenters (Plasma, GNOME) and the CLI/preview consumers are covered by later tickets; the contract uses a fake platform adapter and a fake engine until those exist.
