//! MON-004 responsive grid layout: property tests over generated outputs, the 4K budget, the
//! tier ladder and the re-layout debouncer.

use ascii_runtime::quality::QualityProfile;
use ascii_runtime::responsive::{
    DisplayChanges, FontCell, LayoutError, MAX_GRID_AXIS, MAX_GRID_CELLS, OutputMetrics,
    RelayoutDebouncer, SafeInsets, TIER_ORDER, TierLadder, TierLadderConfig, plan_grid, tier_caps,
    tier_frame_bytes,
};

/// Small deterministic generator; no external property-testing crate.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn range(&mut self, low: u64, high: u64) -> u64 {
        low + self.next() % (high - low + 1)
    }

    fn unit(&mut self) -> f64 {
        self.next() as f64 / f64::from(1_u32 << 31)
    }
}

/// An output between 640x480 and 7680x4320 pixels with an aspect from 9:21 to 32:9.
fn generated_output(random: &mut Lcg) -> OutputMetrics {
    let aspect = (9.0_f64 / 21.0) * ((32.0_f64 / 9.0) / (9.0 / 21.0)).powf(random.unit());
    let area = 640.0 * 480.0 * ((7680.0_f64 * 4320.0) / (640.0 * 480.0)).powf(random.unit());
    let width = ((area * aspect).sqrt().round() as u32).clamp(240, 16_384);
    let height = ((area / aspect).sqrt().round() as u32).clamp(240, 16_384);
    let scale = random.range(100, 300) as u16;
    let insets = SafeInsets {
        left: random.range(0, u64::from(width / 20)) as u32,
        top: random.range(0, u64::from(height / 20)) as u32,
        right: random.range(0, u64::from(width / 20)) as u32,
        bottom: random.range(0, u64::from(height / 10)) as u32,
    };
    OutputMetrics::new(width, height, scale).with_insets(insets)
}

const FONTS: [FontCell; 3] = [
    FontCell::new(9, 16),
    FontCell::new(8, 16),
    FontCell::new(10, 19),
];

#[test]
fn generated_outputs_fill_exactly_with_font_aspect_and_tier_caps() {
    let mut random = Lcg(0x4d4f_4e30_3034);
    for case in 0..4_000 {
        let output = generated_output(&mut random);
        let font = FONTS[case % FONTS.len()];
        let profile = TIER_ORDER[case % TIER_ORDER.len()];
        let plan = plan_grid(output, font, profile).unwrap();
        let (column_cap, cell_cap) = tier_caps(profile);
        let context = format!("{output:?} {font:?} {profile:?} -> {plan:?}");
        // Fills exactly: the pitch times the count is the output extent.
        let width = f64::from(output.width_px);
        let height = f64::from(output.height_px);
        assert!(
            (f64::from(plan.columns) * plan.cell_width_px - width).abs() < 1e-9,
            "{context}"
        );
        assert!(
            (f64::from(plan.rows) * plan.cell_height_px - height).abs() < 1e-9,
            "{context}"
        );
        // Never stretched beyond +/-3% of the font cell aspect.
        let ratio = plan.cell_aspect / font.aspect();
        assert!((ratio - 1.0).abs() <= 0.03, "aspect {ratio}: {context}");
        // Caps.
        assert!(plan.columns >= 1 && plan.rows >= 1, "{context}");
        assert!(
            plan.columns <= column_cap && plan.rows <= MAX_GRID_AXIS,
            "{context}"
        );
        assert!(
            plan.cells() <= cell_cap && plan.cells() <= MAX_GRID_CELLS,
            "{context}"
        );
        // Cells are never smaller than the font cell at the output's DPI scale.
        let scale = f64::from(output.scale_percent) / 100.0;
        assert!(
            plan.cell_width_px >= f64::from(font.width_px) * scale - 1e-6
                && plan.cell_height_px >= f64::from(font.height_px) * scale - 1e-6,
            "{context}"
        );
    }
}

