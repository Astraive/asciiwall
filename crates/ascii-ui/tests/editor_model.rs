#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
#[allow(dead_code)]
mod synthetic_font;

/// UIX-003 contract: shared-engine preview parity, generation-aware cancellation, simulated
/// preview interaction, control catalog and honest comparisons.
mod preview_contract {
    use super::synthetic_font;

    use std::collections::BTreeSet;
    use std::time::Duration;

    use ascii_config::{
        Constraints, EffectiveSettings, Registry, SettingKey, SettingLayers, SettingSource,
        SettingValue, resolve_settings,
    };
    use ascii_convert::{
        ConversionSettings, FitMode, GlyphConfig, GlyphRepertoire, GlyphTable, GridSizing,
        NormalizedRasterResources, SamplingFilter, SamplingOptions, build_glyph_table,
        convert_density_detailed, convert_structural, match_coverage,
    };
    use ascii_core::{
        AlphaMode, Budget, CancellationToken, ColorDescription, FrameMetadata, Generation,
        GlyphTableId, PixelFormat, RasterFrameView, RasterOrientation,
    };
    use ascii_render::RenderQuality;
    use ascii_scene::{
        NormalizedPoint, ParticleFieldGenerator, SceneDimensions, SceneParameters,
        SceneResourceBudget, SceneRuntime,
    };
    use ascii_ui::{
        Availability, BasicItem, BasisField, BeforeAfterComparison, CONTROL_SPECS, ComparisonError,
        ControlGroup, ControlTier, ConversionPlan, Delivery, EffectiveExplanation, EntryError,
        InspectError, InteractionOrigin, MatchScore, Matcher, OriginalAsciiComparison,
        PreviewError, PreviewFidelity, PreviewJob, PreviewPolicy, PreviewRequest, PreviewScheduler,
        PreviewState, SIMULATION_NOTICE, SceneTime, SimulatedInteraction, SourceKind, basic_panel,
        build_controls, compare_matchers, editor_registry, inspect_cell, render_preview,
    };

    const CELL_WIDTH: u32 = 8;
    const CELL_HEIGHT: u32 = 12;
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;

