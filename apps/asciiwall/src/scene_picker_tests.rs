mod scene_picker_consumer_tests {
    use super::super::{DesktopOutputs, FrameContext, RoutedPointer, SceneChoice, blank_frame};
    use super::fixture_display;
    use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
    use ascii_core::{Budget, CancellationToken, GlyphTableId, MonitorIdentity, validate_frame};
    use ascii_runtime::quality::QualityProfile;
    use ascii_runtime::responsive::{FontCell, OutputMetrics, SafeInsets, tier_frame_bytes};
    use ascii_scene::{LIVE_REPERTOIRE, NormalizedButtonEvent, NormalizedPoint};
    use std::time::Duration;

    // The engine's rights-cleared preview font covers exactly the live glyph ramp.
    #[allow(dead_code)]
    mod cell_font {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/ascii-render/examples/support/cell_font.rs"
        ));
    }

    const FONT: FontCell = FontCell::new(8, 16);
    const CHOICES: [SceneChoice; 6] = [
        SceneChoice::Particles,
        SceneChoice::Matrix,
        SceneChoice::Starfield,
        SceneChoice::Wave,
        SceneChoice::Noise,
        SceneChoice::EventHorizon,
    ];

    fn budget() -> Budget {
        // The desktop's own frame budget: the largest profile's presenter bytes.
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
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap()
    }

    fn landscape() -> (MonitorIdentity, OutputMetrics) {
        let insets = SafeInsets { left: 0, top: 0, right: 0, bottom: 48 };
        (fixture_display(1), OutputMetrics::new(1920, 1080, 100).with_insets(insets))
    }

    fn portrait() -> (MonitorIdentity, OutputMetrics) {
        (fixture_display(2), OutputMetrics::new(1080, 1920, 150))
    }

    fn check_frames(outputs: &DesktopOutputs<'_>, displays: &[MonitorIdentity], table: &GlyphTable) {
        let token = CancellationToken::new();
        for &display in displays {
            let frame = outputs.frame_for(display).unwrap();
            let plan = outputs.plan_for(display).unwrap();
            assert_eq!((frame.size().columns(), frame.size().rows()), (plan.columns, plan.rows));
            assert_eq!(frame.glyph_table_id(), GlyphTableId::new(*table.fingerprint()));
            validate_frame(
                frame,
                GlyphTableId::new(*table.fingerprint()),
                table.glyphs().len() as u32,
                &budget(),
                &token,
            )
            .unwrap();
        }
    }

    #[test]
    fn every_display_gets_its_own_aspect_correct_grid() {
        let table = table();
        let token = CancellationToken::new();
        let context = FrameContext { glyph_table: &table, budget: budget(), cancellation: &token };
        let mut outputs =
            DesktopOutputs::new(&table, FONT, QualityProfile::Performance, SceneChoice::EventHorizon)
                .unwrap();
        let mut frame_id = 0;
        let displays = [landscape(), portrait()];
        assert!(outputs.sync(&displays, &context, &mut frame_id, 0).unwrap());
        assert_eq!(outputs.len(), 2);
        let wide = outputs.plan_for(displays[0].0).unwrap();
        let tall = outputs.plan_for(displays[1].0).unwrap();
        for (plan, (_, metrics)) in [(wide, displays[0]), (tall, displays[1])] {
            // The grid fills the monitor exactly.
            let width = f64::from(plan.columns) * plan.cell_width_px;
            let height = f64::from(plan.rows) * plan.cell_height_px;
            assert!((width - f64::from(metrics.width_px)).abs() < 1e-6);
            assert!((height - f64::from(metrics.height_px)).abs() < 1e-6);
            // Square-pixel cells keep the font's proportions: nothing is stretched.
            assert!((plan.cell_aspect / FONT.aspect() - 1.0).abs() < 0.03, "{plan:?}");
            assert!(plan.frame_bytes() <= tier_frame_bytes(QualityProfile::Performance));
        }
        // 150% scaling draws bigger cells, not a stretched copy of the 100% grid.
        assert!(tall.cell_height_px > wide.cell_height_px);
        check_frames(&outputs, &[displays[0].0, displays[1].0], &table);

        // Unplugging a display releases its scene; the other keeps animating.
        assert!(outputs.sync(&displays[..1], &context, &mut frame_id, 10).unwrap());
        assert_eq!(outputs.len(), 1);
        assert!(outputs.frame_for(displays[1].0).is_none());
    }

    #[test]
    fn every_scene_switches_renders_and_animates_on_every_display() {
        let table = table();
        let token = CancellationToken::new();
        let context = FrameContext { glyph_table: &table, budget: budget(), cancellation: &token };
        let mut outputs =
            DesktopOutputs::new(&table, FONT, QualityProfile::Balanced, SceneChoice::Particles)
                .unwrap();
        let mut frame_id = 0;
        let displays = [landscape(), portrait()];
        outputs.sync(&displays, &context, &mut frame_id, 0).unwrap();
        let ids = [displays[0].0, displays[1].0];
        for choice in CHOICES {
            outputs.switch(choice, &context, &mut frame_id).unwrap();
            assert_eq!(outputs.choice(), choice);
            check_frames(&outputs, &ids, &table);
            let first: Vec<_> = ids.iter().map(|&id| outputs.frame_for(id).unwrap().clone()).collect();
            let mut changed = false;
            for _ in 0..120 {
                let (_, frame_changed) =
                    outputs.advance(Duration::from_millis(17), None, &context, &mut frame_id).unwrap();
                changed |= frame_changed;
            }
            assert!(changed, "{choice:?} produced no animation");
            check_frames(&outputs, &ids, &table);
            for (index, &id) in ids.iter().enumerate() {
                assert_ne!(first[index].cells(), outputs.frame_for(id).unwrap().cells(), "{choice:?}");
            }
        }
    }

    #[test]
    fn resize_and_dpi_relayout_after_debounce_without_a_mismatched_frame() {
        let table = table();
        let token = CancellationToken::new();
        let context = FrameContext { glyph_table: &table, budget: budget(), cancellation: &token };
        let mut outputs =
            DesktopOutputs::new(&table, FONT, QualityProfile::Balanced, SceneChoice::EventHorizon)
                .unwrap();
        let mut frame_id = 0;
        let (display, metrics) = landscape();
        outputs.sync(&[(display, metrics)], &context, &mut frame_id, 0).unwrap();
        let before = outputs.plan_for(display).unwrap();

        // Rotate to portrait at 200%: queued, not applied mid-burst.
        let rotated = OutputMetrics::new(1080, 1920, 200);
        assert!(!outputs.sync(&[(display, rotated)], &context, &mut frame_id, 1_000).unwrap());
        assert!(!outputs.poll_relayouts(&context, &mut frame_id, 1_050).unwrap());
        assert_eq!(outputs.plan_for(display).unwrap(), before);
        check_frames(&outputs, &[display], &table);
        outputs.advance(Duration::from_millis(17), None, &context, &mut frame_id).unwrap();
        check_frames(&outputs, &[display], &table);

        assert!(outputs.poll_relayouts(&context, &mut frame_id, 1_200).unwrap());
        let after = outputs.plan_for(display).unwrap();
        assert!(f64::from(after.rows) * after.cell_height_px > f64::from(after.columns) * after.cell_width_px);
        assert!(after.cell_height_px > before.cell_height_px, "200% draws larger cells");
        assert!((after.cell_aspect / FONT.aspect() - 1.0).abs() < 0.03);
        check_frames(&outputs, &[display], &table);
    }

    #[test]
    fn pointer_reactions_reach_only_the_display_under_the_pointer() {
        let table = table();
        let token = CancellationToken::new();
        let context = FrameContext { glyph_table: &table, budget: budget(), cancellation: &token };
        let displays = [landscape(), portrait()];
        let run = |pointer: Option<&RoutedPointer>| {
            let mut outputs =
                DesktopOutputs::new(&table, FONT, QualityProfile::Balanced, SceneChoice::EventHorizon)
                    .unwrap();
            let mut frame_id = 0;
            outputs.sync(&displays, &context, &mut frame_id, 0).unwrap();
            for _ in 0..30 {
                outputs.advance(Duration::from_millis(17), pointer, &context, &mut frame_id).unwrap();
            }
            displays.map(|(id, _)| outputs.frame_for(id).unwrap().cells().to_vec())
        };
        let still = run(None);
        let pointer = RoutedPointer {
            monitor: displays[0].0.id(),
            position: Some(NormalizedPoint::new(26_000, 30_000)),
            buttons: [NormalizedButtonEvent::new(0, false); ascii_platform::MAX_POINTER_TRANSITIONS],
            button_count: 0,
        };
        let lensed = run(Some(&pointer));
        assert_ne!(still[0], lensed[0], "the display under the pointer reacts");
        assert_eq!(still[1], lensed[1], "other displays never see pointer data");
    }

    #[test]
    fn the_attach_frame_is_a_single_blank_cell() {
        let table = table();
        let token = CancellationToken::new();
        let context = FrameContext { glyph_table: &table, budget: budget(), cancellation: &token };
        let frame = blank_frame(&context).unwrap();
        assert_eq!(frame.cells().len(), 1);
        assert_eq!(frame.frame_id(), 0);
        let space = table.glyphs().iter().position(|glyph| glyph.character() == ' ').unwrap();
        assert_eq!(frame.cells()[0].glyph() as usize, space);
    }

    #[test]
    fn gallery_stills_are_rendered_by_the_real_scenes_and_every_scene_is_listed() {
        use super::super::{SCENE_PACKAGES, scene_title, ui_context};
        use std::sync::Arc;

        let context = ui_context(std::path::Path::new("settings.toml"), Arc::new(table()), budget(), SceneChoice::Particles);
        assert_eq!(context.scenes.len(), SCENE_PACKAGES.len());
        assert_eq!(context.current_scene, "scene.particles");
        for (choice, package) in SCENE_PACKAGES {
            let still = context.thumbnails.still(package, 48, 12, Duration::from_millis(1500)).unwrap();
            assert_eq!((still.columns, still.rows), (48, 12), "{package}");
            assert!(
                still.characters.iter().all(|c| LIVE_REPERTOIRE.contains(*c)),
                "{package} uses the live wallpaper repertoire"
            );
            assert!(still.has_content(), "{} renders visible glyphs", scene_title(choice));
        }
        assert!(context.thumbnails.still("scene.unknown", 48, 12, Duration::ZERO).is_err());

        // The gallery lists the reactions the live scenes really implement, never window ones.
        use ascii_ui::reaction::Reaction;
        let mode = |package: &str, reaction: Reaction| {
            let entry = context.scenes.iter().find(|entry| entry.package == package).unwrap();
            entry.reactions.iter().find(|(candidate, _)| *candidate == reaction).unwrap().1.clone()
        };
        assert_eq!(mode("scene.wave", Reaction::Click), "ripple");
        assert_eq!(mode("scene.matrix", Reaction::Pointer), "repel");
        assert_eq!(mode("scene.particles", Reaction::Click), "burst");
        for (_, package) in SCENE_PACKAGES {
            assert_eq!(mode(package, Reaction::Window), "none", "{package}");
        }
    }
}
