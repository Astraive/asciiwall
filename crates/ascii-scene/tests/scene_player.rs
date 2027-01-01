//! SDK-009: whole-scene playback of compiled scene 1.4 documents with `ScenePlayer`.
//!
//! The documents are the checked-in codegen corpus outputs of `ascii-author`
//! (`crates/ascii-author/tests/fixtures/codegen/*/scene.json`), so this exercises exactly what
//! the compiler emits: program fields, particle pools, overlay widgets, builtin generators,
//! groups and composites, and the style bridge from computed custom properties to `ld.var`.

#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, CancellationToken};
use ascii_program::ParamValue;
use ascii_scene::{
    CharFrame, MediaPreferences, NormalizedPoint, PlayerError, PlayerOptions, SceneDimensions,
    ScenePlayer, SceneResourceBudget, SceneViewport,
};

fn table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font::default_repertoire_font(),
        &GlyphRepertoire::new(" .:-=+*#%@").unwrap(),
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn corpus(name: &str) -> ascii_package::Scene {
    let path = format!(
        "{}/../ascii-author/tests/fixtures/codegen/{name}/scene.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(path).unwrap();
    ascii_package::validate_scene(&bytes).unwrap_or_else(|error| panic!("{error:?}"))
}

fn dimensions(width: u32, height: u32) -> SceneDimensions {
    SceneDimensions::new(width / 8, height / 12)
        .unwrap()
        .with_viewport(SceneViewport::new(width, height).unwrap())
        .unwrap()
}

fn budget() -> Budget {
    Budget::new(1 << 32, 1 << 32, 1 << 32)
}

fn frames(scene: &ascii_package::Scene, options: &PlayerOptions, steps: &[u64]) -> Vec<CharFrame> {
    let table = table();
    let mut player =
        ScenePlayer::new(scene, &table, options, &SceneResourceBudget::new(256 << 20)).unwrap();
    let mut out = Vec::new();
    for &target in steps {
        while player.steps() < target {
            player.step(None).unwrap();
        }
        out.push(player.render(&budget(), &CancellationToken::new()).unwrap());
    }
    out
}

fn visible(frame: &CharFrame) -> usize {
    frame.cells().iter().filter(|cell| cell.ch != ' ').count()
}

#[test]
fn program_field_scene_is_deterministic_and_animates() {
    let scene = corpus("pulse");
    let options = PlayerOptions::new(dimensions(320, 240));
    let first = frames(&scene, &options, &[0, 30, 60]);
    let second = frames(&scene, &options, &[0, 30, 60]);
    assert_eq!(first, second, "identical inputs must give identical frames");
    assert_eq!(first[0].grid().columns(), 40);
    assert_eq!(first[0].grid().rows(), 20);
    assert!(visible(&first[0]) > 0, "the field drew nothing");
    assert_ne!(first[0], first[1], "the field does not animate");
}

#[test]
fn settings_preview_fixture_matches_engine_output() {
    use std::fmt::Write as _;
    use std::path::Path;

    let options = PlayerOptions::new(dimensions(320, 240));
    let output = frames(&corpus("pulse"), &options, &[30]);
    let frame = &output[0];
    assert!(visible(frame) > 0, "the preview must not be empty");
    let count = frame.cells().len();
    let mut glyphs = String::with_capacity(count);
    let mut fg = String::with_capacity(count * 6);
    let mut bg = String::with_capacity(count * 6);
    for cell in frame.cells() {
        glyphs.push(cell.ch);
        let [r, g, b, _] = cell.fg;
        write!(fg, "{r:02x}{g:02x}{b:02x}").unwrap();
        let [r, g, b, _] = cell.bg;
        write!(bg, "{r:02x}{g:02x}{b:02x}").unwrap();
    }
    let snapshot = serde_json::json!({
        "display_id": "mock-display",
        "cols": frame.grid().columns(),
        "rows": frame.grid().rows(),
        "glyphs": glyphs,
        "fg": fg,
        "bg": bg,
        "frame_id": 30,
        "visible": true,
    });
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/asciiwall/ui/src/components/fixtures/pulse-grid.json");
    if std::env::var_os("ASCIIWALL_UPDATE_UI_FIXTURES").as_deref() == Some("1".as_ref()) {
        let json = serde_json::to_string_pretty(&snapshot).unwrap();
        std::fs::write(fixture, json + "\n").unwrap();
    } else {
        let actual: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fixture).unwrap()).unwrap();
        assert_eq!(actual, snapshot, "regenerate the settings preview fixture");
    }
}

