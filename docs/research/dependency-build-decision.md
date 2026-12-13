# Dependency build-family decision (REL-010)

Status: **partial evidence, no family locked for release.** Only one host was available (Windows 11 x64, MSVC). Everything not listed under "Observed" is **not-run**, not passed. Research metadata (egui-wgpu 0.37.0 / wgpu ^30.0) is a candidate, not a proven lockfile, until the matrix below is filled for each target.

Evidence base: `origin/main` at `b3ff89156d675fc0b6a4ce7e29769a693b1ad6b7`, 2026-12-13.

## Observed

### Graphics/UI family: egui-wgpu 0.37.0 + wgpu 30.0.2 + winit 0.30.13 + raw-window-handle 0.6.2

Probe: `tests/spikes/dependency-family/graphics/` (standalone, `[workspace]`-isolated, exact `=` pins, committed `Cargo.lock`). It names one type from each crate; it does not open a window or create a surface, so it proves resolution, single-version coherence, compile and link only.

| Item | Value |
|---|---|
| Toolchain | rustc 1.100.0 (0ef1bc386 2026-11-09), the workspace `rust-toolchain.toml` / `rust-version = "1.100"` (no lower MSRV is claimed or tested) |
| Target | `x86_64-pc-windows-msvc` |
| Clean-build command | `cd tests/spikes/dependency-family/graphics && cargo build --locked` |
| Outcome | PASS: builds and links; binary prints `family-probe-linked` and exits 0 |
| Resolved versions | egui 0.37.0, egui-wgpu 0.37.0, wgpu / wgpu-core / wgpu-hal / wgpu-types 30.0.2, winit 0.30.13, raw-window-handle 0.6.2 (single copy of each in the lock) |
| Cargo.lock sha256 | `54aa9d5c1f0a0f7be9218df69e892d7dad3b49e7c84a01e9eafdf99ca98ec878` |
| Cargo.toml sha256 | `40cdde17674ccb9935463ab3cc5459705e62e2e1018c9d8242f8e3636bcb4b22` |
| Features | egui-wgpu `winit` only (default features off); wgpu default features off; winit `rwh_06` only |
| Licenses (crate metadata) | egui, egui-wgpu, wgpu*: MIT OR Apache-2.0; winit: Apache-2.0; raw-window-handle: MIT OR Apache-2.0 OR Zlib |

Note: the shipping workspace currently pins `wgpu =0.19.4` (`ascii-render`, `ascii-platform`) and uses no egui. Adopting this family means a wgpu 0.19.4 -> 30 migration; that is not done or tested here.

`x86_64-unknown-linux-gnu` `cargo check` with `winit` defaults off fails (`compile_error!`: no backend selected). With `x11`/`wayland` enabled on this Windows host it fails in a native `pkg-config` step (no cross sysroot). Linux is therefore **not-run** and needs a native Linux host.

## Not run

| Item | Reason | Needed |
|---|---|---|
| Graphics probe on Linux x64/arm64, macOS x64/arm64, Windows arm64 | No such host/toolchain/sysroot | Native hosts or CI runners; record in the matrix below |
| Native surface creation / present with the family on any target | Probe is compile/link only; no GPU/driver/compositor session recorded | Named OS, GPU, driver, session |
| `ffmpeg-the-third` vs `ffmpeg-next` comparison (decode, seek, EAGAIN, drain, B-frames) | Neither wrapper was built or exercised; this host has no FFmpeg dev libraries and no pinned FFmpeg source build was run. The workspace uses `ffmpeg-sys-next =9.1.1` directly, which is not evidence for either wrapper | Pinned FFmpeg source+config via `tools/ffmpeg/build.ps1` (or per-OS equivalent), a rights-cleared tiny B-frame fixture with license/revision/SHA-256, one decoder trait with both wrappers behind it |
| FFmpeg source/config hashes, native ABI, enabled codecs, licenses | Depends on the above | Record in release metadata per `docs/tech-stack/dependency-selection-and-version-policy.md` |

Wrapper maintenance activity is not selection evidence; no wrapper is selected here.

## Decision

- Graphics: **candidate only**. egui 0.37.0 / egui-wgpu 0.37.0 / wgpu 30.0.2 / winit 0.30.13 / raw-window-handle 0.6.2 compiles and links as one coherent set on Windows x64. It is not locked for release until the remaining targets and a real surface test pass; otherwise document the excluded target or fallback.
- FFmpeg wrapper: **no decision** (not-run). No moving branches; pin by exact version when evidence exists.
- MSRV: no value invented; the project toolchain is 1.100.0.

## Hardware-decode follow-up measurement

API availability of hardware decode (D3D11VA/DXVA, VideoToolbox, VAAPI/VDPAU) is not evidence of benefit. A follow-up must measure end to end on a named machine and driver, using the same pinned fixture and settings for software vs hardware:

- decode-to-presented-frame latency and dropped frames at the target frame rate;
- CPU time, GPU time, and GPU-to-CPU / CPU-to-GPU transfer bytes per frame (the readback needed for ASCII conversion can cancel gains);
- package/system energy over a fixed duration (e.g. 10 minutes) using the platform's counters, with idle baseline;
- failure/fallback behavior (device lost, unsupported profile) and memory use.

Accept hardware decode only if it wins on energy or CPU at equal output; record results in the evidence directory `tests/evidence/gates/M0/`.

## Matrix (to fill)

| Target | Graphics family compile/link | Surface test | ffmpeg-the-third | ffmpeg-next |
|---|---|---|---|---|
| x86_64-pc-windows-msvc | PASS (compile/link only) | not-run | not-run | not-run |
| aarch64-pc-windows-msvc | not-run | not-run | not-run | not-run |
| x86_64-unknown-linux-gnu | not-run | not-run | not-run | not-run |
| aarch64-unknown-linux-gnu | not-run | not-run | not-run | not-run |
| x86_64-apple-darwin | not-run | not-run | not-run | not-run |
| aarch64-apple-darwin | not-run | not-run | not-run | not-run |
