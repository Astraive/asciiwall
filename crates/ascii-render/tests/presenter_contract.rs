//! Portable RND-005 presenter-contract evidence: shared wallpaper/preview semantics, disclosed
//! reduced preview, refresh-independent pacing and the bounded shell bridge. These tests run on
//! the CPU only; they are not evidence for any native QML/GJS host, which remains unverified.
#[allow(dead_code)] // Shared fixture builders are used by different integration-test executables.
#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, GridSize,
};
use ascii_render::{
    BridgeCapabilities, BridgeEffects, BridgeError, BridgeTransport, FrameBridge, FrameRate,
    GLYPH_GRID_RECORD_BYTES, MAX_BRIDGE_PAYLOAD_BYTES, MAX_BRIDGE_QUEUE_DEPTH, MonotonicInstant,
    PresentFeedback, PresenterRoute, PreviewMode, RedrawDecision, RedrawReason, RedrawScheduler,
    ReducedPreviewLimits, RenderKey, RenderPlan, RenderPurpose, RenderQuality, VisualSettings,
    rasterize_static,
};
use ascii_scene::{
    ExportContext, ExportSignalTrack, MatrixRainConfig, MatrixRainGenerator, SceneDimensions,
    SceneParameters, SceneResourceBudget,
};

const REFRESH_144_HZ_NS: u64 = 6_944_444;
const SETTINGS_FINGERPRINT: [u8; 32] = [0x5a; 32];

fn budget() -> Budget {
    Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 20_000_000)
}

fn table() -> GlyphTable {
    let font = synthetic_font::synthetic_font(false);
    let config = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    build_glyph_table(
        &font,
        &repertoire,
        &config,
        &budget(),
        &CancellationToken::new(),
    )
    .expect("pinned synthetic font builds")
}

fn saved_settings(table: &GlyphTable, grid: GridSize, fps: u32) -> VisualSettings {
    VisualSettings::new(
        grid,
        0x0153,
        *table.fingerprint(),
        SETTINGS_FINGERPRINT,
        FrameRate::hz(fps).unwrap(),
    )
    .unwrap()
}

/// The shared engine path both wallpaper and preview use: the key alone selects the cells.
fn render(table: &GlyphTable, key: &RenderKey, generation: u64) -> AsciiFrame {
    assert_eq!(&key.font_identity, table.fingerprint());
    let parameters = SceneParameters::new(key.seed, 1.0, 0, 20, true).unwrap();
    let config = MatrixRainConfig::from_hex_rgba(0.2, 0.5, 20, "#129a35ff").unwrap();
    let exported = ExportContext::new(
        parameters,
        0,
        key.settings_fingerprint,
        key.font_identity,
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        SceneDimensions::new(key.grid.columns(), key.grid.rows()).unwrap(),
        key.step_index,
        &SceneResourceBudget::default(),
        MatrixRainGenerator::new("matrix", config, table),
    )
    .unwrap();
    let metadata = FrameMetadata::new(
        GlyphTableId::new(*table.fingerprint()),
        key.step_index,
        generation,
        0,
        50_000,
    );
    exported
        .render_ascii_frame(metadata, &budget(), &CancellationToken::new())
        .unwrap()
}

fn opaque_frame(table: &GlyphTable, size: GridSize, generation: u64) -> AsciiFrame {
    let glyphs = table.glyphs().len() as u64;
    let cells = (0..size.cell_count())
        .map(|index| {
            AsciiCell::new(
                (index % glyphs) as u32,
                [220, 180, 40, 255],
                [20, 60, 100, 255],
            )
        })
        .collect();
    let metadata = FrameMetadata::new(
        GlyphTableId::new(*table.fingerprint()),
        generation,
        generation,
        0,
        0,
    );
    AsciiFrame::try_new(
        size,
        metadata,
        cells,
        glyphs as u32,
        &budget(),
        &CancellationToken::new(),
    )
    .unwrap()
}

