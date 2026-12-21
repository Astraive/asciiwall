//! SDK-011 and SDK-008: the TypeScript + CSS examples under `examples/scenes`.
//!
//! * Every example builds from its sources to its checked-in `out/` files byte for byte, the
//!   compiled scene passes package validation (program verifier and import budget), and it
//!   plays in the scene player at 1920x1080, 3440x1440 and 1080x1920.
//! * `starfield-ts` matches the built-in `starfield` scene statistically at those viewports:
//!   the share of lit cells in each screen ninth within 5%, and the brightness histogram (the
//!   glyph of every lit cell) within a total-variation distance of [`MAX_HISTOGRAM_DISTANCE`].
//!   Both are averaged over [`PARITY_SEEDS`] seeds, so the comparison is deterministic.
//! * Sprites are isotropic: the grid fills each viewport with the same horizontal and vertical
//!   pixel scale (no stretch), and the lit cells of the star field and of the rings are
//!   rotationally balanced around the centre in pixel space.
//! * Cost at 3840x2160: the port stays within the program work and memory budgets; with
//!   optimisations (`--release`) its measured frame time is within 3x of the built-in.
//! * SDK-008: `tsc --noEmit` type-checks every example against the SDK declarations. The test
//!   needs a TypeScript compiler: `ASCIIWALL_TSC` (a `tsc`, `tsc.cmd` or `tsc.js` path) or `tsc`
//!   on `PATH`. Without one it reports the skip, unless `ASCIIWALL_REQUIRE_TSC=1` makes the
//!   missing compiler a failure.
//!
//! Run `cargo test -p ascii-author --test examples --release -- --nocapture` to print the
//! parity and cost receipts recorded in `tests/evidence/sdk-011/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use ascii_author::codegen::Build;
use ascii_author::{BuildInput, TsLimits};
use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, CancellationToken};
use ascii_program::ParamValue;
use ascii_scene::{
    MediaPreferences, PlayerOptions, SceneDimensions, ScenePlayer, SceneResourceBudget,
    SceneViewport,
};
use serde_json::{Value, json};

const EXAMPLES: [&str; 3] = ["starfield-ts", "responsive-rings", "clock-overlay"];
/// The three review viewports: 16:9, 21:9 and 9:16.
const VIEWPORTS: [(u32, u32); 3] = [(1920, 1080), (3440, 1440), (1080, 1920)];
/// The authoring cell of `asciiwall scene test`, in pixels at 100%.
const CELL_PX: (u32, u32) = (8, 12);
/// The default glyph ramp, darkest first (the CLI's test repertoire).
const RAMP: &str = " .:-=+*#%@";
/// Seeds averaged by the parity comparison.
const PARITY_SEEDS: u32 = 32;
/// Stars per parity run: the particle cap the scene player gives built-in layers.
const PARITY_STARS: i32 = 2_000;
/// Ticks sampled in every parity run (2 s and 5 s).
const PARITY_TICKS: [u64; 2] = [120, 300];
/// Largest relative difference of a ninth's share of lit cells.
const MAX_NINTH_DIFFERENCE: f64 = 0.05;
/// Largest total-variation distance between the brightness histograms. The two scenes
/// quantise brightness the same way (`floor(nearness * 9)`), so the remaining distance is
/// sampling noise plus the port's breathing warp (85% to 125% of the speed).
const MAX_HISTOGRAM_DISTANCE: f64 = 0.03;
/// Largest imbalance of the pixel-space second moments, `|E[dx^2] / E[dy^2] - 1|`.
const MAX_ANISOTROPY: f64 = 0.05;

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/scenes")
}

struct Example {
    dir: PathBuf,
    entry: String,
    stylesheet: String,
}

fn example(name: &str) -> Example {
    let dir = examples_dir().join(name);
    let project: Value =
        serde_json::from_slice(&std::fs::read(dir.join("asciiwall.scene.json")).unwrap()).unwrap();
    assert_eq!(project["id"], name);
    Example {
        entry: project["entry"].as_str().unwrap().to_owned(),
        stylesheet: project["stylesheet"].as_str().unwrap().to_owned(),
        dir,
    }
}

