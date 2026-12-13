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
