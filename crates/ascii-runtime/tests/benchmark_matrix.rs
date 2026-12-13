//! Cross-output benchmark matrix (PERF-003): fixture manifest, ten-row workload matrix, temporal
//! evidence, multi-output accounting, unavailable-host handling and the interaction storm.
//!
//! Fixtures are generated deterministically here and verified against `benches/fixtures`. The
//! matrix runs through the PERF-002 harness with a portable synthetic proxy workload: that proves
//! every spec is executable and reports are well formed. It is not an engine or native measurement.

use std::path::{Path, PathBuf};

use ascii_convert::{
    TemporalCandidate, TemporalFrameContext, TemporalOptions, TemporalReset, TemporalScratch,
};
use ascii_core::{Budget, CancellationToken, Error, MonitorId};
use ascii_platform::{
    Confidence, MAX_POINTER_TRANSITIONS, PointerInputSource, PointerInteraction, PointerLocation,
};
use ascii_runtime::benchmark::{
    BenchmarkReport, BenchmarkSpec, BenchmarkWorkload, Environment, EnvironmentKind, Fixture,
    FrameSample, Phase, Settings, TrialPlan, run_benchmark,
};
use ascii_runtime::metrics::GpuTimestampSupport;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn load(relative: &str) -> Value {
    let text = std::fs::read_to_string(repo_root().join(relative)).expect(relative);
    serde_json::from_str(&text).expect(relative)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn number(value: &Value, key: &str) -> u64 {
    value[key]
        .as_u64()
        .unwrap_or_else(|| panic!("missing {key}"))
}

// ---------------------------------------------------------------------------------------------
// Deterministic synthetic fixtures
// ---------------------------------------------------------------------------------------------

fn mix(value: u64) -> u64 {
    let mut x = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn noise(seed: u64, frame: u64, block_x: u64, block_y: u64) -> i64 {
    let key = (seed << 52) ^ (frame << 40) ^ (block_x << 20) ^ block_y;
    i64::try_from(mix(key) % 7).unwrap() - 3
}

#[derive(Clone, Copy)]
struct Scene {
    width: u64,
    height: u64,
    seed: u64,
    /// First frame of the second scene; `u64::MAX` for none.
    cut_frame: u64,
}

fn luma_frame(kind: &str, scene: Scene, frame: u64) -> Vec<u8> {
    let (w, h) = (scene.width, scene.height);
    let mut out = Vec::with_capacity(usize::try_from(w * h).unwrap());
    for y in 0..h {
        for x in 0..w {
            let base = if kind == "still" {
                (x * 255 / w + y * 255 / h) / 2 + u64::from((x / 64 + y / 64) % 2 == 0) * 8
            } else if frame >= scene.cut_frame {
                255 - y * 255 / h
            } else {
                ((x + y / 2 + frame * 4) * 255 / (w + h / 2)).min(255)
            };
            let flicker = if kind == "still" {
                0
            } else {
                noise(scene.seed, frame, x / 16, y / 16)
            };
            let value = (i64::try_from(base).unwrap() + flicker).clamp(0, 255);
            out.push(u8::try_from(value).unwrap());
        }
    }
    out
}

fn scene_of(params: &Value) -> Scene {
    Scene {
        width: number(params, "width"),
        height: number(params, "height"),
        seed: number(params, "seed"),
        cut_frame: params["cut_frame"].as_u64().unwrap_or(u64::MAX),
    }
}

fn ascii_clip_frame(columns: u64, rows: u64, seed: u64, frame: u64) -> Vec<u8> {
    (0..columns * rows)
        .map(|i| 0x20 + u8::try_from(mix((seed << 48) ^ (frame << 32) ^ i) % 95).unwrap())
        .collect()
}

/// One synthetic pointer event of the storm trace: (time ms, x, y, button mask).
fn storm_event(seed: u64, ms: u64) -> (u64, u16, u16, u8) {
    let h = mix((seed << 40) ^ ms);
    // Button 1 toggles every 10 ms, so at most two transitions fall between 60 Hz steps.
    (
        ms,
        u16::try_from(h & 0xFFFF).unwrap(),
        u16::try_from((h >> 16) & 0xFFFF).unwrap(),
        u8::from((ms / 10) % 2 == 1),
    )
}

fn fixture_digest(entry: &Value) -> String {
    let params = &entry["params"];
    let mut hasher = Sha256::new();
    match text(entry, "kind") {
        kind @ ("still" | "smooth_motion" | "hard_cut") => {
            let scene = scene_of(params);
            let frame_kind = if kind == "still" { "still" } else { "video" };
            for frame in 0..number(params, "frames") {
                hasher.update(luma_frame(frame_kind, scene, frame));
            }
        }
        "ascii_clip" => {
            for frame in 0..number(params, "frames") {
                hasher.update(ascii_clip_frame(
                    number(params, "columns"),
                    number(params, "rows"),
                    number(params, "seed"),
                    frame,
                ));
            }
        }
        "seed_only" => hasher.update(format!("procedural-v1;seed={}", number(params, "seed"))),
        "pointer_storm" => {
            for ms in 0..number(params, "duration_ms") {
                let (t, x, y, buttons) = storm_event(number(params, "seed"), ms);
                hasher.update(t.to_le_bytes());
                hasher.update(x.to_le_bytes());
                hasher.update(y.to_le_bytes());
                hasher.update([buttons]);
            }
        }
        other => panic!("unknown fixture kind {other}"),
    }
    hex(&hasher.finalize())
}

fn validate_fixture(entry: &Value, verify_hash: bool) -> Result<(), String> {
    for key in ["id", "license", "provenance", "generator"] {
        if entry[key].as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(format!(
                "{key} missing: a license or provenance is never inferred"
            ));
        }
    }
    if entry["rights_cleared"] != Value::Bool(true) {
        return Err("fixture is not rights cleared".into());
    }
    let sha = text(entry, "sha256");
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("sha256 malformed".into());
    }
    if verify_hash && fixture_digest(entry) != sha {
        return Err("fixture bytes do not match the recorded hash".into());
    }
    Ok(())
}

