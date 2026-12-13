//! MON-002 fixtures: exact timeline/grid/fit behavior for all four assignment modes, unplug
//! policy, sharing compatibility, aggregate budgets and per-output bounded pacing.
//!
//! All outputs, clocks and GPU adapters are synthetic; no native display is touched.

use ascii_core::{Generation, MonitorId};
use ascii_runtime::output_modes::{
    AggregateBudget, AssignmentMode, BudgetResource, ClockSharing, CostModel, FitPolicy,
    FontMetrics, GpuAdapterId, GpuAllocationKind, GridDims, MissingOutputPolicy, ModeClock,
    ModeKind, OutputDescriptor, OutputGroup, OutputModeError, OutputPacer, PixelRect,
    PresentationRole, ResourceDemand, ResourceLedger, SceneSpec, SharingPlan, Window,
};

const SECOND: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;
const ATLAS: u64 = 65_536;

fn monitor(byte: u8) -> MonitorId {
    let mut bytes = [0_u8; 16];
    bytes[0] = byte;
    MonitorId::new(bytes).expect("non-zero monitor id")
}

fn generation(value: u64) -> Generation {
    Generation::from_value(value)
}

fn font() -> FontMetrics {
    FontMetrics::new(7, 8, 16, ATLAS).expect("font")
}

fn scene(source: u64, settings: u64, size: (u32, u32), fit: FitPolicy) -> SceneSpec {
    SceneSpec::new(source, settings, font(), size, 10 * SECOND, fit).expect("scene")
}

fn output(id: u8, rect: (i32, i32, u32, u32), millihertz: u32, gpu: u64) -> OutputDescriptor {
    OutputDescriptor::new(
        monitor(id),
        PixelRect::new(rect.0, rect.1, rect.2, rect.3).expect("rect"),
        millihertz,
        GpuAdapterId::new(gpu),
    )
    .expect("descriptor")
}

/// 1920x1080 at 60 Hz on adapter 1.
fn wide() -> OutputDescriptor {
    output(1, (0, 0, 1920, 1080), 60_000, 1)
}

/// 1280x1024 at 50 Hz on adapter 2, right of `wide`.
fn square() -> OutputDescriptor {
    output(2, (1920, 0, 1280, 1024), 50_000, 2)
}

fn content(
    plan: &ascii_runtime::output_modes::AssignmentPlan,
    id: u8,
) -> ascii_runtime::output_modes::OutputContent {
    plan.output(monitor(id))
        .expect("planned output")
        .content
        .expect("content")
}

#[test]
fn independent_mode_keeps_scene_grid_and_timeline_per_output() {
    let group = OutputGroup::new(AssignmentMode::Independent(vec![
        (monitor(1), scene(10, 1, (1920, 1080), FitPolicy::Letterbox)),
        (monitor(2), scene(20, 2, (1920, 1080), FitPolicy::Crop)),
    ]))
    .unwrap();
    let plan = group.plan(&[wide(), square()], generation(1)).unwrap();
    assert_eq!(plan.mode, ModeKind::Independent);
    assert!(plan.missing.is_empty());

    let a = content(&plan, 1);
    assert_eq!(a.surface, Window::new(0, 0, 1920, 1080));
    assert_eq!(a.scene, Window::new(0, 0, 1920, 1080));
    assert_eq!(
        a.grid,
        GridDims {
            columns: 240,
            rows: 67
        }
    );
    // Crop on 5:4: full surface, centered 1350x1080 scene window.
    let b = content(&plan, 2);
    assert_eq!(b.surface, Window::new(0, 0, 1280, 1024));
    assert_eq!(b.scene, Window::new(285, 0, 1350, 1080));
    assert_eq!(
        b.grid,
        GridDims {
            columns: 160,
            rows: 64
        }
    );
    let bindings: Vec<_> = plan.outputs.iter().map(|o| o.clock).collect();
    assert_ne!(bindings[0].timeline, bindings[1].timeline);
    assert!(bindings.iter().all(|b| b.sharing == ClockSharing::Own));

    // Pausing one output's timeline leaves the other advancing.
    let mut clock = ModeClock::new(&group, 0);
    assert_eq!(clock.pause(monitor(1), SECOND).unwrap(), vec![monitor(1)]);
    assert_eq!(clock.position(monitor(1), 3 * SECOND).unwrap(), SECOND);
    assert_eq!(clock.position(monitor(2), 3 * SECOND).unwrap(), 3 * SECOND);
    assert_eq!(
        clock.seek(monitor(2), 3 * SECOND, 500 * MS).unwrap(),
        vec![monitor(2)]
    );
    assert_eq!(clock.position(monitor(2), 4 * SECOND).unwrap(), 1500 * MS);
    assert_eq!(clock.position(monitor(1), 4 * SECOND).unwrap(), SECOND);
    assert_eq!(
        clock.position(monitor(1), 0),
        Err(OutputModeError::NonMonotonicTime)
    );
    assert_eq!(
        clock.position(monitor(9), 4 * SECOND),
        Err(OutputModeError::UnknownOutput)
    );
}