    fn glyph_table() -> GlyphTable {
        build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &GlyphRepertoire::new("BA ").expect("fixture repertoire"),
            &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9).expect("fixture geometry"),
            &Budget::new(1_000_000, 2_000_000, 2_000_000),
            &CancellationToken::new(),
        )
        .expect("synthetic font builds a table")
    }

    fn budget() -> Budget {
        Budget::new(64_000_000, 64_000_000, 64_000_000)
    }

    fn resources() -> NormalizedRasterResources {
        NormalizedRasterResources::new(u64::MAX)
    }

    /// Diagonal gray gradient: every cell differs, so parity covers many glyph choices.
    fn gradient_pixels() -> Vec<u8> {
        (0..HEIGHT)
            .flat_map(|y| {
                (0..WIDTH).map(move |x| u8::try_from((x + y) * 255 / (WIDTH + HEIGHT)).unwrap())
            })
            .collect()
    }

    fn raster(pixels: &[u8]) -> RasterFrameView<'_> {
        RasterFrameView::new(
            WIDTH,
            HEIGHT,
            WIDTH as usize,
            PixelFormat::gray8(),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::TopDown,
            pixels,
        )
    }

    fn registry() -> Registry {
        editor_registry().expect("editor descriptors assemble")
    }

    fn effective(registry: &Registry, overrides: &[(&str, SettingValue)]) -> EffectiveSettings {
        let mut layers = SettingLayers::default();
        for (key, value) in overrides {
            let source = if key.starts_with("ui.") {
                SettingSource::Application
            } else {
                SettingSource::Session
            };
            layers.set(source, SettingKey::new(key).unwrap(), value.clone());
        }
        resolve_settings(registry, &layers, &Constraints::default())
            .expect("fixture settings resolve")
    }

    fn policy(max_cells: u64) -> PreviewPolicy {
        PreviewPolicy::new(Duration::from_millis(120), true, 20, max_cells).unwrap()
    }

    fn request<'a>(
        pixels: &'a [u8],
        glyphs: &'a GlyphTable,
        plan: ConversionPlan,
        policy: PreviewPolicy,
        inspector: bool,
    ) -> PreviewRequest<'a> {
        PreviewRequest {
            raster: raster(pixels),
            glyphs,
            plan,
            time: SceneTime {
                step_index: 42,
                pts_us: 1_400_000,
            },
            policy,
            inspector,
        }
    }

    fn production_density(
        pixels: &[u8],
        glyphs: &GlyphTable,
        plan: &ConversionPlan,
        columns: u32,
    ) -> Vec<ascii_core::AsciiCell> {
        let cancellation = CancellationToken::new();
        let settings = ConversionSettings::new(
            GridSizing::columns(columns),
            FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0),
            &cancellation,
            plan.foreground,
            plan.background,
        )
        .unwrap()
        .with_sampling(SamplingOptions::new(
            FitMode::Contain,
            SamplingFilter::Box,
            None,
        ));
        convert_density_detailed(raster(pixels), glyphs, &settings, &budget(), &resources())
            .unwrap()
            .frame()
            .cells()
            .to_vec()
    }

    #[test]
    fn full_quality_preview_is_the_production_engine_output() {
        let registry = registry();
        let glyphs = glyph_table();
        let pixels = gradient_pixels();
        let settings = effective(&registry, &[("grid.columns", SettingValue::Integer(32))]);
        let plan = ConversionPlan::from_effective(&settings).unwrap();
        let request = request(&pixels, &glyphs, plan, policy(16_384), false);

        let still = render_preview(
            &request,
            &PreviewJob::detached(Generation::from_value(1), PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        )
        .unwrap();
        assert_eq!(still.quality(), RenderQuality::Final);
        assert_eq!(still.approximation_label(), None);
        assert_eq!(still.saved_grid(), still.effective_grid());
        assert_eq!(
            still.frame().cells(),
            production_density(&pixels, &glyphs, &plan, 32)
        );
        // Scene time and preview generation travel with the frame.
        assert_eq!(still.frame().frame_id(), 42);
        assert_eq!(still.frame().pts_us(), 1_400_000);
        assert_eq!(still.frame().generation(), 1);

        // Same source/settings/seed/time renders identical cells and basis.
        let again = render_preview(
            &request,
            &PreviewJob::detached(Generation::from_value(2), PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        )
        .unwrap();
        assert_eq!(again.frame().cells(), still.frame().cells());
        assert_eq!(again.basis(), still.basis());

        // Structural matcher parity uses the production structural path.
        let structural_settings = effective(
            &registry,
            &[
                ("grid.columns", SettingValue::Integer(32)),
                ("conversion.matcher", SettingValue::text("structural")),
            ],
        );
        let structural_plan = ConversionPlan::from_effective(&structural_settings).unwrap();
        let structural = render_preview(
            &request_with(&request, structural_plan),
            &PreviewJob::detached(Generation::from_value(3), PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        )
        .unwrap();
        let cancellation = CancellationToken::new();
        let direct = convert_structural(
            raster(&pixels),
            &glyphs,
            &ConversionSettings::new(
                GridSizing::columns(32),
                FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0),
                &cancellation,
                structural_plan.foreground,
                structural_plan.background,
            )
            .unwrap(),
            None,
            &budget(),
        )
        .unwrap();
        assert_eq!(structural.frame().cells(), direct.cells());
    }

    fn request_with<'a>(base: &PreviewRequest<'a>, plan: ConversionPlan) -> PreviewRequest<'a> {
        PreviewRequest { plan, ..*base }
    }

    #[test]
    fn responsive_approximation_is_labelled_and_engine_consistent() {
        let registry = registry();
        let glyphs = glyph_table();
        let pixels = gradient_pixels();
        let settings = effective(&registry, &[("grid.columns", SettingValue::Integer(32))]);
        let plan = ConversionPlan::from_effective(&settings).unwrap();

        // A small cell budget forces a reduced grid; it must be labelled.
        let reduced = render_preview(
            &request(&pixels, &glyphs, plan, policy(128), false),
            &PreviewJob::detached(Generation::from_value(1), PreviewFidelity::Responsive),
            &budget(),
            &resources(),
        )
        .unwrap();
        assert!(reduced.is_approximation());
        assert!(reduced.effective_grid().cell_count() < reduced.saved_grid().cell_count());
        let label = reduced
            .approximation_label()
            .expect("reduction is disclosed");
        assert!(label.contains("instead of 32x16"), "{label}");
        assert!(label.contains("20 fps instead of 30 fps"), "{label}");
        assert!(label.contains("full-quality still"), "{label}");
        // The reduced frame is still the shared engine's output at the reduced grid.
        assert_eq!(
            reduced.frame().cells(),
            production_density(&pixels, &glyphs, &plan, reduced.effective_grid().columns())
        );

        // Requesting the full-quality still removes every approximation.
        let still = render_preview(
            &request(&pixels, &glyphs, plan, policy(128), false),
            &PreviewJob::detached(Generation::from_value(2), PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        )
        .unwrap();
        assert!(!still.is_approximation());
        assert_eq!(still.effective_grid(), still.saved_grid());
    }

    #[test]
    fn preview_policy_is_independent_of_the_desktop_frame_budget() {
        let registry = registry();
        let defaults = PreviewPolicy::from_effective(&effective(&registry, &[])).unwrap();
        assert_eq!(defaults.debounce(), Duration::from_millis(120));
        assert_eq!(defaults.fps(), 20);
        assert!(defaults.auto_update());
        let desktop_changed = PreviewPolicy::from_effective(&effective(
            &registry,
            &[("playback.fps", SettingValue::Integer(5))],
        ))
        .unwrap();
        assert_eq!(desktop_changed, defaults);
        let tuned = PreviewPolicy::from_effective(&effective(
            &registry,
            &[
                ("ui.preview-debounce-ms", SettingValue::Integer(300)),
                ("ui.preview-fps", SettingValue::Integer(10)),
            ],
        ))
        .unwrap();
        assert_eq!(tuned.debounce(), Duration::from_millis(300));
        assert_eq!(tuned.fps(), 10);
    }

    #[test]
    fn slider_storm_shows_only_the_newest_generation_and_never_touches_the_desktop() {
        let registry = registry();
        let glyphs = glyph_table();
        let pixels = gradient_pixels();
        // The applied desktop assignment, captured before editing.
        let desktop = effective(&registry, &[("grid.columns", SettingValue::Integer(40))]);
        let desktop_before = desktop.clone();

        let mut scheduler = PreviewScheduler::new(policy(16_384));
        assert_eq!(scheduler.state(), PreviewState::Idle);

        // Twenty edits 10 ms apart: the debounce keeps every intermediate value from rendering.
        let mut now = Duration::ZERO;
        let mut last = Generation::INITIAL;
        for step in 0..20_u32 {
            last = scheduler.edit(now);
            assert_eq!(
                scheduler.state(),
                PreviewState::Pending { generation: last }
            );
            assert!(scheduler.poll(now).is_none(), "edit {step} rendered early");
            now += Duration::from_millis(10);
        }
        assert!(scheduler.poll(now).is_none());
        now += Duration::from_millis(120);
        let job_a = scheduler.poll(now).expect("debounce elapsed");
        assert_eq!(job_a.generation(), last);
        assert_eq!(
            scheduler.state(),
            PreviewState::Rendering { generation: last }
        );

        // A newer edit supersedes job A and cancels it.
        let settings_a = effective(&registry, &[("grid.columns", SettingValue::Integer(32))]);
        let plan_a = ConversionPlan::from_effective(&settings_a).unwrap();
        let generation_b = scheduler.edit(now);
        assert!(job_a.cancellation().is_cancelled());
        now += Duration::from_millis(120);
        let job_b = scheduler.poll(now).expect("debounced edit");
        assert_eq!(scheduler.in_flight(), 2);

        // Out-of-order completion: B finishes first, then A's (cancelled) render arrives.
        let settings_b = effective(&registry, &[("grid.columns", SettingValue::Integer(48))]);
        let plan_b = ConversionPlan::from_effective(&settings_b).unwrap();
        let frame_b = render_preview(
            &request(&pixels, &glyphs, plan_b, policy(16_384), false),
            &job_b,
            &budget(),
            &resources(),
        );
        assert!(matches!(
            scheduler.deliver(job_b, frame_b),
            Delivery::Presented(generation) if generation == generation_b
        ));
        let frame_a = render_preview(
            &request(&pixels, &glyphs, plan_a, policy(16_384), false),
            &job_a,
            &budget(),
            &resources(),
        );
        assert_eq!(frame_a.as_ref().err(), Some(&PreviewError::Cancelled));
        assert!(matches!(
            scheduler.deliver(job_a, frame_a),
            Delivery::Discarded(_)
        ));
        let canvas = scheduler.canvas().expect("newest frame on canvas");
        assert_eq!(canvas.generation(), generation_b);
        assert_eq!(canvas.saved_grid().columns(), 48);
        assert_eq!(
            scheduler.state(),
            PreviewState::Ready {
                generation: generation_b
            }
        );

        // A stale *successful* result is also rejected.
        now += Duration::from_millis(10);
        let generation_c = scheduler.request_full_quality_still(now);
        let job_c = scheduler.poll(now).expect("still is immediate");
        assert_eq!(job_c.fidelity(), PreviewFidelity::FullQualityStill);
        let generation_d = scheduler.edit(now);
        let stale_success = render_preview(
            &request(&pixels, &glyphs, plan_a, policy(16_384), false),
            &PreviewJob::detached(generation_c, PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        );
        assert!(stale_success.is_ok());
        assert!(matches!(
            scheduler.deliver(job_c, stale_success),
            Delivery::Discarded(generation) if generation == generation_c
        ));
        assert_eq!(scheduler.canvas().unwrap().generation(), generation_b);

        // The newest job fails: the error is shown, the last good canvas stays.
        now += Duration::from_millis(120);
        let job_d = scheduler.poll(now).unwrap();
        assert_eq!(job_d.generation(), generation_d);
        let failure = PreviewError::Unsupported {
            key: "conversion.sample",
            reason: "fixture",
        };
        assert!(matches!(
            scheduler.deliver(job_d, Err(failure)),
            Delivery::Failed(_, _)
        ));
        assert_eq!(
            scheduler.state(),
            PreviewState::Error {
                generation: generation_d,
                error: failure
            }
        );
        assert_eq!(scheduler.canvas().unwrap().generation(), generation_b);

        // Abandoned work (a worker dropping its job) cannot leak a tracking slot.
        scheduler.edit(now);
        now += Duration::from_millis(120);
        let abandoned = scheduler.poll(now).unwrap();
        assert_eq!(scheduler.in_flight(), 1);
        drop(abandoned);
        assert_eq!(scheduler.in_flight(), 0);
        assert_eq!(scheduler.discarded(), 2);

        // Nothing in the storm changed the applied desktop settings.
        assert_eq!(desktop, desktop_before);
    }

    #[test]
    fn manual_refresh_waits_when_auto_update_is_off() {
        let mut scheduler =
            PreviewScheduler::new(PreviewPolicy::new(Duration::ZERO, false, 20, 1_000).unwrap());
        let generation = scheduler.edit(Duration::ZERO);
        assert!(scheduler.poll(Duration::from_secs(10)).is_none());
        scheduler.refresh(Duration::from_secs(10));
        assert_eq!(
            scheduler
                .poll(Duration::from_secs(10))
                .unwrap()
                .generation(),
            generation
        );
        scheduler.cancel_all();
        assert_eq!(scheduler.in_flight(), 0);
    }

    #[test]
    fn simulated_pointer_click_and_window_stay_inside_the_preview() {
        let mut interaction = SimulatedInteraction::new();
        assert_eq!(interaction.origin(), InteractionOrigin::PreviewSimulation);
        assert_eq!(interaction.notice(), SIMULATION_NOTICE);
        assert!(SIMULATION_NOTICE.contains("does not show"));

        let original = interaction.example_window();
        assert!(interaction.begin_drag(NormalizedPoint::new(20_000, 20_000)));
        interaction.move_cursor(NormalizedPoint::new(60_000, 60_000));
        interaction.end_drag();
        let moved = interaction.example_window();
        assert_ne!(moved, original);
        // Dragging clamps the rectangle inside the canvas.
        assert!(u32::from(moved.x_q16()) + u32::from(moved.width_q16()) <= u32::from(u16::MAX));
        assert!(!interaction.begin_drag(NormalizedPoint::new(0, 0)));

        interaction.move_cursor(NormalizedPoint::new(1_000, 1_000));
        interaction.click(0);
        let snapshots = interaction.snapshots();
        assert_eq!(
            snapshots.pointer_position(),
            Some(NormalizedPoint::new(1_000, 1_000))
        );
        assert_eq!(snapshots.pointer_buttons().map(<[_]>::len), Some(2));
        assert_eq!(snapshots.window_rectangles(), Some(&[moved][..]));
        assert_eq!(snapshots.battery_state(), None);

        // The simulated signals drive the shared scene engine exactly like approved host input.
        let parameters = SceneParameters::new(7, 1.0, 64, 60, true).unwrap();
        let dimensions = SceneDimensions::new(32, 16).unwrap();
        let scene_budget = SceneResourceBudget::default();
        let mut with_input = SceneRuntime::try_new(
            parameters,
            dimensions,
            ParticleFieldGenerator::default(),
            &scene_budget,
        )
        .unwrap();
        let mut without_input = SceneRuntime::try_new(
            parameters,
            dimensions,
            ParticleFieldGenerator::default(),
            &scene_budget,
        )
        .unwrap();
        for _ in 0..30 {
            with_input
                .advance(Duration::from_millis(17), &interaction.snapshots())
                .unwrap();
            without_input
                .advance(
                    Duration::from_millis(17),
                    &SimulatedInteractionless::snapshots(),
                )
                .unwrap();
        }
        assert_ne!(with_input.frame(), without_input.frame());
        interaction.clear_clicks();
        assert!(interaction.clicks().is_empty());
    }

    struct SimulatedInteractionless;

    impl SimulatedInteractionless {
        fn snapshots() -> ascii_scene::ApprovedSnapshots<'static> {
            ascii_scene::ApprovedSnapshots::empty()
        }
    }

    #[test]
    fn the_ui_model_cannot_reach_os_observation() {
        // Structural guarantee: no platform crate means no consent prompt, hook or window query.
        let manifest = include_str!("../Cargo.toml");
        let dependencies = manifest
            .split("[dependencies]")
            .nth(1)
            .expect("manifest lists dependencies");
        assert!(!dependencies.contains("ascii-platform"));
        for source in [
            include_str!("../src/simulation.rs"),
            include_str!("../src/preview.rs"),
            include_str!("../src/controls.rs"),
            include_str!("../src/compare.rs"),
        ] {
            for forbidden in [
                "ascii_platform",
                "windows_sys",
                "GetCursorPos",
                "SetWindowsHookEx",
                "EnumWindows",
            ] {
                assert!(
                    !source.contains(forbidden),
                    "UI model references {forbidden}"
                );
            }
        }
    }

    #[test]
    fn catalog_groups_basic_and_advanced_controls() {
        let registry = registry();
        let settings = effective(&registry, &[]);
        let capabilities: BTreeSet<String> =
            ["pointer-position", "pointer-buttons", "window-rectangles"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        let controls =
            build_controls(&registry, &settings, SourceKind::Raster, &capabilities).unwrap();
        assert_eq!(controls.len(), CONTROL_SPECS.len());

        assert_eq!(
            basic_panel(),
            vec![
                BasicItem::SourcePicker,
                BasicItem::PresetPicker,
                BasicItem::Control("color.mode"),
                BasicItem::Control("color.foreground"),
                BasicItem::Control("color.background"),
                BasicItem::Control("grid.columns"),
                BasicItem::Control("playback.speed"),
                BasicItem::Apply,
            ]
        );
        let advanced: BTreeSet<ControlGroup> = controls
            .iter()
            .filter(|control| control.spec.tier == ControlTier::Advanced)
            .map(|control| control.spec.group)
            .collect();
        for group in [
            ControlGroup::Sampling,
            ControlGroup::CalibratedDensity,
            ControlGroup::MatcherWeights,
            ControlGroup::Dithering,
            ControlGroup::TemporalStability,
            ControlGroup::Alpha,
            ControlGroup::FontMetrics,
            ControlGroup::Reaction,
            ControlGroup::Transitions,
            ControlGroup::NodeProperties,
        ] {
            assert!(
                advanced.contains(&group),
                "missing advanced group {group:?}"
            );
        }
        assert!(
            controls
                .iter()
                .all(|control| control.availability == Availability::Enabled)
        );
    }

    #[test]
    fn every_slider_has_entry_unit_bounds_reset_and_explanation() {
        let registry = registry();
        let settings = effective(
            &registry,
            &[("conversion.contrast", SettingValue::Number(2.0))],
        );
        let controls =
            build_controls(&registry, &settings, SourceKind::Raster, &BTreeSet::new()).unwrap();
        let mut sliders = 0;
        for control in controls.iter().filter(|control| control.input.is_slider()) {
            sliders += 1;
            let (min, max) = control.bounds().expect("sliders have bounds");
            assert!(min <= max);
            assert!(!control.help().is_empty());
            let _unit_label = control.unit().label();
            assert!(
                control.parse_entry(&min.to_string()).is_ok(),
                "{}",
                control.spec.key
            );
            assert!(
                control.parse_entry(&max.to_string()).is_ok(),
                "{}",
                control.spec.key
            );
            assert!(matches!(
                control.parse_entry(&(max + 1.0).to_string()),
                Err(EntryError::OutOfRange { .. })
            ));
            assert_eq!(control.parse_entry("abc"), Err(EntryError::NotANumber));
            assert_eq!(control.reset_value(), control.default);
            assert!(control.is_default());
            assert_eq!(control.explanation, EffectiveExplanation::Default);
            assert!(!control.explanation.to_string().is_empty());
        }
        assert!(sliders >= 20, "only {sliders} sliders");

        let columns = registry_control(&registry, "grid.columns", 64);
        assert!(!columns.is_default());
        assert_eq!(
            columns.explanation,
            EffectiveExplanation::Requested {
                source: SettingSource::Session
            }
        );
        assert_eq!(columns.unit().label(), "cells");
        assert_eq!(columns.parse_entry(" 64 "), Ok(SettingValue::Integer(64)));
        assert_eq!(columns.reset_value(), SettingValue::Integer(240));
        let toggle = controls
            .iter()
            .find(|control| control.spec.key == "charset.invert")
            .unwrap();
        assert_eq!(toggle.parse_entry("1"), Err(EntryError::NotNumeric));
    }

    fn registry_control(registry: &Registry, key: &str, columns: i64) -> ascii_ui::EditorControl {
        let settings = effective(
            registry,
            &[("grid.columns", SettingValue::Integer(columns))],
        );
        build_controls(registry, &settings, SourceKind::Raster, &BTreeSet::new())
            .unwrap()
            .into_iter()
            .find(|control| control.spec.key == key)
            .unwrap()
    }

    #[test]
    fn disabled_and_inapplicable_controls_keep_help_and_say_why() {
        let registry = registry();
        let settings = effective(&registry, &[]);
        let controls =
            build_controls(&registry, &settings, SourceKind::Raster, &BTreeSet::new()).unwrap();
        let pointer = controls
            .iter()
            .find(|control| control.spec.key == "interaction.pointer.strength")
            .unwrap();
        match &pointer.availability {
            Availability::Disabled { reason } => assert!(reason.contains("pointer-position")),
            other => panic!("pointer control should be disabled, got {other:?}"),
        }
        assert!(!pointer.help().is_empty());

        for (source, needle) in [
            (SourceKind::BakedVideo, "Baked video"),
            (SourceKind::Procedural, "procedural"),
        ] {
            let controls = build_controls(&registry, &settings, source, &BTreeSet::new()).unwrap();
            for control in &controls {
                let conversion_only =
                    control.spec.applicability == ascii_ui::Applicability::ConversionOnly;
                match (&control.availability, conversion_only) {
                    (Availability::NotApplicable { reason }, true) => {
                        assert!(reason.contains(needle), "{reason}");
                        assert!(!control.help().is_empty());
                    }
                    (Availability::NotApplicable { .. }, false) => {
                        panic!("{} is shared and must stay available", control.spec.key)
                    }
                    (_, true) => panic!("{} must explain inapplicability", control.spec.key),
                    _ => {}
                }
            }
            let density = controls
                .iter()
                .find(|control| control.spec.key == "grid.columns")
                .unwrap();
            assert_eq!(density.availability, Availability::Enabled);
        }
    }

    #[test]
    fn comparisons_keep_the_basis_fixed() {
        let registry = registry();
        let glyphs = glyph_table();
        let pixels = gradient_pixels();
        let plan = ConversionPlan::from_effective(&effective(
            &registry,
            &[("grid.columns", SettingValue::Integer(32))],
        ))
        .unwrap();
        let base = request(&pixels, &glyphs, plan, policy(16_384), true);

        let matchers = compare_matchers(
            &base,
            PreviewFidelity::FullQualityStill,
            &budget(),
            &resources(),
        )
        .unwrap();
        assert_eq!(matchers.density().matcher(), Matcher::Density);
        assert_eq!(matchers.structural().matcher(), Matcher::Structural);
        assert_eq!(matchers.density().basis(), matchers.structural().basis());
        assert_eq!(matchers.basis().time, base.time);
        assert_eq!(matchers.basis().seed, plan.seed);

        let original = OriginalAsciiComparison::new(matchers.density());
        assert_eq!(
            original.original_transform(),
            matchers.density().transform()
        );
        assert_eq!(original.basis().source_dimensions, (WIDTH, HEIGHT));

        let render = |plan: ConversionPlan, time: SceneTime| {
            render_preview(
                &PreviewRequest {
                    time,
                    ..request(&pixels, &glyphs, plan, policy(16_384), false)
                },
                &PreviewJob::detached(Generation::from_value(1), PreviewFidelity::FullQualityStill),
                &budget(),
                &resources(),
            )
            .unwrap()
        };
        // Before/after with only a color change is an honest comparison.
        let recolored = ConversionPlan::from_effective(&effective(
            &registry,
            &[
                ("grid.columns", SettingValue::Integer(32)),
                ("color.foreground", SettingValue::text("#ffffffff")),
            ],
        ))
        .unwrap();
        let pair =
            BeforeAfterComparison::new(render(plan, base.time), render(recolored, base.time))
                .unwrap();
        assert!(pair.changed_cells() > 0);
        // Different grid or time is refused with the differing fields named.
        let wider = ConversionPlan {
            columns: 40,
            ..plan
        };
        assert_eq!(
            BeforeAfterComparison::new(render(plan, base.time), render(wider, base.time))
                .unwrap_err(),
            ComparisonError::BasisMismatch(vec![BasisField::Grid])
        );
        let later = SceneTime {
            step_index: 43,
            pts_us: 1_433_333,
        };
        assert_eq!(
            BeforeAfterComparison::new(render(plan, base.time), render(plan, later)).unwrap_err(),
            ComparisonError::BasisMismatch(vec![BasisField::Time])
        );
        // Dithering would make density/structural differ in more than the matcher.
        let dithered = ConversionPlan::from_effective(&effective(
            &registry,
            &[
                ("grid.columns", SettingValue::Integer(32)),
                ("conversion.dither", SettingValue::text("ordered")),
            ],
        ))
        .unwrap();
        assert_eq!(
            compare_matchers(
                &request_with(&base, dithered),
                PreviewFidelity::FullQualityStill,
                &budget(),
                &resources()
            )
            .unwrap_err(),
            ComparisonError::DitherIncompatible
        );
    }

    #[test]
    fn inspector_reports_correct_fields_without_source_pixels() {
        let registry = registry();
        let glyphs = glyph_table();
        // Uniform mid-gray: every cell has the same known luminance.
        let pixels = vec![128_u8; (WIDTH * HEIGHT) as usize];
        let plan = ConversionPlan::from_effective(&effective(
            &registry,
            &[("grid.columns", SettingValue::Integer(32))],
        ))
        .unwrap();
        let base = request(&pixels, &glyphs, plan, policy(16_384), true);
        let job =
            PreviewJob::detached(Generation::from_value(9), PreviewFidelity::FullQualityStill);
        let frame = render_preview(&base, &job, &budget(), &resources()).unwrap();

        let expected_luminance = ascii_convert::decode_srgb(
            ascii_convert::EncodedSrgb::new(128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0).unwrap(),
        )
        .luminance()
        .value();
        let cell = inspect_cell(&frame, &glyphs, 3, 2).unwrap();
        let luminance = f64::from(cell.luminance.expect("inspector patches retained"));
        assert!((luminance - expected_luminance).abs() < 1e-4, "{luminance}");
        let MatchScore::DensityCoverage {
            target_coverage,
            glyph_coverage,
            error,
        } = cell.score
        else {
            panic!(
                "density frame reports a density score, got {:?}",
                cell.score
            );
        };
        let foreground = plan.foreground.luminance().value();
        let background = plan.background.luminance().value();
        let expected_target =
            ((expected_luminance - background) / (foreground - background)).clamp(0.0, 1.0);
        assert!((target_coverage - expected_target).abs() < 1e-4);
        // The chosen glyph is exactly the density matcher's choice for this target.
        assert_eq!(
            cell.glyph_slot,
            match_coverage(&glyphs, target_coverage).unwrap()
        );
        let record = &glyphs.glyphs()[cell.glyph_slot as usize];
        assert_eq!(cell.glyph, record.character());
        assert_eq!(glyph_coverage, f64::from(record.mean_coverage()));
        assert!((error - (glyph_coverage - target_coverage).abs()).abs() < 1e-12);
        let raw = frame.frame().cells()[2 * 32 + 3];
        assert_eq!(cell.foreground_srgba8, raw.fg_srgba8());
        assert_eq!(cell.background_srgba8, raw.bg_srgba8());

        // No structural score is claimed for density output, and vice versa.
        let structural = render_preview(
            &request_with(
                &base,
                ConversionPlan {
                    matcher: Matcher::Structural,
                    ..plan
                },
            ),
            &job,
            &budget(),
            &resources(),
        )
        .unwrap();
        let structural_cell = inspect_cell(&structural, &glyphs, 3, 2).unwrap();
        assert_eq!(structural_cell.score, MatchScore::StructuralNotExposed);
        assert_eq!(structural_cell.matcher, Matcher::Structural);

        let dithered = render_preview(
            &request_with(
                &base,
                ConversionPlan::from_effective(&effective(
                    &registry,
                    &[
                        ("grid.columns", SettingValue::Integer(32)),
                        ("conversion.dither", SettingValue::text("error-diffusion")),
                    ],
                ))
                .unwrap(),
            ),
            &job,
            &budget(),
            &resources(),
        )
        .unwrap();
        assert_eq!(
            inspect_cell(&dithered, &glyphs, 3, 2).unwrap().score,
            MatchScore::DitheredNotReported
        );
        assert_eq!(
            inspect_cell(&frame, &glyphs, 32, 0).unwrap_err(),
            InspectError::OutOfBounds
        );

        // Diagnostics carry no cell or patch payloads.
        let debug = format!("{frame:?} {cell:?}");
        assert!(!debug.contains("patches"), "{debug}");
        assert!(!debug.contains("cells"), "{debug}");
        assert!(!debug.contains("128, 128"), "{debug}");
    }

    #[test]
    fn unsupported_sampling_is_reported_not_approximated() {
        let registry = registry();
        let settings = effective(
            &registry,
            &[("conversion.sample", SettingValue::text("bilinear"))],
        );
        assert!(matches!(
            ConversionPlan::from_effective(&settings),
            Err(PreviewError::Unsupported {
                key: "conversion.sample",
                ..
            })
        ));
    }
}
