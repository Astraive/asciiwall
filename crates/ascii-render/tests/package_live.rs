//! INT-007: package scenes on the responsive live path. A scene document's output node is
//! activated through the shared validator and played as `LiveSource::Package` by the same
//! `LiveOutput` the desktop gives every monitor, with the document's own parameters and seed.

use std::time::Duration;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{AsciiFrame, Budget, CancellationToken, FrameMetadata, GlyphTableId};
use ascii_runtime::live_output::{LiveOutput, LiveOutputConfig, scene_dimensions};
use ascii_runtime::quality::QualityProfile;
use ascii_runtime::responsive::{FontCell, OutputMetrics, plan_grid, tier_frame_bytes};
use ascii_scene::{
    ActivatedNode, ApprovedSnapshots, EventHorizonV2Config, EventHorizonV2Generator,
    LIVE_REPERTOIRE, LiveScene, LiveSceneKind, LiveSource, SceneParameters, SceneResourceBudget,
    SceneRuntime, activate_procedural_node,
};

#[allow(dead_code)]
#[path = "../examples/support/cell_font.rs"]
mod cell_font;

const FONT: FontCell = FontCell::new(8, 16);
const STEP: Duration = Duration::from_micros(16_667);

/// `presets/low-power.json` of `org.asciiwall.library.event-horizon` 2.0.0
/// (Astraive/asciiwall-library), byte for byte apart from whitespace.
const LIBRARY_LOW_POWER: &str = r#"{"scene_version":"1.2","seed":4128,"nodes":[{"id":"hole","kind":"event-horizon-v2","params":{"speed":2,"inclination":6,"roll":-4,"spin":"counterclockwise","horizon":0.2,"disk_inner":6,"disk_outer":20,"temperature":5200,"beaming":0.8,"exposure":1,"stars":0.25,"twinkle":0,"quality":"low"}}],"edges":[],"output":"hole","controls":[]}"#;

const EVENT_HORIZON_V1: &str = r##"{"scene_version":"1.1","seed":7,"nodes":[{"id":"hole","kind":"event-horizon","params":{"speed":4,"inclination":4,"roll":-6,"horizon":0.17,"disk_extent":6,"brightness":1,"stars":0.35,"twinkle":0.5,"core_color":"#fff4e2ff","rim_color":"#e0782cff"}}],"edges":[],"output":"hole","controls":[]}"##;

fn budget() -> Budget {
    Budget::new(
        tier_frame_bytes(QualityProfile::Performance),
        32 * 1024 * 1024,
        1_000_000_000,
    )
}