#[test]
fn wallpaper_and_final_preview_share_cells_and_static_raster() {
    let table = table();
    let saved = saved_settings(&table, GridSize::new(32, 16), 20);
    let wallpaper = RenderPlan::wallpaper(&saved);
    let final_preview = RenderPlan::preview(&saved, PreviewMode::Final);
    let roomy = ReducedPreviewLimits::new(1_000_000, FrameRate::hz(60).unwrap()).unwrap();
    let responsive_fit = RenderPlan::preview(&saved, PreviewMode::Responsive(roomy));

    assert_eq!(wallpaper.purpose(), RenderPurpose::Wallpaper);
    assert_eq!(wallpaper.disclosure(), None);
    assert_eq!(final_preview.purpose(), RenderPurpose::Preview);
    for plan in [final_preview, responsive_fit] {
        assert_eq!(plan.quality(), RenderQuality::Final);
        assert!(!plan.disclosure().unwrap().is_reduced());
        assert_eq!(plan.effective(), saved);
    }

    let token = CancellationToken::new();
    for step in [0, 1, 37, 600] {
        let key = wallpaper.render_key(step);
        assert_eq!(final_preview.render_key(step), key);
        assert_eq!(responsive_fit.render_key(step), key);
        let wallpaper_frame = render(&table, &key, 1);
        let preview_frame = render(&table, &final_preview.render_key(step), 1);
        assert_eq!(wallpaper_frame.size(), saved.grid());
        assert_eq!(
            wallpaper_frame.cells(),
            preview_frame.cells(),
            "step {step}: identical final-quality inputs produce identical cells"
        );
        let wallpaper_pixels = rasterize_static(&wallpaper_frame, &table, &budget(), &token)
            .expect("static fallback rasterizes the wallpaper frame");
        let preview_pixels = rasterize_static(&preview_frame, &table, &budget(), &token).unwrap();
        assert_eq!(wallpaper_pixels.width(), 32 * table.cell_width());
        assert_eq!(wallpaper_pixels.height(), 16 * table.cell_height());
        assert_eq!(
            wallpaper_pixels, preview_pixels,
            "step {step}: the shared presenter contract yields identical static pixels"
        );
    }
    assert_ne!(
        render(&table, &wallpaper.render_key(0), 1).cells(),
        render(&table, &wallpaper.render_key(600), 1).cells(),
        "fixture actually animates, so equality above is not vacuous"
    );
}

#[test]
fn reduced_preview_discloses_effective_quality_and_final_preview_clears_it() {
    let table = table();
    let saved = saved_settings(&table, GridSize::new(240, 68), 60);
    let before = saved;
    let limits = ReducedPreviewLimits::new(4_000, FrameRate::hz(20).unwrap()).unwrap();

    let reduced = RenderPlan::preview(&saved, PreviewMode::Responsive(limits));
    let disclosure = reduced.disclosure().unwrap();
    assert_eq!(reduced.quality(), RenderQuality::Reduced);
    assert!(disclosure.is_reduced());
    assert_eq!(disclosure.saved_grid(), GridSize::new(240, 68));
    assert_eq!(disclosure.effective_grid(), GridSize::new(118, 33));
    assert!(disclosure.effective_grid().cell_count() <= limits.max_cells());
    assert_eq!(disclosure.saved_fps(), FrameRate::hz(60).unwrap());
    assert_eq!(disclosure.effective_fps(), FrameRate::hz(20).unwrap());
    let reduced_frame = render(&table, &reduced.render_key(5), 1);
    assert_eq!(reduced_frame.size(), disclosure.effective_grid());
    assert_eq!(
        saved, before,
        "planning a preview cannot mutate saved quality"
    );

    let final_preview = RenderPlan::preview(&saved, PreviewMode::Final);
    let cleared = final_preview.disclosure().unwrap();
    assert_eq!(final_preview.quality(), RenderQuality::Final);
    assert!(!cleared.is_reduced());
    assert_eq!(cleared.effective_grid(), cleared.saved_grid());
    assert_eq!(cleared.effective_fps(), cleared.saved_fps());
    let wallpaper = RenderPlan::wallpaper(&saved);
    assert_eq!(final_preview.render_key(5), wallpaper.render_key(5));
    assert_eq!(
        render(&table, &final_preview.render_key(5), 1).cells(),
        render(&table, &wallpaper.render_key(5), 1).cells()
    );
    assert_eq!(saved, before);

    // A frame-rate-only reduction is still disclosed.
    let small = saved_settings(&table, GridSize::new(16, 8), 60);
    let fps_only = RenderPlan::preview(&small, PreviewMode::Responsive(limits));
    assert_eq!(fps_only.quality(), RenderQuality::Reduced);
    assert_eq!(
        fps_only.disclosure().unwrap().effective_grid(),
        small.grid()
    );
    assert!(ReducedPreviewLimits::new(0, FrameRate::hz(20).unwrap()).is_err());
}

/// Drives a scheduler from simulated 144 Hz refresh callbacks for `refreshes` refreshes.
fn drive_refreshes(scheduler: &mut RedrawScheduler, start: u64, refreshes: u64) -> Vec<u64> {
    let mut redraw_times = Vec::new();
    for tick in 0..refreshes {
        let now = start + tick * REFRESH_144_HZ_NS;
        if let RedrawDecision::Redraw(_) = scheduler
            .on_display_refresh(MonotonicInstant::from_nanos(now))
            .unwrap()
        {
            redraw_times.push(now);
        }
    }
    redraw_times
}

