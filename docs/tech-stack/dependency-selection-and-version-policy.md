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

`ascii-convert` pins `fontdue = "=0.9.3"` with default features disabled and only `hashbrown` enabled; the default SIMD and parallel features are not active. It pins `sha2 = "=0.10.9"` for glyph-table identity. The workspace `Cargo.lock` records the resolved transitive graph. These pins describe the current glyph-rasterization boundary, not a complete application dependency set or a cross-platform support claim.

Maintain an SBOM and third-party notices for each distributed artifact. Scan Rust and native dependencies; an absence of Rust advisories does not establish FFmpeg or system-library safety. An urgent security update can override normal release cadence, but must still run package parsing and platform smoke tests.

## Compatibility record

For every accepted dependency family, record Rust compiler version, target triples, graphics backends, native media ABI, system package prerequisites, enabled features, known limitations, and build commands. Store this record beside CI results. Version ranges in a research document do not replace that evidence.

Prefer versioned documentation links in release notes. When consulting a `latest` documentation URL, record the resolved version and date because its contents can change.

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