fn table() -> GlyphTable {
    build_glyph_table(
        &cell_font::cell_font_v2(),
        &GlyphRepertoire::new(LIVE_REPERTOIRE).unwrap(),
        &GlyphConfig::new(13.0, 8, 16, 12).unwrap(),
        &budget(),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn metadata(table: &GlyphTable) -> FrameMetadata {
    FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 16_666)
}

fn node(document: &str) -> ActivatedNode {
    activate_procedural_node(document.as_bytes(), "hole")
        .or_else(|_| activate_procedural_node(document.as_bytes(), "n"))
        .unwrap()
}

fn single(kind: &str, params: &str) -> String {
    format!(
        r#"{{"scene_version":"1.0","seed":77,"nodes":[{{"id":"n","kind":"{kind}","params":{params}}}],"edges":[],"output":"n","controls":[]}}"#
    )
}

fn render(output: &LiveOutput<'_>, table: &GlyphTable) -> AsciiFrame {
    output
        .render(metadata(table), &budget(), &CancellationToken::new())
        .unwrap()
}

#[test]
fn the_library_low_power_package_plays_exactly_its_generator_on_a_live_grid() {
    let table = table();
    let hole = node(LIBRARY_LOW_POWER);
    let source = LiveSource::Package(&hole);
    assert_eq!(source.kind(), LiveSceneKind::EventHorizon);
    let metrics = OutputMetrics::new(1920, 1080, 100);
    let plan = plan_grid(metrics, FONT, QualityProfile::Performance).unwrap();
    let dimensions = scene_dimensions(&plan, metrics).unwrap();
    let scene_budget = SceneResourceBudget::new(64 << 20);
    let mut live = LiveScene::from_source(
        source,
        &table,
        dimensions,
        SceneParameters::DEFAULT,
        &scene_budget,
    )
    .unwrap();
    // The reference: the generator configured by hand from the preset, the document seed and
    // the document's node identifier.
    let mut reference = SceneRuntime::try_new(
        SceneParameters::DEFAULT.with_seed(4128),
        dimensions,
        EventHorizonV2Generator::new(&table, EventHorizonV2Config::low_power())
            .with_node_id("hole"),
        &scene_budget,
    )
    .unwrap();
    for _ in 0..120 {
        live.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
        reference
            .advance(STEP, &ApprovedSnapshots::empty())
            .unwrap();
    }
    let cancellation = CancellationToken::new();
    let ours = live
        .render_ascii_frame(metadata(&table), &budget(), &cancellation)
        .unwrap();
    let theirs = reference
        .render_ascii_frame(metadata(&table), &budget(), &cancellation)
        .unwrap();
    assert_eq!(ours.cells(), theirs.cells());
    assert_eq!(
        (ours.size().columns(), ours.size().rows()),
        (plan.columns, plan.rows)
    );
    // The document seed is honoured: the built-in seed draws a different star field.
    let mut reseeded = SceneRuntime::try_new(
        SceneParameters::DEFAULT,
        dimensions,
        EventHorizonV2Generator::new(&table, EventHorizonV2Config::low_power())
            .with_node_id("hole"),
        &scene_budget,
    )
    .unwrap();
    for _ in 0..120 {
        reseeded.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
    }
    let reseeded = reseeded
        .render_ascii_frame(metadata(&table), &budget(), &cancellation)
        .unwrap();
    assert_ne!(ours.cells(), reseeded.cells());
}

#[test]
fn a_package_output_keeps_its_source_through_relayout_and_scene_switches() {
    let table = table();
    let hole = node(LIBRARY_LOW_POWER);
    let scene_budget = SceneResourceBudget::new(64 << 20);
    let config = LiveOutputConfig::new(FONT, QualityProfile::Performance);
    let landscape = OutputMetrics::new(1920, 1080, 100);
    let mut output = LiveOutput::new(
        &table,
        LiveSource::Package(&hole),
        landscape,
        config,
        &scene_budget,
    )
    .unwrap();
    let builtin = LiveOutput::new(
        &table,
        LiveSceneKind::EventHorizon,
        landscape,
        config,
        &scene_budget,
    )
    .unwrap();
    assert_eq!(output.plan(), builtin.plan());
    assert_ne!(
        render(&output, &table).cells(),
        render(&builtin, &table).cells(),
        "the package's preset, not the built-in default, is on screen"
    );
    // A rotation re-plans the grid and rebuilds the same package scene for it.
    let portrait = OutputMetrics::new(1080, 1920, 100);
    output.apply(portrait, &scene_budget).unwrap();
    assert_eq!(output.source(), LiveSource::Package(&hole));
    let frame = render(&output, &table);
    assert_eq!(
        (frame.size().columns(), frame.size().rows()),
        (output.plan().columns, output.plan().rows)
    );
    assert!(output.plan().rows > output.plan().columns / 2);
    // Switching to a built-in and back follows the requested source each time.
    output
        .switch_scene(LiveSceneKind::Matrix, &scene_budget)
        .unwrap();
    assert_eq!(output.source(), LiveSource::Builtin(LiveSceneKind::Matrix));
    output.apply(landscape, &scene_budget).unwrap();
    assert_eq!(output.kind(), LiveSceneKind::Matrix);
    output
        .switch_scene(LiveSource::Package(&hole), &scene_budget)
        .unwrap();
    assert_eq!(output.kind(), LiveSceneKind::EventHorizon);
    // A budget too small for the scene leaves the current scene in place.
    let tiny = SceneResourceBudget::new(1024);
    assert!(
        output
            .switch_scene(LiveSceneKind::Starfield, &tiny)
            .is_err()
    );
    assert_eq!(output.source(), LiveSource::Package(&hole));
}

#[test]
fn every_activatable_node_kind_plays_on_its_built_in_family() {
    let table = table();
    let scene_budget = SceneResourceBudget::new(64 << 20);
    let config = LiveOutputConfig::new(FONT, QualityProfile::Balanced);
    let metrics = OutputMetrics::new(1280, 720, 100);
    let documents = [
        (
            single(
                "matrix-rain",
                r##"{"density":0.2,"speed":0.5,"trail_cells":20,"color":"#00ff66ff"}"##,
            ),
            LiveSceneKind::Matrix,
        ),
        (
            single(
                "starfield",
                r##"{"count":2000,"speed":3,"depth":50,"color":"#ffffffff"}"##,
            ),
            LiveSceneKind::Starfield,
        ),
        (
            single(
                "waves",
                r##"{"amplitude":0.5,"frequency":2,"speed":0.5,"color":"#66ccffff"}"##,
            ),
            LiveSceneKind::Waves,
        ),
        (
            single(
                "noise-field",
                r##"{"scale":2,"speed":0.2,"color":"#ccccffff"}"##,
            ),
            LiveSceneKind::Noise,
        ),
        (
            EVENT_HORIZON_V1.to_owned(),
            LiveSceneKind::EventHorizonClassic,
        ),
        (LIBRARY_LOW_POWER.to_owned(), LiveSceneKind::EventHorizon),
    ];
    for (document, kind) in &documents {
        let activated = node(document);
        let source = LiveSource::Package(&activated);
        assert_eq!(source.kind(), *kind);
        let mut output = LiveOutput::new(&table, source, metrics, config, &scene_budget).unwrap();
        assert_eq!(output.kind(), *kind);
        for _ in 0..600 {
            output.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
        }
        let frame = render(&output, &table);
        assert!(
            frame.cells().iter().any(|cell| cell.glyph() != 0),
            "{kind:?} draws something"
        );
    }
}