fn build(name: &str) -> Build {
    let example = example(name);
    let script = std::fs::read(example.dir.join(&example.entry)).unwrap();
    let stylesheet = std::fs::read(example.dir.join(&example.stylesheet)).unwrap();
    let output = ascii_author::build_with(
        &BuildInput {
            script: &script,
            script_name: &example.entry,
            stylesheet: Some(&stylesheet),
            stylesheet_name: &example.stylesheet,
        },
        &TsLimits::DEFAULT,
        &AtomicBool::new(false),
    );
    assert!(
        !output.has_errors(),
        "{name} does not build: {:#?}",
        output.diagnostics
    );
    output.build.expect("a successful build")
}

fn table(repertoire: &str) -> GlyphTable {
    let font = std::fs::read(examples_dir().join("test-cells.ttf")).unwrap();
    build_glyph_table(
        &font,
        &GlyphRepertoire::new(repertoire).unwrap(),
        &GlyphConfig::new(8.0, CELL_PX.0, CELL_PX.1, 9).unwrap(),
        &Budget::new(64 << 20, 64 << 20, 64 << 20),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn dimensions(width: u32, height: u32, scale_percent: u16) -> SceneDimensions {
    let scale = u32::from(scale_percent);
    let viewport = SceneViewport::new(width, height)
        .and_then(|viewport| viewport.with_scale_percent(scale_percent))
        .unwrap();
    SceneDimensions::new(
        width * 100 / (CELL_PX.0 * scale),
        height * 100 / (CELL_PX.1 * scale),
    )
    .and_then(|dimensions| dimensions.with_viewport(viewport))
    .unwrap()
}

fn player<'a>(
    scene: &'a ascii_package::Scene,
    table: &'a GlyphTable,
    dimensions: SceneDimensions,
    params: Vec<(String, ParamValue)>,
    reduced_motion: bool,
) -> ScenePlayer<'a> {
    let options = PlayerOptions {
        dimensions,
        pointer: true,
        preferences: MediaPreferences {
            reduced_motion,
            ..MediaPreferences::default()
        },
        params,
    };
    let mut player = ScenePlayer::new(scene, table, &options, &SceneResourceBudget::new(512 << 20))
        .unwrap_or_else(|error| panic!("the scene cannot play: {error}"));
    // Built-in layers start their clock at the first render and catch up to the player's step
    // at later renders (up to 600 steps at once), so render the first frame now.
    frame_at(&mut player, 0);
    player
}

/// The characters of the frame after `ticks` steps, row-major.
fn frame_at(player: &mut ScenePlayer<'_>, ticks: u64) -> Vec<char> {
    while player.steps() < ticks {
        player.step(None).unwrap();
    }
    let budget = Budget::new(1 << 34, 1 << 32, 1 << 32);
    player
        .render(&budget, &CancellationToken::new())
        .unwrap()
        .cells()
        .iter()
        .map(|cell| cell.ch)
        .collect()
}

fn number(value: f64) -> ParamValue {
    ParamValue::Number((value * 65_536.0).round() as i32)
}

fn starfield_params(count: i32, speed: f64, depth: f64) -> Vec<(String, ParamValue)> {
    vec![
        ("count".into(), ParamValue::Int(count)),
        ("speed".into(), number(speed)),
        ("depth".into(), number(depth)),
    ]
}

/// The built-in starfield as a scene 1.0 document with the same parameters.
fn builtin_starfield(count: i32, speed: f64, depth: f64) -> ascii_package::Scene {
    let document = json!({
        "scene_version": "1.0",
        "seed": 1,
        "nodes": [{
            "id": "sky", "kind": "starfield",
            "params": { "count": count, "speed": speed, "depth": depth, "color": "#d8e8ffff" }
        }],
        "edges": [],
        "output": "sky",
        "controls": []
    });
    ascii_package::validate_scene(&serde_json::to_vec(&document).unwrap()).unwrap()
}

fn port_scene() -> ascii_package::Scene {
    ascii_package::validate_scene(build("starfield-ts").scene_json.as_bytes()).unwrap()
}

