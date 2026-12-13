# Fuzz targets (QA-002)

Isolated libFuzzer targets for the untrusted-input parsers. This directory is its own Cargo
workspace so sanitizer builds never touch the product build.

| Target | Parser under test | Seed kinds from the regression corpus |
| --- | --- | --- |
| `archive_inspect` | archive central directory and portable paths | `archive-header`, `archive-path` |
| `manifest_scene` | manifest (duplicate keys, bounds) and scene graph | `manifest-duplicate-key`, `scene-graph` |
| `clip_reader` | clip binary reader and frame decode | `clip-arithmetic` |
| `ipc_envelope` | IPC length prefix and envelope JSON | `ipc-envelope` |
| `image_decode` | raster decoders (pre-existing) | `fuzz/corpus/image_decode` |

## Running

`pwsh scripts/run-fuzz-isolated.ps1 -Target <name> -MaxTotalTimeSeconds 300` runs one target
inside a Windows Job Object with explicit caps (defaults: 300 s fuzz time, 2048 MB RSS limit,
10 s per input, 256 KiB inputs, 1 MiB captured output, 64 processes, kill-on-close). Seeds are
copied into a private scratch directory from `tests/fixtures/ascii-package/regression/`; new
inputs and crash artifacts never land in the repository, and no sample is ever opened,
previewed or executed by the desktop shell. The Job Object bounds memory, process count and
lifetime only; it does not block network or filesystem access, so use a disposable VM or CI
runner for anything beyond a bounded local run.

## Portable regressions versus fuzz coverage

`cargo test -p ascii-package --test regression_corpus` replays the minimized known-invalid
samples and a fixed, bounded mutation smoke. That is portable CI regression coverage. It is not
fuzz coverage and says so in its output (`fuzz_iterations_executed=0`). A crash found by fuzzing
becomes a minimized sample in `tests/fixtures/ascii-package/regression/` (regenerate with
`generate.py`), keeping its reproducer, failure category, affected version and owner.

## Status on this repository's Windows development host

Sanitizer builds are not currently runnable here, so no fuzz run has been recorded: the pinned
stable toolchain (1.100.0) links libFuzzer without a sanitizer only with unresolved
`__stop___sancov_pcs` errors on MSVC, and the installed nightly (1.99) is older than the
workspace `rust-version` (1.100) and fails to build the standard library for `-Zbuild-std`.
All five targets do compile with `cargo check --bins` in this directory. Run the script on a
host with a nightly toolchain at or above 1.100 to produce fuzz evidence; until then none is
claimed.