#[test]
fn twenty_fps_scene_on_144_hz_output_redraws_on_deadlines_not_refreshes() {
    let rate = FrameRate::hz(20).unwrap();
    for feedback in [false, true] {
        let mut scheduler = RedrawScheduler::new(rate, PresenterRoute::NativeSurface, true);
        if feedback {
            scheduler.on_present_feedback(PresentFeedback {
                presented_at: MonotonicInstant::from_nanos(0),
                refresh_interval_ns: Some(REFRESH_144_HZ_NS),
            });
        }
        // Ten seconds of 144 Hz refresh callbacks.
        let redraws = drive_refreshes(&mut scheduler, 0, 1_440);
        let stats = scheduler.stats();
        assert_eq!(stats.refresh_callbacks, 1_440);
        assert_eq!(stats.invalidation_redraws, 1, "only the initial frame");
        // Deadlines at 50 ms, 100 ms, ... 9.95 s fall inside the 9.993 s of callbacks.
        assert_eq!(
            stats.deadline_redraws, 199,
            "feedback={feedback}: exactly 20 redraws/s, not 144"
        );
        assert_eq!(
            stats.refresh_callbacks_without_redraw,
            1_440 - stats.redraws()
        );
        // Redraws land on the first refresh at or after each deadline: individual gaps are
        // quantized to whole refreshes, but never shorter than one period minus one refresh,
        // and the deadline grid itself never drifts.
        for pair in redraws.windows(2) {
            assert!(
                pair[1] - pair[0] + REFRESH_144_HZ_NS > rate.period_ns(),
                "feedback={feedback}: redraws {pair:?} closer than the 20 FPS period allows"
            );
        }
        for (index, time) in redraws.iter().enumerate().skip(1) {
            let ideal = index as u64 * rate.period_ns();
            assert!(
                *time >= ideal && *time < ideal + REFRESH_144_HZ_NS,
                "feedback={feedback}: redraw {index} at {time} drifted from deadline {ideal}"
            );
        }
        assert_eq!(stats.skipped_deadlines, 0);

        // An unchanged static scene stops redrawing entirely.
        scheduler.set_animating(false, PresenterRoute::NativeSurface);
        let start = 1_440 * REFRESH_144_HZ_NS;
        assert_eq!(
            scheduler.poll(MonotonicInstant::from_nanos(start)).unwrap(),
            RedrawDecision::Idle
        );
        assert_eq!(scheduler.next_wakeup(), None, "host blocks on events");
        let before = scheduler.stats().redraws();
        assert!(drive_refreshes(&mut scheduler, start, 144).is_empty());
        assert_eq!(scheduler.stats().redraws(), before);

        // An invalidation produces exactly one redraw, then idles again.
        scheduler.invalidate();
        let later = MonotonicInstant::from_nanos(start + 145 * REFRESH_144_HZ_NS);
        assert!(
            scheduler.next_wakeup().is_some(),
            "a pending invalidation wakes the host"
        );
        assert_eq!(
            scheduler.poll(later).unwrap(),
            RedrawDecision::Redraw(RedrawReason::Invalidated)
        );
        assert_eq!(scheduler.poll(later).unwrap(), RedrawDecision::Idle);
    }
}

#[test]
fn late_host_skips_missed_deadlines_and_static_fallback_never_animates() {
    let rate = FrameRate::hz(20).unwrap();
    let mut scheduler = RedrawScheduler::new(rate, PresenterRoute::NativeSurface, true);
    scheduler.poll(MonotonicInstant::from_nanos(0)).unwrap();
    // The host was suspended for one second: one redraw, not a burst of twenty.
    let resumed = MonotonicInstant::from_nanos(1_000_000_000);
    assert_eq!(
        scheduler.poll(resumed).unwrap(),
        RedrawDecision::Redraw(RedrawReason::Deadline)
    );
    assert!(matches!(
        scheduler.poll(resumed).unwrap(),
        RedrawDecision::WaitUntil(_)
    ));
    assert_eq!(scheduler.stats().deadline_redraws, 1);
    assert_eq!(scheduler.stats().skipped_deadlines, 19);

    let mut fallback = RedrawScheduler::new(rate, PresenterRoute::StaticCpuFallback, true);
    assert!(!fallback.is_animating());
    assert_eq!(
        fallback.poll(MonotonicInstant::from_nanos(0)).unwrap(),
        RedrawDecision::Redraw(RedrawReason::Invalidated)
    );
    assert!(drive_refreshes(&mut fallback, REFRESH_144_HZ_NS, 1_440).is_empty());
    assert_eq!(fallback.next_wakeup(), None);
}