#[test]
#[ignore = "prints fresh fixture hashes for benches/fixtures/manifest.json"]
fn print_fixture_hashes() {
    let manifest = load("benches/fixtures/manifest.json");
    let mut map = serde_json::Map::new();
    for entry in manifest["fixtures"].as_array().unwrap() {
        map.insert(
            text(entry, "id").to_owned(),
            Value::String(fixture_digest(entry)),
        );
    }
    println!("HASHES {}", Value::Object(map));
}

#[test]
fn every_fixture_has_license_provenance_and_a_matching_hash() {
    let manifest = load("benches/fixtures/manifest.json");
    let fixtures = manifest["fixtures"].as_array().unwrap();
    assert!(fixtures.len() >= 12);
    let mut ids: Vec<&str> = fixtures.iter().map(|f| text(f, "id")).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), fixtures.len(), "fixture ids are unique");
    for entry in fixtures {
        validate_fixture(entry, true).unwrap_or_else(|e| panic!("{}: {e}", text(entry, "id")));
    }
}

#[test]
fn fixture_validation_rejects_missing_license_wrong_hash_and_uncleared_rights() {
    let manifest = load("benches/fixtures/manifest.json");
    let good = manifest["fixtures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| text(f, "id") == "procedural-seed-7")
        .unwrap()
        .clone();
    assert!(validate_fixture(&good, true).is_ok());
    let mut no_license = good.clone();
    no_license["license"] = Value::String(String::new());
    assert!(
        validate_fixture(&no_license, true)
            .unwrap_err()
            .contains("license")
    );
    let mut wrong = good.clone();
    wrong["sha256"] = Value::String("ab".repeat(32));
    assert!(validate_fixture(&wrong, true).unwrap_err().contains("hash"));
    let mut uncleared = good;
    uncleared["rights_cleared"] = Value::Bool(false);
    assert!(validate_fixture(&uncleared, false).is_err());
}

// ---------------------------------------------------------------------------------------------
// Matrix structure
// ---------------------------------------------------------------------------------------------

fn source_workload_names() -> Vec<String> {
    let doc = std::fs::read_to_string(repo_root().join("docs/quality/benchmark-plan.md")).unwrap();
    let section = doc.split("## Workload matrix").nth(1).unwrap();
    let section = section.split("\n## ").next().unwrap();
    section
        .lines()
        .filter(|l| l.starts_with("| "))
        .skip(1)
        .map(|l| l.split('|').nth(1).unwrap().trim().to_owned())
        .collect()
}

fn settings_hash(v: &Value) -> String {
    let canonical = ["columns", "rows", "fps", "scene", "seed", "fit", "other"]
        .iter()
        .map(|k| {
            let value = &v[*k];
            format!(
                "{k}={}",
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned)
            )
        })
        .collect::<Vec<_>>()
        .join(";");
    hex(&Sha256::digest(canonical.as_bytes()))
}