#[test]
fn examples_build_to_their_checked_in_output_and_validate() {
    for name in EXAMPLES {
        let build = build(name);
        let out = example(name).dir.join("out");
        let scene = std::fs::read_to_string(out.join("scene.json")).unwrap();
        let map = std::fs::read_to_string(out.join("scene.map.json")).unwrap();
        assert!(
            scene == build.scene_json,
            "{name}: out/scene.json is stale; run `asciiwall build examples/scenes/{name}`"
        );
        assert!(
            map == build.source_map_json,
            "{name}: out/scene.map.json is stale"
        );
        assert_eq!(build.features, ["scene-program-v1"], "{name}");
        let validated = ascii_package::validate_scene(scene.as_bytes())
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert!(validated.program.is_some(), "{name}");
        // The particle and field programs fit the import budget at any grid.
        let cost = build.report.import;
        assert!(cost.frame_work <= ascii_program::limits::MAX_FRAME_WORK_UNITS);
        assert!(cost.memory_bytes <= ascii_program::limits::MAX_PROGRAM_MEMORY_BYTES);
    }
    assert_eq!(build("starfield-ts").report.programs.len(), 3);
    assert_eq!(build("responsive-rings").report.programs.len(), 1);
    assert!(build("clock-overlay").report.programs.is_empty());
}

#[test]
fn examples_play_at_the_three_viewports_without_stretch() {
    let ramp = table(RAMP);
    let text = table(" .:-=+*#%@0123456789acilsw");
    for name in EXAMPLES {
        let scene = ascii_package::validate_scene(build(name).scene_json.as_bytes()).unwrap();
        let table = if name == "clock-overlay" {
            &text
        } else {
            &ramp
        };
        for (width, height) in VIEWPORTS {
            let dimensions = dimensions(width, height, 100);
            // The presenter stretches the grid over the viewport: equal scales mean square
            // pixels per cell, so nothing is stretched.
            let scale_x = f64::from(width) / f64::from(dimensions.columns() * CELL_PX.0);
            let scale_y = f64::from(height) / f64::from(dimensions.rows() * CELL_PX.1);
            assert!(
                (scale_x / scale_y - 1.0).abs() < 0.01,
                "{name} at {width}x{height}: {scale_x} vs {scale_y}"
            );
            let mut player = player(&scene, table, dimensions, Vec::new(), false);
            let first = frame_at(&mut player, 0);
            let later = frame_at(&mut player, 60);
            let lit = |frame: &[char]| frame.iter().filter(|&&ch| ch != ' ').count();
            assert!(
                lit(&first) > 0 && lit(&later) > 0,
                "{name} at {width}x{height}"
            );
            if name != "clock-overlay" {
                assert_ne!(first, later, "{name} animates at {width}x{height}");
            }
        }
    }
}

/// Lit-cell statistics of a frame: per-ninth counts, glyph histogram and the pixel-space
/// second moments of the lit cells inside the centred circle that fits the screen.
#[derive(Default)]
struct Stats {
    ninths: [f64; 9],
    glyphs: BTreeMap<char, f64>,
    xx: f64,
    yy: f64,
}

impl Stats {
    fn add(&mut self, frame: &[char], columns: u32, rows: u32) {
        let (cw, ch) = (f64::from(CELL_PX.0), f64::from(CELL_PX.1));
        let (cx, cy) = (f64::from(columns) * cw / 2.0, f64::from(rows) * ch / 2.0);
        let radius = cx.min(cy) * 0.95;
        for (index, &glyph) in frame.iter().enumerate() {
            if glyph == ' ' {
                continue;
            }
            let (column, row) = (index as u32 % columns, index as u32 / columns);
            let ninth = (row * 3 / rows) * 3 + column * 3 / columns;
            self.ninths[ninth as usize] += 1.0;
            *self.glyphs.entry(glyph).or_default() += 1.0;
            let dx = (f64::from(column) + 0.5) * cw - cx;
            let dy = (f64::from(row) + 0.5) * ch - cy;
            if dx * dx + dy * dy < radius * radius {
                self.xx += dx * dx;
                self.yy += dy * dy;
            }
        }
    }

    fn shares(&self) -> [f64; 9] {
        let total: f64 = self.ninths.iter().sum();
        self.ninths.map(|count| count / total)
    }

    fn histogram(&self) -> BTreeMap<char, f64> {
        let total: f64 = self.glyphs.values().sum();
        self.glyphs
            .iter()
            .map(|(&glyph, &count)| (glyph, count / total))
            .collect()
    }

    fn anisotropy(&self) -> f64 {
        (self.xx / self.yy - 1.0).abs()
    }
}

