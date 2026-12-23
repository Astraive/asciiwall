# Dependency selection and version policy

## Research snapshot, not a lockfile

On 2026-11-11 the published metadata inspected for `egui-wgpu 0.37.0` listed `wgpu ^30.0` and optional `winit ^0.30.13`. The FFmpeg wrapper pages showed `ffmpeg-the-third 6.0.0+ffmpeg-9.0` and `ffmpeg-next 9.0.0`. These are observations, not recommendations to copy version numbers blindly into a manifest. [S25](../research/source-register.md#s25) [S29](../research/source-register.md#s29) [S30](../research/source-register.md#s30)

Choose a coherent graphics/UI family first, then compile it on every target. Do not independently select the newest version of each crate and assume GPU callback types or raw-window-handle versions match. Pin the resolved application graph in `Cargo.lock` and document the minimum supported Rust version after actual builds.

## Binding selection gate

Compare both FFmpeg wrappers on current ABI coverage, supported FFmpeg versions, build scripts, error propagation, frame ownership, unsafe surface, cross-compilation, published issue activity, and security response. The description of one fork calling another abandoned is not sufficient maintenance evidence. Keep all binding-specific types inside `ascii-media`.

Record the exact FFmpeg source revision, build configuration, enabled codecs/demuxers/protocols, compiler, library hashes, licenses, and patches in release metadata. A Rust wrapper version alone cannot establish native-library compatibility or legal obligations. [S33](../research/source-register.md#s33)

## Policy

Application crates share workspace dependencies. Use explicit feature flags and disable unnecessary codecs, network protocols, default backends, or optional integrations. Do not pull `latest`, a moving Git branch, or wildcard production versions. Toolchain updates and dependency updates get dedicated pull requests with lockfile diffs and platform tests.

## Current executable dependency pins

`ascii-convert` pins `fontdue = "=0.9.3"` with default features disabled and only `hashbrown` enabled; the default SIMD and parallel features are not active. It pins `sha2 = "=0.10.9"` for glyph-table identity. `ascii-author` pins the oxc TypeScript parser family at `=0.146.0` (see the [SDK-006 record](#sdk-006-oxc-typescript-parser-compatibility-record)). The workspace `Cargo.lock` records the resolved transitive graph. These pins describe the current glyph-rasterization boundary, not a complete application dependency set or a cross-platform support claim.

Maintain an SBOM and third-party notices for each distributed artifact. Scan Rust and native dependencies; an absence of Rust advisories does not establish FFmpeg or system-library safety. An urgent security update can override normal release cadence, but must still run package parsing and platform smoke tests.

## Compatibility record

For every accepted dependency family, record Rust compiler version, target triples, graphics backends, native media ABI, system package prerequisites, enabled features, known limitations, and build commands. Store this record beside CI results. Version ranges in a research document do not replace that evidence.

Prefer versioned documentation links in release notes. When consulting a `latest` documentation URL, record the resolved version and date because its contents can change.

## PRJ-002 graphics/UI family compatibility record

Status: evaluated on one host for compile-only evidence; no GPU, window, or runtime behavior was exercised. Nothing here is a manifest recommendation: no workspace crate depends on the family yet, so `Cargo.toml` and `Cargo.lock` are intentionally unchanged. The family must be adopted by a dedicated dependency change that repeats the commands below inside the workspace.

**Candidate family (resolved together, not independently newest).** On 2026-12-13 a scratch crate outside the repository (not committed) requested `egui`/`egui-wgpu`/`egui-winit` `0.37` and `winit` `0.30`. Cargo resolved one coherent graph:

| Crate | Resolved | Note |
| --- | --- | --- |
| `egui`, `egui-wgpu`, `egui-winit` | 0.37.0 | `egui-wgpu` requires `wgpu ^30` and optional `winit ^0.30.13` |
| `wgpu` (and `wgpu-core`, `wgpu-hal`, `wgpu-types`, `naga`) | 30.0.2 | single copy in the graph |
| `winit` | 0.30.13 | single copy |
| `raw-window-handle` | 0.6.2 | single copy shared by `wgpu`, `winit` and `egui-winit` (`rwh_06`); no 0.5 duplicate |

`cargo tree -i raw-window-handle` showed one 0.6.2 node used by `egui-winit`, `wgpu`, `wgpu-core`, `wgpu-hal`, `wgpu-types` and `winit`, which is the compatibility property this record exists to protect. Unrelated duplicates (`syn`, `rustc-hash`, `windows-sys`) exist and are not a GPU-type mismatch.

**Features and backends.** The probe used `default-features = false` everywhere and then added only what a target needs:

- `egui-wgpu` with `winit`; `wgpu` with `std`, `wgsl`, `dx12`, `vulkan`.
- With `default-features = false` on `wgpu` and no backend features, the graph compiles but contains no GPU backend (no `ash`, no `gpu-allocator`); that configuration cannot present anything and must not be mistaken for a working renderer.
- `winit` with only `rwh_06` fails on Linux: `error: The platform you're compiling for is not supported by winit`. Linux needs `x11` and/or `wayland` (probe: `rwh_06`, `x11`, `wayland`, `wayland-dlopen`).
- Metal, OpenGL/GLES and the web backends were not selected or built.

**Evidence (compile only).** Compiler `rustc 1.100.0 (0ef1bc386 2026-11-09)`, the repository `rust-toolchain.toml` channel, host Windows 11 x64. Command per target: `cargo check --locked --target <triple>` (with `CARGO_BUILD_JOBS=4`).

| Target | Features | Result |
| --- | --- | --- |
| `x86_64-pc-windows-msvc` | `dx12`, `vulkan`, `wgsl`, `std` | `Finished` with exit 0 (3m00s); two manifest warnings about unused dependencies, no code errors |
| `x86_64-unknown-linux-gnu` (cross `check` from Windows; no linking, no system packages needed because winit uses `wayland-dlopen`/`x11-dl`) | `vulkan`, `dx12` (inert on Linux), `x11`, `wayland`, `wayland-dlopen` | `Finished` with exit 0 (5m44s); same two manifest warnings |

Resolved crate counts (normal edges, unique): about 142 on Windows and 171 on Linux. `cargo check` earlier with Rust 1.95.0 also succeeded for both targets, but the 1.100.0 run is the cited one.

**Not verified; do not claim.** macOS (`x86_64`/`aarch64-apple-darwin` targets are not installed here; Metal untested), Wayland/X11 runtime behavior, linking and system-library prerequisites on Linux, any adapter creation or presentation on any OS, behavior without a hardware GPU, and `egui-wgpu` callback types under a real render pass. Windows ARM64 was not built. MSRV for the family is not established beyond "builds with 1.100.0"; the workspace `rust-version` stays 1.100.

**CPU rasterization is separate.** The static CPU/software rasterizer used for PNG/text export is our own deterministic code and does not depend on `wgpu`. A GPU "software adapter" (for example WARP or llvmpipe) is an environment property that this record did not probe; it must not be assumed to exist and is never the static export path.

## SDK-006 oxc TypeScript parser compatibility record

Status: adopted in the workspace on 2026-12-15 by SDK-006 ([#624](https://github.com/Astraive/asciiwall/issues/624)). The record follows the PRJ-002 format: versions resolved together, features, licences of the resolved graph, compile evidence and what was not verified. The design rationale (oxc instead of a Node-based compiler) is in [TypeScript and CSS scene authoring](../engine/ts-css-authoring.md#toolchain-and-dependency-choice).

**Pins and features.** `crates/ascii-author/Cargo.toml` is the only manifest that names oxc. Every pin is exact `=0.146.0` with `default-features = false`, and no optional feature is enabled:

| Crate | Resolved | Use |
| --- | --- | --- |
| `oxc_parser` | 0.146.0 | TypeScript parsing (`ts/parse.rs` only) |
| `oxc_semantic` | 0.146.0 | scope and symbol resolution (`ts/parse.rs` only) |
| `oxc_ast` | 0.146.0 | AST types read by the subset checker and lowering |
| `oxc_allocator` | 0.146.0 | arena for one parse |
| `oxc_span` | 0.146.0 | spans and source type |
| `oxc_diagnostics` | 0.146.0 | parser error type, converted to `SDK-TS000` at the boundary |

The resolved graph adds the transitive oxc crates `oxc_ast_macros`, `oxc_ast_visit`, `oxc_data_structures`, `oxc_ecmascript`, `oxc_estree`, `oxc_regular_expression`, `oxc_str` and `oxc_syntax` (all 0.146.0), plus `oxc_index` 5.0.1, each as a single copy. oxc's 0.x API churn stays inside `ascii-author/src/ts/`. An oxc upgrade is its own pull request with the lockfile diff, a rerun of the commands below and of the `ts_subset` fixture table.

**Resolved graph and licences.** `cargo metadata --locked --filter-platform x86_64-pc-windows-msvc` on 2026-12-15 gives `ascii-author` 87 normal and build dependency crates: the workspace crates `ascii-program` and `ascii-core`, plus 85 third-party crates. 42 of them are reachable only through `ascii-author`, meaning they are new to the workspace: the 15 oxc crates, plus `castaway`, `compact_str`, `cow-utils`, `dragonbox_ecma`, `either`, `icu_locale_fallback`, `icu_locale_fallback_data`, `icu_segmenter`, `icu_segmenter_data`, `itertools`, `nonmax`, `num-bigint`, `owo-colors`, `phf`, `phf_generator`, `phf_macros`, `phf_shared`, `rustc-hash`, `rustversion`, `self_cell`, `seq-macro`, `siphasher`, `smawk`, `textwrap`, `unicode-id-start`, `unicode-segmentation` and `unicode-width`. Licences of the 85 third-party crates:

| Licence expression | Crates |
| --- | --- |
| `MIT OR Apache-2.0` (and the spellings `Apache-2.0 OR MIT`, `Apache-2.0/MIT`) | 35 |
| `MIT` (all oxc crates) | 27 |
| `Unicode-3.0` (ICU data and segmenter) | 18 |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 2 |
| `Unlicense OR MIT` | 1 |
| `Apache-2.0 WITH LLVM-exception OR BSL-1.0` (`dragonbox_ecma`) | 1 |
| `Apache-2.0 OR GPL-2.0-only` (`self_cell`; the Apache-2.0 option is elected, recorded in the ledger) | 1 |

No MPL, no GPL-only and no network crate appears. `python scripts/license_ledger.py generate` recorded every new crate in `docs/delivery/license-ledger.json` with policy `ok`, and `python scripts/license_ledger.py check` passes. The SEC-006 forbidden-crate test (`cargo test -p ascii-runtime --test offline_privacy`) passes with the new lockfile.

**Confinement.** `ascii-author` is linked only by `apps/cli`. `cargo tree -p asciiwall-cli -e normal,build -i <crate>` shows `ascii-author` as the only dependent of each of the six pinned oxc crates outside oxc itself, and `asciiwall-cli` as the only dependent of `ascii-author`. `cargo tree -p asciiwall-windows -i oxc_parser` (the desktop app) fails with "did not match any packages", and `cargo tree -p asciiwall-windows -e all` lists no `oxc_*` or `ascii-author` node. The captured output is in `tests/evidence/sdk/sdk-006-cargo-tree.txt`. (captured before APP-001 renamed the desktop package to `asciiwall-daemon`; the same commands now name `asciiwall-daemon`). Two tests enforce the boundary on every run: `tests/contracts/engine_boundaries.rs` (no crate depends on `ascii-author`) and `authoring_compiler_stack_is_confined_to_ascii_author_and_the_cli` in `tests/security/offline_privacy.rs` (a `Cargo.lock` walk including dev and build edges).

**Evidence (compile and test).** Compiler `rustc 1.100.0 (0ef1bc386 2026-11-09)`, the repository `rust-toolchain.toml` channel, host Windows 11 x64, `CARGO_BUILD_JOBS=4`:

| Command | Result |
| --- | --- |
| `cargo test --locked -p ascii-author` | builds on `x86_64-pc-windows-msvc`; unit tests and the `ts_subset` fixture table pass |
| `cargo test --locked -p asciiwall-cli --test scene_check` | the CLI links `ascii-author` and runs the front end end to end |
| `cargo check --locked -p ascii-author --all-targets --target x86_64-unknown-linux-gnu` | `Finished` with exit 0 (cross `check` from Windows, no linking): the crate stays portable |

**Not verified; do not claim.** macOS targets were not built. The Linux target was type-checked only, not linked or run. Windows ARM64 was not built. oxc's MSRV is not established beyond "builds with 1.100.0". Fuzzing the front end is SDK-012.

## PRJ-002 FFmpeg binding comparison

Review basis: crates.io and GitHub metadata read on 2026-12-13, plus the VID-001 findings recorded below. No candidate wrapper was compiled against a native FFmpeg in this ticket; ABI behavior, unsafe surface and error propagation findings are therefore documentation/issue-based, not measured here.

| Property | `ffmpeg-the-third` | `ffmpeg-next` |
| --- | --- | --- |
| Latest release | 6.0.0+ffmpeg-9.0 (2026-08-09; sys crate `ffmpeg-sys-the-third` same version) | 9.1.0 (2026-11-11; sys crate `ffmpeg-sys-next` 9.1.1) |
| FFmpeg line targeted | 9.0 (release series 8.1, 8.0, 7.1 before it) | 9.1 |
| Declared MSRV | 1.80.0 | none declared |
| License | WTFPL | WTFPL |
| Repository last push | 2026-08-09, 36 open issues | 2026-12-10, 98 open issues |
| `SECURITY.md` | not present | not present |
| Build script | sys crate builds or links FFmpeg | sys crate builds or links FFmpeg, `FFMPEG_DIR` supported |

Findings:

- The native build recorded for VID-001 is FFmpeg 9.1. `ffmpeg-the-third`'s newest release targets 9.0, so adopting it would add a native-version skew; `ffmpeg-next`/`ffmpeg-sys-next` 9.1.x match the pinned native line.
- Neither project publishes a security policy or advisory channel; security response cannot be assumed for either. Issue counts alone are not maintenance evidence (see the gate above), but recent pushes show both active as of this date.
- The VID-001 review (issues #154, #157, #158) found wrapper surfaces with frame-setter, invalid-UTF-8 dictionary and mutable-aliasing reports. Those reports were not re-verified here.
- Cross-compilation was not exercised for either candidate.

**Decision.** The earlier stack table named `ffmpeg-the-third` as the initial candidate. That candidate is superseded: neither high-level wrapper is adopted. Production code uses only `ffmpeg-sys-next = "=9.1.1"` (default features off, `avformat` only), with all binding types confined to `ascii-media` (see `crates/ascii-media/Cargo.toml`, target-gated to x86_64 Windows MSVC). A wrapper can be reconsidered only through the binding selection gate with native builds, ownership/unsafe review and a recorded security-response path. Other targets have no FFmpeg binding decision and no claim.

## Pinning and lockfile rules (restated for PRJ-002)

- Production dependencies are exact (`=x.y.z`) or locked by `Cargo.lock` with `--locked` builds; no `*`, `latest`, or Git branch dependencies. Current exact pins are in `crates/ascii-media/Cargo.toml` and `crates/ascii-convert/Cargo.toml`.
- Codecs, demuxers, protocols and GPU backends are opt-in per the reviewed profile in the next section; defaults stay off.
- A graphics-family or FFmpeg update is its own pull request containing the lockfile diff, the target compile logs and, for native media, the provenance file.
- Native FFmpeg identity (source archive hash and signature, configure arguments, compiler and SDK versions, DLL/import library hashes, patches (none), licenses (LGPL-only profile)) is produced by `tools/ffmpeg/build.ps1` as `ffmpeg-provenance.json` and belongs in release metadata; wrapper crate versions never stand in for it. Source archive and toolchain identifiers for the Windows reference build are listed below.

## VID-001 Windows FFmpeg source build

The Windows reference build uses the upstream FFmpeg 9.1 release archive as its source. `tools/ffmpeg/build.ps1` checks `ffmpeg-9.1.tar.xz` against the pinned SHA-256 (`1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433`) and verifies its [official detached signature](https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz.asc) using a build-local GnuPG keyring. It requires a successful verifier exit and exactly one well-formed machine-readable `VALIDSIG` matching the [FFmpeg release-archive signing key](https://ffmpeg.org/download.html#release-verification), `FCF986EA15E6E293A5644F10B4322F04D67658D8`. It extracts the verified build-local copy into the private build root with MSYS2 `tar`. The build does not use a Git checkout or claim the archive is identical to a Git tree. `tools/ffmpeg/test-gpg-status.ps1` contains deterministic positive and negative status cases; it is not run by provisioning.

The worker depends directly on `ffmpeg-sys-next = 9.1.1` with default features disabled and only `avformat` enabled (`avcodec` is selected by that feature; `avutil` is baseline). It deliberately does not ship the higher-level `ffmpeg-next` wrapper: direct FFI is confined to the worker so it can control NULL-URL/custom-AVIO operation, deny secondary opens, check native layouts/ownership, and keep synchronous callback lifetimes explicit rather than use wrapper surfaces implicated by frame-setter, invalid-UTF-8 dictionary, and mutable-aliasing reports (#154, #157, #158).

The native target is x64 MSVC toolset directory `14.44.35207`, compiler binary version `19.44.35228.0`, and Windows SDK `10.0.26100.0`. `build.ps1` verifies the toolset environment, compiler file version, and a successful bounded compile probe in the private build root; it records both version identities. The build uses isolated caller-provided build/install roots and an isolated MSYS2 `bash`/`make`/`cygpath` root; it does not install FFmpeg globally. `tools/ffmpeg/provision-llvm.ps1` provisions the matching `clang.exe`, `libclang.dll`, and resource headers for bindgen from the official LLVM 20.1.8 release tarball after SHA-256 verification (`f229769f11d6a6edc8ada599c0cda964b7dee6ab1a08c6cf9dd7f513e85b107f`). Pinned MSVC `dumpbin` verifies their native dependencies before staging. Set both `CLANG_PATH` and `LIBCLANG_PATH`: bindgen uses the driver to discover system include paths independently of the library, and otherwise may pick an unrelated compiler from `PATH`. The recipe pins the target and resource directory, clears ambient Clang include-path variables, and restricts `INCLUDE` to the selected MSVC and Windows SDK headers.

The reviewed FFmpeg component profile is dynamic LGPL-only x64: `libavutil`, `libavcodec`, and `libavformat`; IVF demuxer; VP8 and VP9 decoders; VP9 parser and `vp9_superframe_split` bitstream filter required by the VP9 decoder dependency closure. No other demuxers, protocols, encoders, muxers, hardware accelerators, devices, filters, `swscale`, `swresample`, or assembly are enabled; all FFmpeg threading backends are disabled. The exact configure arguments and SHA-256 hashes of headers/import libraries/runtime DLLs are recorded by the build script in `ffmpeg-provenance.json`. MOV is unsupported.

Use `tools/ffmpeg/stage-worker.ps1` to place the worker executable and the three matching FFmpeg DLLs beside one another in the application-owned package directory. This avoids `PATH`-based lookup and global installation. Keep the worker package's FFmpeg provenance and `COPYING.LGPLv2.1` notice. The runtime job-object memory cap is not filesystem/network confinement; restricted local handles and custom AVIO remain mandatory. It is not an aggregate native-allocation accounting claim.

FFmpeg build and LLVM provisioning require PowerShell 7 or later (`pwsh`), not Windows PowerShell 5.1. Run the following commands from the repository root in a Visual Studio Developer PowerShell with the stated MSVC/SDK selected. Use an isolated local MSYS2 installation and paths without spaces. Cargo reports the worker and test executable paths; the recipe does not assume a target directory layout.

Run this recipe with a trusted Cargo, toolchain, and checkout. Cargo JSON reports where artifacts were written; it does not authenticate them. Staging accepts only the expected executables inside fresh, task-owned Cargo directories.

 ```powershell
 pwsh -File tools/ffmpeg/provision-llvm.ps1 -Root D:\ffmpeg-tools\llvm-20.1.8 -Msys2Root D:\ffmpeg-tools\msys64
 if ($LASTEXITCODE -ne 0) { throw 'Pinned LLVM provisioning failed; do not reuse an unverified root.' }
 $env:LIBCLANG_PATH = 'D:\ffmpeg-tools\llvm-20.1.8\bin'
 $env:CLANG_PATH = 'D:\ffmpeg-tools\llvm-20.1.8\bin\clang.exe'
 if (-not (Test-Path -LiteralPath $env:CLANG_PATH -PathType Leaf) -or
     -not (Test-Path -LiteralPath (Join-Path $env:LIBCLANG_PATH 'libclang.dll') -PathType Leaf) -or
     -not (Test-Path -LiteralPath 'D:\ffmpeg-tools\llvm-20.1.8\lib\clang\20\include' -PathType Container)) {
     throw 'Pinned LLVM driver, library, or resource headers are missing.'
 }
 foreach ($name in @('CPATH', 'C_INCLUDE_PATH', 'CPLUS_INCLUDE_PATH', 'OBJC_INCLUDE_PATH', 'EXTERNAL_INCLUDE', 'CCC_OVERRIDE_OPTIONS')) {
     Remove-Item "Env:$name" -ErrorAction SilentlyContinue
 }
 if ($env:VCToolsVersion -ne '14.44.35207' -or $env:WindowsSDKVersion.TrimEnd('\') -ne '10.0.26100.0') {
     throw 'Select MSVC 14.44.35207 and Windows SDK 10.0.26100.0 first.'
 }
 $sdkInclude = Join-Path $env:WindowsSdkDir 'Include\10.0.26100.0'
 $includeDirs = @((Join-Path $env:VCToolsInstallDir 'include'), (Join-Path $sdkInclude 'ucrt'),
     (Join-Path $sdkInclude 'shared'), (Join-Path $sdkInclude 'um'))
 foreach ($directory in $includeDirs) {
     if (-not (Test-Path -LiteralPath $directory -PathType Container)) { throw "Missing MSVC/SDK include directory: $directory" }
 }
 $env:INCLUDE = $includeDirs -join ';'
 $bindgenArgs = '--no-default-config --target=x86_64-pc-windows-msvc -resource-dir=D:/ffmpeg-tools/llvm-20.1.8/lib/clang/20'
 Set-Item 'Env:BINDGEN_EXTRA_CLANG_ARGS_x86_64-pc-windows-msvc' $bindgenArgs
 Set-Item 'Env:BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_msvc' $bindgenArgs
 pwsh -File tools/ffmpeg/build.ps1 -BuildRoot D:\ffmpeg-build\9.1 -InstallRoot D:\ffmpeg-stage\9.1 -Msys2Root D:\ffmpeg-tools\msys64
 if ($LASTEXITCODE -ne 0) { throw 'FFmpeg build failed; do not use its install root.' }
 $env:FFMPEG_DIR = 'D:\ffmpeg-stage\9.1'
 function Get-PlainItem([string] $Path) {
     $item = Get-Item -LiteralPath $Path -Force -ErrorAction Stop
     for ($entry = $item; $null -ne $entry;) {
         if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) {
             throw 'Refusing a symlink or other reparse point in a Cargo artifact path.'
         }
         $parent = [IO.Path]::GetDirectoryName($entry.FullName)
         if (-not $parent) { break }
         $entry = Get-Item -LiteralPath $parent -Force -ErrorAction Stop
     }
     return $item
 }

 $scratchParent = Get-PlainItem ([Environment]::GetFolderPath('LocalApplicationData'))
 $scratchPath = Join-Path $scratchParent.FullName ('asciiwall-vid001-' + [Guid]::NewGuid().ToString('N'))
 $scratchRoot = (New-Item -ItemType Directory -Path $scratchPath -ErrorAction Stop).FullName
 $env:CARGO_TARGET_DIR = Join-Path $scratchRoot 'target'
 $env:CARGO_BUILD_BUILD_DIR = Join-Path $scratchRoot 'build'
 $cargoRoots = @($env:CARGO_TARGET_DIR, $env:CARGO_BUILD_BUILD_DIR)
 $target = 'x86_64-pc-windows-msvc'
 $mediaManifest = (Resolve-Path -LiteralPath 'crates/ascii-media/Cargo.toml' -ErrorAction Stop).ProviderPath
 function Get-MediaCargoExecutable([string[]] $Messages, [string] $Name, [string] $Kind, [string] $Source) {
     $targetSource = (Resolve-Path -LiteralPath $Source -ErrorAction Stop).ProviderPath
     $artifacts = @(foreach ($line in $Messages) {
         # Other tools can write non-JSON lines to Cargo's stdout.
         if (-not $line.StartsWith('{', [StringComparison]::Ordinal)) { continue }
         try {
             $message = ConvertFrom-Json -InputObject $line -ErrorAction Stop
         } catch {
             throw 'Could not parse Cargo JSON artifact metadata.'
         }
         if ($message.reason -ceq 'compiler-artifact' -and
             [string]::Equals($message.manifest_path, $mediaManifest, [StringComparison]::Ordinal) -and
             [string]::Equals($message.target.src_path, $targetSource, [StringComparison]::Ordinal) -and
             $message.target.name -ceq $Name -and $message.target.kind -ccontains $Kind -and
             $message.profile.test -is [bool] -and $message.profile.test -eq ($Kind -ceq 'test')) {
             $message
         }
     })
     if ($artifacts.Count -ne 1) {
         throw "Expected exactly one Cargo artifact for $Name; got $($artifacts.Count)."
     }
     $reported = $artifacts[0].executable
     if ($reported -isnot [string] -or $reported -cnotmatch '\A[A-Za-z]:[\\/]' -or
         $reported.Substring(3) -match '[<>:"|?*\x00-\x1f]') {
         throw "Cargo did not report a normal absolute executable path for $Name."
     }
     $path = $reported.Replace('/', '\')
     if (-not [string]::Equals($path, [IO.Path]::GetFullPath($path), [StringComparison]::Ordinal) -or
         $path -match '[. ](?:\\|\z)') {
         throw "Cargo reported a non-canonical path for $Name."
     }
     $roots = @($cargoRoots | Where-Object { $path.StartsWith(($_ + '\'), [StringComparison]::Ordinal) })
     if ($roots.Count -ne 1) {
         throw "Cargo reported an executable outside the task's build and target directories for $Name."
     }
     $fileName = [IO.Path]::GetFileName($path)
     if (($Kind -ceq 'bin' -and $fileName -cne "$Name.exe") -or
         ($Kind -ceq 'test' -and $fileName -cnotmatch '\Avideo_decode-[0-9a-f]{16}\.exe\z')) {
         throw "Cargo reported an unexpected executable filename for $Name."
     }
     $item = Get-PlainItem $path
     if ($item -isnot [IO.FileInfo] -or
         -not [string]::Equals($item.FullName, $path, [StringComparison]::Ordinal)) {
         throw "Cargo did not report the canonical path of an existing executable for $Name."
     }
     return $item.FullName
 }

 $workerMessages = @(cargo build --locked -p ascii-media --features video-ffmpeg --bin ascii-media-video-worker --target $target --message-format=json)
 if ($LASTEXITCODE -ne 0) { throw 'Video worker build failed.' }
 $workerExe = Get-MediaCargoExecutable -Messages $workerMessages -Name 'ascii-media-video-worker' -Kind 'bin' -Source 'crates/ascii-media/src/bin/ascii-media-video-worker.rs'
 $testMessages = @(cargo test --no-run --locked -p ascii-media --features video-ffmpeg --test video_decode --target $target --message-format=json)
 if ($LASTEXITCODE -ne 0) { throw 'Video test compilation failed.' }
 $testExe = Get-MediaCargoExecutable -Messages $testMessages -Name 'video_decode' -Kind 'test' -Source 'crates/ascii-media/tests/video_decode.rs'
 $runtimeDirectory = Split-Path -LiteralPath $testExe
 pwsh -File tools/ffmpeg/stage-test-runtime.ps1 -InstallRoot $env:FFMPEG_DIR -WorkerExe $workerExe -RuntimeDirectories $runtimeDirectory
 if ($LASTEXITCODE -ne 0) { throw 'Video test runtime staging failed.' }
 cargo test --locked -p ascii-media --features video-ffmpeg --test video_decode --target $target
 if ($LASTEXITCODE -ne 0) { throw 'Video decoder tests failed.' }
 $packageDirectory = Join-Path $scratchRoot 'package'
 pwsh -File tools/ffmpeg/stage-worker.ps1 -WorkerExe $workerExe -InstallRoot $env:FFMPEG_DIR -OutputDirectory $packageDirectory
 if ($LASTEXITCODE -ne 0) { throw 'Video worker staging failed.' }
 ```

The build script emits exact artifact byte counts and hashes rather than relying on estimates. The LLVM download is approximately 896 MB compressed (as reported on its upstream release); extracted bindgen resources and all generated FFmpeg artifacts are measured in their manifests. No native build or decode test result is implied by this recipe.

## Settings app dependency family (ADR 0005)

[ADR 0005](../decisions/0005-daemon-and-tauri-settings-app.md) replaces the `egui` UI family above with Tauri 2. The family to record together is `tauri` 2.x and `tauri-build` (crates), `@tauri-apps/api` and `@tauri-apps/cli` (npm), the system WebView2 runtime, Vite, React and TypeScript. The earlier `egui`/`egui-wgpu`/`egui-winit` record stays as history only and no longer gates anything; `wgpu` remains a daemon renderer dependency.

Licence gates: new crates go through `scripts/license_ledger.py` (MPL stays blocked). npm **production** dependencies must be MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause or ISC; APP-002 adds an equivalent stdlib-only checker over `pnpm licenses list --prod --json` that fails on anything else, and devDependencies are recorded but not shipped. Pin exact versions (`save-exact`), commit `pnpm-lock.yaml`, and keep the webview free of remote code (strict CSP, bundled assets only).