#[test]
fn mirror_mode_shares_time_but_fits_each_output_independently() {
    let mirror = |fit| {
        OutputGroup::new(AssignmentMode::Mirror {
            scene: scene(10, 1, (1920, 1080), fit),
            outputs: vec![monitor(1), monitor(2)],
        })
        .unwrap()
    };

    let letterbox = mirror(FitPolicy::Letterbox)
        .plan(&[wide(), square()], generation(1))
        .unwrap();
    assert_eq!(
        content(&letterbox, 2),
        ascii_runtime::output_modes::OutputContent {
            surface: Window::new(0, 152, 1280, 720),
            scene: Window::new(0, 0, 1920, 1080),
            grid: GridDims {
                columns: 160,
                rows: 45
            },
        }
    );
    assert_eq!(
        content(&letterbox, 1).grid,
        GridDims {
            columns: 240,
            rows: 67
        }
    );

    let crop = mirror(FitPolicy::Crop)
        .plan(&[wide(), square()], generation(1))
        .unwrap();
    assert_eq!(content(&crop, 2).scene, Window::new(285, 0, 1350, 1080));
    assert_eq!(content(&crop, 2).surface, Window::new(0, 0, 1280, 1024));

    let stretch = mirror(FitPolicy::Stretch)
        .plan(&[wide(), square()], generation(1))
        .unwrap();
    assert_eq!(content(&stretch, 2).scene, Window::new(0, 0, 1920, 1080));
    assert_eq!(content(&stretch, 2).surface, Window::new(0, 0, 1280, 1024));

    let bindings: Vec<_> = letterbox.outputs.iter().map(|o| o.clock).collect();
    assert_eq!(bindings[0], bindings[1]);
    assert_eq!(bindings[0].sharing, ClockSharing::SharedTimeline);

    // A pause through either member pauses both; positions stay identical.
    let mut clock = ModeClock::new(&mirror(FitPolicy::Letterbox), 0);
    assert_eq!(
        clock.pause(monitor(2), 2 * SECOND).unwrap(),
        vec![monitor(1), monitor(2)]
    );
    assert_eq!(clock.position(monitor(1), 5 * SECOND).unwrap(), 2 * SECOND);
    assert_eq!(clock.position(monitor(2), 5 * SECOND).unwrap(), 2 * SECOND);
    clock.resume(monitor(1), 5 * SECOND).unwrap();
    // Loops modulo the 10 s scene duration.
    assert_eq!(clock.position(monitor(2), 14 * SECOND).unwrap(), SECOND);
}

fn span_group(policy: MissingOutputPolicy) -> OutputGroup {
    OutputGroup::new(AssignmentMode::Span {
        scene: scene(10, 1, (8080, 2160), FitPolicy::Letterbox),
        outputs: vec![monitor(1), monitor(3)],
        virtual_rect: PixelRect::new(-1920, 0, 4040, 1080).unwrap(),
        missing: policy,
    })
    .unwrap()
}

/// Left output with a negative origin, then a 200 px gap, then the right output.
fn span_outputs() -> [OutputDescriptor; 2] {
    [
        output(1, (-1920, 0, 1920, 1080), 60_000, 1),
        output(3, (200, 0, 1920, 1080), 144_000, 1),
    ]
}