fn variants(matrix: &Value) -> Vec<(&Value, &Value)> {
    matrix["rows"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| {
            row["variants"]
                .as_array()
                .unwrap()
                .iter()
                .map(move |v| (row, v))
        })
        .collect()
}

fn row<'a>(matrix: &'a Value, id: &str) -> &'a Value {
    matrix["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| text(r, "id") == id)
        .unwrap()
}

#[test]
fn ten_source_rows_each_have_specs_hashes_stage_and_report_path() {
    let matrix = load("benches/specs/matrix.json");
    let manifest = load("benches/fixtures/manifest.json");
    let fixture_ids: Vec<&str> = manifest["fixtures"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| text(f, "id"))
        .collect();

    let names = source_workload_names();
    assert_eq!(names.len(), 10, "benchmark-plan.md lists ten workload rows");
    let rows = matrix["rows"].as_array().unwrap();
    let matrix_names: Vec<&str> = rows.iter().map(|r| text(r, "workload")).collect();
    assert_eq!(
        matrix_names,
        names.iter().map(String::as_str).collect::<Vec<_>>()
    );

    let mut artifacts = Vec::new();
    for r in rows {
        assert!(
            !r["isolated_stages"].as_array().unwrap().is_empty(),
            "{}",
            text(r, "id")
        );
        assert!(!text(r, "isolates").is_empty());
        let vs = r["variants"].as_array().unwrap();
        assert!(!vs.is_empty());
        for v in vs {
            let id = text(v, "id");
            assert_eq!(settings_hash(v), text(v, "settings_sha256"), "{id}");
            for f in v["fixtures"].as_array().unwrap() {
                assert!(
                    fixture_ids.contains(&f.as_str().unwrap()),
                    "{id}: unknown fixture"
                );
            }
            let artifact = text(v, "report_artifact");
            assert_eq!(
                artifact,
                format!("benches/reports/{}/{id}.json", text(r, "id"))
            );
            artifacts.push(artifact);
            let plan = &v["plan"];
            assert!(number(plan, "cold_trials") >= 5 && number(plan, "warm_trials") >= 5);
            assert!(number(plan, "warmup_frames") > 0 && number(plan, "frames_per_trial") > 0);
            // Rows come from the real aspect (cells are one unit wide, two tall), never a square grid.
            let (cols, w, h) = (
                number(v, "columns"),
                number(v, "source_width"),
                number(v, "source_height"),
            );
            assert_eq!(number(v, "rows"), (cols * h + w) / (2 * w), "{id}");
            match text(v, "execution") {
                "portable-proxy" => {}
                "unavailable" => assert!(!text(v, "unavailable_reason").is_empty(), "{id}"),
                other => panic!("{id}: unknown execution {other}"),
            }
        }
    }
    let total = artifacts.len();
    artifacts.sort_unstable();
    artifacts.dedup();
    assert_eq!(artifacts.len(), total, "report artifact paths are unique");
}

