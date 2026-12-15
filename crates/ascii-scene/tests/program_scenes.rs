//! SDK-002: scene 1.4 program layers through `SceneRuntime`: exact goldens, MON-004 aspect
//! correctness, budgets and preflight rejection, cancellation and fuel, and pool behaviour.
//!
//! Goldens live in `tests/goldens/program_scenes.txt`; `UPDATE_GOLDENS=1` rewrites them. The
//! same file is checked by debug and release test runs, so a pass in both proves the frames
//! are identical across builds.

#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

use std::collections::BTreeMap;
use std::time::Duration;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GlyphTableId};
use ascii_program::fixed::ONE;
use ascii_program::limits::MAX_FRAME_WORK_UNITS;
use ascii_program::{PreflightErrorKind, VerifyCode};
use ascii_scene::{
    ActivatedProgramNode, ActivationError, ApprovedSnapshots, NormalizedPoint,
    ParticleSystemGenerator, ProgramActivationOptions, ProgramFault, ProgramFieldGenerator,
    ProgramLayer, SceneDimensions, SceneParameters, SceneResourceBudget, SceneRuntime,
    SceneViewport, SimulationLimits, SnapshotCandidates, SnapshotCapabilities,
    activate_program_from_scene,
};
use serde_json::{Value, json};

const FRAME: Duration = Duration::from_nanos(16_666_667);
const GOLDENS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/goldens/program_scenes.txt"
);

fn table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font::synthetic_font(false),
        &GlyphRepertoire::new("BA ").unwrap(),
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

const fn color(rgba: u32) -> i32 {
    rgba as i32
}

fn params() -> Value {
    json!([
        { "id": "speed", "type": "number", "default": 65536, "min": 0, "max": 655360, "label": "Speed" },
        { "id": "count", "type": "int", "default": 20000, "min": 0, "max": 20000, "label": "Count" }
    ])
}

/// The reference field: an fbm/sine plasma mixed in Oklab, scaled by the `speed` parameter.
fn plasma_program(id: &str) -> Value {
    json!({
        "id": id, "role": "field", "ir_version": 1,
        "regs": ["vec2", "fx", "fx", "fx", "fx", "color", "color", "color", "fx"],
        "consts": [196_608, color(0x1b2a_6bff), color(0xffb3_47ff), 32_768],
        "ops": [
            ["ld.cell", 0, "pos"],
            ["ld.time", 3, "seconds"], ["ld.param", 4, "speed"], ["mul.fx", 3, 3, 4],
            ["call", 1, "noise.fbm2", 0, 3],
            ["x", 2, 0], ["ld.const", 4, 0], ["mul.fx", 2, 2, 4], ["add.fx", 2, 2, 3],
            ["call", 2, "sin", 2],
            ["ld.const", 8, 3], ["mul.fx", 2, 2, 8], ["add.fx", 2, 2, 8],
            ["mix.fx", 1, 1, 2, 8],
            ["ld.const", 5, 1], ["ld.const", 6, 2], ["call", 7, "color.mix.oklab", 5, 6, 1],
            ["st.out", "fg", 7], ["st.out", "intensity", 1]
        ]
    })
}

/// The reference particle system: sparks with velocity, gravity and a lifetime.
fn spark_programs(prefix: &str) -> Vec<Value> {
    vec![
        json!({
            "id": format!("{prefix}-spawn"), "role": "particle-spawn", "ir_version": 1,
            "regs": ["fx", "fx", "fx"],
            "consts": [-16_384, 16_384, -65_536, 65_536, 196_608],
            "ops": [
                ["ld.const", 0, 0], ["ld.const", 1, 1],
                ["call", 2, "rand.range", 0, 1], ["st.state", "x", 2],
                ["call", 2, "rand.range", 0, 1], ["st.state", "y", 2],
                ["ld.const", 0, 2], ["ld.const", 1, 3],
                ["call", 2, "rand.range", 0, 1], ["st.state", "vx", 2],
                ["call", 2, "rand.range", 0, 1], ["st.state", "vy", 2],
                ["ld.const", 0, 3], ["ld.const", 1, 4],
                ["call", 2, "rand.range", 0, 1], ["st.state", "life", 2]
            ]
        }),
        json!({
            "id": format!("{prefix}-update"), "role": "particle-update", "ir_version": 1,
            "regs": ["fx", "fx", "fx", "fx", "fx", "fx", "fx", "bool", "fx"],
            "consts": [32_768, 0],
            "ops": [
                ["ld.state", 0, "x"], ["ld.state", 1, "y"], ["ld.state", 2, "vx"],
                ["ld.state", 3, "vy"], ["ld.state", 4, "life"], ["ld.time", 5, "dt"],
                ["mul.fx", 6, 2, 5], ["add.fx", 0, 0, 6],
                ["mul.fx", 6, 3, 5], ["add.fx", 1, 1, 6],
                ["ld.const", 8, 0], ["mul.fx", 6, 8, 5], ["add.fx", 3, 3, 6],
                ["sub.fx", 4, 4, 5], ["ld.const", 6, 1], ["le.fx", 7, 4, 6],
                ["if", 7], ["recycle"], ["end"],
                ["st.state", "x", 0], ["st.state", "y", 1], ["st.state", "vy", 3],
                ["st.state", "life", 4]
            ]
        }),
        json!({
            "id": format!("{prefix}-draw"), "role": "particle-draw", "ir_version": 1,
            "regs": ["fx", "fx", "vec2", "fx", "fx", "fx", "color", "color", "color"],
            "consts": [196_608, color(0xfff4_d6ff), color(0xff40_20ff)],
            "ops": [
                ["ld.state", 0, "x"], ["ld.state", 1, "y"], ["vec2", 2, 0, 1], ["st.pos", 2],
                ["ld.state", 3, "life"], ["ld.const", 4, 0], ["div.fx", 5, 3, 4],
                ["ld.const", 6, 1], ["ld.const", 7, 2],
                ["call", 8, "color.mix.srgb", 7, 6, 5],
                ["st.out", "fg", 8], ["st.out", "intensity", 5]
            ]
        }),
    ]
}

