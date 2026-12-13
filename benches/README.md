# Benchmark harness

`ascii_runtime::benchmark::run_benchmark` runs a workload through five cold and five (or more) warm
trials and emits a versioned `BenchmarkReport` (see `crates/ascii-runtime/src/benchmark.rs`).

- Cold and warm trials are never pooled; cold trials discard workload caches and use no warmup.
- Provenance hashes (environment, source, settings, font, codec, shader) gate `compare_reports`;
  a changed input is reported as `Incomparable`, and differing cell output forbids a speedup claim.
- GPU timestamps, energy and thermal sampling are reported as limitations when absent.
- Provisional goals (33.3 ms interval, conversion p95 8 ms, rendering p95 4 ms) are recorded as
  met, missed or not measured. No measured results are published here; baselines and regression
  thresholds come only after stable runs on a named reference machine.
- CI virtual runners validate algorithm/report regressions only, not GPU or energy behavior.

Tests: `cargo test -p ascii-runtime --test benchmark_runner`.

## Workload matrix and fixtures (PERF-003)

- `benches/specs/matrix.json` holds the ten rows of the benchmark plan's workload matrix (45
  variants). Each variant records columns/rows (rows derived from the real source aspect, one cell
  unit wide by two tall), fps, scene, seed, fit, matcher settings, the exact settings hash, its
  fixtures, the five-cold/five-warm trial plan and its report artifact path
  (`benches/reports/<row>/<variant>.json`, generated, not committed).
- `benches/fixtures/manifest.json` lists the rights-cleared fixtures: 1080p/4K stills, smooth-motion and
  hard-cut clips at 1080p30 and 4K30, three extra independent 1080p30 sources for multi-output runs,
  an ASCII clip, a procedural seed and a 1000 Hz pointer-storm trace. All are generated
  deterministically (CC0, no third-party content, nothing downloaded at run time) and verified by
  SHA-256 in `crates/ascii-runtime/tests/benchmark_matrix.rs`. A missing license, unset rights flag or
  hash mismatch is rejected; a license is never inferred.
- Run `cargo test -p ascii-runtime --test benchmark_matrix`. Set `ASCIIWALL_BENCH_REPORT_DIR=<dir>` to
  write the per-variant reports to their artifact paths.
- 41 variants run through the PERF-002 harness with a **portable synthetic proxy workload** on a
  `virtual_runner` environment. That proves the specs and report plumbing execute (five cold and five
  warm trials, per-trial quality artifacts); it is not an engine, GPU or native measurement. No
  reference-hardware numbers are published.
- Unverified, never passed: baked video (no encoder/decoder/presenter in the repository), the Qt and
  GNOME shell bridges (no adapter exists; GNOME is Linux, deferred by user decision) and the
  window-move storm (needs a live Windows observer on a named machine).
- Smooth-motion and hard-cut fixtures run through the temporal stabilizer at identical quality
  settings: stabilization reduces glyph flips on smooth motion, and a hard cut discards all retained
  history while the cut frame stays fully responsive.
- Two/four-output variants distinguish independent sources (one decoder per output) from a single
  shared synchronized source (one decoder, shared clock epoch). Shared content at different epochs is
  rejected as not synchronizable, and decoded-frame memory scales with the decoder count.
- The interaction storm feeds 1000 Hz pointer and button events for two seconds while the simulation
  drains exactly 60 steps per second; motion is latest-only and the 32-transition cap holds (a flood
  beyond it fails closed).
