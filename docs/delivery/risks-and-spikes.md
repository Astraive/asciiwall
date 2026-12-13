# Risk register and proof-of-concept gates

## Risk-based work, not optimistic assumptions

| Risk | Impact | Required spike | Pass evidence / fallback |
|---|---|---|---|
| Windows shell hierarchy changes | Wallpaper above icons or invisible | Minimal attach/detach on named current builds | Survives Explorer/Win+D; otherwise preview/static only |
| macOS Spaces/Stage Manager behavior | Wrong desktop/fullscreen layering | AppKit-only host across spaces/screens | Nonactivating below icons; restrict supported configurations if not |
| Wayland lacks required protocol | No host or reactions | Capability discovery on selected compositors | Explicit limited mode; no privileged workaround |
| Qt/GNOME presentation copies too expensive | Shell stalls, power drain | Offscreen versus glyph-buffer bridge comparison | Measured responsive shell; keep experimental if budgets fail |
| FFmpeg wrapper/native ABI mismatch | Build/runtime crash | Minimal decode/seek/drain on each target | Locked working family; replace wrapper behind abstraction |
| Codec/parser attack | File/privacy compromise | Restricted worker denial tests and fuzzing | No unrelated file/network access; otherwise trusted-input-only build |
| Structural matcher too slow | Low FPS or battery drain | Same-quality CPU profile with shortlist sizes | Adjust grid/candidates; GPU compute only after evidence |
| Temporal stabilization smears motion | Poor perceived quality | Fast motion/hard-cut comparative fixtures | Tunable penalty and reliable history reset |
| Multi-monitor/GPU lifetime errors | Crash/leaks | Hotplug/scale/GPU-loss stress | No stale leases or leaked resources |
| Exact window geometry unavailable | Misleading interaction feature | Per-adapter metadata matrix | Disable geometry effects; retain other modes |
| Export portability fails | Shared package missing assets/font | Clean-machine network-denied round trip | All assets declared; fallback or block export |
| Library signing/CI compromise | Malicious trusted distribution | PR privilege review and key-rotation rehearsal | Separate signing, immutable artifacts, verified catalogs |
| License uncertainty | Distribution/legal exposure | Asset/native dependency ledger review | Exclude uncertain assets/build components |
| UI complexity overwhelms users | Unusable settings surface | First-run/editor usability tests | Basic presets plus searchable advanced controls |
| Tray unavailable | User cannot stop wallpaper | Tray-less desktop test | Relaunch and CLI controls always work |
| Process isolation overhead | Latency/memory copies | Shared-buffer and multi-output benchmark | Coherent batching/sharing without weakening boundaries |

## Decision register (QA-008)

Status as of this register: **no spike below has produced pass evidence.** This repository contains documents, schemas and fixtures only; no native attach, codec build, confinement, benchmark or usability receipt exists in `tests/evidence/`. Every row is therefore `OPEN`. A row moves to `PASS` or `FALLBACK-APPLIED` only when its owner links a receipt that names the exact environment (OS build, compositor, GPU, toolchain) and the observed result. Blank, narrative-only or optimistic evidence is rejected; unknowns stay `OPEN`, and an experimental adapter is never advertised as supported while its row is `OPEN`.

Status values: `OPEN` (no evidence), `PASS` (receipt linked), `FALLBACK-APPLIED` (spike failed; fallback in force and documented in the support matrix).

