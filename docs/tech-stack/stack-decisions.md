# Technology stack and alternatives

## Recommended stack

| Area | Proposed choice | Reason and boundary |
| --- | --- | --- |
| Language/build | Rust, Cargo workspace | One core for app, CLI, tooling, and renderer |
| GPU abstraction | `wgpu` + first-party WGSL | Glyph instancing, compositing, later measured compute acceleration |
| Settings UI | Tauri 2 (`tauri`, `@tauri-apps/cli`, `@tauri-apps/api`) with TypeScript, Vite, React and plain CSS variables/CSS Modules in WebView2 | Separate on-demand settings app (`apps/asciiwall`); the always-on daemon carries no UI ([ADR 0005](../decisions/0005-daemon-and-tauri-settings-app.md), [app design](../ui/app-design.md)) |
| Wallpaper daemon | Rust, Win32 (`windows-sys`), `wgpu` | `apps/daemon`: renders the wallpaper, owns the tray, schedules, serves `ascii-ipc`; hard CPU/RAM budgets |
| Ordinary windows | Tauri (settings app); raw Win32 (daemon surfaces, CLI preview window) | `winit` is no longer planned for UI windows |
| Font masks | `fontdue` | Deterministic glyph rasterization for a restricted monospace repertoire |
| Raster codecs | `image` with selected features | Local input/output, explicit decoder limits |
| Video codecs | FFmpeg behind `Decoder` abstraction | Mature demux/codec support; conversion stays our Rust code |
| FFmpeg binding | Direct `ffmpeg-sys-next =9.1.1` confined to `ascii-media` on x86_64 Windows MSVC; no high-level wrapper adopted | PRJ-002 comparison in [dependency selection](dependency-selection-and-version-policy.md#prj-002-ffmpeg-binding-comparison); `ffmpeg-the-third` targets FFmpeg 9.0, native build is 9.1; replaceable via `Decoder` |
| CPU work | `rayon` with explicit pool size | Parallel independent cells/tiles; not uncontrolled nested pools |
| Queues | `crossbeam-channel` or equivalent bounded channels | Backpressure and generation-aware cancellation |
| Settings | `serde`, `toml`, `serde_json` | Human-readable local config and portable package contracts |
| Schema checks | `jsonschema` or equivalent reviewed validator | Strict bundled schemas; no remote `$ref` resolution |
| Packages | `zip`, SHA-256 implementation, optional `zstd` for clips | Safe archive transport and deterministic content identity |
| CLI | `clap` | Explicit subcommands and machine-readable output |
| Errors/logs | `thiserror`, `tracing` | Typed failures and redacted structured diagnostics |
| File dialogs | `rfd` | Native user-mediated local file selection |
| Tray | `Shell_NotifyIconW` in the daemon (Windows) | Always-visible daemon icon; not the only control entry point (relaunch and CLI work without it) |
| Windows APIs | `windows` | Win32, DWM, display, input, shell metadata |
| macOS APIs | `objc2`, `objc2-app-kit`, CoreGraphics bindings | Main-thread AppKit and carefully scoped native observation |
| X11 | `x11rb` | X connection, properties, supported extension observation |
| Wayland | `wayland-client`, `smithay-client-toolkit` | Native protocol negotiation and layer-shell surfaces |
| Local paths | `directories` or equivalent | Per-user config/data/cache locations |
| Tests | Rust tests, `proptest`, `criterion`, `cargo-fuzz` | Invariants, benchmarks, malformed-input coverage |
| CI/tooling | GitHub Actions + Rust `xtask` | Reusable release and library validation pipeline |

Superseded by ADR 0005: the earlier graphics/UI family (`egui`/`egui-wgpu`/`egui-winit` 0.37, `wgpu` 30, `winit` 0.30, `raw-window-handle` 0.6) keeps only its historical compile-only compatibility record in [dependency selection](dependency-selection-and-version-policy.md#prj-002-graphicsui-family-compatibility-record); it is not yet a workspace dependency. These are proposed dependencies, not an already compiled bill of materials. The core graphics, font, image, and native-toolkit choices have documented capabilities. [S24](../research/source-register.md#s24) [S25](../research/source-register.md#s25) [S26](../research/source-register.md#s26) [S27](../research/source-register.md#s27) [S23](../research/source-register.md#s23) [S52](../research/source-register.md#s52)

## Alternatives considered

**Tauri control UI (selected, 2026-12-15):** originally rejected here because it adds a web stack. The user decision recorded in [ADR 0005](../decisions/0005-daemon-and-tauri-settings-app.md) reverses that: the always-on daemon must stay tiny, so the settings UI moves into a separate on-demand Tauri 2 app with a local-only WebView2 (strict CSP, no remote content). Wallpaper surfaces and conversion stay native Rust. A remote-web UI is still not part of the plan.

**`egui` settings UI (superseded):** selected on paper but never built; superseded by ADR 0005 because it would keep UI code resident in, or loadable into, the always-on process and offers a lower design ceiling for the requested product look.

**Electron control UI:** rejected; it bundles Chromium and Node, enlarging footprint and attack surface compared with Tauri on the system WebView2.

**Bevy or another general game engine:** useful for broad scene/game functionality, but larger than the initial cell-grid renderer needs. Reconsider only if 3D scene authoring becomes a dominant requirement; do not rebuild a general-purpose game engine accidentally.

**CPU-only drawing:** valuable for deterministic PNG/text export and a reduced static fallback, but not the main high-resolution animated path. A software adapter is not guaranteed on every machine, so provide an explicit CPU rasterizer for static exports rather than relying on a magical GPU fallback.

**Platform-native video decoders everywhere:** potentially efficient, but adds multiple decoding and color/timing paths before the product is stable. Start with a pinned FFmpeg adapter, then evaluate hardware-assisted/native decode on measured workloads.

## Native integration caveats

The Linux tray can require a particular backend and host support; it cannot be assumed to appear merely because the binary links. Keep Open Settings and Stop available through the application launcher and CLI. macOS native objects and menu integration must obey main-thread requirements. [S51](../research/source-register.md#s51) [S52](../research/source-register.md#s52)

The application may use small QML/GJS/native bridge components for desktop integration. 'Rust engine' does not require pretending that every desktop-shell plugin is naturally pure Rust.
