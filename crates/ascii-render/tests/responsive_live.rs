//! MON-004 end-to-end checks of the responsive live path: output metrics -> grid plan -> scene
//! -> frame -> viewport raster, for every live scene, on generated and named displays.

use std::time::Duration;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, CancellationToken, FrameMetadata, GlyphTableId, validate_frame};
use ascii_render::rasterize_viewport;
use ascii_runtime::live_output::{LiveOutput, LiveOutputConfig};
use ascii_runtime::quality::QualityProfile;
use ascii_runtime::responsive::{FontCell, OutputMetrics, tier_caps, tier_frame_bytes};
use ascii_scene::{ApprovedSnapshots, LIVE_REPERTOIRE, LiveSceneKind, SceneResourceBudget};

#[allow(dead_code)]
#[path = "../examples/support/cell_font.rs"]
mod cell_font;

const FONT: FontCell = FontCell::new(8, 16);

/// The desktop's frame budget: the largest profile's presenter bytes and its work ceiling.
fn desktop_budget() -> Budget {
    Budget::new(
        tier_frame_bytes(QualityProfile::Performance),
        32 * 1024 * 1024,
        1_000_000_000,
    )
}

fn table() -> GlyphTable {
    assert_eq!(cell_font::CELL_FONT_V2_CHARACTERS, LIVE_REPERTOIRE);
    build_glyph_table(
        &cell_font::cell_font_v2(),
        &GlyphRepertoire::new(LIVE_REPERTOIRE).unwrap(),
        &GlyphConfig::new(13.0, 8, 16, 12).unwrap(),
        &desktop_budget(),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn metadata(table: &GlyphTable) -> FrameMetadata {
    FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 16_666)
}

fn output<'a>(
    table: &'a GlyphTable,
    kind: LiveSceneKind,
    metrics: OutputMetrics,
    profile: QualityProfile,
) -> LiveOutput<'a> {
    let budget = SceneResourceBudget::new(64 << 20);
    LiveOutput::new(
        table,
        kind,
        metrics,
        LiveOutputConfig::new(FONT, profile),
        &budget,
    )
    .unwrap()
}

/// Deterministic generator over 640x480..7680x4320, aspect 9:21..32:9, scale 100..300%.
fn generated_outputs(count: usize) -> Vec<OutputMetrics> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move |low: u32, high: u32| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        low + (state % u64::from(high - low + 1)) as u32
    };
    let mut outputs = Vec::new();
    while outputs.len() < count {
        let width = next(480, 7680);
        let height = next(480, 7680);
        let aspect = f64::from(width) / f64::from(height);
        let (long, short) = (width.max(height), width.min(height));
        if long < 640 || short > 4320 || !(9.0 / 21.0..=32.0 / 9.0).contains(&aspect) {
            continue;
        }
        let scale = [100, 125, 150, 175, 200, 250, 300][next(0, 6) as usize];
        outputs.push(OutputMetrics::new(width, height, scale));
    }
    outputs
}

#[test]
fn every_scene_fills_generated_outputs_without_stretch_within_budget() {
    let table = table();
    let token = CancellationToken::new();
    let budget = desktop_budget();
    let profiles = [
        QualityProfile::Battery,
        QualityProfile::Quiet,
        QualityProfile::Balanced,
        QualityProfile::Performance,
    ];
    for (index, metrics) in generated_outputs(24).into_iter().enumerate() {
        let profile = profiles[index % profiles.len()];
        let kind = LiveSceneKind::ALL[index % LiveSceneKind::ALL.len()];
        let mut live = output(&table, kind, metrics, profile);
        let plan = live.plan();
        let (column_cap, cell_cap) = tier_caps(profile);
        assert!(plan.columns <= column_cap && plan.cells() <= cell_cap);
        // The grid covers the output exactly and cells keep the font's proportions.
        let covered_w = f64::from(plan.columns) * plan.cell_width_px;
        let covered_h = f64::from(plan.rows) * plan.cell_height_px;
        assert!(
            (covered_w - f64::from(metrics.width_px)).abs() < 1e-6,
            "{metrics:?}"
        );
        assert!(
            (covered_h - f64::from(metrics.height_px)).abs() < 1e-6,
            "{metrics:?}"
        );
        assert!(
            (plan.cell_aspect / FONT.aspect() - 1.0).abs() <= 0.03,
            "{kind:?} {metrics:?} {plan:?}"
        );
        for _ in 0..3 {
            live.advance(Duration::from_millis(17), &ApprovedSnapshots::empty())
                .unwrap();
        }
        let frame = live.render(metadata(&table), &budget, &token).unwrap();
        assert_eq!(
            (frame.size().columns(), frame.size().rows()),
            (plan.columns, plan.rows)
        );
        validate_frame(
            &frame,
            GlyphTableId::new(*table.fingerprint()),
            table.glyphs().len() as u32,
            &budget,
            &token,
        )
        .unwrap();
    }
}