#[test]
fn span_mode_maps_virtual_rect_with_gap_and_negative_origin() {
    let plan = span_group(MissingOutputPolicy::KeepLayout)
        .plan(&span_outputs(), generation(1))
        .unwrap();
    let preview = plan.span.expect("span preview");
    assert_eq!(
        preview.virtual_rect,
        PixelRect::new(-1920, 0, 4040, 1080).unwrap()
    );
    assert_eq!(
        preview.scene_content,
        PixelRect::new(-1920, 0, 4040, 1080).unwrap()
    );
    assert_eq!(preview.visible_scene, Window::new(0, 0, 8080, 2160));
    // The 200x1080 gap is part of the scene but shown nowhere.
    assert_eq!(preview.uncovered_pixels, 200 * 1080);

    let left = content(&plan, 1);
    assert_eq!(left.surface, Window::new(0, 0, 1920, 1080));
    assert_eq!(left.scene, Window::new(0, 0, 3840, 2160));
    let right = content(&plan, 3);
    assert_eq!(right.surface, Window::new(0, 0, 1920, 1080));
    assert_eq!(right.scene, Window::new(4240, 0, 3840, 2160));
    assert_eq!(left.grid, right.grid);

    // Span members share one timeline.
    let mut clock = ModeClock::new(&span_group(MissingOutputPolicy::KeepLayout), 0);
    clock.seek(monitor(3), SECOND, 4 * SECOND).unwrap();
    assert_eq!(clock.position(monitor(1), 2 * SECOND).unwrap(), 5 * SECOND);

    // Overlapping span outputs are rejected.
    let overlapping = [
        output(1, (-1920, 0, 1920, 1080), 60_000, 1),
        output(3, (-100, 0, 1920, 1080), 60_000, 1),
    ];
    assert_eq!(
        span_group(MissingOutputPolicy::KeepLayout).plan(&overlapping, generation(1)),
        Err(OutputModeError::OverlappingOutputs)
    );
}

#[test]
fn span_letterbox_leaves_bars_outside_scene_content() {
    let group = OutputGroup::new(AssignmentMode::Span {
        scene: scene(10, 1, (1920, 1080), FitPolicy::Letterbox),
        outputs: vec![monitor(1), monitor(3)],
        virtual_rect: PixelRect::new(-1920, 0, 4040, 1080).unwrap(),
        missing: MissingOutputPolicy::KeepLayout,
    })
    .unwrap();
    let plan = group.plan(&span_outputs(), generation(1)).unwrap();
    let preview = plan.span.unwrap();
    // 1920x1080 fitted into 4040x1080 is pillarboxed: left = (4040 - 1920) / 2 = 1060.
    assert_eq!(
        preview.scene_content,
        PixelRect::new(-860, 0, 1920, 1080).unwrap()
    );
    assert_eq!(content(&plan, 1).surface, Window::new(1060, 0, 860, 1080));
    assert_eq!(content(&plan, 1).scene, Window::new(0, 0, 860, 1080));
    assert_eq!(content(&plan, 3).surface, Window::new(0, 0, 860, 1080));
    assert_eq!(content(&plan, 3).scene, Window::new(1060, 0, 860, 1080));
    assert_eq!(preview.uncovered_pixels, 200 * 1080);
}

#[test]
fn unplugged_span_output_never_stretches_unless_refit_was_selected() {
    let present = [span_outputs()[0]];

    let keep = span_group(MissingOutputPolicy::KeepLayout)
        .plan(&present, generation(2))
        .unwrap();
    assert_eq!(keep.missing, vec![monitor(3)]);
    assert!(!keep.suspended);
    assert_eq!(content(&keep, 1).scene, Window::new(0, 0, 3840, 2160));
    assert_eq!(content(&keep, 1).surface, Window::new(0, 0, 1920, 1080));
    assert_eq!(keep.span.unwrap().uncovered_pixels, 2120 * 1080);

    let refit = span_group(MissingOutputPolicy::RefitToRemaining)
        .plan(&present, generation(2))
        .unwrap();
    let preview = refit.span.unwrap();
    assert_eq!(
        preview.virtual_rect,
        PixelRect::new(-1920, 0, 1920, 1080).unwrap()
    );
    // Explicit refit letterboxes the whole scene into the remaining output.
    let left = content(&refit, 1);
    assert_eq!(left.surface, Window::new(0, 283, 1920, 513));
    assert_eq!(left.scene, Window::new(0, 0, 8080, 2160));
    assert_eq!(
        left.grid,
        GridDims {
            columns: 240,
            rows: 32
        }
    );

    let suspend = span_group(MissingOutputPolicy::SuspendGroup)
        .plan(&present, generation(2))
        .unwrap();
    assert!(suspend.suspended);
    assert_eq!(suspend.output(monitor(1)).unwrap().content, None);
    assert!(
        SharingPlan::from_plan(&suspend, CostModel::default())
            .decode
            .is_empty()
    );

    // Non-span modes keep the remaining outputs unchanged on unplug.
    let mirror = OutputGroup::new(AssignmentMode::Mirror {
        scene: scene(10, 1, (1920, 1080), FitPolicy::Letterbox),
        outputs: vec![monitor(1), monitor(2)],
    })
    .unwrap();
    let both = mirror.plan(&[wide(), square()], generation(1)).unwrap();
    let one = mirror.plan(&[wide()], generation(2)).unwrap();
    assert_eq!(one.missing, vec![monitor(2)]);
    assert_eq!(content(&one, 1), content(&both, 1));
}