fn glyph_caps(depth: u8, effects: BridgeEffects) -> BridgeCapabilities {
    BridgeCapabilities {
        transport: BridgeTransport::GlyphGrid,
        max_width: 32,
        max_height: 16,
        max_payload_bytes: 32 * 16 * GLYPH_GRID_RECORD_BYTES,
        max_queue_depth: depth,
        supported_effects: effects,
    }
}

#[test]
fn missing_or_invalid_bridge_capability_reports_unsupported() {
    assert_eq!(
        FrameBridge::negotiate(None).unwrap_err(),
        BridgeError::Unsupported
    );
    for broken in [
        BridgeCapabilities {
            max_width: 0,
            ..glyph_caps(2, BridgeEffects::NONE)
        },
        BridgeCapabilities {
            max_payload_bytes: 0,
            ..glyph_caps(2, BridgeEffects::NONE)
        },
        glyph_caps(0, BridgeEffects::NONE),
    ] {
        assert_eq!(
            FrameBridge::negotiate(Some(broken)).unwrap_err(),
            BridgeError::InvalidCapabilities
        );
    }
    let clamped = FrameBridge::negotiate(Some(BridgeCapabilities {
        max_payload_bytes: u64::MAX,
        max_queue_depth: u8::MAX,
        ..glyph_caps(2, BridgeEffects::NONE)
    }))
    .unwrap();
    assert_eq!(
        clamped.capabilities().max_payload_bytes,
        MAX_BRIDGE_PAYLOAD_BYTES
    );
    assert_eq!(
        clamped.capabilities().max_queue_depth,
        MAX_BRIDGE_QUEUE_DEPTH
    );
}

#[test]
fn glyph_grid_bridge_rejects_oversized_and_stale_frames_with_bounded_accounting() {
    let table = table();
    let depth = 2;
    let mut bridge = FrameBridge::negotiate(Some(glyph_caps(depth, BridgeEffects::TRANSPARENCY)))
        .expect("glyph-grid bridge negotiates");
    let size = GridSize::new(32, 16);
    let payload = size.cell_count() * GLYPH_GRID_RECORD_BYTES;

    // Accepted frames are copied once each; the queue never exceeds the negotiated depth.
    for generation in 1..=6 {
        let frame = opaque_frame(&table, size, generation);
        let report = bridge
            .submit_glyph_grid(&frame, BridgeEffects::TRANSPARENCY)
            .unwrap();
        assert_eq!(report.copied_bytes, payload);
        assert!(report.unsupported_effects.is_empty());
        assert!(bridge.queue_depth() <= usize::from(depth));
    }
    let stats = bridge.stats();
    assert_eq!(stats.accepted, 6);
    assert_eq!(stats.copies, 6);
    assert_eq!(stats.copied_bytes, 6 * payload);
    assert_eq!(stats.superseded, 4);
    assert_eq!(stats.peak_queue_depth, depth);
    assert!(
        stats.peak_buffer_bytes <= (u64::from(depth) + 1) * payload,
        "retained buffers stay within depth + 1 payloads: {stats:?}"
    );
    assert!(!stats.zero_copy());

    // The host receives the newest frames in order with the shared glyph table identity.
    let first = bridge.take_next().unwrap();
    assert_eq!(first.generation(), 5);
    assert_eq!(first.transport(), BridgeTransport::GlyphGrid);
    assert_eq!((first.width(), first.height()), (32, 16));
    assert_eq!(first.glyph_table_id(), Some(*table.fingerprint()));
    let reference = opaque_frame(&table, size, 5);
    let record = &first.payload()[..16];
    assert_eq!(
        u32::from_le_bytes(record[..4].try_into().unwrap()),
        reference.cells()[0].glyph()
    );
    assert_eq!(&record[4..8], &reference.cells()[0].fg_srgba8());
    assert_eq!(&record[8..12], &reference.cells()[0].bg_srgba8());
    bridge.recycle(first);
    assert_eq!(bridge.take_next().unwrap().generation(), 6);
    assert_eq!(bridge.take_next(), None);

    // Stale generations are refused without copying.
    let before = bridge.stats();
    for generation in [6, 3] {
        assert_eq!(
            bridge
                .submit_glyph_grid(&opaque_frame(&table, size, generation), BridgeEffects::NONE)
                .unwrap_err(),
            BridgeError::Stale {
                generation,
                latest: 6
            }
        );
    }
    // Oversized frames are refused before any copy or allocation.
    let wide = opaque_frame(&table, GridSize::new(33, 16), 7);
    assert!(matches!(
        bridge.submit_glyph_grid(&wide, BridgeEffects::NONE),
        Err(BridgeError::Oversized { width: 33, .. })
    ));
    assert!(matches!(
        bridge.submit_rgba8(1, 1, 8, &[0; 4], BridgeEffects::NONE),
        Err(BridgeError::TransportMismatch)
    ));
    let after = bridge.stats();
    assert_eq!(after.rejected_stale, before.rejected_stale + 2);
    assert_eq!(after.rejected_oversized, before.rejected_oversized + 1);
    assert_eq!(after.rejected_other, before.rejected_other + 1);
    assert_eq!(
        (after.copies, after.copied_bytes, after.accepted),
        (before.copies, before.copied_bytes, before.accepted)
    );
    assert_eq!(bridge.queue_depth(), 0);

    // Unsupported effects are reported, and the frame is delivered without them.
    let report = bridge
        .submit_glyph_grid(
            &opaque_frame(&table, size, 9),
            BridgeEffects::LINEAR_SAMPLING.union(BridgeEffects::TRANSPARENCY),
        )
        .unwrap();
    assert_eq!(report.unsupported_effects, BridgeEffects::LINEAR_SAMPLING);
    assert_eq!(bridge.stats().degraded_frames, 1);
}