fn character_grid(table: &GlyphTable, frame: &ascii_core::AsciiFrame) -> Vec<char> {
    frame
        .cells()
        .iter()
        .map(|cell| table.glyphs()[cell.glyph() as usize].character())
        .collect()
}

/// Horizontal and vertical shadow radii in physical pixels, measured on the rendered grid at the
/// plan's cell pitch, around the expected subject centre `(cx, cy)`.
fn shadow_radii(
    characters: &[char],
    columns: u32,
    rows: u32,
    (cell_w, cell_h): (f64, f64),
    (cx, cy): (f64, f64),
) -> (f64, f64, f64) {
    let at = |c: u32, r: u32| characters[(r * columns + c) as usize];
    let column = (cx / cell_w) as u32;
    let mut row = (cy / cell_h) as u32;
    // Skip the disk band crossing the centre, then walk up through the blank shadow.
    while row > 0 && at(column, row) != ' ' {
        row -= 1;
    }
    let mut top = row;
    while top > 0 && at(column, top - 1) == ' ' {
        top -= 1;
    }
    let radius_y = cy - f64::from(top) * cell_h;
    // Half way up the shadow, the blank run's width gives the horizontal radius.
    let probe = ((cy - radius_y / 2.0) / cell_h) as u32;
    let mut left = column;
    while left > 0 && at(left - 1, probe) == ' ' {
        left -= 1;
    }
    let mut right = column;
    while right + 1 < columns && at(right + 1, probe) == ' ' {
        right += 1;
    }
    let half_width = f64::from(right + 1 - left) * cell_w / 2.0;
    let dy = cy - (f64::from(probe) + 0.5) * cell_h;
    let radius_x = (half_width * half_width + dy * dy).sqrt();
    let centre_x = f64::from(left + right + 1) * cell_w / 2.0;
    let _ = rows;
    (radius_x, radius_y, centre_x)
}

#[test]
fn event_horizon_shadow_is_round_and_centred_on_named_displays() {
    let table = table();
    let token = CancellationToken::new();
    let budget = desktop_budget();
    for (width, height, scale) in [
        (1366, 768, 100),
        (1920, 1080, 125),
        (2560, 1440, 150),
        (3840, 2160, 200),
        (3440, 1440, 100),
        (1080, 1920, 150),
    ] {
        let metrics = OutputMetrics::new(width, height, scale);
        let live = output(
            &table,
            LiveSceneKind::EventHorizon,
            metrics,
            QualityProfile::Performance,
        );
        let plan = live.plan();
        let frame = live.render(metadata(&table), &budget, &token).unwrap();
        let characters = character_grid(&table, &frame);
        let centre = (f64::from(width) / 2.0, f64::from(height) / 2.0);
        let (radius_x, radius_y, centre_x) = shadow_radii(
            &characters,
            plan.columns,
            plan.rows,
            (plan.cell_width_px, plan.cell_height_px),
            centre,
        );
        // The shadow spans several cells, so the roundness check is not vacuous.
        assert!(
            radius_y >= 4.0 * plan.cell_height_px && radius_x >= 4.0 * plan.cell_width_px,
            "{width}x{height}@{scale}: shadow {radius_x:.1} x {radius_y:.1} px is too small"
        );
        // ±3% roundness, plus the one-cell quantization of measuring on the glyph grid.
        let tolerance = 0.03 + plan.cell_height_px / radius_y;
        assert!(
            (radius_x / radius_y - 1.0).abs() <= tolerance,
            "{width}x{height}@{scale}: shadow {radius_x:.1} x {radius_y:.1} px"
        );
        assert!((centre_x - centre.0).abs() <= plan.cell_width_px * 1.5);
        // The shadow is sized from the shorter side, not stretched across the longer one.
        let shorter = f64::from(width.min(height));
        assert!(radius_y < shorter / 2.0, "{width}x{height}");

        // The viewport raster is exactly the output and opaque everywhere.
        let raster = rasterize_viewport(&frame, &table, width, height, &budget, &token).unwrap();
        assert_eq!((raster.width(), raster.height()), (width, height));
        let (pixels, rest) = raster.pixels().as_chunks::<4>();
        assert!(rest.is_empty() && pixels.iter().all(|pixel| pixel[3] == 255));
    }
}