fn total_variation(a: &BTreeMap<char, f64>, b: &BTreeMap<char, f64>) -> f64 {
    let keys: std::collections::BTreeSet<char> = a.keys().chain(b.keys()).copied().collect();
    keys.iter()
        .map(|key| (a.get(key).unwrap_or(&0.0) - b.get(key).unwrap_or(&0.0)).abs())
        .sum::<f64>()
        / 2.0
}

#[test]
fn starfield_port_matches_the_builtin_density_brightness_and_isotropy() {
    let table = table(RAMP);
    let mut port_scene = port_scene();
    let mut builtin = builtin_starfield(PARITY_STARS, 0.5, 20.0);
    let mut receipt = Vec::new();
    for (width, height) in VIEWPORTS {
        let dimensions = dimensions(width, height, 100);
        let (columns, rows) = (dimensions.columns(), dimensions.rows());
        let (mut port, mut reference) = (Stats::default(), Stats::default());
        for seed in 1..=PARITY_SEEDS {
            port_scene.seed = seed;
            builtin.seed = seed;
            // The port fills its pool at 256 stars per step; 8 steps fill 2,000.
            let params = starfield_params(PARITY_STARS, 0.5, 20.0);
            let mut player_port = player(&port_scene, &table, dimensions, params, false);
            let mut player_builtin = player(&builtin, &table, dimensions, Vec::new(), false);
            for ticks in PARITY_TICKS {
                port.add(&frame_at(&mut player_port, ticks), columns, rows);
                reference.add(&frame_at(&mut player_builtin, ticks), columns, rows);
            }
        }
        let (port_shares, reference_shares) = (port.shares(), reference.shares());
        let worst_ninth = port_shares
            .iter()
            .zip(reference_shares)
            .map(|(p, r)| (p - r).abs() / r)
            .fold(0.0, f64::max);
        let distance = total_variation(&port.histogram(), &reference.histogram());
        let lit_ratio = port.ninths.iter().sum::<f64>() / reference.ninths.iter().sum::<f64>();
        receipt.push(json!({
            "viewport": format!("{width}x{height}"),
            "grid": format!("{columns}x{rows}"),
            "worst_ninth_difference": (worst_ninth * 10_000.0).round() / 10_000.0,
            "histogram_distance": (distance * 10_000.0).round() / 10_000.0,
            "lit_cell_ratio": (lit_ratio * 10_000.0).round() / 10_000.0,
            "anisotropy_port": (port.anisotropy() * 10_000.0).round() / 10_000.0,
            "anisotropy_builtin": (reference.anisotropy() * 10_000.0).round() / 10_000.0,
        }));
        assert!(
            worst_ninth <= MAX_NINTH_DIFFERENCE,
            "{width}x{height}: ninth shares {port_shares:?} vs {reference_shares:?}"
        );
        assert!(
            distance <= MAX_HISTOGRAM_DISTANCE,
            "{width}x{height}: histograms {:?} vs {:?}",
            port.histogram(),
            reference.histogram()
        );
        assert!(
            port.anisotropy() <= MAX_ANISOTROPY,
            "{width}x{height}: port anisotropy {}",
            port.anisotropy()
        );
        assert!(
            (0.95..=1.05).contains(&lit_ratio),
            "{width}x{height}: lit cells {lit_ratio}"
        );
    }
    println!(
        "SDK-011 parity receipt: {}",
        json!({
            "seeds": PARITY_SEEDS, "stars": PARITY_STARS, "ticks": PARITY_TICKS,
            "thresholds": {
                "ninth": MAX_NINTH_DIFFERENCE,
                "histogram_total_variation": MAX_HISTOGRAM_DISTANCE,
                "anisotropy": MAX_ANISOTROPY,
            },
            "viewports": receipt,
        })
    );
}

#[test]
fn rings_stay_circular_at_every_aspect_ratio() {
    let table = table(RAMP);
    let scene =
        ascii_package::validate_scene(build("responsive-rings").scene_json.as_bytes()).unwrap();
    for (width, height) in VIEWPORTS {
        let dimensions = dimensions(width, height, 100);
        let mut stats = Stats::default();
        // Reduced motion: the rings hold still, so one frame is the whole pattern.
        let mut player = player(&scene, &table, dimensions, Vec::new(), true);
        stats.add(
            &frame_at(&mut player, 0),
            dimensions.columns(),
            dimensions.rows(),
        );
        assert!(
            stats.anisotropy() <= MAX_ANISOTROPY,
            "{width}x{height}: rings anisotropy {}",
            stats.anisotropy()
        );
    }
}

