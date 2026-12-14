# Procedural scene system

## Scene contract

`SceneGenerator` is a sealed first-party execution contract driven by generic `SceneRuntime<G>`. It exposes the versioned descriptor and node ID, checked scratch sizing, reservation-permitted preparation, bounded fixed-step updates, and rendering into caller-owned character storage. Each update receives validated parameters, fixed-step context, dimensions, and capability-filtered approved snapshots. The crate must not open files, query native/OS state, access the network, or evaluate package code.

Generator descriptors declare a local parameter schema/version, limits, supported signals, reduced-motion policy, export support, presets, and a logical resource estimate. Runtime construction reserves checked resources before calling generator preparation; updates and rendering reuse owned buffers without per-step allocation. The crate exposes the runtime contract, not a consumer: this repository has no wallpaper, thumbnail, application-preview, or native-surface consumer, so those integrations are not claimed.

## Initial generator families

| Family | Output | Core controls | Interaction hook |
| --- | --- | --- | --- |
| Solid | uniform fill | color | none |
| Digital rain | character streams | density, speed, trail length, color | pointer deflection, click burst (separate operators) |
| Starfield | particles/cells | depth, velocity, brightness | attraction, warp impulse |
| Wave field | scalar field | wavelength, phase, amplitude | ripple impulses |
| Noise field | scalar field | scale, speed, color | optional terrain parallax |
| Fire | scalar/color field | cooling, turbulence, fuel | optional gust (explicit zero fallback; never an observation feed) |
| Terrain contour | field/edges | scale, seed, contour spacing | parallax |
| Wireframe solids (cube-wireframe implemented by SCN-006) | projected edges | speed, scale, color (object/camera/orbit internal-only) | controlled orbit |
| Particle garden | particles/cells | emission, lifetime, drag | pointer attraction/repulsion |
| Clock typography | character layout | format, alignment, locale | none required |
| Event Horizon (scene 1.1 extension) | lensed disk, ring, shadow, stars | speed, inclination, roll, horizon, disk extent, brightness, stars, twinkle, colors | none |
| Event Horizon v2 (scene 1.2 extension) | ray-traced Schwarzschild shadow, photon ring, lensed disk images, blackbody color, lensed stars | speed, inclination, roll, spin, horizon, disk inner/outer, temperature, beaming, exposure, stars, twinkle, quality | none |

These are first-party generators, not third-party downloadable code. The bounded particle field, the SCN-007 solid generator, the SCN-010 clock-typography generator, and the incomplete SCN-002 Matrix Rain, SCN-003 starfield, SCN-004 wave-field and SCN-005 noise-field generators, the SCN-008 fire generator (internal only), the SCN-009 particle garden (internal only), and the SCN-012 Event Horizon extension generator, are implemented in `ascii-scene`; the other families remain proposals. Solid, Matrix Rain, starfield, wave and noise can snapshot their current state or an exact offline step into the existing `ascii_core::AsciiFrame` consumed by `ascii_render::Renderer::present`. A community package must select a reviewed generator through a separately owned package contract and cannot provide executable code.

### SCN-002 matrix-rain generator (partial; issue remains blocked)

`ascii_scene::MatrixRainGenerator` keeps one bounded stream record per grid column at nonzero density, derives a separate deterministic random stream for each column from the node stream, advances heads in the SCN-001 fixed-step runtime, and clips each trail to the grid. It borrows the existing immutable `ascii_convert::GlyphTable` and selects glyphs by its table order; it does not copy or regenerate font records. Density, speed, trail length, and `#RRGGBBAA` configuration are validated before the runtime allocates its frame and stream buffers. Zero density allocates no column streams; zero density and zero speed skip both simulation and refresh.

The local descriptor groups density (0–1) under Streams, speed (0–10 cells per simulated second) under Motion, and trail length (integer 1–200) and `#RRGGBBAA` color under Appearance. Each group exposes field descriptions and ambient defaults for editor tooltips and reset. These are the draft-v1 parameter names and bounds; the immutable glyph table is a runtime input, not a portable parameter.

| Preset | `density` | `speed` | `trail_cells` | `color` |
| --- | ---: | ---: | ---: | --- |
| Ambient | 0.2 | 0.5 | 20 | `#00ff66ff` |
| Dense | 0.8 | 2 | 60 | `#00ff66ff` |
| Static | 0.2 | 0 | 20 | `#00ff66ff` |

Static freezes the seeded initial colored grid. The runtime's reduced-motion policy (`background_motion = false`) also freezes animated presets without changing their saved values. Neither path schedules simulation steps or refreshes the character output, so Matrix Rain itself cannot generate temporal flashes in these modes. On-display behavior, including host transitions and compositing, remains unverified.

The shared clock applies time scale to the number of simulated steps, not to each stream's fixed-step displacement. At a given seed, configuration, glyph table and simulation step, scaled live playback and exact offline replay produce the same cells. Export preflight counts bounded column preparation, per-step column updates, and the initial and (when needed) final render before reserving runtime state; it does not charge for redraws that offline replay skips.

Matrix implementation version `2` retains fractional Q16 movement in a bounded shared remainder, so a nonzero quantized speed smaller than the simulation rate still advances over time. The parameter schema remains version `1`. Exported frames expose the actual generator descriptor; callers must retain its ID and implementation version alongside their settings and font fingerprints, which do not authenticate generator identity.

The character-only `SceneRuntime::frame` and `ExportedFrame::cells` APIs are unchanged. Matrix Rain's `render_ascii_frame` methods use the same trail placement and glyph-table indices, giving each trail cell the configured encoded sRGBA8 foreground unchanged, including alpha. Backgrounds and unoccupied cells are transparent. The caller provides the core byte/work budget for the owned output, cancellation, and timing/generation metadata bound to the immutable glyph table; the exported frame also checks the selected export font identity. Taking a colored snapshot does not advance or re-run the simulation.