#[test]
fn four_k_frames_fit_the_presenter_budget_on_every_tier() {
    let table = table();
    let token = CancellationToken::new();
    let budget = desktop_budget();
    let metrics = OutputMetrics::new(3840, 2160, 100);
    for profile in [QualityProfile::Balanced, QualityProfile::Performance] {
        for kind in LiveSceneKind::ALL {
            let mut live = output(&table, kind, metrics, profile);
            assert!(live.plan().frame_bytes() <= tier_frame_bytes(profile));
            live.advance(Duration::from_millis(17), &ApprovedSnapshots::empty())
                .unwrap();
            let frame = live.render(metadata(&table), &budget, &token).unwrap();
            let presenter_bytes = frame.cells().len() as u64 * 16 * 3;
            assert!(
                presenter_bytes <= budget.max_frame_bytes(),
                "{kind:?} {profile:?}"
            );
        }
    }
}

fn fnv(characters: &[char]) -> u64 {
    characters
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, &character| {
            (hash ^ u64::from(character)).wrapping_mul(0x0100_0000_01b3)
        })
}

#[test]
fn event_horizon_goldens_at_two_resolutions() {
    let table = table();
    let token = CancellationToken::new();
    let budget = desktop_budget();
    let mut hashes = Vec::new();
    for (width, height) in [(1280, 720), (720, 1280)] {
        let live = output(
            &table,
            LiveSceneKind::EventHorizon,
            OutputMetrics::new(width, height, 100),
            QualityProfile::Balanced,
        );
        let frame = live.render(metadata(&table), &budget, &token).unwrap();
        hashes.push((
            live.plan().columns,
            live.plan().rows,
            fnv(&character_grid(&table, &frame)),
        ));
    }
    assert_eq!(hashes, GOLDENS, "{hashes:?}");
}

/// Captured from the Balanced plan at 1280x720 (landscape) and 720x1280 (portrait).
const GOLDENS: [(u32, u32, u64); 2] = [
    (160, 45, 8_282_051_850_471_078_814),
    (90, 80, 10_133_894_375_552_813_228),
];

/// The live path draws with the whole preview ramp, not the legacy desktop's four glyphs.
#[test]
fn live_scenes_use_the_full_glyph_ramp() {
    let table = table();
    let token = CancellationToken::new();
    let budget = desktop_budget();
    let mut union = std::collections::BTreeSet::new();
    for kind in LiveSceneKind::ALL {
        let mut live = output(
            &table,
            kind,
            OutputMetrics::new(1920, 1080, 100),
            QualityProfile::Performance,
        );
        for _ in 0..60 {
            live.advance(Duration::from_millis(17), &ApprovedSnapshots::empty())
                .unwrap();
        }
        let frame = live.render(metadata(&table), &budget, &token).unwrap();
        let used: std::collections::BTreeSet<char> =
            character_grid(&table, &frame).into_iter().collect();
        // Every scene shades with at least twice the legacy ` .+*` repertoire.
        assert!(used.len() >= 8, "{kind:?} used only {used:?}");
        union.extend(used);
    }
    let ramp: std::collections::BTreeSet<char> = LIVE_REPERTOIRE.chars().collect();
    let missing: String = ramp.difference(&union).collect();
    assert!(missing.is_empty(), "glyphs never drawn: {missing:?}");
}