#[test]
fn offscreen_bridge_carries_static_raster_and_rejects_malformed_or_oversized_frames() {
    let table = table();
    let token = CancellationToken::new();
    let frame = opaque_frame(&table, GridSize::new(4, 2), 1);
    let raster = rasterize_static(&frame, &table, &budget(), &token).unwrap();
    let bytes = u64::from(raster.width()) * u64::from(raster.height()) * 4;
    let mut png = Vec::new();
    raster.write_png(&mut png, &token).unwrap();
    assert!(png.starts_with(b"\x89PNG"));

    let mut bridge = FrameBridge::negotiate(Some(BridgeCapabilities {
        transport: BridgeTransport::OffscreenRgba8,
        max_width: raster.width(),
        max_height: raster.height(),
        max_payload_bytes: bytes,
        max_queue_depth: 1,
        supported_effects: BridgeEffects::NONE,
    }))
    .unwrap();
    let report = bridge
        .submit_rgba8(
            raster.width(),
            raster.height(),
            1,
            raster.pixels(),
            BridgeEffects::ANIMATION,
        )
        .unwrap();
    assert_eq!(report.copied_bytes, bytes);
    assert_eq!(report.unsupported_effects, BridgeEffects::ANIMATION);
    let delivered = bridge.take_next().unwrap();
    assert_eq!(delivered.payload(), raster.pixels());
    assert_eq!(delivered.glyph_table_id(), None);

    assert_eq!(
        bridge
            .submit_rgba8(
                raster.width(),
                raster.height(),
                2,
                &[0; 4],
                BridgeEffects::NONE
            )
            .unwrap_err(),
        BridgeError::Malformed
    );
    assert!(matches!(
        bridge.submit_rgba8(
            raster.width() + 1,
            raster.height(),
            3,
            &[],
            BridgeEffects::NONE
        ),
        Err(BridgeError::Oversized { .. })
    ));
    assert_eq!(
        bridge
            .submit_rgba8(u32::MAX, u32::MAX, 4, &[], BridgeEffects::NONE)
            .unwrap_err(),
        BridgeError::SizeOverflow,
        "checked size arithmetic fails before any allocation"
    );
    assert!(matches!(
        bridge.submit_rgba8(u32::MAX, 1, 5, &[], BridgeEffects::NONE),
        Err(BridgeError::Oversized {
            width: u32::MAX,
            height: 1,
            ..
        })
    ));
    assert_eq!(bridge.stats().copies, 1);
}

#[test]
fn static_raster_is_budgeted_before_allocation() {
    let table = table();
    let frame = opaque_frame(&table, GridSize::new(4, 2), 1);
    let token = CancellationToken::new();
    let needed = u64::from(4 * table.cell_width()) * u64::from(2 * table.cell_height()) * 4;
    let tight = Budget::new(32 * 1024 * 1024, needed - 1, 20_000_000);
    assert_eq!(
        rasterize_static(&frame, &table, &tight, &token).unwrap_err(),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
    token.cancel();
    assert_eq!(
        rasterize_static(&frame, &table, &budget(), &token).unwrap_err(),
        Error::Cancelled
    );
}