#[test]
fn synchronized_mode_shares_phase_only() {
    let make = |duration| {
        SceneSpec::new(10, 1, font(), (1920, 1080), duration, FitPolicy::Letterbox).unwrap()
    };
    let group = OutputGroup::new(AssignmentMode::Synchronized(vec![
        (monitor(1), make(3 * SECOND)),
        (monitor(2), make(5 * SECOND)),
    ]))
    .unwrap();
    let plan = group.plan(&[wide(), square()], generation(1)).unwrap();
    let bindings: Vec<_> = plan.outputs.iter().map(|o| o.clock).collect();
    assert!(
        bindings
            .iter()
            .all(|b| b.sharing == ClockSharing::SharedPhase)
    );
    assert_ne!(bindings[0].timeline, bindings[1].timeline);

    let mut clock = ModeClock::new(&group, 0);
    assert_eq!(clock.position(monitor(1), 7 * SECOND).unwrap(), SECOND);
    assert_eq!(clock.position(monitor(2), 7 * SECOND).unwrap(), 2 * SECOND);
    assert_eq!(
        clock.pause(monitor(1), 7 * SECOND).unwrap(),
        vec![monitor(1), monitor(2)]
    );
    assert_eq!(clock.position(monitor(2), 9 * SECOND).unwrap(), 2 * SECOND);

    // Same source but phase-only sharing: decode stays per output.
    let sharing = SharingPlan::from_plan(&plan, CostModel::default());
    assert_eq!(sharing.decode.len(), 2);
}

#[test]
fn only_compatible_stages_share_and_adapters_never_share_allocations() {
    let mirror = OutputGroup::new(AssignmentMode::Mirror {
        scene: scene(10, 1, (1920, 1080), FitPolicy::Letterbox),
        outputs: vec![monitor(1), monitor(2)],
    })
    .unwrap();
    let costs = CostModel::default();
    let cells = 240 * 67 * costs.cell_bytes;

    // Same grid, same adapter: one decode, one conversion, one atlas, one cell buffer.
    let same = [wide(), output(2, (1920, 0, 1920, 1080), 60_000, 1)];
    let shared = SharingPlan::from_plan(&mirror.plan(&same, generation(1)).unwrap(), costs);
    assert_eq!(shared.decode.len(), 1);
    assert_eq!(shared.convert.len(), 1);
    assert_eq!(shared.convert[0].consumers, vec![monitor(1), monitor(2)]);
    assert_eq!(shared.gpu.len(), 2);
    assert_eq!(shared.demand.total_gpu_bytes(), ATLAS + cells);
    assert_eq!(shared.demand.cpu_bytes, 1920 * 1080 * 4 + cells);

    // Same grid on two adapters: conversion is shared, native allocations are not.
    let cross = [wide(), output(2, (1920, 0, 1920, 1080), 60_000, 2)];
    let split = SharingPlan::from_plan(&mirror.plan(&cross, generation(1)).unwrap(), costs);
    assert_eq!(split.decode.len(), 1);
    assert_eq!(split.convert.len(), 1);
    assert_eq!(split.gpu.len(), 4);
    assert_eq!(
        split.demand.adapter_bytes(GpuAdapterId::new(1)),
        ATLAS + cells
    );
    assert_eq!(
        split.demand.adapter_bytes(GpuAdapterId::new(2)),
        ATLAS + cells
    );
    assert_eq!(split.demand.total_gpu_bytes(), 2 * (ATLAS + cells));
    assert_eq!(split.demand.transfer_bytes_per_frame, 2 * cells);
    assert!(split.gpu.iter().all(|alloc| alloc.consumers.len() == 1));

    // Different resolution: decode shared, separate grids and conversions.
    let mixed = SharingPlan::from_plan(
        &mirror.plan(&[wide(), square()], generation(1)).unwrap(),
        costs,
    );
    assert_eq!(mixed.decode.len(), 1);
    assert_eq!(mixed.convert.len(), 2);
    assert_ne!(mixed.convert[0].key.grid, mixed.convert[1].key.grid);

    // Independent outputs with the same source and settings do not share a timeline or decode.
    let independent = OutputGroup::new(AssignmentMode::Independent(vec![
        (monitor(1), scene(10, 1, (1920, 1080), FitPolicy::Letterbox)),
        (monitor(2), scene(10, 1, (1920, 1080), FitPolicy::Letterbox)),
    ]))
    .unwrap();
    let separate = SharingPlan::from_plan(&independent.plan(&same, generation(1)).unwrap(), costs);
    assert_eq!(separate.decode.len(), 2);
    assert_eq!(separate.convert.len(), 2);
    // The atlas is per (adapter, font), so it is the only shared allocation.
    let atlas = separate
        .gpu
        .iter()
        .find(|alloc| matches!(alloc.kind, GpuAllocationKind::GlyphAtlas { .. }))
        .unwrap();
    assert_eq!(atlas.consumers.len(), 2);

    // Different effective settings on otherwise equal scenes do not share conversion.
    let settings = OutputGroup::new(AssignmentMode::Synchronized(vec![
        (monitor(1), scene(10, 1, (1920, 1080), FitPolicy::Letterbox)),
        (monitor(2), scene(10, 2, (1920, 1080), FitPolicy::Letterbox)),
    ]))
    .unwrap();
    let plan = SharingPlan::from_plan(&settings.plan(&same, generation(1)).unwrap(), costs);
    assert_eq!(plan.convert.len(), 2);
}