fn spark_node(id: &str, prefix: &str, capacity: u32, emit: u32) -> Value {
    json!({ "id": id, "kind": "particle-system", "params": {
        "capacity": capacity, "state": ["x", "y", "vx", "vy", "life"],
        "spawn": format!("{prefix}-spawn"), "update": format!("{prefix}-update"),
        "draw": format!("{prefix}-draw"), "emit_per_step_max": emit
    }})
}

/// A scene 1.4 document; several layers are chained through `composite` nodes.
fn document(mut nodes: Vec<Value>, programs: Vec<Value>) -> ascii_package::Scene {
    let mut output = nodes[0]["id"].clone();
    let mut edges = Vec::new();
    let layers: Vec<Value> = nodes.iter().map(|node| node["id"].clone()).collect();
    for (index, layer) in layers.iter().enumerate().skip(1) {
        let id = json!(format!("composite-{index}"));
        nodes.push(
            json!({ "id": id, "kind": "composite", "params": { "mode": "over", "opacity": 1 } }),
        );
        edges.push(json!({ "from": output, "to": id, "slot": 0 }));
        edges.push(json!({ "from": layer, "to": id, "slot": 1 }));
        output = id;
    }
    let doc = json!({
        "scene_version": "1.4", "seed": 42, "params": params(), "programs": programs,
        "nodes": nodes, "edges": edges, "output": output, "controls": []
    });
    ascii_package::validate_scene(&serde_json::to_vec(&doc).unwrap())
        .unwrap_or_else(|error| panic!("{error:?}"))
}

fn field_scene() -> ascii_package::Scene {
    document(
        vec![json!({ "id": "plasma", "kind": "program-field", "params": { "program": "plasma" } })],
        vec![plasma_program("plasma")],
    )
}

fn spark_scene(capacity: u32, emit: u32) -> ascii_package::Scene {
    document(
        vec![spark_node("sparks", "spark", capacity, emit)],
        spark_programs("spark"),
    )
}

fn dimensions(columns: u32, rows: u32, viewport: Option<(u32, u32)>) -> SceneDimensions {
    let dimensions = SceneDimensions::new(columns, rows).unwrap();
    match viewport {
        Some((width, height)) => dimensions
            .with_viewport(SceneViewport::new(width, height).unwrap())
            .unwrap(),
        None => dimensions,
    }
}

fn activate(
    scene: &ascii_package::Scene,
    node: &str,
    dimensions: SceneDimensions,
) -> ActivatedProgramNode {
    activate_program_from_scene(scene, node, &ProgramActivationOptions::new(dimensions))
        .unwrap_or_else(|error| panic!("{error}"))
}

fn parameters() -> SceneParameters {
    SceneParameters::new(42, 1.0, 20_000, 60, true).unwrap()
}

fn budget() -> SceneResourceBudget {
    SceneResourceBudget::new(16 << 20)
}

fn field_runtime<'a>(
    generator: ProgramFieldGenerator<'a>,
    dimensions: SceneDimensions,
) -> Result<SceneRuntime<ProgramFieldGenerator<'a>>, Error> {
    SceneRuntime::try_new_with_limits(
        parameters(),
        dimensions,
        generator,
        &budget(),
        SimulationLimits::new(8).unwrap(),
    )
}

fn particle_runtime<'a>(
    generator: ParticleSystemGenerator<'a>,
    dimensions: SceneDimensions,
) -> Result<SceneRuntime<ParticleSystemGenerator<'a>>, Error> {
    SceneRuntime::try_new_with_limits(
        parameters(),
        dimensions,
        generator,
        &budget(),
        SimulationLimits::new(8).unwrap(),
    )
}

fn metadata(table: &GlyphTable) -> FrameMetadata {
    FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 0, 1, 0, 16_667)
}

const OUTPUT_BUDGET: Budget = Budget::new(1 << 24, 0, 1 << 24);