This is not yet a portable node or native wallpaper feature. Package schema and registry validation belong to PKG-001 ([#405](https://github.com/Astraive/asciiwall/pull/405)) and PKG-003 ([#406](https://github.com/Astraive/asciiwall/pull/406)). The activation boundary must use the shared validator to reject missing or unknown parameters and the registry's zero-input rule before passing a validated `SceneNode::MatrixRain` and its node ID into the local generator. This is not a second schema. Editor reset actions and tooltips remain CFG/UI-owned. Matrix Rain declares no signals and rejects nonempty recorded tracks; pointer deflection and click bursts belong to separately composed reaction operators using approved feeds, not direct observation by the generator. No production capability-approved native input adapter is claimed. FNT-002/FNT-003 remain open; an immutable borrowed table alone does not establish portable font provenance or acceptance. The offscreen render is not native wallpaper/preview or on-display flash evidence. These limitations and SCN-001 integration (#124) keep SCN-002 open.

#### Deterministic fixture

The previous version `1` cell hashes for ambient, dense and static were `5e536b47a9c9df32`, `f683a8d8f6813dd6` and `6d180171bde34b25`. They are historical, not version `2` evidence.

The focused fixture is generated from `crates/ascii-convert/tests/support/synthetic_font.rs::synthetic_font(false)` (rights-cleared, source-generated SFNT), repertoire `BA `, and `GlyphConfig(8.0, 8, 12, 9)`. With node `matrix`, seed `0x0153`, a `32 × 16` grid, empty approved snapshots, and 600 submitted steps at 60 Hz, the immutable glyph-table fingerprint is `6c6abc84e1246419c3545d76b44487fd28b23cb4e4c6e61406af16e7a87b42f4`. The version `2` expected cell hashes are ambient `b3323a372f4abb0f`, dense `49ce4399aa85be89`, and static `6d180171bde34b25`. They were calculated with an independent reference using absolute rational displacement at each step and the shared SCN-001 PRNG, not captured from the generator. Tests compare complete output grids and hashes against that reference. The coordinator observed the ambient hash at `cd118cee`; the new full reference comparison and other expected hashes remain unverified. This synthetic fixture does not establish accepted FNT mapping.

The longer 27-case loop is opt-in and its version `2` expected hashes are also derived from the independent reference; no version `2` performance measurement is claimed.

The Matrix branch's focused tests exercise both trail endpoints at full density by checking each column's occupied span and glyph order before recycling. They compare 600-step live and offline snapshots for all three presets at `320 × 48`, including non-unit time scale, and compare the frozen colored output for both static and reduced motion. Its in-tree 60-second simulation loop reports a declared resource estimate, not allocator instrumentation. These are historical branch evidence, not verification of the reconciled head.

The focused CPU color tests compare current-state and exact-export frames and check explicit RGBA channel order, table identity, transparent cells, and budget/cancellation failures. The GPU integration test passes an exported Matrix Rain frame to the actual presenter and checks texture readback without a window: `cargo test --locked -p ascii-render --test glyph_render matrix_rain_export_presents_configured_color -- --ignored --nocapture`. It requires a wgpu adapter; an unavailable adapter is not a pass.

#### Host-side simulation benchmark

The historical version `1` [27-case release-profile run, raw CSV, and harness hashes](https://github.com/Astraive/asciiwall/pull/397#issuecomment-7619679100) record commit `0b8d806`, Windows 11 build `26300` (`x86_64-pc-windows-msvc`), a Core i7-13650HX, and Rust `1.100.0`. Each preset ran with the synthetic fixture, seed `0x0153`, and no input at 160/240/320 columns × 48 rows and 20/30/60 FPS. Each case submitted exactly 60 seconds of simulated time without wall-clock pacing. No advance was clamped: ambient and dense each took 3,600 fixed steps at 60 Hz, static took none, and each preset and grid width produced the same final cell hash across the three frame rates. These measurements do not establish version `2` performance or memory usage.

The table gives the range of each case's percentile across the nine grid-width/frame-rate combinations per preset. Timings cover `SceneRuntime::advance`, including character-grid refresh when needed. A recorded zero does not mean the call is cost-free.

| Preset | p50 (ns) | p95 (ns) | p99 (ns) |
| --- | ---: | ---: | ---: |
| Ambient | 500–1,700 | 1,000–2,300 | 1,100–2,500 |
| Dense | 4,800–9,800 | 7,600–15,600 | 7,700–16,800 |
| Static | 0 | 100 | 100 |

Measured peak live heap payload requested by the runtime on the scene thread was 34,560 / 51,840 / 69,120 bytes at 160 / 240 / 320 columns respectively, identical across presets and frame rates. These independently measured peaks matched the separately reported logical reservations in every case; the measurement excludes glyph assets, the caller's budget object, stack, allocator overhead, and process RSS. No allocations occurred during the advance loop. This CPU-only run did not measure colored snapshots, native or GPU presentation, or native safe-motion/flash behavior.

### SCN-003 depth-projected starfield generator (partial; issue remains blocked)

`ascii_scene::StarfieldGenerator` implements deterministic Q16 depth projection through the SCN-001 `SceneRuntime`, borrowing the existing immutable `ascii_convert::GlyphTable`. It keeps one independent SplitMix64 stream per effective particle, recycles particles at the near plane or when their projection leaves the grid, and maps depth brightness to the measured table's immutable coverage order. Configuration validates requested count (1–20,000), speed (0–10), depth (0.1–100), and exact `#RRGGBBAA` spelling before runtime activation. `SceneRuntime::requested_count` reports the saved value and `effective_count` reports the prepared particle count capped by `scene.max-particles`; checked scratch sizing and SCN-001 resource reservation happen before particle storage is allocated.

Ambient uses count 500, speed 0.5, depth 20 and `#d8e8ffff`; Warp uses 2,000, 3, 50 and `#ffffffff`; Still uses Ambient's count, depth and color with speed zero. Still and the scene's reduced-motion setting freeze the initialized field independently. Local parameter descriptors expose groups, bounds, defaults and descriptions; they do not wire creator reset actions or tooltips into an application.

Approved pointer-button tracks are admitted only up to `MAX_APPROVED_BUTTON_EVENTS` (256). The host filter rejects an oversized track in full (`pointer_buttons() == None`) before the approved snapshot retains its slice; it does not silently keep an arbitrary-length input or scan a prefix. Starfield's checked per-advance work estimate charges the full 256-event maximum times the configured catch-up step count (1,024 units at the default four-step limit), covering the worst-case button scan on every fixed step.

Live `SceneRuntime::render_ascii_frame` and exact-step `ExportedFrame::render_ascii_frame` produce the renderer's owned `ascii_core::AsciiFrame` contract. They preserve the projected glyph indices and configured sRGBA8 foreground, including alpha, with transparent background and unoccupied cells. Both use the same depth-to-glyph projection as the reusable character grid, including last-particle-wins when stars share a cell. The snapshot checks the immutable glyph-table fingerprint, caller's byte/work budget and cancellation; offline snapshots additionally check the selected export font identity. `ExportContext::execute_frame_with` replays approved pointer-position and button signals without native capture. Neither snapshot advances simulation or writes a media file.

Draft-v1 package validation is delivered by the shared registry through `activate_procedural_node` (see the activation section below); the local descriptor remains generator introspection. The fixture does not establish accepted FNT mapping, and no application integration, native wallpaper/surface, native motion safety, or CFG persistence is claimed.

The dedicated integration test exercises deterministic 600-step timelines, near-plane recycling and a 27-case simulation benchmark (Ambient/Warp/Still × 160/240/320 columns × 20/30/60 FPS). The historical results below were measured on Windows 11 x64 build 26300 (`x86_64-pc-windows-msvc`), Rust `1.100.0` (`0ef1bc386`, LLVM `23.1.5`), debug test profile. The historical benchmark used truncated frame intervals, so the 30/60 FPS cases stopped just short of 60 seconds. p50/p95/p99 are `Instant` durations around `SceneRuntime::advance`, in nanoseconds. State bytes are the SCN-001 logical frame-plus-particle estimate, excluding allocator overhead and RSS, not independently measured heap peaks. The revised benchmark compensates frame intervals to reach exactly 60 seconds, checks the step count and logical bounds, and needs fresh recorded results; it does not measure colored snapshots or native presentation.

| Preset | Columns | FPS | p50 ns | p95 ns | p99 ns | Logical state bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| ambient | 160 | 20 | 96,000 | 99,700 | 123,800 | 88,808 |
| ambient | 160 | 30 | 81,300 | 83,400 | 84,900 | 88,808 |
| ambient | 160 | 60 | 66,600 | 67,000 | 70,300 | 88,808 |
| ambient | 240 | 20 | 111,300 | 114,500 | 172,500 | 127,208 |
| ambient | 240 | 30 | 96,700 | 99,500 | 110,800 | 127,208 |
| ambient | 240 | 60 | 82,000 | 84,100 | 86,900 | 127,208 |
| ambient | 320 | 20 | 126,500 | 130,200 | 160,400 | 165,608 |
| ambient | 320 | 30 | 111,800 | 115,000 | 150,500 | 165,608 |
| ambient | 320 | 60 | 97,500 | 100,300 | 167,100 | 165,608 |
| warp | 160 | 20 | 294,500 | 300,200 | 393,900 | 124,808 |
| warp | 160 | 30 | 236,000 | 242,900 | 248,700 | 124,808 |
| warp | 160 | 60 | 183,500 | 481,100 | 944,800 | 124,808 |
| warp | 240 | 20 | 705,800 | 984,300 | 1,313,300 | 163,208 |
| warp | 240 | 30 | 567,500 | 778,400 | 1,224,800 | 163,208 |
| warp | 240 | 60 | 442,900 | 742,700 | 2,174,100 | 163,208 |
| warp | 320 | 20 | 739,600 | 1,261,700 | 2,756,400 | 201,608 |
| warp | 320 | 30 | 606,800 | 1,118,200 | 2,616,700 | 201,608 |
| warp | 320 | 60 | 466,900 | 1,217,600 | 2,421,600 | 201,608 |
| still | 160 | 20 | 100 | 100 | 100 | 88,808 |
| still | 160 | 30 | 100 | 100 | 100 | 88,808 |
| still | 160 | 60 | 100 | 200 | 200 | 88,808 |
| still | 240 | 20 | 100 | 200 | 200 | 127,208 |
| still | 240 | 30 | 100 | 200 | 200 | 127,208 |
| still | 240 | 60 | 100 | 200 | 200 | 127,208 |
| still | 320 | 20 | 100 | 200 | 200 | 165,608 |
| still | 320 | 30 | 100 | 200 | 200 | 165,608 |
| still | 320 | 60 | 100 | 200 | 200 | 165,608 |

The SCN-003 synthetic fixture uses `synthetic_font(false)`, repertoire `BA `, `GlyphConfig(8.0, 8, 12, 9)`, node `starfield`, seed `0x0154`, ambient config, an `80 × 40` grid, and 600 fixed steps at 60 Hz. Its immutable glyph-table fingerprint is `6c6abc84e1246419c3545d76b44487fd28b23cb4e4c6e61406af16e7a87b42f4`; the row-major scalar-wise FNV-1a-64 cell hash is `0f7090f8c4d34773`. The same cell hash is asserted for offline export with `scene.max-particles = 500` (the ambient requested count), selected start timestamp `1735689600000`, settings fingerprint `a5` repeated 32 times, the fixture font fingerprint, and `IdleFallback`; its preflight is 461,500 work units, within the 1,000,000-unit bound. Export identity and step index are asserted by `crates/ascii-scene/tests/starfield.rs`. Recorded normalized pointer/button export replay is also tested there. This hash pins this synthetic-table implementation output, not an accepted FNT portable mapping.

The colored-frame regression uses the same ambient motion with foreground `#12a4e3b7`; it checks every exported glyph and color against the live snapshot and verifies transparent cells, glyph binding, budget failures, and cancellation at the frame boundary.

For longer starfield exports, call `ExportContext::execute_frame_with` at step zero or an initial step that fits the per-call budget, then call `ExportedFrame::advance_to_step` with increasing absolute steps. For example, the full 2,000-particle Warp preset on the `80 × 40` fixture uses 1,366,000 logical work units for a single idle export to step 600, including 1,200,000 particle updates alone. The unchanged 1,000,000-unit cap rejects that call. Starting at zero, then advancing to 440 and 600 uses 997,840 and 366,160 units respectively. Each advance charges a single grid and particle refresh, new particle steps, the per-step button-scan ceiling, and a conservative bound for unconsumed recorded events. It reuses the same reserved runtime, fixed-step state and event cursor; it does not reduce the particle count, skip steps, or replay from zero. Those counts describe preflight work, not measured timing.

The integration regressions compare full Warp cells and sRGBA8 against the live runtime, compare split and one-call recorded pointer/button replays where the one-call replay fits, and exercise rejected advances and static output. These are synchronous CPU snapshots, not a media writer or a host export job. Callers choose the checkpoints and must yield between calls if responsiveness is required; there is no cancellation within a replay chunk. Still and reduced-motion exports keep the initial frame when their requested step advances.


### SCN-004 deterministic wave field (partial; issue remains blocked)

`ascii_scene::WaveFieldGenerator` samples a two-dimensional periodic scalar field with integer fixed-point phase. Each normalized coverage sample is matched by `ascii_convert::match_coverage`, the same nearest-measured-coverage matcher and tie-breaking used by raster density conversion. It declares amplitude `0..10`, frequency `0..20`, speed `0..10`, and portable `#RRGGBBAA` color with exactly eight hexadecimal digits. Calm is `0.5 / 2 / 0.5 / #66ccffff`, contour is `2 / 5 / 1 / #ffffffff`, and still reuses calm values with speed zero. Zero frequency is spatially uniform (temporal phase may still change it); zero amplitude matches coverage 0.5. A zero-amplitude, zero-speed, or reduced-motion runtime does not evolve or refresh its frame.

Matching examines the immutable table without per-frame allocation; the runtime accounts for cell count times glyph count as additional work. Equal coverage distances use font glyph index, Unicode scalar, then table position. The generator stores a bounded phase word in addition to the SCN-001 frame; checked grid/resource limits and shared runtime reservation govern construction.

Live `SceneRuntime::render_ascii_frame` and exact-step `ExportedFrame::render_ascii_frame` snapshot the existing wave grid without advancing simulation. Every cell preserves the character frame's measured-coverage glyph index and the configured big-endian sRGBA8 foreground, including alpha, with a transparent background. The caller supplies metadata, byte/work budget and cancellation; metadata is bound to the immutable glyph table, and export also checks the selected font identity. Offline replay is deterministic and rejects all recorded signals because Wave declares none.

The Wave descriptor identifies implementation version `2` and parameter schema version `1`; v2 adds colored snapshots and deterministic export without changing the measured-coverage character algorithm. Each export retains the producing descriptor. Consumers must preserve its generator ID and implementation version alongside caller-supplied settings and font fingerprints; those fingerprints do not authenticate generator identity.

The configuration and descriptor are local Rust introspection; draft-v1 schema validation is performed by the shared registry through `activate_procedural_node`. Native/application integration and accepted FNT-002/FNT-003 glyph mapping remain open. Ripple impulses are not synthesized from pointer/button observations: the wave interface has no approved ripple-effect snapshot contract, so the generator advertises no supported signals and consumes no snapshots. Successor-head scene/export and renderer checks remain unverified; no current performance or downstream acceptance is claimed.

Ripple integration is blocked on the FX-001 effect executor/pass-order contract and INT-001 qualified event feed. `SceneRuntime` owns one sealed generator, not a character-space effect pipeline. A button snapshot contains button and pressed state, while pointer position is separate; neither associates a position, qualification or scope with an event. A host advance also supplies the same snapshot to every catch-up step. Treating each observed press as a new click would invent host policy, potentially repeat it, and diverge from deterministic bake. The Wave branch's `approved_button_batches_do_not_become_wave_impulses` regression covers fail-closed behavior, not ripple functionality.

#### Historical Wave branch evidence

The independent golden fixture uses `synthetic_font(false)`, repertoire `BA `, raster size 8, an `8 × 12` cell with baseline 9, an `8 × 1` grid, amplitude 10, frequency 1, speed 0.25, RGBA `#ffffffff`, the default wave node, and seed `0x0155`. The A and B outlines are identical; A wins their coverage tie by glyph index. Their approximate cell coverage is 0.233, placing the space/ink threshold near 0.117. At full amplitude the negative-eighth sample is approximately 0.147, so only the negative peak selects space. Initial cells are `AAAAAA A` (scalar-wise FNV-1a-64 `2a1ec40ceb6bf270`); after 60 simulation steps at 60 Hz they are `AAAA AAA` (`65239f07fd7a1254`). These literals were derived independently of the matcher; they are branch fixture evidence, not verification of the reconciled successor head.

The 27-case Wave benchmark is ignored by default and can be run on an isolated measurement host with `cargo test -p ascii-scene --test waves benchmark_27_sixty_second_timelines -- --ignored --nocapture`. The following historical branch measurements used the earlier ordinal mapping, not the later shared-coverage mapping, and do not verify the successor head or measure current mapping performance.

The historical focused suite ran with `CARGO_HOME=C:/Users/gskne/.cargo/asciiwall-img001 CARGO_TARGET_DIR=D:/target cargo test -p ascii-scene --lib --test contracts --test matrix_rain --test starfield --test waves -- --nocapture`. The host was Windows 11 build 26300, Intel Core i7-13650HX, `x86_64-pc-windows-msvc`, Rust/cargo `1.100.0` (`rustc 0ef1bc386`, LLVM `23.1.5`), debug test profile; `Cargo.lock` SHA-256 was `9a6e77e2100867550053f0e79ae8b6ead95e2ea6b67edfa6058fe164be210ae8`. Each case advanced 60 seconds at its requested presentation rate. p50/p95/p99 are `Instant` durations per `SceneRuntime::advance` in nanoseconds; logical state is checked frame storage plus the two-byte phase word, excluding allocator overhead and RSS.

| Preset | Columns | FPS | p50 ns | p95 ns | p99 ns | Peak logical state bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| calm | 160 | 20 | 268,700 | 284,700 | 463,600 | 57,602 |
| calm | 160 | 30 | 270,000 | 286,900 | 417,300 | 57,602 |
| calm | 160 | 60 | 269,200 | 283,000 | 366,700 | 57,602 |
| calm | 240 | 20 | 597,600 | 622,300 | 1,095,300 | 129,602 |
| calm | 240 | 30 | 1,571,400 | 3,078,300 | 4,679,800 | 129,602 |
| calm | 240 | 60 | 2,102,000 | 3,495,900 | 4,903,300 | 129,602 |
| calm | 320 | 20 | 3,733,900 | 5,856,700 | 8,240,800 | 230,402 |
| calm | 320 | 30 | 3,671,800 | 5,990,800 | 10,318,400 | 230,402 |
| calm | 320 | 60 | 3,694,800 | 5,895,600 | 9,446,800 | 230,402 |
| contour | 160 | 20 | 943,200 | 1,695,400 | 3,512,000 | 57,602 |
| contour | 160 | 30 | 941,500 | 1,422,200 | 2,701,200 | 57,602 |
| contour | 160 | 60 | 922,800 | 1,482,700 | 3,241,000 | 57,602 |
| contour | 240 | 20 | 2,101,400 | 3,474,300 | 6,021,400 | 129,602 |
| contour | 240 | 30 | 2,227,300 | 4,338,300 | 5,911,400 | 129,602 |
| contour | 240 | 60 | 2,127,100 | 3,758,100 | 5,703,900 | 129,602 |
| contour | 320 | 20 | 3,833,300 | 6,260,800 | 8,566,400 | 230,402 |
| contour | 320 | 30 | 3,761,600 | 5,746,800 | 8,127,000 | 230,402 |
| contour | 320 | 60 | 3,784,000 | 6,037,100 | 10,662,900 | 230,402 |
| still | 160 | 20 | 100 | 200 | 200 | 57,602 |
| still | 160 | 30 | 100 | 200 | 200 | 57,602 |
| still | 160 | 60 | 100 | 200 | 200 | 57,602 |
| still | 240 | 20 | 100 | 200 | 200 | 129,602 |
| still | 240 | 30 | 100 | 100 | 100 | 129,602 |
| still | 240 | 60 | 100 | 200 | 200 | 129,602 |
| still | 320 | 20 | 100 | 100 | 100 | 230,402 |
| still | 320 | 30 | 100 | 200 | 200 | 230,402 |
| still | 320 | 60 | 100 | 100 | 100 | 230,402 |

### SCN-005 seeded noise field (portable generator-core slice; issue remains open)

`ascii_scene::NoiseFieldGenerator` samples one bounded scalar per output cell and maps it through the borrowed immutable glyph table. Its `value-noise-q16-v3` algorithm uses SplitMix64 lattice hashing and fixed-point smoothstep interpolation: for a 16-bit fraction `t`, the weight is `floor(floor(t*t/65535) * (3*65535 - 2*t) / 65535)`. This corrects v2's cubic-factor error and changes deterministic cells; v2 output is not reproduced by v3. Q16.16 spatial and temporal coordinates wrap over the full representable period, including lattice neighbors and signed parallax offsets. Scene/node seeds derive from SCN-001 independent streams; terrain uses an additional effect-derived stream mixed with its internal seed.

Portable configuration is scale `0.01..=100`, speed `0..=10`, and `#RRGGBBAA` color. Presets are cloud (`2 / 0.2 / #ccccffff`), fine-noise (`20 / 0.5 / #88ffccff`), and static terrain (scale `4`, internal spacing `0.1`, seed `1`). Terrain controls are typed Rust-only values, not portable-v1 properties. Optional terrain parallax consumes only a capability-filtered normalized pointer snapshot and applies a bounded one-sample offset; it does not query or synthesize input. Scratch is fixed-size, the character frame is preallocated, and runtime dimensions and resource estimates are checked before preparation. Reduced motion and zero speed avoid phase evolution.

Live `SceneRuntime::render_ascii_frame` and exact-step `ExportedFrame::render_ascii_frame` snapshot the existing noise grid without advancing simulation. Every output cell retains its grid glyph index, exact configured big-endian sRGBA8 foreground including alpha, and transparent background. The caller supplies frame metadata, byte/work budget and cancellation; glyph-table identity is validated, and export also checks the selected font identity. The renderer integration test presents an exported noise frame and checks texture readback without a window; it requires a wgpu adapter and has not been verified on the successor head.

The descriptor identifies implementation version `3` independently of parameter schema version `1`. An export retains the producing descriptor; consumers must preserve its generator ID and implementation version alongside settings and font fingerprints, which do not authenticate generator identity. Accepted portable font mapping, application exporter integration, native surfaces and native safe-motion evidence remain open.

#### Fixture provenance and verification

The fixture from Noise #361 source commit `1c452b5` uses the rights-cleared source-generated `synthetic_font(false)`, repertoire `BA `, `GlyphConfig(8.0, 8, 12, 9)`, scene seed `1`, empty approved snapshots, a `32 × 16` grid, and 600 steps at 60 Hz. Its glyph-table fingerprint is `6c6abc84e1246419c3545d76b44487fd28b23cb4e4c6e61406af16e7a87b42f4`. Independent integer reference calculations give v3 row-major scalar-wise FNV-1a-64 cell hashes cloud `477ae98219d05b11`, fine-noise `7117d74079ad893f`, and terrain `126cde4d082a4bc5`; the source fixture asserts these and compares complete grids to its reference. The source coordinator reported analytic smoothstep and seeded-preset tests passing at `3e319dc`; later export provenance changes were not tested there. Historical v1 and v2 outputs do not verify v3.

All successor-head checks, including scene/export snapshot and renderer tests, are unverified. The source branch's v1 timing and sampled process-working-set benchmarks predate v2 and v3 and do not establish current performance or scene-attributable peak allocation. Current performance, memory acceptance and native presentation remain unverified; the ignored 27-case timing and Windows working-set harnesses are measurement tools, not acceptance results.

### SCN-007 solid scene frames (no-animation baseline)

`ascii_scene::SolidGenerator` (`builtin.solid`, implementation version `1`, parameter schema version `1`) is the zero-input fallback and composite base. Its one parameter is a required portable `#RRGGBBAA` color: `SolidConfig::from_hex_rgba` accepts `#` plus exactly eight hexadecimal digits and otherwise fails with `InvalidConfiguration` before any allocation; `SolidConfig::new(u32)` accepts any RGBA value. Presets: `opaque-black` `#000000ff`, `opaque-neutral` `#202020ff`, `transparent` `#00000000`; all are static and their costs are measured below.

The blank glyph is the first glyph of the immutable table whose character is U+0020. A table with no space glyph is rejected at preparation (and at snapshot time) with `InvalidConfiguration`; no other glyph index is substituted. `SceneRuntime::render_ascii_frame` and `ExportedFrame::render_ascii_frame` fill every cell with that glyph and the configured big-endian sRGBA8 as both foreground and background, so alpha is preserved exactly (alpha `00` stays transparent, `ff` stays opaque). Metadata is bound to the glyph table (export also to the selected font identity); the caller supplies byte/work budget and cancellation, and the work cost is one unit per cell.

The generator is always static: it declares no particles, signals, or scratch bytes, performs zero simulation ticks and never refreshes its frame after the initial valid one, whether or not background motion is enabled, so reduced-motion and normal runs are identical. Offline export is deterministic and rejects all recorded signals because none are declared. The configuration is local Rust introspection, not draft-v1 registry validation; the portable `solid` registry kind and native host integration are owned by other tickets.

Evidence (`crates/ascii-scene/tests/solid.rs`): 4x4, 240x68, 1x1 and 1024x1 frames contain exactly the declared glyph and color for seven alpha endpoints and mid values; 60 s idle at 20/30/60 FPS gives zero ticks and zero redraws; a 600-step timeline per preset keeps the state estimate constant; export equals live output. The ignored benchmark (`cargo test -p ascii-scene --test solid benchmark_27_sixty_second_timelines -- --ignored --nocapture`) ran on Windows 11 x64, debug test profile, 60 s per case at 160/240/320 columns (16:9 rows) and 20/30/60 FPS for each preset: `SceneRuntime::advance` p50/p95/p99 were 100 ns, 100 ns, 100 ns except one 200 ns p95/p99 outlier at 240 columns/20 FPS (opaque-neutral), limited by the 100 ns clock resolution; logical state (reusable character frame, excluding allocator overhead and RSS) was 57,600 / 129,600 / 230,400 bytes at 160x90 / 240x135 / 320x180, never exceeded. macOS and Linux runs and native visual acceptance are deferred by user decision.

### SCN-008 bounded fire simulation (internal engine capability)

`ascii_scene::FireGenerator` (`builtin.fire`, implementation version `1`, parameter schema version `1`) is a first-party heat-field simulation. It is **not** a draft-v1 node kind: `fire` is absent from the node registry and from the scene 1.1 extension descriptors, so `scene_version` `1.0` and `1.1` documents naming kind `fire` fail structural validation (tested), and no package expression is accepted. Export is baked character/color frames; portable authoring needs a separately reviewed, versioned registry/schema extension.

Configuration (`FireConfig::new(cooling, turbulence, fuel, gust)`, validated before any allocation; non-finite or out-of-range values fail with `InvalidConfiguration`): cooling `0..1` (default `0.2`), turbulence `0..1` (default `0.3`), fuel `0..1` (default `0.5`), and optional normalized gust `-1..1` (default `0`, the explicit no-wind fallback; positive drifts flames toward +x). The descriptor declares no signals: gust is a configured number and cannot request an observation feed, and any recorded export track is rejected with `InvalidConfiguration`. Descriptor parameters carry group, bounds, default (the reset value) and a tooltip description. Presets (cooling/turbulence/fuel, gust 0): `embers` `.4/.1/.2`, `hearth` `.2/.3/.5`, `still` (hearth values, static). Preset costs remain labeled estimates until measured; measured values are below.

Rule (integer, per fixed step, `FIRE_ALGORITHM`): the heat field is one `u16` per cell, range `0..=FIRE_HEAT_MAX` (65,535). The bottom row is the fuel source: it is set to `fuel * 65535 * f` where `f` is a per-cell flicker in `[0.5, 1)` from a dedicated ignition stream. Every other cell takes the integer average of four taps below it (three in the next row, one two rows down, edge-clamped) sampled at a horizontal offset `-1..1` chosen by turbulence (probability per cell) and gust (probability `|gust|`, sign gives direction), then subtracts `cooling * 4096` heat. Each row owns an independent SplitMix64 stream (`fire-turbulence` effect seed, one stream per row) and every cell consumes exactly one draw per step, so replay is independent of configuration. Averaging cannot exceed the injected `fuel * 65535`, so heat is finite and bounded for every configuration and step count. Fuel-zero rule: with fuel `0` the source row is not re-ignited and decays by `FIRE_FUEL_ZERO_DECAY` (1,023) per step, and every cell additionally loses that amount per step, so any state is all zero within `FIRE_FUEL_ZERO_QUIET_STEPS` (64) steps regardless of cooling or gust. Cells below `FIRE_VISIBLE_HEAT` (1,023) render as the table's blank glyph with a transparent foreground; hotter cells spread over the remaining glyphs in table order and take an integer red-orange-yellow-white sRGBA8 foreground on a transparent background.

Bounds: state is the heat buffer (2 bytes per cell) plus 8 bytes per row and 8 for ignition, allocated once in preparation after checked reservation: `2*cells + 8*rows + 8` bytes (15,752 / 23,432 / 31,112 at 160 / 240 / 320 columns by 48 rows), inside the shared 1,024-column, 65,536-cell and 1 MiB per-runtime ceilings, which are the fixed grid buffer ceiling. Work is one unit per cell per step. The runtime clamps catch-up to its step limit and never changes saved artistic values; a smaller effective cap fails before allocation. A resize is a new runtime with a zeroed state. Export charges `cells * (steps + 1)` against the shared 1,000,000-unit ceiling, so a 600-step export fits small grids (for example 32x48) and a larger grid is refused with `BudgetExceeded(WorkUnits)` rather than allocating.

Reduced motion and `still`: the static variant seeds an analytic flame column and applies `FIRE_STILL_SETTLE_STEPS` (8) fixed steps once in preparation (the fixed selected timestamp), then never steps or refreshes. `background_motion = false` on any preset yields exactly the `still` frame for that seed. The settle work is charged in the resource estimate before activation.

Evidence (`crates/ascii-scene/tests/fire.rs`, `src/fire.rs`): an independent double-buffered reference model of the rule above equals the generator's heat field after 600 steps for the three presets and nine boundary configurations (cooling 0/1, turbulence 0/1, fuel 0/1, gust ±1, all maxima) at 32x48, seed `0x0158`, node `fire`. Pinned FNV-1a heat-field hashes are embers `3ee679f102a936d1`, hearth `2f09858e6cde371d`, still `55fd76d31415a5f6`; character-grid hashes over the synthetic `BA ` table (`ascii-convert` fixture, fingerprint not authoritative for font acceptance) are embers `99171dbb46d9e53f`, hearth `751873b0fbb6036f`, still `a1253147cb27cec5` (the character hashes are generator output, not independently derived). Other tests cover heat ceilings, the fuel-zero decay to all zero, gust direction, same-seed reproduction and seed/node divergence, 60-second runs at 20 and 60 FPS never exceeding declared state, reduced-motion/still equality over 3,600 inert advances, live versus exported frame equality, color snapshot font binding/budget/cancellation, and config rejection.

Measured with the ignored 27-case harness (`cargo test -p ascii-scene --test fire benchmark_nine_dimension_rate_cases_for_each_preset -- --ignored --nocapture`) on Windows 11 x64, debug test profile, 60 s per case at 160/240/320 columns x 48 rows and 20/30/60 FPS, per-`SceneRuntime::advance` `Instant` durations (a 20 FPS advance runs three steps), range across the nine width/rate combinations per preset:

| Preset | p50 (ns) | p95 (ns) | p99 (ns) |
| --- | ---: | ---: | ---: |
| Embers | 494,000-2,759,700 | 1,339,500-4,038,500 | 2,049,100-4,683,100 |
| Hearth | 578,400-2,802,400 | 820,700-5,747,400 | 1,404,600-8,865,900 |
| Still | 100 | 200-900 | 600-1,300 |

Peak logical state was 15,752 / 23,432 / 31,112 bytes at 160 / 240 / 320 columns, never above the declared estimate in any case (excluding allocator overhead and RSS), with every cell inside `0..=FIRE_HEAT_MAX`. These debug-profile numbers are not a release or native-presenter performance claim; no benchmark on named reference hardware, assistive-technology, or native visual evidence is claimed. macOS and Linux are deferred by user decision.

### SCN-010 clock typography (safe text and clock, deterministic export)

`ascii_scene::ClockTypographyGenerator` (`builtin.clock-typography`, implementation version `1`, parameter schema version `1`) is an internal first-party engine capability. It is not a draft-v1 node kind: `ascii_package::validate_scene` rejects `clock-typography`, `clock` and `text` kinds, and nothing here adds an unknown v1 kind or package expression. Exports are baked media until a reviewed versioned registry extension enables portable authoring.

Inputs are all supplied, never read from the system: a text string (at most 4096 Unicode scalars, no control characters; counted in scalars, not bytes), one of the allowlisted formats (`text`, `HH:mm`, `HH:mm:ss`, `hh:mm a`, `yyyy-MM-dd`, `dd.MM.yyyy`; any other pattern is `InvalidConfiguration`), alignment left/center/right, one installed locale (`en-US`, `en-GB`, `de-DE`; the locale selects only the 12-hour day-period marker and never changes arithmetic), integer scale 1 through 4, a start timestamp in Unix milliseconds (0 through 9999-12-31T23:59:59.999Z minus 14 h) and a fixed UTC offset from -720 to +840 minutes, plus an sRGBA foreground over a transparent background. The offset is a host-resolved constant: a DST change inside a run is not applied, and the same UTC instant with two offsets yields two deterministic displays. At fixed step `n` the shown instant is `start + n * 1000 / simulation_hz`, saturating at the maximum timestamp rather than overflowing. Malformed values fail in `ClockTypographyConfig::new`/`with_time` before any allocation; seed and particle limits are unused (no randomness, zero particles).

Layout is aspect-aware: a glyph covers `scale` columns by `(scale + 1) / 2` rows, the block is vertically centered, and horizontal overflow is clipped deterministically (left keeps the start, right keeps the end, center clips both sides). Glyphs come from the immutable table by scalar; a scalar absent from the table (which includes every symbol that is not one terminal cell, since the table holds only single-cell glyphs) is replaced by the first of U+FFFD, `?` or space present in the table, and `ClockTypographyGenerator::count_unsupported` reports how many would be replaced. A table without a space glyph is rejected at preparation.

Presets: `clock-24-hour-center` (`HH:mm`, centered), `date-left` (`yyyy-MM-dd`, left), `static-text-center` (neutral text, centered, no timer) and `reduced-motion` (`HH:mm` frozen at the supplied timestamp; no scrolling, blinking or timer). Parameter descriptors carry group, bounds, default (the reset value) and a tooltip-style description; text, timestamp and offset are host inputs that the local parameter kinds cannot express. Costs below are measured on the stated host only.

Invalidation: the clock recomputes its string only when the displayed unit changes (minute, second or day), and `SceneRuntime::advance` reports `output_refreshed` only when the visible cells changed (`SceneGenerator::take_output_dirty`). Static text and the frozen preset take no fixed steps at all. Reduced motion (background motion off) freezes any clock at the supplied timestamp. Exact export (`ExportContext::execute_frame_with`) at step `n` equals live playback after `n` steps and does not touch the wall clock or machine locale; the host passes the same timestamp to the export context and the config.

Evidence (`crates/ascii-scene/tests/clock_typography.rs`, 12 tests): exact strings for every format, offsets, date-line and 12-hour boundaries and locales; alignment, scale and clipping; unsupported-glyph fallback; HH:mm refreshes exactly once, HH:mm:ss 60 times and the date zero times over 60 s at 20/30/60 FPS, with no redraw without a visible change; static and reduced-motion runs have zero ticks and redraws; export equals live at 20/30/60 Hz for 0, 1, 599, 600 and 1800 steps; maximum-timestamp saturation; a 600-step timeline per preset keeps the state estimate constant and pins the 160x90 cell hashes (FNV-1a-64 over the character grid, 60 Hz, T0 = 1709212050000 UTC, offset 0: `clock-24-hour-center` and `reduced-motion` 0x9224608f04e1544a, `date-left` 0xd58bf441011c5c8c, `static-text-center` 0xf482f4250fcb722c); snapshots check table identity, byte/work budgets and cancellation. The ignored benchmark (`cargo test --release -p ascii-scene --test clock_typography benchmark -- --ignored --nocapture`) ran on Windows 11 x64, release test profile, 60 s per case at 160/240/320 columns (16:9 rows) and 20/30/60 FPS for all four presets: `SceneRuntime::advance` p50/p95/p99 were 100 ns (200 ns for `clock-24-hour-center` at 160 and 240 columns, one 0 ns p50), limited by the 100 ns clock resolution; refresh spikes occur at most once a minute and lie beyond p99. Logical state (reusable frame plus text scratch, excluding allocator overhead and RSS) was 57,636-57,664 / 129,636-129,664 / 230,436-230,464 bytes at 160x90 / 240x135 / 320x180 and never grew. The 60-second declared-limit runs never exceeded the reserved estimate. macOS and Linux runs and native visual acceptance are deferred by user decision.

### SCN-009 particle-garden generator (internal engine capability)

`ascii_scene::ParticleGardenGenerator` runs through the SCN-001 `SceneRuntime` over a borrowed immutable `ascii_convert::GlyphTable`. It is **not** a draft-v1 portable node kind: scene 1.0 and 1.1 reject a `particle-garden` node (asserted in `crates/ascii-scene/tests/particle_garden.rs`), no package expression or schema field exists for it, and its output leaves the engine as baked frames (`ExportContext::execute_frame_with` / `ExportedFrame::render_ascii_frame`) until a reviewed versioned registry/schema extension enables portable authoring. Its `GeneratorDescriptor` (`builtin.particle-garden`, `PARTICLE_GARDEN_DESCRIPTOR`) is generator-local and registers no settings keys.

**Configuration** (`ParticleGardenControls` -> validated `ParticleGardenConfig`; nothing is clamped, non-finite or out-of-range values fail before any allocation): emission 0-1000/s (default 50), lifetime 0.05-30 s (5), drag 0-1 per second (0.1), max speed 0-100 cells/s (12), acceleration 0-100 cells/s^2 (24), artist cap <= 20,000 (2,000), initial particles <= cap (250), collision iterations 0-4 (2), obstacle fade 0.05-10 s (1) and an exact `#RRGGBBAA` foreground. The parameter descriptors carry groups, bounds, defaults (the reset values) and descriptions for tooltips.

**Presets** (`PARTICLE_GARDEN_PRESETS`): `garden` 50/s, 5 s, 0.1 drag; `sparse` 10/s, 2 s, 0.3 drag (20 initial particles); `static` emission 0 with a frozen 250-particle snapshot. Static (emission 0), `scene.background-motion = false` and time scale 0 never step the simulation, so no continuous work is done and the frame is unchanged by `advance`.

**Simulation.** Fixed-point Q16 integer arithmetic only, so identical seed, settings, time and approved input reproduce the grid on every host. Two independent SplitMix64 streams (`emission`, `motion`) derive from the scene seed and node id. The pool is one pre-reserved vector sized `min(artist cap, scene cap, steady state)` where steady state is emission x (lifetime + two 15 Hz ticks) + 1, never below the initial population; initial particles get evenly staggered ages so the cohort starts at steady state. Dead particles are swap-removed and emission above the pool is dropped and counted (`dropped_spawns`); a zero scene cap creates no particles. Each step applies pointer attraction (repulsion while button 0 is pressed) with linear falloff inside a third of the longer grid side, drag, a speed ceiling, edge bounce, then up to four coarse-obstacle collision passes. Windows rectangles are rasterized into a fixed 32 x 18 `u16` constraint field (at most 16 rectangles per step). Withdrawing or revoking the geometry never deletes particles: each constraint decays linearly to zero within the configured fade interval. A particle inside a constraint is pushed along the field gradient (upward when the field is flat) and its inward velocity is reflected at half speed. Rendering maps remaining life to the measured table's coverage order, as the starfield does.

**Bounds and estimates.** Checked scratch bytes are `pool x 24 + 1,184` (particle records, obstacle field, two random streams, two counters) and the shared estimate additionally charges the per-step collision lookups, the obstacle raster and the 256-event button scan for every catch-up step. Offline export charges the exact obstacle-decay and collision lookups per replayed step because export carries no window geometry. Both are logical estimates, not allocator or RSS measurements.

**Evidence.** `cargo test -p ascii-scene --test particle_garden` asserts: pool and live counters never exceed the artist/scene/effective caps (including an emission storm and a zero cap); particles stay in-grid and below the speed ceiling at 15 Hz with time scale 4, coincident pointer/button/full-grid-obstacle forces and four collision passes; revocation keeps live counts identical to a geometry-free control and constraints fade monotonically within the interval (0.5 s -> at most 30 ticks at 60 Hz); obstacles displace particles; per-preset 600-step cell hashes are pinned on the synthetic fixture (`synthetic_font(false)`, repertoire `BA `, `GlyphConfig(8.0, 8, 12, 9)`, node `garden`, seed `0x0159`, `80 x 40`, 60 Hz, scene cap 2,000): garden `fc38252e1429e981`, sparse `8e3860319284d559`, static `4b995cf9bd47b066` (row-major scalar FNV-1a-64; this pins the synthetic-table output, not an accepted FNT mapping); 20/30/60 fps presentation yields the same grid; export replay is deterministic; colored frames are font-bound and budgeted.

**Measured simulation timing.** The ignored `benchmark_27_sixty_second_timelines` ran in release on this Windows 11 x64 development machine (shared with concurrent builds, not reference hardware, 60 Hz simulation, 120 rows, scene cap 2,000) over 60 seconds at each presentation rate. Per-`advance` p50/p95/p99 in microseconds:

| Preset | Columns | 20 fps | 30 fps | 60 fps | Peak logical state bytes |
| --- | --- | --- | --- | --- | --- |
| garden | 160 | 27.8/29.7/48.4 | 16.8/20.5/37.1 | 9.5/14.4/43.7 | 84,176 |
| garden | 240 | 28.4/49.6/88.3 | 16.9/27.1/57.8 | 8.3/13.0/19.8 | 122,576 |
| garden | 320 | 19.4/27.5/45.1 | 16.8/22.5/55.7 | 10.5/14.7/20.7 | 160,976 |
| sparse | 160 | 3.2/3.6/4.6 | 2.7/3.2/4.3 | 2.1/2.5/3.7 | 78,536 |
| sparse | 240 | 3.7/4.1/4.7 | 3.1/3.6/4.5 | 2.6/4.4/4.7 | 116,936 |
| sparse | 320 | 4.4/5.0/6.0 | 5.7/6.6/7.5 | 3.1/4.1/10.8 | 155,336 |
| static | 160/240/320 | 0.0/0.1/0.1 | 0.0/0.1/0.1 | 0.0/0.1/0.1 | 83,984 / 122,384 / 160,784 |

Timer resolution is 100 ns, so static rounds to zero. The live count never exceeded the pool in any case and peak logical state equaled the reserved estimate (below the 1,048,576-byte runtime cap). These are measured on one machine only; native visual tolerances, macOS and Linux runs are deferred by user decision and no assistive-technology or reference-hardware evidence is claimed.

### SCN-012 Event Horizon lensed-disk generator (scene 1.1 extension)

`ascii_scene::EventHorizonGenerator` draws an original, stylised black hole: a round shadow, a thin photon ring at its edge, a bright accretion disk crossing the frame whose far side is lensed into an arch over the shadow, a fainter secondary arc beneath it, horizontal-streak disk glyphs with Keplerian differential rotation, and a sparse, slowly twinkling starfield on an opaque black background. It is generated procedurally from scratch; no video, image or converted footage is involved, and it is an artistic approximation rather than a ray tracer or a likeness of any film asset.

**Contract.** The generator runs through the SCN-001 `SceneRuntime`. `EventHorizonConfig::new`/`from_portable` validate every portable value (finite, in range, exact `#RRGGBBAA`) before anything is reserved. Preparation derives the node seed, resolves ten glyph slots (space, `.`, `-`, `=`, the ring tangents `-` `/` `|` `\`, and star `+` `*`; a character missing from the table falls back to `match_coverage` at a fixed target coverage), builds a 256-entry angular-rate table and one 8-byte geometry record per cell. Geometry uses only IEEE-754 correctly rounded operations (`+ - * /`, `sqrt`; sine, cosine and atan2 are local polynomials), then is quantized, so it does not depend on the platform math library. A fixed step only records the step index; every refresh is integer arithmetic on the rational time `step / simulation_hz`, so equal simulation steps give identical frames at any presentation rate. Disk texture is two octaves of integer value noise over (radius, azimuth − Ω(r)·t) with Ω ∝ r^-1.5, so inner rings drift faster. Stars twinkle by at most 45% of their brightness with periods of roughly 2-6 seconds; there is no flashing.

**Static paths.** `still` (zero speed and zero twinkle), zero speed with zero stars or twinkle, zero time scale and `background_motion = false` schedule no steps and no refresh, so the character grid is never rewritten after preparation.

**Resources.** Scratch is `cells × 8` bytes plus 1,104 fixed bytes; with the 4-byte character grid the maximum logical state at the 65,536-cell ceiling is 787,536 bytes, within the 1 MiB runtime limit. Per-advance work is declared as 12 units per cell for the one refresh (`cells × 13` with the shared grid charge), below the 1,000,000-unit cap at every legal grid. Exact export also charges 4 units per cell for geometry preparation and 12 for the initial refresh, so one export call is limited to grids of about 30,000 cells or fewer (for example 200 × 56 and 320 × 90 fit; 256 × 256 must be exported live).

**Output.** `SceneRuntime::render_ascii_frame` and `ExportedFrame::render_ascii_frame` produce an `AsciiFrame` with per-cell straight sRGBA8 foregrounds from the rim/core palette and an opaque black background, bound to the glyph table (and, for export, the selected font identity). Because the background is opaque the frame is valid input to `rasterize_static` + `write_png`; it also feeds `ascii_render::export` for text and ANSI. Recorded pointer/button tracks are rejected because the generator declares no signals.

| Preset | speed | inclination | roll | horizon | disk_extent | brightness | stars | twinkle | core / rim |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| default | 4 | 4 | -6 | 0.17 | 6 | 1 | 0.35 | 0.5 | `#fff4e2ff` / `#e0782cff` |
| calm | 1.5 | 9 | -4 | 0.15 | 5 | 0.8 | 0.25 | 0.2 | `#f2e6d2ff` / `#b8692eff` |
| intense | 9 | 5 | -8 | 0.2 | 8 | 1.35 | 0.5 | 0.8 | `#ffffffff` / `#ff8c2aff` |
| still | 0 | 4 | -6 | 0.17 | 6 | 1 | 0.35 | 0 | default colors |

**Portable node.** Packages reference the generator only through scene version `1.1` and the feature `scene-event-horizon-v1` (see [scene schema](../package/scene-schema.md#scene-11-extension-event-horizon-scn-012)); scene 1.0 rejects the kind. No application activation path maps a validated `SceneNode::EventHorizon` into the desktop host yet; the preview example below performs that mapping for offline rendering only.

**Previews.** `cargo run --release -p ascii-render --example event_horizon_preview -- --out <dir> [--scene scene.json]` exports each preset (or the first `event-horizon` node of a validated scene document) at step 600, 60 Hz, as 200 × 56 wide and 68 × 120 portrait frames to `.txt`, true-color `.ansi` and `.png`, printing SHA-256 digests. Its glyph table comes from a cell font generated from constants in `crates/ascii-render/examples/support/cell_font.rs`, so shipped previews rasterize no system or third-party font; `--font` is for local comparison only.

**Evidence.** `crates/ascii-scene/tests/event_horizon.rs` pins per-preset character and colored-frame hashes after 600 steps on the synthetic fixture font, checks seed determinism, identical frames at 20/30/60 presentation fps, still/reduced-motion immobility, live versus exact-step export parity, colored-frame table binding, budget and cancellation errors, rejection of recorded signal tracks, bounded 1 x 1 to 1,024 x 64 / 64 x 1,024 / 256 x 256 grids and the declared reservation at 65,536 cells. `crates/ascii-package/tests/scene_extensions.rs` covers the scene 1.1 contract. The ignored `benchmark_27_sixty_second_timelines` (release, Windows development machine shared with concurrent builds; not a reference-hardware measurement) measured per-advance p50 of 0.12-0.18 ms for `calm` and 0.19-0.29 ms for `intense` at 160-320 x 48 cells, and 0.1 microseconds for `still`; p95/p99 tails of 1-10 ms were dominated by host contention. Logical state was 93,280 / 139,360 / 185,440 bytes. macOS and Linux runs are not yet recorded.

### SCN-013 Event Horizon v2 ray-traced black hole (scene 1.2 extension)

`ascii_scene::EventHorizonV2Generator` (`builtin.event-horizon` version 3; version 2 before the photon-ring fix below) replaces the v1 artistic approximation with a physically based image of a non-rotating (Schwarzschild, `M = 1`) black hole and a thin accretion disk. v1 is unchanged and keeps its goldens; v2 is a separate node kind so existing packages render exactly as before.

**Geometry.** Each cell is supersampled (1, 2 × 2 or 3 × 3 rays by quality tier). Every ray is a null geodesic in its own orbital plane: `u(phi)` (with `u = 1/r`) is read from a process-wide deflection table built once by RK4 integration of the Binet equation `u'' + u = 3u^2` (224 impact-parameter rows, quartic-spaced around the critical value `b_c = 3 sqrt 3` and up to `b_c + 45`, × 256 sweep columns over `0..3 pi`, 8 substeps per column; captured orbits are marked). Rays beyond the table use the weak-field orbit `u = sin(phi)/b + (1 - cos(phi))^2 / b^2`. The ray crosses the disk plane at sweeps `phi_0 + n pi`: `n = 0` is the primary image (the near side passing in front of the lower half of the shadow and the far side lensed into the arch over it), `n = 1` the secondary image beneath the shadow, and `n >= 2` images, each about `e^-pi` thinner, are integrated analytically as one continuous photon ring just outside `b_c`. Rays with `b < b_c` that reach the horizon before crossing the disk make the solid shadow.

**Emission.** The disk runs from `disk_inner` (default 6 M, the ISCO) to `disk_outer`, with the Page-Thorne (Novikov-Thorne, `a = 0`) flux, a 30% smoothstep fade at the outer edge and local temperature `T proportional to F^(1/4)` scaled to `temperature`. Keplerian orbits give the redshift `g = sqrt(1 - 3/r) / (1 - Omega lambda)` (gravitational redshift plus Doppler), blended by `beaming`; intensity scales as `g^4` and the observed temperature as `g T`, so the approaching side is brighter and whiter-blue and the receding side dimmer and amber. Observed temperature indexes a 64-entry blackbody table (Planck spectrum through CIE colour matching, precomputed offline into linear sRGB constants), then an extended-Reinhard tone curve and an sRGB table give the cell colour.

**Photon ring on cheap tiers (version 3).** The integrated photon ring (orders three and above) is analytic and much thinner than a cell. Version 2 evaluated it only at the tier's ray positions, so the `low` tier (one ray per cell), and a `high` preset degraded by the preparation sample cap on a large grid, hit it only where a cell centre happened to land on it and drew a dashed, broken ring. Version 3 integrates the ring on at least `3 × 3` sub-cell samples on every tier (`RING_MIN_SAMPLES_PER_AXIS`); each finer sample is weighted as `samples² / 9` of a main ray, so cell luminance normalisation is unchanged, and a geodesic is traced at that point only when it lies on the ring, to keep the opaque primary image in front of it. `high` output is byte-identical to version 2; only the `low-power` and `reduced-motion` goldens changed. `the_photon_ring_stays_continuous_on_every_quality_tier` scores the ring's upper arch in 48 angular bins on all three tiers and on a sample-capped `480 × 135` grid (version 2 scored 0.85 on `standard`; every tier now scores at least 0.9).

**Texture and motion.** Streaks are value noise in (radius, azimuth − Omega(r) t), long along the orbit and fine across radii, with 1-3 octaves by tier, stretched so a few hot filaments sit on dimmer gas; `Omega` follows Keplerian shear `(6/r)^1.5` relative to `speed` turns per minute at the ISCO, and `spin` chooses counterclockwise or clockwise rotation (which also flips the beamed side). Background stars are a seeded grid seen through the lens (`beta = b - D alpha(b)` with an Einstein radius of 2.3 shadow radii), so they bend around the shadow and smear near the Einstein ring; they twinkle smoothly by at most 55% of their brightness with 2-6 s periods and never flash.

**Glyphs.** Glyph choice uses the engine glyph table's own metrics: per class (blank, horizontal, vertical, the two diagonals, low and high horizontal strokes, star points) preparation ranks every table glyph by mean coverage and `edge_orientation`/ink centroid, then picks 16 density levels. Disk images are horizontal streaks; a partly lit cell whose light sits low or high uses a low or high stroke, and the photon ring uses its tangent class, so arches and the ring stay smooth.

**Determinism.** All geometry uses only correctly rounded IEEE-754 `+ - * / sqrt`, a series logarithm, polynomial `atan2`/sine/cosine and a fixed Newton cube root; nothing calls the platform math library. Preparation quantizes each cell into an 8-byte record; fixed steps only record the step index and every refresh is integer arithmetic on rational time `step / simulation_hz`, so equal steps match at any presentation rate and across platforms.

**Resources and quality tiers.** The deflection table is 116,480 bytes (`EVENT_HORIZON_V2_LUT_BYTES`), built once per process and charged to every runtime's scratch together with `cells × 8` bytes of records and fixed tables; at the 65,536-cell ceiling the logical state stays under the 1 MiB runtime limit. Preparation costs `cells × (samples × 4 + 16)` work units (plus `9` per cell for the analytic photon-ring samples on tiers below `3 × 3`) plus 57,344 for the table and caps the total at 131,072 samples (`EVENT_HORIZON_V2_MAX_PREPARE_SAMPLES`), lowering the tier on large grids. Each refresh costs `6 + 2 × octaves` units per cell: `low` 8, `standard` 10, `high` 12. Cancellation is checked every 1,024 cells. On the Windows development machine (release, shared with concurrent builds, not reference hardware) the ignored `benchmark_preparation_and_frames_at_200_by_60` measured 16-26 ms preparation and 0.3-0.8 ms p50 per advance + colour render at 200 × 60 for the high-tier presets, and 3.7 ms / 0.44 ms for `low-power`.

| Preset | speed | incl. | roll | spin | horizon | inner | outer | temp K | beaming | exposure | stars | twinkle | quality |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| default | 3 | 6 | -4 | ccw | 0.2 | 6 | 20 | 5200 | 0.8 | 1 | 0.35 | 0.5 | high |
| calm | 1.2 | 10 | -3 | ccw | 0.18 | 6 | 18 | 6000 | 0.45 | 0.8 | 0.25 | 0.2 | high |
| intense | 7 | 4 | -6 | ccw | 0.19 | 6 | 28 | 10000 | 1 | 1.4 | 0.5 | 0.8 | high |
| still | 0 | 6 | -4 | ccw | 0.2 | 6 | 20 | 5200 | 0.8 | 1 | 0.35 | 0 | high |
| low-power | 2 | 6 | -4 | ccw | 0.2 | 6 | 20 | 5200 | 0.8 | 1 | 0.25 | 0 | low |
| reduced-motion | 0 | 6 | -4 | ccw | 0.2 | 6 | 20 | 5200 | 0.8 | 0.9 | 0.35 | 0 | standard |

`still` and `reduced-motion` schedule no steps; zero time scale and `background_motion = false` freeze every preset as in v1.

**Portable node and desktop.** Packages reference v2 only through scene version `1.2`, node kind `event-horizon-v2` and feature `scene-event-horizon-v2` (see [scene schema](../package/scene-schema.md#scene-12-extension-event-horizon-v2-scn-013)); scenes 1.0 and 1.1 reject the kind and older hosts refuse it (see [migrations](../package/compatibility-and-migrations.md#event-horizon-v1-to-v2)). The experimental Windows desktop picker offers the default preset as **Horizon**; it uses the desktop's existing four-glyph repertoire, so streak glyphs there are coarser than in the previews.

**Previews and evidence.** `event_horizon_preview -- --model v2 [--preset <name>|all] [--layout wide|portrait|both|<cols>x<rows>] [--scene scene.json]` renders v2 with the cell font's extended v2 character set (`CELL_FONT_V2_CHARACTERS`) and prints per-render timings. `crates/ascii-scene/tests/event_horizon_v2.rs` pins goldens for the six presets and covers descriptor/preset equality with portable values, validation before reservation, seed determinism, 20/30/60 fps parity, still/reduced-motion immobility, live/export parity, colour-frame binding, budget and cancellation errors, recorded-signal rejection, extreme grids and parameters, quality tiers and the peak reservation at 65,536 cells; module tests check the logarithm and strong-deflection constants, capture below `b_c`, the weak-field deflection and periapsis, the Page-Thorne flux peak, the solid shadow, the near band in front of the shadow, the arch and secondary image, the photon ring and the beamed side for both spins. `crates/ascii-package/tests/scene_extensions_v2.rs` covers the scene 1.2 contract.

### SCN-006 clipped cube wireframe (`builtin.cube-wireframe`)

`ascii_scene::CubeWireframeGenerator` projects the twelve edges of a cube with integer fixed-point math only, so cells are identical on every platform. Portable parameters match draft-v1 exactly: `speed` `0..10`, `scale` `0.05..1`, `color` `#RRGGBBAA` (exactly eight hex digits). Out-of-range, non-finite, or malformed values fail with `InvalidConfiguration`; any further control is internal/editor-only (`CubeWireframeControls`: camera distance `0.5..8`, default `4`; cell width/height aspect `0.25..2`, default `0.5`; orbit on/off) and is not a schema parameter. Presets: ambient `0.25 / 0.5 / #aaddffff`, full frame `1 / 1 / #ffffffff`, still (ambient with speed `0`). Preset costs are estimates until measured.

Pipeline per fixed step: rotate vertices (yaw from time, a fixed 20 degree tilt, plus the capped orbit offset), translate to the camera, clip each edge against a near plane at `0.25`, perspective-project into aspect-aware cell space (the unit square is the shorter physical viewport axis, so cell shape does not distort the cube), clip the 2D segment to the grid rectangle with integer Liang-Barsky, then rasterize with a loop of at most `max(|dx|, |dy|) + 1` iterations whose writes are index-checked. Per-cell shade is empty, far edge, or near edge; shades map through `ascii_convert::match_coverage` at coverage `0`, `0.6`, `1` on the immutable glyph table. Speed `1` rotates one sixteenth of a turn per second. Sine and cosine reuse the wave field's integer Bhaskara approximation.

Speed zero is static: the runtime never steps, so rotation and pointer orbit both stop. The orbit is the only signal consumer: an approved normalized pointer position sets a target yaw of at most plus or minus 1/8 turn and pitch of at most plus or minus 1/16 turn; the live orbit slews toward that target by at most a quarter turn per second, so a rapid pointer jump cannot teleport the cube. Without approved pointer data the last target persists. Reduced motion (`background_motion == false`) or zero time scale freezes the scene, including the orbit. Offline export replays recorded `PointerPosition` events and rejects button events.

State is one shade byte per cell plus a fixed 32-byte record (`cells + 32` logical bytes, reported by `resource_estimate()` before activation and reserved before allocation). Per-pass work is `cells + 12 * (columns + rows + 8)`.

`SceneRuntime::render_ascii_frame` and `ExportedFrame::render_ascii_frame` snapshot the current or exact exported step: wire cells carry the configured big-endian sRGBA8 foreground, empty cells are fully transparent, and metadata is bound to the glyph table (and the export font identity).

Evidence: `crates/ascii-scene/tests/cube_wireframe.rs` pins regression cell hashes at steps 0, 200, 400 and 600 of a 600-step 48 x 24 timeline per preset (these detect drift; they are not an independent oracle), and covers the aspect-ratio fixture, tiny grids (1 x 1 to 1024 x 64), a near-plane camera, maximum scale, rapid orbit, denied/disabled/reduced-motion pointer paths, export parity with the live run, snapshot color/binding, and resource reservation. The ignored `benchmark_presets_600_step_timelines` test (`cargo test -p ascii-scene --test cube_wireframe benchmark -- --ignored --nocapture`) printed these per-`advance` durations (600 steps, debug test profile, Windows 11 x64, a shared non-isolated host, so indicative only): ambient 80 x 24 p50 62 us / p95 76 us / p99 1.5 ms and 240 x 67 p50 364 us / p95 2.3 ms / p99 3.7 ms; full frame 80 x 24 p50 63 us / p95 72 us / p99 1.5 ms and 240 x 67 p50 380 us / p95 2.3 ms / p99 3.1 ms; still p50 100 ns. Peak state: 1,952 bytes at 80 x 24 and 16,112 bytes at 240 x 67, excluding allocator overhead. Native visual tolerance, scene-registry wiring (CFG/PKG), desktop integration, and macOS/Linux runs are not part of this slice (macOS/Linux deferred by user decision).

### SCN-002..SCN-005 registry activation and release-profile evidence

**Registry activation (requirement 5).** `ascii_scene::activate_procedural_node` (and `activate_from_scene`) is the single boundary between a draft-v1 package scene and the four procedural field generators. It runs the shared `ascii_package::validate_scene` (closed schema: exact parameter names and bounds, no missing or unknown keys, unregistered kinds rejected) and `validate_graph` (source arity: no incoming edges, valid output, bounded node and edge counts) first, and only then converts the already typed node parameters into `MatrixRainConfig`, `StarfieldConfig`, `WaveFieldConfig` or `NoiseFieldConfig` through their bounds-checking constructors. It defines no second schema and allocates no simulation state; failures are `ActivationError::{Package, Graph, UnknownNode, NotProcedural, Config}`. The `noise-field` node accepts only `scale`, `speed` and `color`; terrain contour spacing, seed and parallax stay typed internal controls and are rejected as unknown parameters if smuggled into a document. Evidence: `crates/ascii-scene/tests/activation.rs` (preset round trips, every schema endpoint and just-outside value, missing/unknown/non-numeric/non-finite parameters, terrain smuggling, incoming-edge and dangling-edge rejection, unknown and non-procedural nodes). Editor reset actions and tooltips remain CFG/UI-owned; the generators' local descriptors carry the group, bound and default metadata they consume.

**Measured simulation cost (requirement 6).** Release profile (`cargo test --release -p ascii-scene`), Windows 11 x64 build 26300, Intel Core i7-13650HX, Rust `1.100.0`, `x86_64-pc-windows-msvc`, run on a shared development machine that was concurrently building other lanes, so tails are indicative rather than reference-hardware numbers. Each of the 27 cases per generator (3 presets x 160/240/320 columns x 20/30/60 FPS) advanced exactly 60 simulated seconds; 600-step determinism timelines and pinned cell hashes are asserted in each generator's own test file. p50/p95/p99 are `Instant` durations around `SceneRuntime::advance`, in nanoseconds, with the range taken across the three frame rates (100 ns clock resolution; 0 ns means below resolution, not free). State bytes are the SCN-001 logical reservation (frame plus generator state, excluding allocator overhead and RSS) and were never exceeded in any 60-second run. Harnesses: `matrix_rain::benchmark_nine_dimension_rate_cases_for_each_preset` and `noise_field::benchmark_noise_field_27_sixty_second_timelines` (ignored, `-- --ignored --nocapture`), `waves::benchmark_27_sixty_second_timelines` (ignored) and `starfield::benchmark_27_cases_for_sixty_second_timelines`. Grid rows follow each harness (see the test files). Noise-field terrain is static (zero simulation steps). Native/GPU presentation and macOS/Linux runs are not measured (macOS/Linux deferred by user decision).

| Generator | Preset | Columns | p50 ns | p95 ns | p99 ns | Logical state bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Matrix Rain | ambient | 160 | 800-1,200 | 1,100-1,600 | 1,200-2,400 | 34,564 |
| Matrix Rain | dense | 160 | 6,400-7,300 | 10,800-12,200 | 11,200-14,400 | 34,564 |
| Matrix Rain | static | 160 | 0 | 100 | 100 | 34,564 |
| Matrix Rain | ambient | 240 | 1,400-2,200 | 2,600-2,900 | 3,100-3,300 | 51,844 |
| Matrix Rain | dense | 240 | 9,900-10,400 | 16,300-18,400 | 17,100-20,700 | 51,844 |
| Matrix Rain | static | 240 | 0 | 100 | 100 | 51,844 |
| Matrix Rain | ambient | 320 | 2,400-3,000 | 3,300-4,600 | 3,700-5,400 | 69,124 |
| Matrix Rain | dense | 320 | 13,900-15,300 | 21,400-23,100 | 24,200-25,300 | 69,124 |
| Matrix Rain | static | 320 | 0-100 | 100 | 100 | 69,124 |
| Starfield | ambient | 160 | 8,800-15,000 | 9,700-25,200 | 19,000-172,000 | 88,808 |
| Starfield | ambient | 240 | 9,600-15,700 | 10,800-17,400 | 22,700-97,900 | 127,208 |
| Starfield | ambient | 320 | 10,400-16,400 | 12,500-20,400 | 29,700-102,900 | 165,608 |
| Starfield | warp | 160 | 30,100-55,100 | 34,600-75,300 | 75,500-246,900 | 124,808 |
| Starfield | warp | 240 | 31,000-55,800 | 50,200-78,000 | 152,400-337,900 | 163,208 |
| Starfield | warp | 320 | 31,700-56,400 | 48,500-77,700 | 221,900-567,700 | 201,608 |
| Starfield | still | 160 | 0 | 100 | 100 | 88,808 |
| Starfield | still | 240 | 0 | 100 | 100 | 127,208 |
| Starfield | still | 320 | 0 | 100 | 100 | 165,608 |
| Waves | calm | 160 | 259,300-265,200 | 323,300-339,300 | 404,300-771,100 | 57,602 |
| Waves | calm | 240 | 362,000-565,000 | 715,900-747,600 | 800,300-1,183,500 | 129,602 |
| Waves | calm | 320 | 1,023,300-1,066,500 | 1,544,000-1,625,400 | 2,323,500-2,635,500 | 230,402 |
| Waves | contour | 160 | 163,400-257,700 | 268,600-378,300 | 314,900-789,000 | 57,602 |
| Waves | contour | 240 | 416,600-586,600 | 657,200-914,600 | 839,100-1,436,600 | 129,602 |
| Waves | contour | 320 | 1,087,000-1,106,800 | 1,893,600-3,232,600 | 3,438,600-8,668,800 | 230,402 |
| Waves | still | 160 | 0 | 100 | 100 | 57,602 |
| Waves | still | 240 | 0 | 100 | 100 | 129,602 |
| Waves | still | 320 | 0 | 100 | 100 | 230,402 |
| Noise field | cloud | 160 | 227,700-237,000 | 359,900-562,000 | 2,062,900-2,657,500 | 57,616 |
| Noise field | cloud | 240 | 530,700-542,000 | 1,380,900-1,515,800 | 4,140,300-5,054,500 | 129,616 |
| Noise field | cloud | 320 | 978,700-1,302,000 | 2,476,300-2,624,600 | 8,187,400-12,084,800 | 230,416 |
| Noise field | fine-noise | 160 | 232,700-240,800 | 387,300-446,000 | 2,016,500-2,397,500 | 57,616 |
| Noise field | fine-noise | 240 | 521,900-691,200 | 1,019,100-1,248,400 | 2,891,300-3,800,500 | 129,616 |
| Noise field | fine-noise | 320 | 980,200-1,018,200 | 2,525,300-2,691,500 | 8,951,700-12,485,500 | 230,416 |
| Noise field | terrain | 160 | 0 | 100 | 100 | 57,616 |
| Noise field | terrain | 240 | 0 | 100 | 100 | 129,616 |
| Noise field | terrain | 320 | 0 | 100 | 100 | 230,416 |

Resource estimates are reported before activation by each generator's `ResourceEstimate` and are checked against the runtime caps without altering saved artistic values; the starfield effective count additionally honours `scene.max-particles` and reports requested and effective counts separately.

## Simulation

`ascii-scene` uses an integer Q16.16 fixed-step clock and a default catch-up maximum of four steps (configurable from one through eight). The finite time-scale parameter is rounded to Q16.16 during validation. Each advance clamps elapsed simulation time to that step budget; a 60-second resume gap therefore cannot cause more than the configured number of updates. A zero time scale or disabled background motion skips simulation and frame regeneration, with zero estimated per-advance work units.

The particle field caps the grid at 1,024 columns, 1,024 rows, and 65,536 cells; particles at 20,000; and per-runtime logical storage at 1 MiB. A runtime advance is bounded to 1,000,000 estimated work units, counting grid writes and bounded particle passes; export preflight also charges its recorded-event scan against that cap. Velocity is clamped to 64 cells/second; initial acceleration is bounded to ±1 cell/second² and pointer attraction is combined under the 16 cells/second² descriptor cap; lifetime is at most 7,200 simulation ticks. A single bounded pass updates each active particle per fixed step; collision solving is not implemented. Character-grid output is discrete, so no render interpolation is exposed. Character and particle buffers are allocated after checked preflight and reused.

The default shared aggregate resource budget is 4 MiB. The maximum current logical estimate is 902,144 requested bytes per runtime (65,536 `char` cells plus 20,000 32-byte particle records), or 3,608,576 requested bytes for four such previews. These requested-storage estimates exclude allocator over-allocation, allocator metadata, and process RSS. Node identifiers are limited to 128 UTF-8 bytes and recorded export tracks to 65,536 events.

## Implemented SCN-001 slice

The version-1 `builtin.particle-field` descriptor reports five typed, bounded parameters: seed (`u32`, default 1), time scale (finite 0..4, default 1), particle cap (0..20,000, default 2,000), simulation frequency (15..120 Hz, default 60), and background motion (default enabled). The generator-local parameter metadata is not a settings registry, persistent CFG contract, or package schema. Settings persistence and graph semantics remain owned by CFG and PKG.

The built-in generator emits direct character cells and supports only normalized pointer-position signals. `ApprovedSnapshots` can retain normalized pointer, button, window-rectangle, or battery values only when the host explicitly approves the matching capability; pointer attraction consumes only the approved pointer position and never observes the OS or global state itself. Q0.16 coordinates map linearly to grid Q16.16; each fixed step adds one-eighth of the shortest wrapped pointer delta to base acceleration, clamped to the 16 cells/second² descriptor cap. Empty snapshots and explicit idle export remain valid no-input paths. No application UI or native input adapter is claimed.

Unit and integration regressions in `crates/ascii-scene/src/generator.rs` and `crates/ascii-scene/tests/contracts.rs` check same-seed exact cells across 600 fixed steps, trait-driven runtime dispatch and preparation-failure reservation cleanup, exact exports for seeds 0 and `u32::MAX`, deterministic synthetic pointer interaction and recorded-track replay, last-event-wins duplicate ordering, future-event exclusion, the maximum-event/two-scan work boundary before reservation, independent node and effect streams, default/configured catch-up boundaries, static behavior, buffer reuse, aggregate resource budgets, capability filtering, unsupported-event rejection, and invalid input/resource failures. The suite is contract evidence, not a performance benchmark. No native visual, cross-device, or wall-clock performance measurement is claimed.

## Determinism

Version 1 pins SplitMix64 for random streams. Node seeds use FNV-1a-64 over the versioned node domain, little-endian `u32` scene seed, and length-prefixed UTF-8 node ID; effect seeds use a separate versioned domain and include both node and effect IDs. IDs are bounded to 128 bytes; adding a node or effect does not consume an existing stream. Particle state and fixed-step accumulation use integer Q16.16 arithmetic. Under identical parameters, dimensions, and step track, the implementation produces exact same-version character cells; no cross-version serialized-state guarantee is implied.

`ExportContext` requires a selected start timestamp, validated scene parameters/seed, settings fingerprint, font identity, and a recorded normalized event track or explicit idle fallback. Recorded tracks are nondecreasing by step and capped at 65,536 events. Only signals declared by the selected generator are replayed; unsupported kinds fail before runtime reservation. Pointer position persists from its event step onward, while button events are supplied only to their indexed step. Events at a step are processed in input order, so the last pointer position at duplicate steps wins and button order is preserved; no more than 256 button events are approved for one step, and an oversized per-step button batch is rejected in full by the snapshot filter. Step-zero input applies before the first update; a future event beyond the requested output step is retained in the returned track but does not affect that frame. A single forward cursor makes replay O(events + steps); checked preflight charges both full-track scan bounds (supported-signal validation and replay) against the work-unit cap before runtime reservation, with no per-step allocation. Empty recorded tracks and explicit idle fallback perform no synthetic interaction. No event is acquired from the OS, and no native capture is part of export.

## Creator affordances

Descriptor metadata groups the five bounded particle-field parameters and supplies descriptions suitable for control labels/tooltips, along with baseline and static preset values. A local runtime can use empty snapshots or host-approved normalized pointer snapshots without global observation permission. The built-in particle field supports deterministic pointer attraction only; no application controls, preview UI, live input adapter, or native consumer are implemented here. Particle-field preset cost is explicitly an estimate; no particle-field benchmark or native visual measurement is claimed. The separate SCN-002 matrix-rain simulation measurements above are not native-renderer performance results.

## SCN-011 design proposal: finite mathematical fields

**Status: proposal for review; no formula below is implemented or registered by this design.** This decision compares candidate patterns against portable `waves` and `noise-field` entries and the proposed terrain-contour family. Terrain contour is documented as a proposal, not an implemented family. The new candidates below require a versioned extension and are not scene-version 1.0 capabilities.

### Existing-family comparison

| Request / visual | Existing representation | Decision |
| --- | --- | --- |
| Smooth periodic bands, traveling waves, or two-axis interference | `waves` provides bounded amplitude, frequency, speed, and color; two waves can be composed where existing graph arity permits. | Use existing `waves`; do not add a second sinusoid family. |
| Organic mottling / slowly changing field | `noise-field` provides bounded scale, speed, and color. | Use existing `noise-field`; its algorithm/version contract owns exact output. |
| Isolines over terrain-like or scalar content | Terrain contour is a documented proposed family; contour spacing over an existing field is a conversion/composition concept. | No new math family proposed; availability remains subject to that family's future implementation. |
| Concentric rings | Neither a single `waves` node nor noise expresses center-origin radial phase in its schema. | Candidate `radial-wave` below, as a versioned built-in. |
| Two-frequency interference | Composable from two `waves` nodes where registry and graph composition permit. | Reject as a separate family; existing built-ins suffice. |

### Candidate decision table (all values proposed)

Coordinates are converted to signed Q16.16 by round-to-nearest, ties-to-even; `center_x`/`center_y` and `phase_turns` convert from Q0.16 by dividing their unsigned integer value by 65536. `speed_q8_8` converts by dividing by 256; `gain_q8_8` likewise. Multiplication results return to Q16.16 with round-to-nearest, ties-to-even; addition/subtraction are checked. Output `v` is converted to signed Q1.15 with round-to-nearest, ties-to-even and clamp to `[-32768,32767]`. `t` is a fixed-step tick in `[0,65535]`; outside this domain reject before reservation. Phase uses checked signed 64-bit Q16.16 arithmetic followed by Euclidean fractional reduction to `[0,1)`, never wraparound. No wall clock, random generator, per-node seed, downloaded data, or expression evaluator is used. Unknown fields and non-finite values reject before allocation.

| Candidate and formula | Finite typed parameters (inclusive bounds; default) | Singular/domain outcome | Deterministic fixture (exact signed-Q1.15 expected values, rows top-to-bottom) | Maximum work |
| --- | --- | --- | --- | --- |
| `radial-wave`: let `d²=(x-cx)²+(y-cy)²`; `u=frac(cycles*d² + speed_q8_8*t/256 + phase_turns/65536)`; `v=1 - 4*min(u,1-u)`. This triangle-wave phase defines concentric rings without sqrt or trig. | `center_x`,`center_y`: `u16` Q0.16 `[0,65535]` (`32768`); `cycles`: `u8` `[1,32]` (`1`); `speed_q8_8`: `i16` `[-256,256]` (`0`); `phase_turns`: `u16` `[0,65535]` (`0`). | No division by radius or singular center; `frac` uses Euclidean modulo in `[0,1)`. `t` outside `[0,65535]` rejects; phase arithmetic uses checked 64-bit intermediates and Euclidean modular reduction, never wraparound. Overflow rejects at preflight. | 3×3; center `(32768,32768)`, cycles `1`, speed `0`, phase `0`, tick `0`. Expected `[[3640,18204,3640],[18204,32767,18204],[3640,18204,3640]]`. Repeat at identical inputs must be byte-identical. | Count each normalized coordinate conversion as 3 units (integer add, multiply, divide/round); dx/dy as 2; squares and sum as 3; cycles multiply as 1; phase/speed conversion and addition as 4; Euclidean frac as 2; min/triangle as 2; output conversion/clamp as 2. Total `≤25` work units/cell including fixed center/phase conversion allowance; one output field, no scratch. At most 40,000 cells per invocation (`≤1,000,000` work units), also bounded by implemented runtime's 65,536-cell ceiling. |
| `saddle-field`: `v=clamp(gain_q8_8/256 * 4(x-½)(y-½) + bias_q1_15/32768, -1, 1)`. | `gain_q8_8`: `u16` `[0,1024]` (`256`, i.e. gain 1); `bias_q1_15`: `i16` `[-32768,32767]` (`0`). | No singularity. Checked intermediate overflow rejects at preflight; clamp only the final value before Q1.15 output conversion. | 3×3; gain `256`, bias `0`, tick `0`. Expected `[[14564,0,-14564],[0,0,0],[-14564,0,14564]]`. Repeat at identical inputs must be byte-identical. | Count coordinates as 6 units; centered coordinates as 2; product and scale as 3; bias addition as 1; clamp and output conversion as 2. Total `≤14` work units/cell plus 2 fixed parameter-conversion units; one output field, no scratch. At most 65,536 cells per invocation (`≤917,506` work units including parameter conversion), also bounded by implemented runtime's 65,536-cell ceiling. |

Fixture fractions are exact before fixed-point conversion: radial corners `1/9`, edge middles `5/9`, center `1`; saddle corners have signed magnitude `4/9` and all other cells are zero. With specified Q16.16 conversion and operation rounding, radial corner Q16.16 phase is `14564`, edge phase is `7282`, and saddle corner magnitude is Q16.16 `29128`. Final Q1.15 values are radial `3640`/`18204`/`32767` and saddle `±14564`/`0`. These are analytically calculated expected values for proposed algorithms, not observed implementation outputs.

Work units are proposal accounting: each listed primitive operation costs one unit, and comparisons/clamps/rounding/modulo each cost one, except the explicitly grouped coordinate conversion counts as three. Counts deliberately include coordinate conversion, radial square distance, phase work, and final conversion; radial includes a conservative fixed center/phase conversion allowance, while saddle includes its two fixed parameter conversions. A future implementation must instrument/verify each operation category, reject dimensions whose checked product exceeds both the candidate work ceiling and the engine's actual 65,536-cell cap, and demonstrate no undercounting. These are proposed ceilings, not measured runtime data.

### Measurable implementation acceptance proposal

An implementation issue must require a versioned descriptor and closed typed parameter schema; exact same-version golden values above plus repeated-run equality; tick-domain, zero/maximum dimension, checked-overflow, and invalid-parameter rejection before reservation; measured per-category and total work at one-cell and maximum candidate grids without exceeding the stated ceilings; no per-frame allocation; and rejection of unsupported schema versions without changing the active safe scene. Exact same-version output is the quality target; any algorithm/output change requires a new algorithm version and reviewed golden update. No benchmark or implementation evidence is claimed here.

Reduced motion freezes the tick at the selected initial value and must not schedule continuous redraws for a static candidate. Export uses the explicit bounded start tick and fixed-step track and must match these same-version fixtures exactly. Neither formula consumes live signals, wall clock, optional host capabilities, or downloaded assets. Offline export is proposed only after conformance; it is not current engine support.

### Unresolved artistic choices and versioning

Reviewers must decide whether the triangle-wave radial profile is artistically preferable to sinusoidal rings, aspect-corrected distance, contrast mapping, saddle orientation, and UI exposure. No palette, glyph ramp, native tolerance, or benchmark hardware is chosen here.

Add approved generators only under a new schema version or explicitly negotiated feature extension defining node IDs, exact parameter types/defaults/bounds, serialization and algorithm versions, required-node behavior, deterministic fixtures, and checked work accounting. A v1 reader must reject unknown kinds and fields; unsupported required features fail closed. Conformance requires schema rejection fixtures, exact deterministic CPU goldens, max-dimension/work-bound cases, and reduced-motion/export tests. This proposal does not change engine capability.