#[test]
fn starfield_port_freezes_under_reduced_motion_and_the_still_preset() {
    let table = table(RAMP);
    let scene = port_scene();
    let dimensions = dimensions(640, 360, 100);
    let mut reduced = player(&scene, &table, dimensions, Vec::new(), true);
    let filled = frame_at(&mut reduced, 10);
    assert_eq!(filled, frame_at(&mut reduced, 120));
    let mut still = player(
        &scene,
        &table,
        dimensions,
        starfield_params(500, 0.0, 20.0),
        false,
    );
    let filled = frame_at(&mut still, 10);
    assert_eq!(filled, frame_at(&mut still, 120));
    let mut moving = player(&scene, &table, dimensions, Vec::new(), false);
    let filled = frame_at(&mut moving, 10);
    assert_ne!(filled, frame_at(&mut moving, 120));
}

/// Wall time of one step-and-render frame.
fn timed_frame(player: &mut ScenePlayer<'_>) -> Duration {
    let budget = Budget::new(1 << 34, 1 << 32, 1 << 32);
    let start = Instant::now();
    player.step(None).unwrap();
    player.render(&budget, &CancellationToken::new()).unwrap();
    start.elapsed()
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

/// Median frame times of `a` and `b` after `warm_up` steps, measured alternately frame by
/// frame so both see the same machine load.
fn interleaved_frame_times(
    a: &mut ScenePlayer<'_>,
    b: &mut ScenePlayer<'_>,
    warm_up: u64,
    frames: u32,
) -> (Duration, Duration) {
    frame_at(a, warm_up);
    frame_at(b, warm_up);
    let (mut times_a, mut times_b) = (Vec::new(), Vec::new());
    for _ in 0..frames {
        times_a.push(timed_frame(a));
        times_b.push(timed_frame(b));
    }
    (median(times_a), median(times_b))
}

#[test]
fn starfield_port_cost_at_4k_is_within_budget_and_3x_of_the_builtin() {
    let table = table(RAMP);
    let build = build("starfield-ts");
    // Particle programs cost the same at every grid; this is the verified per-frame bound at
    // the full 20,000-star pool.
    let cost = build.report.import;
    assert!(cost.frame_work <= ascii_program::limits::MAX_FRAME_WORK_UNITS);
    assert!(cost.memory_bytes <= ascii_program::limits::MAX_PROGRAM_MEMORY_BYTES);
    let scene = ascii_package::validate_scene(build.scene_json.as_bytes()).unwrap();
    // The 4K grid of the SDK-002 budget test: 341x192 cells (65,472, the engine's grid
    // ceiling is 65,536) over a 3840x2160 viewport.
    let dimensions = SceneDimensions::new(341, 192)
        .and_then(|dimensions| dimensions.with_viewport(SceneViewport::new(3840, 2160).unwrap()))
        .unwrap();
    let optimised = !cfg!(debug_assertions);
    let frames = if optimised { 300 } else { 8 };
    let mut rows = Vec::new();
    let mut over = Vec::new();
    // The scene player caps built-in layers at 2,000 particles, so the comparison runs at the
    // ambient (500) and warp (2,000) presets; the port alone also runs its 20,000-star pool.
    for (label, count, speed, depth, compare) in [
        ("ambient", 500, 0.5, 20.0, true),
        ("warp", 2_000, 3.0, 50.0, true),
        ("port-max", 20_000, 10.0, 100.0, false),
    ] {
        let mut port = player(
            &scene,
            &table,
            dimensions,
            starfield_params(count, speed, depth),
            false,
        );
        let builtin = builtin_starfield(count, speed, depth);
        let mut reference = player(&builtin, &table, dimensions, Vec::new(), false);
        // 20,000 stars fill at 256 per step in 79 steps.
        let (port_time, builtin_time) =
            interleaved_frame_times(&mut port, &mut reference, 90, frames);
        let mut row = json!({
            "case": label, "count": count, "speed": speed, "depth": depth,
            "port_ms": (port_time.as_secs_f64() * 1e5).round() / 100.0,
        });
        if compare {
            let ratio = port_time.as_secs_f64() / builtin_time.as_secs_f64().max(1e-9);
            row["builtin_ms"] = json!((builtin_time.as_secs_f64() * 1e5).round() / 100.0);
            row["ratio"] = json!((ratio * 100.0).round() / 100.0);
            if optimised && ratio > 3.0 {
                // The built-in is native code; the port runs the verified program interpreter.
                // Both times include composing the 341x192 frame.
                over.push(format!(
                    "{label}: port {port_time:?} vs built-in {builtin_time:?}"
                ));
            }
        }
        rows.push(row);
    }
    println!(
        "SDK-011 cost receipt: {}",
        json!({
            "viewport": "3840x2160", "grid": "341x192",
            "optimised": optimised, "frames": frames,
            "frame_work_units": cost.frame_work,
            "frame_work_limit": ascii_program::limits::MAX_FRAME_WORK_UNITS,
            "memory_bytes": cost.memory_bytes,
            "memory_limit": ascii_program::limits::MAX_PROGRAM_MEMORY_BYTES,
            "cases": rows,
        })
    );
    assert!(over.is_empty(), "more than 3x the built-in: {over:?}");
}

// ---------------------------------------------------------------------------------------------
// SDK-008: the examples type-check with `tsc --noEmit` against the SDK declarations.
// ---------------------------------------------------------------------------------------------

/// The TypeScript compiler: `ASCIIWALL_TSC`, else `tsc` on `PATH`.
fn find_tsc() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ASCIIWALL_TSC") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "ASCIIWALL_TSC is not a file: {}",
            path.display()
        );
        return Some(path);
    }
    let names: &[&str] = if cfg!(windows) {
        &["tsc.cmd", "tsc.exe"]
    } else {
        &["tsc"]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| path.is_file())
}