/// FNV-1a over every cell's glyph index and colours.
fn hash_frame(frame: &ascii_core::AsciiFrame) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for cell in frame.cells() {
        let mut bytes = cell.glyph().to_le_bytes().to_vec();
        bytes.extend(cell.fg_srgba8());
        bytes.extend(cell.bg_srgba8());
        for byte in bytes {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn advance_field(runtime: &mut SceneRuntime<ProgramFieldGenerator<'_>>, frames: u32) {
    for _ in 0..frames {
        runtime.advance(FRAME, &ApprovedSnapshots::empty()).unwrap();
    }
}

fn advance_particles(runtime: &mut SceneRuntime<ParticleSystemGenerator<'_>>, frames: u32) {
    for _ in 0..frames {
        runtime.advance(FRAME, &ApprovedSnapshots::empty()).unwrap();
    }
}

/// Frame hashes after 0, 30 and 90 frames of one fresh run.
fn run_golden(kind: &str, columns: u32, rows: u32, table: &GlyphTable) -> [u64; 3] {
    let dims = dimensions(columns, rows, None);
    let token = CancellationToken::new();
    let mut hashes = [0; 3];
    match kind {
        "field" => {
            let scene = field_scene();
            let node = activate(&scene, "plasma", dims);
            let mut runtime = field_runtime(node.field_generator(table).unwrap(), dims).unwrap();
            for (slot, frames) in [(0, 0), (1, 30), (2, 60)] {
                advance_field(&mut runtime, frames);
                hashes[slot] = hash_frame(
                    &runtime
                        .render_ascii_frame(metadata(table), &OUTPUT_BUDGET, &token)
                        .unwrap(),
                );
            }
        }
        _ => {
            let scene = spark_scene(2_000, 40);
            let node = activate(&scene, "sparks", dims);
            let mut runtime =
                particle_runtime(node.particle_generator(table).unwrap(), dims).unwrap();
            for (slot, frames) in [(0, 0), (1, 30), (2, 60)] {
                advance_particles(&mut runtime, frames);
                hashes[slot] = hash_frame(
                    &runtime
                        .render_ascii_frame(metadata(table), &OUTPUT_BUDGET, &token)
                        .unwrap(),
                );
            }
        }
    }
    hashes
}

fn read_goldens() -> BTreeMap<String, String> {
    std::fs::read_to_string(GOLDENS)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .filter_map(|line| {
            line.split_once(' ')
                .map(|(key, value)| (key.to_owned(), value.trim().to_owned()))
        })
        .collect()
}

#[test]
fn golden_frames_match_exactly_across_runs_and_builds() {
    let table = table();
    let mut actual = BTreeMap::new();
    for kind in ["field", "particles"] {
        for (columns, rows) in [(80, 25), (240, 68)] {
            let first = run_golden(kind, columns, rows, &table);
            let second = run_golden(kind, columns, rows, &table);
            assert_eq!(first, second, "{kind} {columns}x{rows} is not repeatable");
            assert_ne!(
                first[0], first[2],
                "{kind} {columns}x{rows} does not animate"
            );
            actual.insert(
                format!("{kind}-{columns}x{rows}"),
                first
                    .iter()
                    .map(|hash| format!("{hash:016x}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
    }
    if std::env::var_os("UPDATE_GOLDENS").is_some() {
        let mut text = String::from(
            "# SDK-002 program scene goldens: FNV-1a of glyph+fg+bg after 0, 30 and 90 frames.\n\
             # Regenerate with UPDATE_GOLDENS=1 only for an intended IR or table change.\n",
        );
        for (key, value) in &actual {
            text.push_str(&format!("{key} {value}\n"));
        }
        std::fs::create_dir_all(std::path::Path::new(GOLDENS).parent().unwrap()).unwrap();
        std::fs::write(GOLDENS, text).unwrap();
        return;
    }
    assert_eq!(
        read_goldens(),
        actual,
        "goldens differ (UPDATE_GOLDENS=1 to regenerate)"
    );
}

/// A field that paints the world disc `|pos| < 0.5` (contain: `[-1, 1]` spans the shorter
/// side), so its physical width and height must match on every display.
fn disc_scene() -> ascii_package::Scene {
    document(
        vec![json!({ "id": "disc", "kind": "program-field", "params": { "program": "disc" } })],
        vec![json!({
            "id": "disc", "role": "field", "ir_version": 1,
            "regs": ["vec2", "fx", "fx", "bool", "fx", "fx"],
            "consts": [32_768, 65_536, 0],
            "ops": [
                ["ld.cell", 0, "pos"], ["length.v2", 1, 0], ["ld.const", 2, 0],
                ["lt.fx", 3, 1, 2], ["ld.const", 4, 1], ["ld.const", 5, 2],
                ["select", 4, 3, 4, 5], ["st.out", "intensity", 4]
            ]
        })],
    )
}

#[test]
fn fields_are_aspect_correct_on_every_display_through_the_layout() {
    let table = table();
    let scene = disc_scene();
    for (columns, rows, viewport) in [
        (240, 68, (1920, 1080)),
        (68, 120, (1080, 1920)),
        (344, 72, (3440, 1440)),
        (80, 25, (1280, 1024)),
    ] {
        let dims = dimensions(columns, rows, Some(viewport));
        let node = activate(&scene, "disc", dims);
        let runtime = field_runtime(node.field_generator(&table).unwrap(), dims).unwrap();
        let frame = runtime.frame();
        let painted: Vec<(u32, u32)> = frame
            .iter()
            .enumerate()
            .filter(|(_, glyph)| **glyph != frame[0])
            .map(|(index, _)| (index as u32 % columns, index as u32 / columns))
            .collect();
        assert!(!painted.is_empty(), "{viewport:?}: nothing painted");
        let (cell_w, cell_h) = (
            f64::from(viewport.0) / f64::from(columns),
            f64::from(viewport.1) / f64::from(rows),
        );
        let span = |values: Vec<u32>| {
            f64::from(values.iter().max().unwrap() - values.iter().min().unwrap() + 1)
        };
        let width = span(painted.iter().map(|cell| cell.0).collect()) * cell_w;
        let height = span(painted.iter().map(|cell| cell.1).collect()) * cell_h;
        let shorter = f64::from(viewport.0.min(viewport.1));
        // Diameter is half the shorter side, to within one cell on each axis.
        assert!(
            (width - shorter / 2.0).abs() <= 2.0 * cell_w,
            "{viewport:?}: width {width} vs {}",
            shorter / 2.0
        );
        assert!(
            (height - shorter / 2.0).abs() <= 2.0 * cell_h,
            "{viewport:?}: height {height} vs {}",
            shorter / 2.0
        );
        // The disc is centred.
        let mean = |values: Vec<u32>| {
            values.iter().map(|v| f64::from(*v) + 0.5).sum::<f64>() / values.len() as f64
        };
        let centre_x = mean(painted.iter().map(|cell| cell.0).collect()) * cell_w;
        let centre_y = mean(painted.iter().map(|cell| cell.1).collect()) * cell_h;
        assert!((centre_x - f64::from(viewport.0) / 2.0).abs() <= cell_w);
        assert!((centre_y - f64::from(viewport.1) / 2.0).abs() <= cell_h);
    }
}

#[test]
fn particles_map_world_positions_through_the_layout() {
    // Two particles at world (0.5, 0) and (0, 0.5): equal physical distance from the centre.
    let table = table();
    let scene = document(
        vec![json!({ "id": "dots", "kind": "particle-system", "params": {
            "capacity": 2, "state": ["x"], "spawn": "s", "update": "u", "draw": "d",
            "emit_per_step_max": 1 }})],
        vec![
            json!({ "id": "s", "role": "particle-spawn", "ir_version": 1, "regs": ["i32", "fx"],
                    "consts": [], "ops": [["ld.slot", 0], ["i2fx", 1, 0], ["st.state", "x", 1]] }),
            json!({ "id": "u", "role": "particle-update", "ir_version": 1, "regs": ["fx"],
                    "consts": [], "ops": [["ld.state", 0, "x"], ["st.state", "x", 0]] }),
            json!({ "id": "d", "role": "particle-draw", "ir_version": 1,
                    "regs": ["fx", "fx", "fx", "fx", "vec2", "bool"],
                    "consts": [32_768, 0],
                    "ops": [
                        ["ld.state", 0, "x"], ["ld.const", 1, 0], ["ld.const", 2, 1],
                        ["lt.fx", 5, 0, 1],
                        ["select", 3, 5, 1, 2], ["select", 0, 5, 2, 1],
                        ["vec2", 4, 3, 0], ["st.pos", 4]
                    ] }),
        ],
    );
    for (columns, rows, viewport) in [(240, 68, (1920, 1080)), (68, 120, (1080, 1920))] {
        let dims = dimensions(columns, rows, Some(viewport));
        let node = activate(&scene, "dots", dims);
        let runtime = particle_runtime(node.particle_generator(&table).unwrap(), dims).unwrap();
        let frame = runtime.frame();
        let cells: Vec<(f64, f64)> = frame
            .iter()
            .enumerate()
            .filter(|(_, glyph)| **glyph != ' ')
            .map(|(index, _)| {
                (
                    (f64::from(index as u32 % columns) + 0.5) * f64::from(viewport.0)
                        / f64::from(columns),
                    (f64::from(index as u32 / columns) + 0.5) * f64::from(viewport.1)
                        / f64::from(rows),
                )
            })
            .collect();
        assert_eq!(cells.len(), 2, "{viewport:?}");
        let centre = (f64::from(viewport.0) / 2.0, f64::from(viewport.1) / 2.0);
        let distances: Vec<f64> = cells
            .iter()
            .map(|(x, y)| ((x - centre.0).powi(2) + (y - centre.1).powi(2)).sqrt())
            .collect();
        let expected = f64::from(viewport.0.min(viewport.1)) / 4.0;
        for distance in distances {
            assert!(
                (distance - expected).abs() <= 1.5 * f64::from(viewport.0) / f64::from(columns),
                "{viewport:?}: {distance} vs {expected}"
            );
        }
    }
}

#[test]
fn a_4k_grid_at_the_frame_cap_stays_within_the_work_budget() {
    // 3840x2160 at 341x192 = 65,472 cells (the grid cap is 65,536), with the reference field
    // and a full 20,000-particle pool.
    let table = table();
    let dims = dimensions(341, 192, Some((3840, 2160)));
    let mut programs = vec![plasma_program("plasma")];
    programs.extend(spark_programs("spark"));
    let scene = document(
        vec![
            json!({ "id": "plasma", "kind": "program-field", "params": { "program": "plasma" } }),
            spark_node("sparks", "spark", 20_000, 64),
        ],
        programs,
    );
    let field = activate(&scene, "plasma", dims);
    let sparks = activate(&scene, "sparks", dims);
    assert_eq!(field.scene_cost, sparks.scene_cost);
    let cost = field.scene_cost;
    assert!(
        cost.frame_work <= MAX_FRAME_WORK_UNITS,
        "frame work {} > {MAX_FRAME_WORK_UNITS}",
        cost.frame_work
    );
    assert!(cost.memory_bytes <= ascii_program::limits::MAX_PROGRAM_MEMORY_BYTES);
    let ProgramLayer::Field(plasma) = &field.layer else {
        panic!("field layer expected");
    };
    let field_work = u64::from(plasma.static_cost()) * dims.cell_count() as u64;

    let mut field_rt = field_runtime(field.field_generator(&table).unwrap(), dims).unwrap();
    let mut spark_rt = particle_runtime(sparks.particle_generator(&table).unwrap(), dims).unwrap();
    let started = std::time::Instant::now();
    for _ in 0..10 {
        field_rt
            .advance(FRAME, &ApprovedSnapshots::empty())
            .unwrap();
        spark_rt
            .advance(FRAME, &ApprovedSnapshots::empty())
            .unwrap();
        // Measured work never exceeds the verified estimate.
        assert!(field_rt.generator().last_frame_work() <= field_work);
        let (step, draw) = spark_rt.generator().last_work();
        assert!(field_rt.generator().last_frame_work() + step + draw <= cost.frame_work);
    }
    assert_eq!(field_rt.generator().fault(), None);
    assert_eq!(spark_rt.generator().fault(), None);
    eprintln!(
        "4K program frame: {} work units budgeted, {:?} per frame measured",
        cost.frame_work,
        started.elapsed() / 10
    );
    // The runtimes reserved within their raised ceilings.
    assert!(field_rt.resource_estimate().work_units() <= (1 << 25) + 1_000_000);
}

/// A field whose straight-line cost is about 600 work units per cell.
fn heavy_scene(fields: usize, heavy: bool) -> ascii_package::Scene {
    let body: Vec<Value> = if heavy {
        vec![
            json!(["loop", 18, 2]),
            json!(["call", 1, "noise.simplex2", 0]),
            json!(["end"]),
        ]
    } else {
        Vec::new()
    };
    let mut ops = vec![json!(["ld.cell", 0, "pos"])];
    ops.extend(body);
    ops.push(json!(["st.out", "intensity", 1]));
    let nodes = (0..fields)
        .map(|i| json!({ "id": format!("f{i}"), "kind": "program-field", "params": { "program": format!("p{i}") } }))
        .collect();
    let programs = (0..fields)
        .map(|i| {
            json!({ "id": format!("p{i}"), "role": "field", "ir_version": 1,
                         "regs": ["vec2", "fx", "i32"], "consts": [], "ops": ops.clone() })
        })
        .collect();
    document(nodes, programs)
}

#[test]
fn over_budget_scenes_are_rejected_at_preflight_with_typed_errors() {
    let four_k = dimensions(341, 192, Some((3840, 2160)));
    // Work: about 600 units x 65,472 cells exceeds 2^25.
    let heavy = heavy_scene(1, true);
    match activate_program_from_scene(&heavy, "f0", &ProgramActivationOptions::new(four_k)) {
        Err(ActivationError::Preflight(error)) => {
            assert_eq!(error.kind, PreflightErrorKind::FrameWork);
            assert_eq!(error.limit, MAX_FRAME_WORK_UNITS);
            assert!(error.required > error.limit);
        }
        other => panic!("expected a frame-work rejection, got {other:?}"),
    }
    // The same scene fits a smaller grid.
    let small = dimensions(80, 25, None);
    let node = activate(&heavy, "f0", small);
    // Defence in depth: the runtime refuses that verified layer on the 4K grid before
    // allocating anything.
    let table = table();
    assert_eq!(
        field_runtime(node.field_generator(&table).unwrap(), four_k).err(),
        Some(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    // Memory: three double-buffered 65,472-cell fields exceed 4 MiB.
    let wide = heavy_scene(3, false);
    match activate_program_from_scene(&wide, "f0", &ProgramActivationOptions::new(four_k)) {
        Err(ActivationError::Preflight(error)) => {
            assert_eq!(error.kind, PreflightErrorKind::Memory);
        }
        other => panic!("expected a memory rejection, got {other:?}"),
    }
}

#[test]
fn cancellation_keeps_the_previous_frame_and_publishes_nothing_partial() {
    let table = table();
    let dims = dimensions(80, 25, None);
    let token = CancellationToken::new();

    let scene = field_scene();
    let node = activate(&scene, "plasma", dims);
    let mut runtime = field_runtime(
        node.field_generator(&table)
            .unwrap()
            .with_cancellation(&token),
        dims,
    )
    .unwrap();
    advance_field(&mut runtime, 10);
    let before = runtime.frame().to_vec();
    let frame_before = hash_frame(
        &runtime
            .render_ascii_frame(metadata(&table), &OUTPUT_BUDGET, &CancellationToken::new())
            .unwrap(),
    );
    token.cancel();
    advance_field(&mut runtime, 20);
    assert_eq!(runtime.generator().fault(), Some(ProgramFault::Cancelled));
    assert!(
        runtime.frame() == &before[..],
        "the last complete frame was replaced"
    );
    assert_eq!(
        hash_frame(
            &runtime
                .render_ascii_frame(metadata(&table), &OUTPUT_BUDGET, &CancellationToken::new())
                .unwrap()
        ),
        frame_before
    );

    let token = CancellationToken::new();
    let sparks = spark_scene(2_000, 40);
    let node = activate(&sparks, "sparks", dims);
    let mut runtime = particle_runtime(
        node.particle_generator(&table)
            .unwrap()
            .with_cancellation(&token),
        dims,
    )
    .unwrap();
    advance_particles(&mut runtime, 10);
    let before = runtime.frame().to_vec();
    token.cancel();
    advance_particles(&mut runtime, 20);
    assert_eq!(runtime.generator().fault(), Some(ProgramFault::Cancelled));
    assert!(
        runtime.frame() == &before[..],
        "the last complete frame was replaced"
    );

    // Cancelled before activation completes: no runtime is built.
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let node = activate(&scene, "plasma", dims);
    assert_eq!(
        field_runtime(
            node.field_generator(&table)
                .unwrap()
                .with_cancellation(&cancelled),
            dims
        )
        .err(),
        Some(Error::Cancelled)
    );
}

#[test]
fn fuel_exhaustion_keeps_the_previous_frame() {
    // A field that takes an expensive branch once scene time passes one second. With fuel
    // lowered to the cheap path, the first expensive frame is dropped and the layer stops.
    let table = table();
    let dims = dimensions(80, 25, None);
    let scene = document(
        vec![json!({ "id": "late", "kind": "program-field", "params": { "program": "late" } })],
        vec![json!({
            "id": "late", "role": "field", "ir_version": 1,
            "regs": ["fx", "fx", "bool", "i32", "fx"],
            "consts": [65_536],
            "ops": [
                ["ld.time", 0, "seconds"], ["ld.const", 1, 0], ["gt.fx", 2, 0, 1],
                ["if", 2], ["loop", 8, 3], ["call", 4, "sin", 0], ["end"], ["end"],
                ["call", 0, "sin", 0], ["st.out", "intensity", 0]
            ]
        })],
    );
    let node = activate(&scene, "late", dims);
    let ProgramLayer::Field(program) = &node.layer else {
        panic!("field layer expected");
    };
    // Cheap path: ld.time, ld.const, gt.fx, if, sin, st.out.
    let limited = program.clone().with_fuel_limit(1 + 1 + 1 + 1 + 4 + 1);
    let generator =
        ProgramFieldGenerator::new("late", &table, limited, Box::new(node.uniforms().clone()))
            .unwrap();
    let mut runtime = field_runtime(generator, dims).unwrap();
    let mut before = runtime.frame().to_vec();
    let mut frames = 0;
    while runtime.generator().fault().is_none() {
        before = runtime.frame().to_vec();
        advance_field(&mut runtime, 1);
        frames += 1;
        assert!(frames < 120, "the expensive branch never ran");
    }
    // The fault happens once scene time passes one second (frame 61 at 60 Hz).
    assert!(frames > 55, "{frames}");
    assert_eq!(runtime.generator().fault(), Some(ProgramFault::Exhausted));
    assert!(
        runtime.frame() == &before[..],
        "the dropped frame was published"
    );
    advance_field(&mut runtime, 10);
    assert!(
        runtime.frame() == &before[..],
        "a faulted layer kept running"
    );

    // The same for a particle update that grows expensive after one second.
    let scene = document(
        vec![json!({ "id": "p", "kind": "particle-system", "params": {
            "capacity": 50, "state": ["x"], "spawn": "s", "update": "u", "draw": "d",
            "emit_per_step_max": 5 }})],
        vec![
            json!({ "id": "s", "role": "particle-spawn", "ir_version": 1, "regs": ["fx", "fx", "fx"],
                    "consts": [-65_536, 65_536],
                    "ops": [["ld.const", 0, 0], ["ld.const", 1, 1],
                            ["call", 2, "rand.range", 0, 1], ["st.state", "x", 2]] }),
            json!({ "id": "u", "role": "particle-update", "ir_version": 1,
                    "regs": ["fx", "fx", "bool", "i32", "fx"], "consts": [65_536],
                    "ops": [["ld.time", 0, "seconds"], ["ld.const", 1, 0], ["gt.fx", 2, 0, 1],
                            ["if", 2], ["loop", 8, 3], ["call", 4, "sin", 0], ["end"], ["end"]] }),
            json!({ "id": "d", "role": "particle-draw", "ir_version": 1,
                    "regs": ["fx", "fx", "vec2"], "consts": [0],
                    "ops": [["ld.state", 0, "x"], ["ld.const", 1, 0], ["vec2", 2, 0, 1],
                            ["st.pos", 2]] }),
        ],
    );
    let node = activate(&scene, "p", dims);
    let ProgramLayer::Particles(mut programs) = node.layer.clone() else {
        panic!("particle layer expected");
    };
    programs.update = programs.update.with_fuel_limit(4);
    let generator =
        ParticleSystemGenerator::new("p", &table, programs, Box::new(node.uniforms().clone()))
            .unwrap();
    let mut runtime = particle_runtime(generator, dims).unwrap();
    let mut before = runtime.frame().to_vec();
    let mut frames = 0;
    while runtime.generator().fault().is_none() {
        before = runtime.frame().to_vec();
        advance_particles(&mut runtime, 1);
        frames += 1;
        assert!(frames < 120, "the expensive branch never ran");
    }
    assert!(frames > 55, "{frames}");
    assert_eq!(runtime.generator().fault(), Some(ProgramFault::Exhausted));
    assert!(
        runtime.frame() == &before[..],
        "the dropped frame was published"
    );
}

#[test]
fn a_full_pool_that_all_dies_respawns_within_the_emit_bound_without_allocating() {
    let table = table();
    let dims = dimensions(240, 68, None);
    let scene = document(
        vec![json!({ "id": "doom", "kind": "particle-system", "params": {
            "capacity": 20_000, "state": ["x"], "spawn": "s", "update": "u", "draw": "d",
            "emit_per_step_max": 64 }})],
        vec![
            json!({ "id": "s", "role": "particle-spawn", "ir_version": 1, "regs": ["fx", "fx", "fx"],
                    "consts": [-65_536, 65_536],
                    "ops": [["ld.const", 0, 0], ["ld.const", 1, 1],
                            ["call", 2, "rand.range", 0, 1], ["st.state", "x", 2]] }),
            json!({ "id": "u", "role": "particle-update", "ir_version": 1, "regs": ["fx"],
                    "consts": [], "ops": [["recycle"]] }),
            json!({ "id": "d", "role": "particle-draw", "ir_version": 1,
                    "regs": ["fx", "fx", "vec2"], "consts": [0],
                    "ops": [["ld.state", 0, "x"], ["ld.const", 1, 0], ["vec2", 2, 0, 1],
                            ["st.pos", 2]] }),
        ],
    );
    let run = || {
        let node = activate(&scene, "doom", dims);
        let mut runtime = particle_runtime(node.particle_generator(&table).unwrap(), dims).unwrap();
        assert_eq!(runtime.generator().live_count(), 20_000);
        let capacity = runtime.frame_storage_capacity();
        let mut trace = Vec::new();
        for _ in 0..5 {
            runtime.advance(FRAME, &ApprovedSnapshots::empty()).unwrap();
            let generator = runtime.generator();
            // Every live particle recycled; at most 64 respawned, in slot order.
            assert_eq!(generator.live_count(), 64);
            let (step, _) = generator.last_work();
            // update (1) x 20,000 at the first step, then 64; spawn (5) x 64.
            assert!(step <= 20_000 + 5 * 64, "{step}");
            trace.push((step, runtime.frame().to_vec()));
        }
        assert_eq!(runtime.frame_storage_capacity(), capacity);
        assert_eq!(runtime.generator().fault(), None);
        trace
    };
    let first = run();
    assert_eq!(first[0].0, 20_000 + 5 * 64);
    assert_eq!(first[1].0, 64 + 5 * 64);
    assert!(first == run(), "the dying pool is not deterministic");
}

fn pointer_scene() -> ascii_package::Scene {
    document(
        vec![json!({ "id": "follow", "kind": "program-field", "params": { "program": "follow" } })],
        vec![json!({
            "id": "follow", "role": "field", "ir_version": 1,
            "regs": ["vec2", "vec2", "fx", "bool", "fx", "fx", "fx"],
            "consts": [16_384, 65_536, 0],
            "ops": [
                ["ld.cell", 0, "pos"], ["ld.pointer", 1, "pos"], ["sub.v2", 0, 0, 1],
                ["length.v2", 2, 0], ["ld.const", 4, 0], ["lt.fx", 3, 2, 4],
                ["ld.const", 5, 1], ["ld.const", 6, 2], ["select", 5, 3, 5, 6],
                ["st.out", "intensity", 5]
            ]
        })],
    )
}

#[test]
fn pointer_reads_need_the_capability_and_consent() {
    let table = table();
    let dims = dimensions(80, 25, None);
    let scene = pointer_scene();
    match activate_program_from_scene(&scene, "follow", &ProgramActivationOptions::new(dims)) {
        Err(ActivationError::Program(error)) => {
            assert_eq!(error.error.code, VerifyCode::PointerCapability);
            assert_eq!(error.pointer(), "/programs/0/ops/1");
        }
        other => panic!("expected a capability rejection, got {other:?}"),
    }
    let options = ProgramActivationOptions::new(dims).with_pointer(true);
    let node = activate_program_from_scene(&scene, "follow", &options).unwrap();
    let mut runtime = field_runtime(node.field_generator(&table).unwrap(), dims).unwrap();
    // Without consent the pointer reads as the origin: the disc stays centred.
    advance_field(&mut runtime, 2);
    let centred = runtime.frame().to_vec();
    let consent = SnapshotCapabilities::new(true, false, false, false);
    let point = NormalizedPoint::new(60_000, 10_000);
    let snapshots = ApprovedSnapshots::filter(
        consent,
        SnapshotCandidates::new(Some(point), None, None, None),
    );
    runtime.advance(FRAME, &snapshots).unwrap();
    assert!(runtime.frame() != &centred[..], "the pointer had no effect");
    assert!(runtime.generator().uniforms().pointer.active);
    // Consent withdrawn: back to the origin.
    let denied = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(false, false, false, false),
        SnapshotCandidates::new(Some(point), None, None, None),
    );
    runtime.advance(FRAME, &denied).unwrap();
    assert!(
        runtime.frame() == &centred[..],
        "the pointer was read without consent"
    );
    assert!(!runtime.generator().uniforms().pointer.active);
}

#[test]
fn particle_layers_are_seed_isolated_and_parameters_are_validated() {
    let table = table();
    let dims = dimensions(80, 25, None);
    let alone = spark_scene(500, 10);
    let mut programs = spark_programs("other");
    programs.extend(spark_programs("spark"));
    let crowded = document(
        vec![
            spark_node("other", "other", 300, 10),
            spark_node("sparks", "spark", 500, 10),
        ],
        programs,
    );
    let frames = |scene: &ascii_package::Scene| {
        let node = activate(scene, "sparks", dims);
        let mut runtime = particle_runtime(node.particle_generator(&table).unwrap(), dims).unwrap();
        advance_particles(&mut runtime, 40);
        runtime.frame().to_vec()
    };
    assert!(
        frames(&alone) == frames(&crowded),
        "another layer perturbed this one"
    );

    // The active parameter sets the live count; values are validated, never clamped.
    let scene = document(
        vec![json!({ "id": "n", "kind": "particle-system", "params": {
            "capacity": 1_000, "state": ["x", "y", "vx", "vy", "life"],
            "spawn": "spark-spawn", "update": "spark-update", "draw": "spark-draw",
            "emit_per_step_max": 10, "active_param": "count" }})],
        spark_programs("spark"),
    );
    let mut node = activate(&scene, "n", dims);
    assert_eq!(
        node.set_param("count", ascii_program::ParamValue::Int(20_001)),
        Err(ascii_program::UniformError::OutOfRange)
    );
    node.set_param("count", ascii_program::ParamValue::Int(250))
        .unwrap();
    let runtime = particle_runtime(node.particle_generator(&table).unwrap(), dims).unwrap();
    assert_eq!(runtime.generator().active_count(), 250);
    assert_eq!(runtime.generator().live_count(), 250);
    let _ = ONE;
}

#[test]
fn graph_cache_identity_covers_the_compiled_program_sections() {
    let budget = Budget::new(64 * 1024 * 1024, 0, u64::MAX);
    let key = |scene: ascii_package::Scene| {
        let program = ascii_scene::compile_scene(scene, &budget).unwrap();
        program.structure_key()
    };
    let base = key(field_scene());
    assert_eq!(base, key(field_scene()), "identity must be deterministic");

    // Same node params (they only name the program), different ops: a different identity.
    let mut edited = plasma_program("plasma");
    edited["consts"][0] = json!(262_144);
    let edited_scene = document(
        vec![json!({ "id": "plasma", "kind": "program-field", "params": { "program": "plasma" } })],
        vec![edited],
    );
    assert_ne!(
        base,
        key(edited_scene),
        "an edited program reused the cached identity"
    );

    // A different parameter default changes what `ld.param` reads, so it changes identity too.
    let mut scene = field_scene();
    let mut sections = scene.program.as_deref().unwrap().clone();
    match &mut sections.params.as_mut().unwrap()[0].kind {
        ascii_program::ParamKind::Number { default, .. } => *default = 131_072,
        other => panic!("unexpected speed parameter {other:?}"),
    }
    scene.program = Some(std::sync::Arc::new(sections));
    assert_ne!(
        base,
        key(scene),
        "a parameter default change reused the cached identity"
    );
}