#[test]
fn common_screens_keep_native_cells_when_the_tier_allows() {
    let font = FontCell::new(9, 16);
    // 1366x768 at 100% on Performance: 151 x 48 native cells, well under every cap.
    let plan = plan_grid(
        OutputMetrics::new(1366, 768, 100),
        font,
        QualityProfile::Performance,
    )
    .unwrap();
    assert_eq!(plan.rows, 48);
    assert!((plan.cell_height_px - 16.0).abs() < 1e-9);
    // 1920x1080 at 150%: cells are at least 13.5 x 24 pixels.
    let plan = plan_grid(
        OutputMetrics::new(1920, 1080, 150),
        font,
        QualityProfile::Performance,
    )
    .unwrap();
    assert!(plan.cell_height_px >= 24.0 && plan.rows <= 45);
    // Portrait 1080x1920 keeps the same cell shape, rotated layout, not rotated cells.
    let portrait = plan_grid(
        OutputMetrics::new(1080, 1920, 100),
        font,
        QualityProfile::Balanced,
    )
    .unwrap();
    assert!((portrait.cell_aspect / font.aspect() - 1.0).abs() < 0.03);
    // Tall cells on a tall screen: 120 x 120 native cells of 9 x 16 pixels.
    assert_eq!((portrait.columns, portrait.rows), (120, 120));
}

#[test]
fn four_k_on_performance_stays_within_the_cell_and_frame_budgets() {
    let font = FontCell::new(9, 16);
    // Documented budget: Performance's 51 200-cell cap at 16-byte records and three presenter
    // passes is 2 457 600 bytes, the desktop frame budget for the top tier.
    assert_eq!(tier_frame_bytes(QualityProfile::Performance), 2_457_600);
    for scale in [100, 125, 150, 200] {
        let plan = plan_grid(
            OutputMetrics::new(3840, 2160, scale),
            font,
            QualityProfile::Performance,
        )
        .unwrap();
        assert!(plan.cells() <= 51_200, "{scale}%: {plan:?}");
        assert!(plan.frame_bytes() <= tier_frame_bytes(QualityProfile::Performance));
        assert!((plan.cell_aspect / font.aspect() - 1.0).abs() < 0.03);
    }
    for profile in TIER_ORDER {
        let plan = plan_grid(OutputMetrics::new(3840, 2160, 100), font, profile).unwrap();
        assert!(
            plan.frame_bytes() <= tier_frame_bytes(profile),
            "{profile:?}"
        );
    }
}

#[test]
fn invalid_outputs_are_rejected() {
    let font = FontCell::new(9, 16);
    let profile = QualityProfile::Balanced;
    let cases = [
        (OutputMetrics::new(0, 1080, 100), LayoutError::EmptyOutput),
        (
            OutputMetrics::new(16_385, 1080, 100),
            LayoutError::OutputTooLarge,
        ),
        (
            OutputMetrics::new(1920, 1080, 20),
            LayoutError::InvalidScale,
        ),
        (
            OutputMetrics::new(1920, 1080, 100).with_insets(SafeInsets {
                left: 1000,
                top: 0,
                right: 920,
                bottom: 0,
            }),
            LayoutError::InvalidInsets,
        ),
    ];
    for (output, error) in cases {
        assert_eq!(plan_grid(output, font, profile), Err(error));
    }
    assert_eq!(
        plan_grid(
            OutputMetrics::new(1920, 1080, 100),
            FontCell::new(0, 16),
            profile
        ),
        Err(LayoutError::EmptyFontCell)
    );
}