| # | Risk | Spike (one question) | Observed result | Go/no-go fallback if the spike fails | Status | Resolution owner (ticket) | Priority |
|---|---|---|---|---|---|---|---|
| R01 | Windows shell hierarchy changes | Does a minimal attach/detach survive Explorer restart and Win+D on named current builds? | none recorded | Unsafe layering: preview/static only | OPEN | WND-001, then WND-002 | 1 |
| R02 | macOS Spaces/Stage Manager | Does an AppKit-only nonactivating host stay below icons across spaces/screens? | none recorded | Restrict supported configurations | OPEN | MAC-001 | 3 |
| R03 | Wayland lacks required protocol | Which compositors expose the needed protocols (capability discovery)? | none recorded | Explicit limited mode; no privileged workaround | OPEN | LNX-003 | 3 |
| R04 | Qt/GNOME presentation copies too expensive | Offscreen vs glyph-buffer bridge: does the shell stay responsive within budget? | none recorded | Stalled shell bridge: keep experimental | OPEN | LNX-004, LNX-005, LNX-007 | 2 |
| R05 | FFmpeg wrapper/native ABI mismatch | Does minimal decode/seek/drain work on each target with the chosen wrapper? | none recorded | Locked working family; replace wrapper behind abstraction | OPEN | REL-010, VID-002 | 1 |
| R06 | Codec/parser attack | Do restricted workers deny unrelated file/network access; does fuzzing find escapes? | Windows (SEC-002, [receipt](../../tests/platform/windows-worker-confinement.md#sec-002-confinement-spike-decision)): file read/write and child creation denied, CPU/commit limits terminate the worker, loopback denial inconclusive, DNS and nested media I/O not run; Windows runs in reduced isolation with untrusted community media disabled. macOS/Linux: none recorded | Failed confinement: trusted-input-only build | OPEN | SEC-002 (Windows), SEC-003 (macOS), SEC-004 (Linux), SEC-005 | 1 |
| R07 | Structural matcher too slow | Same-quality CPU profile at several shortlist sizes: is FPS/battery acceptable? | none recorded | Evidence-based lower density/candidate count; GPU compute only after evidence; never weaken boundaries | OPEN | CNV-007, CNV-008, CNV-012 | 2 |
| R08 | Temporal stabilization smears motion | Do fast-motion/hard-cut fixtures show acceptable smear with the default penalty? | none recorded | Tunable penalty and reliable history reset | OPEN | CNV-010, CNV-012 | 3 |
| R09 | Multi-monitor/GPU lifetime errors | Does hotplug/scale/GPU-loss stress leave stale leases or leaks? | none recorded | No stale leases or leaked resources; otherwise block the feature | OPEN | RND-003, MON-003, PERF-006 | 2 |
| R10 | Exact window geometry unavailable | Which adapters report usable geometry (per-adapter metadata matrix)? | none recorded | Disable geometry effects; retain other modes | OPEN | WND-001, WND-003, LNX-002, MAC-002 | 3 |
| R11 | Export portability fails | Does a clean-machine, network-denied round trip reproduce the package? | none recorded | All assets declared; fallback or block export | OPEN | PKG-009, PKG-010, PKG-012 | 3 |
| R12 | Library signing/CI compromise | Does PR privilege review plus a key-rotation rehearsal pass? | none recorded | Separate signing, immutable artifacts, verified catalogs | OPEN | REL-001, SEC-008 | 2 |
| R13 | License uncertainty | Does the asset/native dependency ledger review clear every item? | none recorded | Exclude uncertain assets/build components | OPEN | LEG-001, REL-002, FNT-003 | 2 |
| R14 | UI complexity overwhelms users | Do first-run/editor usability tests succeed without help? | none recorded | Basic presets plus searchable advanced controls | OPEN | UIX-001, UIX-002 | 3 |
| R15 | Tray unavailable | On a tray-less desktop can the user still stop the wallpaper? | none recorded | Relaunch and CLI controls always work | OPEN | CLI-003, SEC-001 | 3 |
| R16 | Process isolation overhead | Shared-buffer and multi-output benchmark: are latency and copies within budget? | none recorded | Coherent batching/sharing without weakening boundaries | OPEN | PERF-002, PERF-003, PERF-006 | 2 |

Priority 1 rows (R01, R05, R06) cover Windows attachment, graphics/codec compilation and worker restrictions, and must report before a large gallery/editor is built. Shell-bridge feasibility (R04) is priority 2 alongside them.

### Stop decisions

These are fixed in advance so a failed spike changes scope, not safety:

- Unsafe Windows layering: ship preview/static only.
- Stalled shell bridge (Qt/GNOME): keep the adapter experimental and unadvertised.
- Failed worker confinement: trusted-input-only build; untrusted media is not decoded.
- Slow structural matching: lower density or candidate count based on measurements. Do not remove validation, confinement or bounds to regain speed.

### Unresolved details and owners

| Detail | Owner (ticket) | Status |
|---|---|---|
| Minimum OS versions / compositor matrix | WND-001, MAC-001, LNX-001, LNX-003 | OPEN |
| Final Rust MSRV and graphics family | REL-010, RND-001 | OPEN |
| FFmpeg binding/build family | REL-010, VID-001, VID-002 | OPEN |
| Plasma/GNOME presenter path | LNX-005, LNX-007 | OPEN |
| Hardware decode benefit | PERF-004, VID-002 | OPEN |
| Sandbox primitives per OS/distribution | SEC-002 (Windows primitives recorded in the [receipt](../../tests/platform/windows-worker-confinement.md#sec-002-confinement-spike-decision)), SEC-003, SEC-004 | OPEN |
| Catalog key operation and rotation | SEC-008 (process and nonproduction rehearsal in [catalog key operations](../security/catalog-key-operations.md#recovery-rehearsal-record)), REL-001 (production key ceremony) | OPEN |

### Spike receipt template

Each spike records, under `tests/evidence/` (or a linked issue comment): the single question; the disposable experiment (prototype code is not carried into production without tests and security review); the exact environment; the observed result; the go/no-go decision and which fallback now applies. Findings and small reproducible fixtures are kept; unexplained hacks are not.

## Spike discipline

A spike has one question, a minimal disposable experiment, the exact environment, observed result, and a go/no-go decision. It is not production implementation and should not be merged wholesale without tests/security review. Preserve findings and small reproducible fixtures instead of a pile of unexplained hacks.

Prioritize Windows attachment, dependency/codec compilation, worker restrictions, and shell-host bridge feasibility before building a large gallery/editor. These can invalidate assumptions that ordinary preview demos do not exercise.

## Unresolved details intentionally retained

Exact minimum OS versions, chosen FFmpeg binding/build, final Rust MSRV, Qt/GNOME presenter path, hardware decode benefit, sandbox primitives per distribution, and trusted catalog key-management process require implementation evidence. The documentation recommends a direction but does not invent successful results.

## Scope control

Custom executable plugins, arbitrary shaders, lock-screen wallpaper, microphone/system-audio capture, per-pixel app-window masks, universal Wayland parity, and automatic binary updates are not stable-v1 prerequisites. Each is a separate risk decision with its own user value and security cost.

A high-quality small release is preferable to enabling fragile hidden features to satisfy a checklist. The full blueprint remains useful as a roadmap while support claims stay narrow and truthful.

### Stable-v1 exclusions (research kept separate)

None of the following is a stable-v1 prerequisite, and none has a register row that gates v1: custom executable plugins, arbitrary shaders, lock-screen wallpaper, microphone/system-audio capture, per-pixel window masks, universal Wayland parity, automatic binary self-update. Any research on them is tracked as optional feature research, each needing its own user-value and security-cost decision, and must not block or be implied by a v1 support claim.