#[test]
fn matrix_covers_every_required_dimension() {
    let matrix = load("benches/specs/matrix.json");
    let ids = |row_id: &str| -> Vec<String> {
        row(&matrix, row_id)["variants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| text(v, "id").to_owned())
            .collect()
    };
    let cold = ids("static-image-cold-load");
    for res in ["1080p", "4k"] {
        for cols in [120, 240, 320] {
            assert!(cold.contains(&format!("{res}-{cols}col")));
        }
    }
    let idle = row(&matrix, "static-image-idle")["variants"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        idle.iter()
            .map(|v| number(v, "columns"))
            .collect::<Vec<_>>(),
        [120, 240, 320]
    );
    assert!(idle.iter().all(|v| number(v, "idle_duration_s") == 60));
    let procedural = ids("procedural-rain-waves");
    for scene in ["rain", "waves"] {
        for cols in [160, 240, 320] {
            for fps in [20, 30, 60] {
                assert!(procedural.contains(&format!("{scene}-{cols}col-{fps}fps")));
            }
        }
    }
    let density = ids("live-video-density");
    for res in ["1080p30", "4k30"] {
        for kind in ["smooth", "hardcut"] {
            assert!(density.contains(&format!("{res}-{kind}")));
        }
    }
    let structural = row(&matrix, "live-video-structural")["variants"]
        .as_array()
        .unwrap()
        .clone();
    let counts: Vec<u64> = structural
        .iter()
        .map(|v| number(v, "candidate_count"))
        .collect();
    assert!(counts.len() >= 3 && counts.windows(2).all(|w| w[0] < w[1]));
    for key in ["fixtures", "seed", "fit", "columns", "rows"] {
        assert!(
            structural.iter().all(|v| v[key] == structural[0][key]),
            "identical {key}"
        );
    }
    let clip = &row(&matrix, "ascii-clip-playback")["variants"][0];
    assert_eq!(
        clip["isolated_substages"],
        serde_json::json!(["parse", "decompress", "upload"])
    );
    let baked = &row(&matrix, "baked-video")["variants"][0];
    assert_eq!(baked["editable_parity_claim"], Value::Bool(false));
    assert_eq!(ids("multi-output").len(), 4);
}

// ---------------------------------------------------------------------------------------------
// Smooth motion vs hard cut: temporal matcher reset and stability at identical quality settings
// ---------------------------------------------------------------------------------------------

const COLUMNS: usize = 240;
const GLYPH_LEVELS: u32 = 16;
// Identical for every fixture: weight, maximum threshold, history gap.
const TEMPORAL_QUALITY: (f64, f64, u64) = (1.0, 0.5, 2_000_000_000);
const FRAME_NS: u64 = 33_333_333;

fn cell_means(scene: Scene, frame: &[u8], rows: usize) -> Vec<u32> {
    let (w, h) = (
        usize::try_from(scene.width).unwrap(),
        usize::try_from(scene.height).unwrap(),
    );
    let mut sums = vec![(0u64, 0u64); COLUMNS * rows];
    for y in 0..h {
        let cy = y * rows / h;
        for x in 0..w {
            let slot = &mut sums[cy * COLUMNS + x * COLUMNS / w];
            slot.0 += u64::from(frame[y * w + x]);
            slot.1 += 1;
        }
    }
    sums.iter()
        .map(|&(s, n)| u32::try_from(s / n.max(1)).unwrap())
        .collect()
}

fn glyph(luma: u32) -> u32 {
    (luma * GLYPH_LEVELS / 256).min(GLYPH_LEVELS - 1)
}

fn center(glyph_id: u32) -> f64 {
    f64::from(glyph_id * 256 / GLYPH_LEVELS) + 8.0
}

struct TemporalEvidence {
    independent_flips: Vec<usize>,
    stabilized_flips: Vec<usize>,
    cut_output_equals_independent: bool,
}

fn run_temporal(fixture_id: &str) -> TemporalEvidence {
    let manifest = load("benches/fixtures/manifest.json");
    let entry = manifest["fixtures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| text(f, "id") == fixture_id)
        .unwrap();
    let params = &entry["params"];
    let scene = scene_of(params);
    let rows =
        usize::try_from((COLUMNS as u64 * scene.height + scene.width) / (2 * scene.width)).unwrap();
    let options =
        TemporalOptions::new(TEMPORAL_QUALITY.0, TEMPORAL_QUALITY.1, TEMPORAL_QUALITY.2).unwrap();
    let budget = Budget::new(10_000_000, 10_000_000, 1_000_000);
    let token = CancellationToken::new();
    let mut state = TemporalScratch::default();
    let (mut prev_means, mut prev_independent, mut prev_output): (Vec<u32>, Vec<u32>, Vec<u32>) =
        (Vec::new(), Vec::new(), Vec::new());
    let mut evidence = TemporalEvidence {
        independent_flips: Vec::new(),
        stabilized_flips: Vec::new(),
        cut_output_equals_independent: true,
    };
    for frame in 0..number(params, "frames") {
        let means = cell_means(scene, &luma_frame("video", scene, frame), rows);
        let independent: Vec<u32> = means.iter().map(|&m| glyph(m)).collect();
        let candidates: Vec<TemporalCandidate> = means
            .iter()
            .enumerate()
            .map(|(i, &m)| {
                let luma = f64::from(m);
                let previous = prev_output.get(i).copied().unwrap_or(independent[i]);
                let motion = prev_means
                    .get(i)
                    .map_or(1.0, |&p| (f64::from(m.abs_diff(p)) / 255.0 * 8.0).min(1.0));
                TemporalCandidate {
                    glyph_id: independent[i],
                    best_score: (luma - center(independent[i])).abs() / 255.0,
                    previous_score: (luma - center(previous)).abs() / 255.0,
                    motion,
                }
            })
            .collect();
        let is_cut = frame == params["cut_frame"].as_u64().unwrap_or(u64::MAX);
        let mut context = TemporalFrameContext::new(
            1,
            frame * FRAME_NS,
            u32::try_from(COLUMNS).unwrap(),
            u32::try_from(rows).unwrap(),
            [1; 32],
            [2; 32],
            [3; 32],
        );
        if is_cut {
            context = context.with_reset(TemporalReset::HardCut);
        }
        let output = state
            .stabilize(context, &candidates, options, &budget, &token)
            .unwrap()
            .to_vec();
        if is_cut {
            evidence.cut_output_equals_independent = output == independent;
        }
        if frame > 0 {
            let flips = |a: &[u32], b: &[u32]| a.iter().zip(b).filter(|(x, y)| x != y).count();
            evidence
                .independent_flips
                .push(flips(&independent, &prev_independent));
            evidence.stabilized_flips.push(flips(&output, &prev_output));
        }
        prev_means = means;
        prev_independent = independent;
        prev_output = output;
    }
    evidence
}

#[test]
fn smooth_motion_is_stabilized_and_hard_cut_resets_history_at_equal_quality() {
    let smooth = run_temporal("video-smooth-1080p30");
    let independent: usize = smooth.independent_flips.iter().sum();
    let stabilized: usize = smooth.stabilized_flips.iter().sum();
    assert!(
        independent > 0,
        "the smooth fixture flickers without stabilization"
    );
    assert!(
        stabilized < independent,
        "stabilization reduces flips: {stabilized} vs {independent}"
    );

    let cut = run_temporal("video-hardcut-1080p30");
    assert!(
        cut.cut_output_equals_independent,
        "a hard cut discards all retained glyphs"
    );
    let cut_entry = 3 - 1; // flip entries start at frame 1
    let cells = COLUMNS * 68;
    assert!(
        cut.stabilized_flips[cut_entry] > cells / 2,
        "the cut frame is fully responsive, not smoothed"
    );
    // Quality accompanies timing: after the cut, stabilization still never adds flips.
    let after_independent: usize = cut.independent_flips[cut_entry + 1..].iter().sum();
    let after_stabilized: usize = cut.stabilized_flips[cut_entry + 1..].iter().sum();
    assert!(after_stabilized <= after_independent);
}

// ---------------------------------------------------------------------------------------------
// Harness execution of every portable-proxy variant
// ---------------------------------------------------------------------------------------------

struct ProxyWorkload {
    cells: Vec<u8>,
    seed: u64,
    columns: u64,
    rows: u64,
    static_scene: bool,
}

impl BenchmarkWorkload for ProxyWorkload {
    fn prepare(&mut self, _phase: Phase) -> Result<(), Error> {
        self.cells = vec![0; usize::try_from(self.columns * self.rows).unwrap()];
        Ok(())
    }

    fn run_frame(&mut self, frame: u32) -> Result<FrameSample, Error> {
        let started = std::time::Instant::now();
        let converted = !self.static_scene || frame == 0;
        if converted {
            let epoch = if self.static_scene {
                0
            } else {
                u64::from(frame)
            };
            for (i, cell) in self.cells.iter_mut().enumerate() {
                let key = (self.seed << 40) ^ (epoch << 24) ^ i as u64;
                *cell = 0x20 + u8::try_from(mix(key) % 95).unwrap();
            }
        }
        let elapsed = u64::try_from(started.elapsed().as_nanos())
            .unwrap_or(u64::MAX)
            .max(1);
        Ok(FrameSample {
            conversion_ns: converted.then_some(elapsed),
            cpu_submit_ns: 1,
            gpu_ns: None,
        })
    }

    fn cell_output(&self) -> &[u8] {
        &self.cells
    }
}

fn environment() -> Environment {
    let t = |s: &str| s.to_owned();
    Environment {
        kind: EnvironmentKind::VirtualRunner,
        hardware: t("unnamed-local-host"),
        os_build: t("host-os-unrecorded"),
        compositor: t("none"),
        gpu: t("none"),
        gpu_driver_backend: t("none"),
        power_mode: t("unrecorded"),
        display_layout: t("none"),
        display_resolution: t("none"),
        display_refresh: t("none"),
        thermal_conditions: t("not recorded: portable proxy"),
        background_conditions: t("unrecorded"),
    }
}

fn run_variant(row_id: &str, v: &Value, manifest: &Value) -> Result<BenchmarkReport, Error> {
    if text(v, "execution") != "portable-proxy" {
        return Err(Error::TemporarilyUnavailable);
    }
    let fixture_id = v["fixtures"][0].as_str().unwrap();
    let entry = manifest["fixtures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| text(f, "id") == fixture_id)
        .unwrap();
    let t = |s: &str| s.to_owned();
    let scene = text(v, "scene");
    let spec = BenchmarkSpec {
        name: format!("{row_id}/{}", text(v, "id")),
        environment: environment(),
        fixture: Fixture {
            name: t(fixture_id),
            sha256: t(text(entry, "sha256")),
            rights_cleared: true,
        },
        settings: Settings {
            columns: u32::try_from(number(v, "columns")).unwrap(),
            rows: u32::try_from(number(v, "rows")).unwrap(),
            scene: t(scene),
            seed: number(v, "seed"),
            fit: t(text(v, "fit")),
            font: t("none-portable-proxy"),
            codec_build: t("none"),
            shader_revision: t("none"),
            engine_revision: t("portable-proxy"),
            other: format!(
                "{};settings_sha256={}",
                text(v, "other"),
                text(v, "settings_sha256")
            ),
        },
        plan: TrialPlan {
            cold_trials: u32::try_from(number(&v["plan"], "cold_trials")).unwrap(),
            warm_trials: u32::try_from(number(&v["plan"], "warm_trials")).unwrap(),
            warmup_frames: 1,
            // The proxy is bounded so the whole matrix stays a quick test; real runs use the
            // frames_per_trial recorded in the matrix.
            frames_per_trial: u32::try_from(number(&v["plan"], "frames_per_trial").min(4)).unwrap(),
        },
        gpu_timestamps: GpuTimestampSupport::Unsupported("portable_proxy"),
    };
    let mut workload = ProxyWorkload {
        cells: Vec::new(),
        seed: number(v, "seed"),
        columns: number(v, "columns"),
        rows: number(v, "rows"),
        static_scene: scene == "static-image",
    };
    run_benchmark(&spec, &mut workload, &CancellationToken::new())
}

#[test]
fn every_portable_variant_runs_with_five_cold_and_warm_trials_and_quality_artifacts() {
    let matrix = load("benches/specs/matrix.json");
    let manifest = load("benches/fixtures/manifest.json");
    let (mut ran, mut unverified) = (0, Vec::new());
    for (r, v) in variants(&matrix) {
        let id = format!("{}/{}", text(r, "id"), text(v, "id"));
        match run_variant(text(r, "id"), v, &manifest) {
            Ok(report) => {
                ran += 1;
                assert_eq!(report.trials.len(), 10, "{id}");
                assert!(!report.method.phases_pooled);
                assert_eq!(
                    report.artifacts.len(),
                    10,
                    "{id}: quality artifact per trial"
                );
                for phase in [Phase::Cold, Phase::Warm] {
                    let summary = report.summary(phase).unwrap();
                    assert_eq!(summary.trials, 5, "{id}");
                    assert!(summary.quality_consistent, "{id}");
                }
                if text(v, "scene") == "static-image" {
                    assert!(
                        report
                            .trials
                            .iter()
                            .all(|t| t.conversion_ticks_after_first == 0),
                        "{id}: static scenes stop converting after the first frame"
                    );
                }
                let json = report.to_json();
                assert!(serde_json::from_str::<Value>(&json).is_ok());
                if let Ok(dir) = std::env::var("ASCIIWALL_BENCH_REPORT_DIR") {
                    let path = Path::new(&dir).join(text(v, "report_artifact"));
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, json).unwrap();
                }
            }
            Err(Error::TemporarilyUnavailable) => {
                assert_eq!(text(v, "execution"), "unavailable", "{id}");
                unverified.push(id);
            }
            Err(error) => panic!("{id}: {error:?}"),
        }
    }
    assert_eq!(ran, 41);
    // Hosts and encoders that do not exist here are listed as unverified, never passed.
    assert_eq!(
        unverified,
        [
            "baked-video/1080p30-baseline",
            "shell-bridge/qt",
            "shell-bridge/gnome",
            "interaction-storm/window-move-1000hz",
        ]
    );
}

#[test]
fn unhashed_fixtures_block_the_harness() {
    let matrix = load("benches/specs/matrix.json");
    let mut manifest = load("benches/fixtures/manifest.json");
    let (r, v) = variants(&matrix)[0];
    let fixture_id = v["fixtures"][0].as_str().unwrap().to_owned();
    let slot = manifest["fixtures"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| text(f, "id") == fixture_id)
        .unwrap();
    slot["sha256"] = Value::String("not-a-hash".into());
    assert!(run_variant(text(r, "id"), v, &manifest).is_err());
}

// ---------------------------------------------------------------------------------------------
// Two/four outputs: shared vs independent sources, counts and arithmetic
// ---------------------------------------------------------------------------------------------

const RGBA_BYTES: u64 = 4;

fn validate_outputs(v: &Value) -> Result<(u64, u64), String> {
    let outputs = number(v, "outputs");
    let sources = v["fixtures"].as_array().unwrap().len() as u64;
    let sync = &v["sync"];
    let decoders = match text(v, "source_mode") {
        "independent" => {
            if sources != outputs {
                return Err("independent outputs need one distinct source each".into());
            }
            outputs
        }
        "shared" => {
            if sync["shared_clock"] != Value::Bool(true)
                || sync["epochs_equal"] != Value::Bool(true)
            {
                return Err("shared content at different time epochs is not synchronizable".into());
            }
            if sources != 1 {
                return Err("a shared source is a single source".into());
            }
            1
        }
        other => return Err(format!("unknown source mode {other}")),
    };
    if number(&v["expected"], "decoders") != decoders {
        return Err("decoder count disagrees with the source mode".into());
    }
    Ok((
        decoders,
        decoders * number(v, "source_width") * number(v, "source_height") * RGBA_BYTES,
    ))
}

#[test]
fn multi_output_reports_distinguish_shared_and_independent_counts() {
    let matrix = load("benches/specs/matrix.json");
    let mut by_key = std::collections::BTreeMap::new();
    for v in row(&matrix, "multi-output")["variants"].as_array().unwrap() {
        let (decoders, bytes) =
            validate_outputs(v).unwrap_or_else(|e| panic!("{}: {e}", text(v, "id")));
        by_key.insert(
            (number(v, "outputs"), text(v, "source_mode").to_owned()),
            (decoders, bytes),
        );
    }
    for n in [2, 4] {
        let independent = by_key[&(n, "independent".to_owned())];
        let shared = by_key[&(n, "shared".to_owned())];
        assert_eq!(independent.0, n);
        assert_eq!(shared.0, 1);
        assert_eq!(independent.1, n * 1920 * 1080 * RGBA_BYTES);
        assert_eq!(
            independent.1,
            n * shared.1,
            "decoded-frame memory scales with decoders"
        );
    }
}

#[test]
fn shared_sources_at_different_epochs_are_not_assumed_synchronizable() {
    let matrix = load("benches/specs/matrix.json");
    let mut shared = row(&matrix, "multi-output")["variants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| text(v, "source_mode") == "shared")
        .unwrap()
        .clone();
    assert!(validate_outputs(&shared).is_ok());
    shared["sync"]["epochs_equal"] = Value::Bool(false);
    assert!(validate_outputs(&shared).unwrap_err().contains("epochs"));
    let mut miscounted = shared.clone();
    miscounted["sync"]["epochs_equal"] = Value::Bool(true);
    miscounted["expected"]["decoders"] = Value::from(2);
    assert!(validate_outputs(&miscounted).is_err());
}

#[test]
fn shell_bridge_hosts_are_unverified_with_stated_limitations() {
    let matrix = load("benches/specs/matrix.json");
    let bridges = row(&matrix, "shell-bridge")["variants"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(bridges.len(), 2);
    for v in &bridges {
        assert_eq!(text(v, "execution"), "unavailable");
        assert!(text(v, "host_limitations").contains("unmeasured"));
    }
    assert!(
        row(&matrix, "shell-bridge")["isolated_stages"]
            .to_string()
            .contains("ipc_copy")
    );
}

// ---------------------------------------------------------------------------------------------
// Interaction storm: 1000 Hz input, fixed-rate simulation, bounded state
// ---------------------------------------------------------------------------------------------

fn monitor() -> MonitorId {
    MonitorId::new([7; 16]).unwrap()
}

#[test]
fn storm_at_1000_hz_keeps_simulation_at_configured_rate_and_caps() {
    let matrix = load("benches/specs/matrix.json");
    let v = &row(&matrix, "interaction-storm")["variants"][0];
    let (event_hz, sim_hz, duration_ms) = (
        number(v, "event_hz"),
        number(v, "sim_hz"),
        number(v, "duration_ms"),
    );
    assert_eq!(event_hz, 1000);
    let max_transitions = usize::try_from(number(&v["caps"], "max_transitions")).unwrap();
    assert_eq!(max_transitions, MAX_POINTER_TRANSITIONS);

    let mut pointer = PointerInteraction::new();
    let (mut events, mut steps, mut max_seen) = (0u64, 0u64, 0usize);
    for ms in 0..duration_ms {
        let (t, x, y, buttons) = storm_event(1, ms);
        let location = PointerLocation::new(x, y);
        assert!(pointer.preview_position(t, monitor(), location));
        assert!(pointer.observe_buttons(
            t,
            buttons,
            Confidence::High,
            PointerInputSource::PreviewOnly
        ));
        events += 1;
        // Simulation ticks at sim_hz regardless of how many events arrived since the last tick.
        if ((ms + 1) * sim_hz) / event_hz > (ms * sim_hz) / event_hz {
            let step = pointer.take_step();
            steps += 1;
            max_seen = max_seen.max(step.transition_count);
            assert_eq!(step.position, Some(location), "motion is latest-only");
            assert!(step.motion_event.is_some());
        }
    }
    assert_eq!(events, duration_ms);
    assert_eq!(
        steps,
        duration_ms * sim_hz / event_hz,
        "simulation stays at the configured Hz"
    );
    assert!(
        max_seen <= max_transitions,
        "transition cap holds: {max_seen}"
    );
}

#[test]
fn button_flood_beyond_the_cap_fails_closed_instead_of_growing() {
    let mut pointer = PointerInteraction::new();
    assert!(pointer.preview_position(0, monitor(), PointerLocation::new(1, 1)));
    let mut rejected = false;
    for ms in 0..200u64 {
        let mask = u8::from(ms % 2 == 0);
        if !pointer.observe_buttons(ms, mask, Confidence::High, PointerInputSource::PreviewOnly) {
            rejected = true;
            break;
        }
        assert!(pointer.pending_step().transition_count <= MAX_POINTER_TRANSITIONS);
    }
    assert!(
        rejected,
        "more than {MAX_POINTER_TRANSITIONS} transitions per step is refused"
    );
    assert_eq!(
        pointer.pending_step().transition_count,
        0,
        "stale input is cleared, not kept"
    );
}