fn budget() -> AggregateBudget {
    AggregateBudget {
        cpu_bytes: 20_000_000,
        decoders: 2,
        exports: 1,
        adapter_bytes: 200_000,
        total_gpu_bytes: 300_000,
    }
}

#[test]
fn ledger_refuses_cross_adapter_oversubscription_instead_of_assuming_shared_memory() {
    let mirror = OutputGroup::new(AssignmentMode::Mirror {
        scene: scene(10, 1, (1920, 1080), FitPolicy::Letterbox),
        outputs: vec![monitor(1), monitor(2)],
    })
    .unwrap();
    let costs = CostModel::default();
    let one_adapter = [wide(), output(2, (1920, 0, 1920, 1080), 60_000, 1)];
    let two_adapters = [wide(), output(2, (1920, 0, 1920, 1080), 60_000, 2)];

    let mut ledger = ResourceLedger::new(budget());
    let demand =
        SharingPlan::from_plan(&mirror.plan(&one_adapter, generation(1)).unwrap(), costs).demand;
    ledger.activate_initial(generation(1), demand).unwrap();
    ledger.release_active(generation(1)).unwrap();

    // Two adapters hold two copies (388,352 bytes), which exceeds the 300,000 byte total.
    let demand =
        SharingPlan::from_plan(&mirror.plan(&two_adapters, generation(1)).unwrap(), costs).demand;
    assert_eq!(
        ledger.activate_initial(generation(1), demand),
        Err(OutputModeError::BudgetExceeded(
            BudgetResource::TotalGpuMemory
        ))
    );
    assert_eq!(ledger.usage().states, 0);
}

#[test]
fn ledger_counts_prepared_and_replaced_states_and_allows_at_most_two() {
    let demand = |cpu| ResourceDemand {
        cpu_bytes: cpu,
        decoders: 1,
        gpu_bytes: vec![(GpuAdapterId::new(1), 50_000)],
        transfer_bytes_per_frame: 0,
    };
    let mut ledger = ResourceLedger::new(budget());
    ledger
        .activate_initial(generation(1), demand(8_000_000))
        .unwrap();
    ledger.prepare(generation(2), demand(8_000_000)).unwrap();
    let usage = ledger.usage();
    assert_eq!(usage.cpu_bytes, 16_000_000);
    assert_eq!(usage.decoders, 2);
    assert_eq!(usage.gpu_bytes, vec![(GpuAdapterId::new(1), 100_000)]);
    assert_eq!(
        ledger.prepare(generation(3), demand(1)),
        Err(OutputModeError::ApplyOverlapExceeded)
    );

    ledger.commit(generation(2)).unwrap();
    assert_eq!(ledger.role(generation(1)), Some(PresentationRole::Replaced));
    assert_eq!(ledger.role(generation(2)), Some(PresentationRole::Active));
    // The replaced state is still charged until released.
    assert_eq!(
        ledger.prepare(generation(3), demand(1)),
        Err(OutputModeError::ApplyOverlapExceeded)
    );
    assert_eq!(
        ledger.commit(generation(9)),
        Err(OutputModeError::StaleGeneration)
    );
    assert_eq!(
        ledger.commit(generation(2)),
        Err(OutputModeError::InvalidState)
    );
    ledger.release_replaced(generation(1)).unwrap();

    // Oversized prepared states are denied, not partially admitted.
    assert_eq!(
        ledger.prepare(generation(3), demand(12_000_001)),
        Err(OutputModeError::BudgetExceeded(BudgetResource::CpuMemory))
    );
    ledger.prepare(generation(3), demand(1_000)).unwrap();
    ledger.abort(generation(3)).unwrap();

    // Exports are charged against the same aggregate budget.
    let export = ledger
        .begin_export(ResourceDemand {
            cpu_bytes: 1_000,
            decoders: 1,
            ..ResourceDemand::default()
        })
        .unwrap();
    assert_eq!(
        ledger.begin_export(ResourceDemand::default()),
        Err(OutputModeError::BudgetExceeded(BudgetResource::Exports))
    );
    assert_eq!(
        ledger.prepare(generation(4), demand(1)),
        Err(OutputModeError::BudgetExceeded(BudgetResource::Decoders))
    );
    ledger.end_export(export);
    ledger.prepare(generation(4), demand(1)).unwrap();
}