#[test]
fn computed_custom_properties_reach_program_uniforms() {
    // `pulse` multiplies its intensity by `css.number("--gain")`; the stylesheet sets
    // `--gain: 0.5` under `prefers-reduced-motion: reduce`.
    let scene = corpus("pulse");
    let normal = PlayerOptions::new(dimensions(320, 240));
    let mut reduced = normal.clone();
    reduced.preferences = MediaPreferences {
        reduced_motion: true,
        ..MediaPreferences::default()
    };
    let bright = frames(&scene, &normal, &[0]);
    let dim = frames(&scene, &reduced, &[0]);
    assert_ne!(
        bright, dim,
        "the media query did not change the program's --gain"
    );
    let ink = |frame: &CharFrame| {
        let ramp = " .:-=+*#%@";
        frame
            .cells()
            .iter()
            .map(|cell| ramp.find(cell.ch).unwrap_or(0))
            .sum::<usize>()
    };
    assert!(
        ink(&dim[0]) < ink(&bright[0]),
        "half gain must draw less ink"
    );
}

#[test]
fn parameter_overrides_are_validated_and_applied() {
    let scene = corpus("pulse");
    let mut still = PlayerOptions::new(dimensions(320, 240));
    still.params = vec![("speed".to_owned(), ParamValue::Number(0))];
    let frames = frames(&scene, &still, &[0, 45]);
    assert_eq!(frames[0], frames[1], "speed 0 must freeze the wave");

    let table = table();
    for bad in [
        ("speed", ParamValue::Number(1 << 30)),
        ("speed", ParamValue::Bool(true)),
        ("missing", ParamValue::Number(0)),
    ] {
        let mut options = PlayerOptions::new(dimensions(320, 240));
        options.params = vec![(bad.0.to_owned(), bad.1)];
        let error = ScenePlayer::new(&scene, &table, &options, &SceneResourceBudget::new(1 << 28))
            .err()
            .expect("an invalid override must be refused");
        assert_eq!(error, PlayerError::Param(bad.0.to_owned()));
    }
}

#[test]
fn layered_scene_composes_builtins_fields_and_overlays() {
    // `hud`: a group of a noise-field builtin and a program field, under an overlay.
    let scene = corpus("hud");
    let options = PlayerOptions::new(dimensions(480, 240));
    let frames = frames(&scene, &options, &[0, 20]);
    assert!(visible(&frames[0]) > 0);
    assert_ne!(
        frames[0], frames[1],
        "the noise-field builtin does not animate"
    );
    let again = self::frames(&scene, &options, &[0, 20]);
    assert_eq!(frames, again);
}

#[test]
fn particle_pools_step_and_pointer_needs_the_capability() {
    let scene = corpus("sparks");
    let options = PlayerOptions::new(dimensions(320, 240));
    let frames = frames(&scene, &options, &[1, 40]);
    assert_ne!(frames[0], frames[1], "the particle pool does not move");

    // A pointer sample without the capability changes nothing.
    let table = table();
    let run = |pointer: Option<NormalizedPoint>| {
        let mut player =
            ScenePlayer::new(&scene, &table, &options, &SceneResourceBudget::new(1 << 28)).unwrap();
        for _ in 0..20 {
            player.step(pointer).unwrap();
        }
        player.render(&budget(), &CancellationToken::new()).unwrap()
    };
    assert_eq!(run(None), run(Some(NormalizedPoint::new(60_000, 5_000))));
}

#[test]
fn render_observes_cancellation() {
    let scene = corpus("pulse");
    let table = table();
    let mut player = ScenePlayer::new(
        &scene,
        &table,
        &PlayerOptions::new(dimensions(320, 240)),
        &SceneResourceBudget::new(1 << 28),
    )
    .unwrap();
    let token = CancellationToken::new();
    token.cancel();
    assert!(player.render(&budget(), &token).is_err());
}