#[test]
fn tier_ladder_steps_down_recovers_and_never_oscillates() {
    let deadline = 16_000_000;
    let mut ladder = TierLadder::new(QualityProfile::Performance, TierLadderConfig::DEFAULT);
    // Two slow windows hold; the third steps down exactly one tier.
    assert_eq!(ladder.observe(20_000_000, deadline), None);
    assert_eq!(ladder.observe(20_000_000, deadline), None);
    assert_eq!(
        ladder.observe(20_000_000, deadline),
        Some(QualityProfile::Balanced)
    );
    // Dead-band windows (between 60% and 100% of the deadline) never recover.
    for _ in 0..100 {
        assert_eq!(ladder.observe(12_000_000, deadline), None);
    }
    // Ten fast windows recover one tier, never above the requested profile.
    for _ in 0..9 {
        assert_eq!(ladder.observe(5_000_000, deadline), None);
    }
    assert_eq!(
        ladder.observe(5_000_000, deadline),
        Some(QualityProfile::Performance)
    );
    for _ in 0..100 {
        assert_eq!(ladder.observe(1_000_000, deadline), None);
    }
    // Alternating slow and fast windows never accumulate a streak.
    for index in 0..1_000 {
        let frame = if index % 2 == 0 {
            30_000_000
        } else {
            1_000_000
        };
        assert_eq!(ladder.observe(frame, deadline), None);
    }
    // A cost model where Performance misses and Balanced is comfortable: recovery attempts
    // back off exponentially, so tier changes stay rare instead of flapping every few windows.
    let mut ladder = TierLadder::new(QualityProfile::Performance, TierLadderConfig::DEFAULT);
    let mut changes = 0;
    for _ in 0..20_000 {
        let frame = match ladder.current() {
            QualityProfile::Performance => 24_000_000,
            _ => 6_000_000,
        };
        if ladder.observe(frame, deadline).is_some() {
            changes += 1;
        }
    }
    assert!(changes < 80, "{changes} tier changes");
    assert_eq!(ladder.fast_windows_required(), 640);
    // Sustained overload walks to the bottom and stops there.
    let mut ladder = TierLadder::new(QualityProfile::Balanced, TierLadderConfig::DEFAULT);
    for _ in 0..100 {
        let _ = ladder.observe(u64::MAX, deadline);
    }
    assert_eq!(ladder.current(), QualityProfile::Battery);
    // Static content is never adapted.
    let mut fixed = TierLadder::new(QualityProfile::Static, TierLadderConfig::DEFAULT);
    assert_eq!(fixed.observe(u64::MAX, deadline), None);
    assert_eq!(fixed.current(), QualityProfile::Static);
}

#[test]
fn debouncer_coalesces_bursts_and_skips_unchanged_metrics() {
    let initial = OutputMetrics::new(1920, 1080, 100);
    let mut debouncer = RelayoutDebouncer::default();
    debouncer.set_applied(initial);
    // A drag-resize burst every 16 ms for 100 ms re-lays out once, after the quiet period.
    for step in 0..7_u64 {
        let width = 1600 + 40 * step as u32;
        debouncer.notify(
            DisplayChanges::RESIZE,
            OutputMetrics::new(width, 1080, 100),
            step * 16,
        );
        assert_eq!(debouncer.poll(step * 16), None);
    }
    assert_eq!(debouncer.poll(96 + 149), None);
    let relayout = debouncer.poll(96 + 150).unwrap();
    assert_eq!(relayout.metrics.width_px, 1840);
    assert!(relayout.changes.contains(DisplayChanges::RESIZE));
    assert_eq!(debouncer.poll(10_000), None);

    // A continuous storm still re-lays out after the maximum delay.
    let mut now = 1_000;
    let mut emitted = 0;
    for step in 0..100_u32 {
        debouncer.notify(
            DisplayChanges::DPI.union(DisplayChanges::WORK_AREA),
            OutputMetrics::new(2560, 1440, 100 + (step % 2) as u16 * 50),
            now,
        );
        if debouncer.poll(now).is_some() {
            emitted += 1;
        }
        now += 50;
    }
    assert!((9..=11).contains(&emitted), "{emitted} re-layouts in 5 s");

    // Notifications that settle on the applied metrics are dropped.
    let _ = debouncer.poll(now + 1_000);
    let applied = debouncer.applied().unwrap();
    debouncer.notify(DisplayChanges::HOTPLUG, applied, now + 2_000);
    assert!(debouncer.is_pending());
    assert_eq!(debouncer.poll(now + 3_000), None);
    assert!(!debouncer.is_pending());

    // Rotation produces a single re-layout with the rotated extents.
    debouncer.notify(
        DisplayChanges::ROTATION,
        OutputMetrics::new(1440, 2560, 100),
        now + 4_000,
    );
    let rotated = debouncer.poll(now + 4_200).unwrap();
    assert_eq!(
        (rotated.metrics.width_px, rotated.metrics.height_px),
        (1440, 2560)
    );
    assert!(!rotated.changes.contains(DisplayChanges::RESIZE));
}