fn tsc_command(tsc: &Path) -> Command {
    let script = tsc
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("js"));
    if script {
        let mut command = Command::new("node");
        command.arg(tsc);
        command
    } else {
        Command::new(tsc)
    }
}

fn type_check(tsc: &Path, tsconfig: &Path) -> (bool, String) {
    let output = tsc_command(tsc)
        .arg("-p")
        .arg(tsconfig)
        .arg("--noEmit")
        .arg("--pretty")
        .arg("false")
        .output()
        .unwrap_or_else(|error| panic!("cannot run {}: {error}", tsc.display()));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

#[test]
fn examples_type_check_with_tsc_against_the_sdk_types() {
    let Some(tsc) = find_tsc() else {
        assert!(
            std::env::var_os("ASCIIWALL_REQUIRE_TSC").is_none_or(|value| value != "1"),
            "ASCIIWALL_REQUIRE_TSC=1 but no TypeScript compiler was found; set ASCIIWALL_TSC"
        );
        eprintln!(
            "SKIP examples_type_check_with_tsc_against_the_sdk_types: no TypeScript compiler (set ASCIIWALL_TSC or put tsc on PATH)"
        );
        return;
    };
    for name in EXAMPLES {
        let tsconfig = example(name).dir.join("tsconfig.json");
        let (ok, text) = type_check(&tsc, &tsconfig);
        assert!(ok, "{name} does not type-check:\n{text}");
    }

    // A control: the same configuration rejects a type error, so a pass means something.
    let dir = std::env::temp_dir().join(format!("asciiwall-sdk008-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../sdk/asciiwall-sdk/tsconfig.base.json")
        .canonicalize()
        .unwrap();
    let base = base
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    std::fs::write(
        dir.join("tsconfig.json"),
        format!(r#"{{ "extends": "{base}", "include": ["scene.ts"] }}"#),
    )
    .unwrap();
    std::fs::write(
        dir.join("scene.ts"),
        "import { param } from \"@asciiwall/sdk\";\nconst p = param.int({ default: \"many\", min: 1, max: 2 });\nexport default p;\n",
    )
    .unwrap();
    let (ok, text) = type_check(&tsc, &dir.join("tsconfig.json"));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!ok, "a type error passed tsc:\n{text}");
    assert!(text.contains("scene.ts"), "{text}");
}
