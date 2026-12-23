# Fuzz targets (QA-002, SDK-012)

Isolated libFuzzer targets for the untrusted-input parsers. This directory is its own Cargo
workspace so sanitizer builds never touch the product build.

| Target | Parser under test | Seed kinds from the regression corpus |
| --- | --- | --- |
| `archive_inspect` | archive central directory and portable paths | `archive-header`, `archive-path` |
| `manifest_scene` | manifest (duplicate keys, bounds) and scene graph | `manifest-duplicate-key`, `scene-graph` |
| `clip_reader` | clip binary reader and frame decode | `clip-arithmetic` |
| `ipc_envelope` | IPC length prefix and envelope JSON | `ipc-envelope` |
| `image_decode` | raster decoders (pre-existing) | `fuzz/corpus/image_decode` |
| `author_css` | CSS front end (SDK-003 to SDK-005) | `fuzz/corpus/author_css` |
| `author_ts` | TypeScript front end (SDK-006) | `fuzz/corpus/author_ts` |
| `author_pipeline` | TS + CSS build as `asciiwall build` runs it (SDK-007) | `fuzz/corpus/author_pipeline` |
| `scene13_validate_verify` | scene validation 1.0 to 1.4, verifier, preflight, VM | `fuzz/corpus/scene13_validate_verify` |
| `program_vm` | structure-aware programs through the verifier and VM (SDK-002) | `fuzz/corpus/program_vm` |

The SDK-012 oracles are in `harness/` and shared, through `#[path]`, with the stable sweeps
below; [the design doc](../docs/engine/ts-css-authoring.md#fuzzing) states each oracle.

## Running

`pwsh scripts/run-fuzz-isolated.ps1 -Target <name> -MaxTotalTimeSeconds 300` runs one target
inside a Windows Job Object with explicit caps (defaults: 300 s fuzz time, 2048 MB RSS limit,
10 s per input, 256 KiB inputs, 1 MiB captured output, 64 processes, kill-on-close). Seeds are
copied into a private scratch directory from `tests/fixtures/ascii-package/regression/`; new
inputs and crash artifacts never land in the repository, and no sample is ever opened,
previewed or executed by the desktop shell. The Job Object bounds memory, process count and
lifetime only; it does not block network or filesystem access, so use a disposable VM or CI
runner for anything beyond a bounded local run.

## Stable deterministic sweeps (SDK-012)

The same oracles run under `cargo test` on the pinned stable toolchain, with fixed budgets and
a fixed RNG seed, so they are identical on every machine:

```powershell
cargo test -p ascii-author --test fuzz_sweeps    # author_css, author_ts, author_pipeline
cargo test -p ascii-package --test fuzz_sweeps   # scene13_validate_verify
cargo test -p ascii-program --test fuzz_sweeps   # program_vm
# A longer local campaign (any seed gives a different, still reproducible stream):
$env:ASCIIWALL_FUZZ_ITERATIONS = 100000; $env:ASCIIWALL_FUZZ_SEED = 7
cargo test -p ascii-author -p ascii-package -p ascii-program --test fuzz_sweeps --release -- --nocapture
```

Each sweep runs every file of `corpus/<target>/`, then mutated inputs (bit flips, truncation,
deletions, duplication, splices, numeric extremes, grammar-aware dictionary tokens, and JSON
tree edits for scene documents). It prints executions, accepted inputs and the slowest
execution, fails if nothing mutated is accepted or one execution exceeds 10 s, and on a
failure prints the minimised input as a Rust byte string. `ASCIIWALL_FUZZ_SHOW_SLOWEST=1`
prints each new slowest input. These sweeps are regression and property coverage on stable;
they are not a substitute for a coverage-guided libFuzzer campaign.

Regression samples of fixed SDK-012 failures are `corpus/<target>/regress-*`, each with a
named `regress_*` test in the sweep file.

## Portable regressions versus fuzz coverage

`cargo test -p ascii-package --test regression_corpus` replays the minimized known-invalid
samples and a fixed, bounded mutation smoke. That is portable CI regression coverage. It is not
fuzz coverage and says so in its output (`fuzz_iterations_executed=0`). A crash found by fuzzing
becomes a minimized sample in `tests/fixtures/ascii-package/regression/` (regenerate with
`generate.py`), keeping its reproducer, failure category, affected version and owner.

## Running on a Windows development host

The pinned stable toolchain cannot link libFuzzer on MSVC, so the script uses `cargo +nightly`.
The nightly must be at or above the workspace `rust-version`; update an older one with
`rustup update nightly`. The script builds the target before it enters the Job Object, because
optimised sanitizer builds need more memory than the fuzzing cap, and finds the MSVC
AddressSanitizer runtime DLL (Visual Studio "C++ AddressSanitizer" component) through `vswhere`.

`author_pipeline` and `scene13_validate_verify` compile the scene JSON schemas while libFuzzer
initialises. That takes up to a minute under AddressSanitizer, so doing it lazily inside the first
input would trip the 10 s per-input limit.
