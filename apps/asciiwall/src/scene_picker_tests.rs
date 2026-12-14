mod scene_picker_consumer_tests {
    use super::super::{build_halo_frame, switch_scene, CursorHalo, DesktopScene, FrameContext, SceneChoice, SceneGlyphs};
    use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
    use ascii_core::{Budget, CancellationToken, GlyphTableId, validate_frame};
    use ascii_scene::{SceneDimensions, SceneResourceBudget};
    use std::time::Duration;

    // Reuse the rights-cleared outline fixture, with a cmap for the desktop repertoire.
    #[allow(dead_code)]
    mod font_fixture {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/ascii-convert/tests/support/synthetic_font.rs"
        ));

        pub fn desktop_font() -> Vec<u8> {
            let mut subtable = Vec::new();
            for value in [4, 56, 0, 10, 8, 2, 2] {
                push_u16(&mut subtable, value);
            }
            for value in [0x20, 0x2a, 0x2b, 0x2e, 0xffff, 0] {
                push_u16(&mut subtable, value);
            }
            for value in [0x20, 0x2a, 0x2b, 0x2e, 0xffff] {
                push_u16(&mut subtable, value);
            }
            for (character, glyph) in [(0x20u16, 1u16), (0x2a, 2), (0x2b, 3), (0x2e, 2), (0xffff, 0)] {
                push_u16(&mut subtable, glyph.wrapping_sub(character));
            }
            for _ in 0..5 {
                push_u16(&mut subtable, 0);
            }
            let mut cmap = Vec::new();
            for value in [0, 1, 3, 1] {
                push_u16(&mut cmap, value);
            }
            push_u32(&mut cmap, 12);
            cmap.extend_from_slice(&subtable);
            font_with_glyphs_and_cmap(
                vec![rectangle(600, 800), Vec::new(), rectangle(500, 700), rectangle(350, 700)],
                cmap,
            )
        }
    }

    fn table(budget: &Budget, token: &CancellationToken) -> GlyphTable {
        build_glyph_table(
            &font_fixture::desktop_font(),
            &GlyphRepertoire::new(" .+*").unwrap(),
            &GlyphConfig::new(16.0, 10, 16, 13).unwrap(),
            budget,
            token,
        )
        .unwrap()
    }

    #[test]
    fn all_scenes_render_bound_deterministic_frames_without_pointer_input() {
        let budget = Budget::new(512 * 1024, 32 * 1024 * 1024, 1_000_000_000);
        let token = CancellationToken::new();
        let table = table(&budget, &token);
        let context = FrameContext {
            glyphs: SceneGlyphs::from_table(&table).unwrap(),
            glyph_table: &table,
            budget,
            cancellation: &token,
        };
        let dimensions = SceneDimensions::new(64, 36).unwrap();
        let choices = [
            SceneChoice::Particles, SceneChoice::Matrix, SceneChoice::Starfield, SceneChoice::Wave, SceneChoice::Noise,
            SceneChoice::EventHorizon,
        ];
        let mut outputs = Vec::new();

        for choice in choices {
            let resources = SceneResourceBudget::new(1024 * 1024);
            {
                let mut scene = DesktopScene::new(choice, &table, dimensions, &resources).unwrap();
                let repeat_resources = SceneResourceBudget::new(1024 * 1024);
                let mut repeat = DesktopScene::new(choice, &table, dimensions, &repeat_resources).unwrap();
                assert!(resources.reserved_bytes() <= resources.maximum_bytes());
                let first = scene.render(&context, 17).unwrap();
                let cancelled = CancellationToken::new();
                cancelled.cancel();
                let cancelled_context = FrameContext {
                    glyphs: SceneGlyphs::from_table(&table).unwrap(),
                    glyph_table: &table,
                    budget,
                    cancellation: &cancelled,
                };
                assert!(scene.render(&cancelled_context, 17).is_err(), "{choice:?} ignored cancellation");
                let first_repeat = repeat.render(&context, 17).unwrap();
                assert_eq!(first, first_repeat, "initial {choice:?}");
                for _ in 0..60 {
                    scene.advance(Duration::from_millis(17)).unwrap();
                    repeat.advance(Duration::from_millis(17)).unwrap();
                }
                let advanced = scene.render(&context, 18).unwrap();
                let advanced_repeat = repeat.render(&context, 18).unwrap();
                assert_eq!(advanced, advanced_repeat, "advanced {choice:?}");
                for (frame, id) in [(&first, 17), (&advanced, 18)] {
                    assert_eq!(frame.size(), dimensions.grid_size());
                    assert_eq!(frame.frame_id(), id);
                    assert_eq!(frame.glyph_table_id(), GlyphTableId::new(*table.fingerprint()));
                    assert_eq!(frame.generation(), 1);
                    assert!(frame.duration_us() > 0);
                    assert_eq!(frame.cells().len(), 64 * 36);
                    validate_frame(frame, GlyphTableId::new(*table.fingerprint()), table.glyphs().len() as u32, &budget, &token).unwrap();
                    assert!(frame.cells().iter().all(|cell| (cell.glyph() as usize) < table.glyphs().len()));
                }
                match choice {
                    SceneChoice::Matrix => {
                        assert!(advanced.cells().iter().any(|cell| cell.fg_srgba8() == [0, 255, 102, 255]));
                        assert!(advanced.cells().iter().all(|cell| {
                            matches!(cell.fg_srgba8(), [0, 0, 0, 0] | [0, 255, 102, 255])
                                && cell.bg_srgba8() == [0; 4]
                        }));
                    }
                    SceneChoice::Wave | SceneChoice::Noise => {
                        let color = if choice == SceneChoice::Wave {
                            [102, 204, 255, 255]
                        } else {
                            [204, 204, 255, 255]
                        };
                        for frame in [&first, &advanced] {
                            assert!(frame.cells().iter().all(|cell| {
                                cell.fg_srgba8() == color && cell.bg_srgba8() == [0; 4]
                            }));
                        }
                    }
                    SceneChoice::EventHorizon => {
                        // Opaque black sky with a lit disk and ring around a dark shadow.
                        assert!(advanced.cells().iter().all(|cell| cell.bg_srgba8() == [0, 0, 0, 255]));
                        assert!(advanced.cells().iter().any(|cell| cell.fg_srgba8() != [0, 0, 0, 255]));
                    }
                    SceneChoice::Particles | SceneChoice::Starfield => {}
                }
                assert!(advanced.pts_us() > first.pts_us(), "{choice:?} did not advance");
                assert_ne!(first.cells(), advanced.cells(), "{choice:?} produced no animation");
                assert!(resources.reserved_bytes() <= resources.maximum_bytes());
                outputs.push((choice, advanced.cells().to_vec()));
            }
            assert_eq!(resources.reserved_bytes(), 0, "{choice:?} leaked its reservation");
            assert!(DesktopScene::new(choice, &table, dimensions, &SceneResourceBudget::new(0)).is_err());
        }
        for (index, (choice, cells)) in outputs.iter().enumerate() {
            for (other, other_cells) in &outputs[index + 1..] {
                assert_ne!(cells, other_cells, "{choice:?} and {other:?} rendered identically");
            }
        }
    }

    #[test]
    fn desktop_matrix_produces_visible_glyphs_within_seven_simulated_seconds() {
        let budget = Budget::new(512 * 1024, 32 * 1024 * 1024, 1_000_000_000);
        let token = CancellationToken::new();
        let table = table(&budget, &token);
        let context = FrameContext {
            glyphs: SceneGlyphs::from_table(&table).unwrap(),
            glyph_table: &table,
            budget,
            cancellation: &token,
        };
        let dimensions = SceneDimensions::new(120, 68).unwrap();
        let resources = SceneResourceBudget::new(1024 * 1024);
        let mut scene = DesktopScene::new(SceneChoice::Matrix, &table, dimensions, &resources).unwrap();
        let mut first_visible_second = None;
        for second in 1..=7 {
            for _ in 0..60 {
                scene.advance(Duration::from_nanos(16_666_667)).unwrap();
            }
            let frame = scene.render(&context, second).unwrap();
            if frame.cells().iter().any(|cell| {
                cell.glyph() != context.glyphs.space && cell.fg_srgba8() == [0, 255, 102, 255]
            }) {
                first_visible_second = Some(second);
                break;
            }
        }
        assert!(first_visible_second.is_some(), "no non-space Matrix glyph within seven simulated seconds");
        eprintln!("first sampled visible Matrix glyph: {first_visible_second:?} simulated seconds");
    }

    #[test]
    fn selection_is_transactional_and_halo_preserves_the_color_frame() {
        let budget = Budget::new(512 * 1024, 32 * 1024 * 1024, 1_000_000_000);
        let token = CancellationToken::new();
        let table = table(&budget, &token);
        let context = FrameContext {
            glyphs: SceneGlyphs::from_table(&table).unwrap(),
            glyph_table: &table,
            budget,
            cancellation: &token,
        };
        let dimensions = SceneDimensions::new(64, 36).unwrap();
        let resources = SceneResourceBudget::new(1024 * 1024);
        let mut scene = DesktopScene::new(SceneChoice::Particles, &table, dimensions, &resources).unwrap();
        let mut frame = scene.render(&context, 4).unwrap();
        let original = std::sync::Arc::clone(&frame);
        let original_reserved = resources.reserved_bytes();
        let mut id = 4;
        assert!(switch_scene(
            SceneChoice::Wave, &mut scene, &context, &SceneResourceBudget::new(0), &mut frame, &mut id,
            |_| panic!("preparation failure must not present"),
        ).is_err());
        assert!(std::sync::Arc::ptr_eq(&frame, &original));
        assert_eq!(id, 4);
        assert_eq!(resources.reserved_bytes(), original_reserved);
        assert!(matches!(scene, DesktopScene::Particles(_)));

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let cancelled_context = FrameContext {
            glyphs: SceneGlyphs::from_table(&table).unwrap(),
            glyph_table: &table,
            budget,
            cancellation: &cancelled,
        };
        assert!(switch_scene(
            SceneChoice::Noise, &mut scene, &cancelled_context, &resources, &mut frame, &mut id,
            |_| panic!("cancelled preparation must not present"),
        ).is_err());
        assert!(std::sync::Arc::ptr_eq(&frame, &original));
        assert_eq!(id, 4);
        assert_eq!(resources.reserved_bytes(), original_reserved);
        assert!(matches!(scene, DesktopScene::Particles(_)));

        assert!(!switch_scene(
            SceneChoice::Wave, &mut scene, &context, &resources, &mut frame, &mut id,
            |candidate| {
                assert_eq!(candidate.frame_id(), 5);
                assert!(resources.reserved_bytes() > original_reserved);
                Ok(false) // Retired lease, deferred present, or incomplete native presentation.
            },
        ).unwrap());
        assert!(std::sync::Arc::ptr_eq(&frame, &original));
        assert_eq!(id, 4);
        assert_eq!(resources.reserved_bytes(), original_reserved);
        assert!(matches!(scene, DesktopScene::Particles(_)));

        assert!(switch_scene(
            SceneChoice::Wave, &mut scene, &context, &resources, &mut frame, &mut id,
            |_| Err(std::io::Error::other("native presentation failed").into()),
        ).is_err());
        assert!(std::sync::Arc::ptr_eq(&frame, &original));
        assert_eq!(id, 4);
        assert_eq!(resources.reserved_bytes(), original_reserved);
        assert!(matches!(scene, DesktopScene::Particles(_)));

        assert!(switch_scene(
            SceneChoice::Wave, &mut scene, &context, &resources, &mut frame, &mut id,
            |candidate| {
                assert_eq!(candidate.frame_id(), 5);
                assert!(resources.reserved_bytes() > original_reserved);
                assert!(resources.reserved_bytes() <= resources.maximum_bytes());
                Ok(true)
            },
        ).unwrap());
        assert!(matches!(scene, DesktopScene::Wave(_)));
        assert_eq!(id, 5);
        assert_eq!(frame.frame_id(), 5);
        assert!(resources.reserved_bytes() <= resources.maximum_bytes());
        let halo = CursorHalo { column: 20, row: 15 };
        let overlay = build_halo_frame(&frame, halo, &context, 6).unwrap();
        for (index, (&base, &overlaid)) in frame.cells().iter().zip(overlay.cells()).enumerate() {
            if halo.covers(index % 64, index / 64) {
                assert_eq!(overlaid, ascii_core::AsciiCell::new(context.glyphs.plus, [80, 255, 229, 255], [0, 50, 59, 255]));
            } else {
                assert_eq!(overlaid, base);
            }
        }
        assert_eq!(overlay.frame_id(), 6);
        assert_eq!(overlay.glyph_table_id(), frame.glyph_table_id());
        drop(scene);
        assert_eq!(resources.reserved_bytes(), 0);
    }

    #[test]
    fn gallery_stills_are_rendered_by_the_real_scenes_and_every_scene_is_listed() {
        use super::super::{SCENE_PACKAGES, scene_title, ui_context};
        use std::sync::Arc;

        let budget = Budget::new(512 * 1024, 32 * 1024 * 1024, 1_000_000_000);
        let token = CancellationToken::new();
        let context = ui_context(std::path::Path::new("settings.toml"), Arc::new(table(&budget, &token)), budget, SceneChoice::Particles);
        assert_eq!(context.scenes.len(), SCENE_PACKAGES.len());
        assert_eq!(context.current_scene, "scene.particles");
        for (choice, package) in SCENE_PACKAGES {
            let still = context.thumbnails.still(package, 48, 12, Duration::from_millis(1500)).unwrap();
            assert_eq!((still.columns, still.rows), (48, 12), "{package}");
            assert!(still.characters.iter().all(|c| " .+*".contains(*c)), "{package} uses the wallpaper repertoire");
            assert!(still.has_content(), "{} renders visible glyphs", scene_title(choice));
        }
        assert!(context.thumbnails.still("scene.unknown", 48, 12, Duration::ZERO).is_err());
    }
}