#[test]
fn stalled_output_leaves_healthy_output_advancing_under_bounded_queues() {
    let mirror = OutputGroup::new(AssignmentMode::Mirror {
        scene: scene(10, 1, (1920, 1080), FitPolicy::Letterbox),
        outputs: vec![monitor(1), monitor(2)],
    })
    .unwrap();
    let present = [wide(), square()];
    let plan = mirror.plan(&present, generation(1)).unwrap();
    let clock = ModeClock::new(&mirror, 0);
    let mut pacer = OutputPacer::new(&plan, &present, 2, 0).unwrap();

    let mut last_position = None;
    for now in (0..1_000).map(|ms| ms * MS) {
        pacer.tick(now, &clock).unwrap();
        // Only the 60 Hz presenter consumes; the 50 Hz presenter is stalled.
        while let Some(frame) = pacer.take(monitor(1)).unwrap() {
            assert!(last_position.is_none_or(|last| frame.position_ns > last));
            last_position = Some(frame.position_ns);
        }
    }
    let healthy = pacer.stats(monitor(1)).unwrap();
    assert_eq!(healthy.produced, 60);
    assert_eq!(healthy.presented, 60);
    assert_eq!(healthy.dropped, 0);
    let stalled = pacer.stats(monitor(2)).unwrap();
    assert_eq!(stalled.produced, 50);
    assert_eq!(stalled.queued, pacer.capacity());
    assert_eq!(stalled.dropped, 48);
    assert_eq!(stalled.presented, 0);

    // Production fell behind by 3 s: missed deadlines are skipped, not replayed.
    pacer.tick(4 * SECOND, &clock).unwrap();
    let healthy = pacer.stats(monitor(1)).unwrap();
    assert_eq!(healthy.produced, 61);
    assert!(healthy.skipped_deadlines >= 179);

    // Change assignment while output 2 is still stalled: its stale frames are discarded.
    let independent = OutputGroup::new(AssignmentMode::Independent(vec![
        (monitor(1), scene(10, 1, (1920, 1080), FitPolicy::Letterbox)),
        (monitor(2), scene(20, 2, (1920, 1080), FitPolicy::Crop)),
    ]))
    .unwrap();
    let next = independent.plan(&present, generation(2)).unwrap();
    let clock = ModeClock::new(&independent, 4 * SECOND);
    let discarded = pacer.retarget(&next, &present, 4 * SECOND).unwrap();
    assert_eq!(discarded, 3);
    assert_eq!(pacer.stats(monitor(2)).unwrap().queued, 0);
    pacer.tick(5 * SECOND, &clock).unwrap();
    let frame = pacer.take(monitor(2)).unwrap().unwrap();
    assert_eq!(frame.generation, generation(2));
    assert_eq!(frame.position_ns, SECOND);

    // Removing an output drops its pacer; frames for it are refused as unknown.
    let alone = mirror.plan(&[wide()], generation(3)).unwrap();
    pacer.retarget(&alone, &[wide()], 5 * SECOND).unwrap();
    assert_eq!(pacer.take(monitor(2)), Err(OutputModeError::UnknownOutput));
    assert_eq!(
        OutputPacer::new(&alone, &[wide()], 0, 0).err(),
        Some(OutputModeError::InvalidQueueCapacity)
    );
}
