//! INT-001 end to end: host pointer samples are normalized through a typed output transform,
//! coalesced per simulation step by `PointerInteraction`, and consumed by the scene's bounded
//! `PointerReactions`. A 1000 Hz feed never increases the simulation rate.

use ascii_core::coordinates::{
    CharacterGrid, DesktopLogicalRect, DisplayRoutingMode, FitMode, FittedContent, OutputGeometry,
    OutputRotation, OutputScale, SceneRect, SurfaceRect, TopologySnapshot,
};
use ascii_core::{Generation, MonitorId};
use ascii_platform::{
    Confidence, HostPointerEvent, HostPointerKind, HostPointerPosition, MAX_POINTER_TRANSITIONS,
    PointerButton, PointerEventKind, PointerInputSource, PointerInteraction, PointerLocation,
    PointerStep, normalize_pointer,
};
use ascii_scene::{
    NormalizedButtonEvent, NormalizedPoint, PointerFeed, PointerInput, PointerReactionConfig,
    PointerReactions, TrailReset,
};

const GENERATION: Generation = Generation::from_value(5);
const STEP_MS: u64 = 16;

fn monitor(byte: u8) -> MonitorId {
    MonitorId::new([byte; 16]).expect("nonzero id")
}

/// A left-of-primary 150% output at negative x and a 100% primary.
fn topology() -> TopologySnapshot<2> {
    let make = |id: u8, left: f64, scale: f64| {
        let desktop = DesktopLogicalRect::new(left, 0.0, 1000.0, 1000.0).expect("rect");
        OutputGeometry::new(
            monitor(id),
            desktop,
            OutputScale::new(scale, scale).expect("scale"),
            OutputRotation::None,
            FittedContent::new(
                SurfaceRect::new(0.0, 0.0, 1000.0 * scale, 1000.0 * scale).expect("surface"),
                SceneRect::new(0.0, 0.0, 1.0, 1.0).expect("scene"),
                FitMode::Stretch,
            )
            .expect("fitted"),
            CharacterGrid::new(80, 25).expect("grid"),
        )
        .expect("geometry")
    };
    TopologySnapshot::new(
        GENERATION,
        DisplayRoutingMode::PerDisplay,
        &[make(1, 0.0, 1.0), make(2, -1000.0, 1.5)],
    )
    .expect("topology")
}

fn host(kind: HostPointerKind, position: HostPointerPosition) -> HostPointerEvent {
    HostPointerEvent {
        kind,
        observed_at_ms: 10,
        generation: GENERATION,
        output: Some(monitor(2)),
        position,
        button: None,
        confidence: Confidence::High,
        source: PointerInputSource::GlobalObserver,
    }
}

#[test]
fn normalize_pointer_maps_absolute_positions_and_never_fabricates_one() {
    let transform = topology()
        .output_transform(monitor(2), GENERATION)
        .expect("transform");
    let moved = normalize_pointer(
        host(
            HostPointerKind::Moved,
            HostPointerPosition::Absolute {
                x: -500.0,
                y: 250.0,
            },
        ),
        &transform,
    )
    .expect("absolute motion normalizes");
    assert_eq!(moved.kind, PointerEventKind::PointerMoved);
    assert_eq!(moved.output, Some(monitor(2)));
    let position = moved.position.expect("scene position");
    assert_eq!((position.x_q16(), position.y_q16()), (32_768, 16_384));

    // Relative raw motion is not a global cursor position.
    assert_eq!(
        normalize_pointer(
            host(
                HostPointerKind::Moved,
                HostPointerPosition::RelativeOnly { dx: 5, dy: -3 }
            ),
            &transform
        ),
        None
    );
    // Unknown or out-of-output positions do not become scene locations.
    assert_eq!(
        normalize_pointer(
            host(HostPointerKind::Moved, HostPointerPosition::Unknown),
            &transform
        ),
        None
    );
    assert_eq!(
        normalize_pointer(
            host(
                HostPointerKind::EnteredOutput,
                HostPointerPosition::Absolute { x: 500.0, y: 250.0 }
            ),
            &transform
        ),
        None
    );
    // Buttons survive without a position but keep it unknown.
    let mut press = host(
        HostPointerKind::ButtonPressed,
        HostPointerPosition::RelativeOnly { dx: 1, dy: 1 },
    );
    press.button = Some(PointerButton::Left);
    let pressed = normalize_pointer(press, &transform).expect("button event");
    assert_eq!(pressed.position, None);
    assert_eq!(pressed.button, Some(PointerButton::Left));
    press.button = None;
    assert_eq!(
        normalize_pointer(press, &transform),
        None,
        "button events need a button"
    );

    // A stale generation or another output's transform is refused, not misdirected.
    let mut stale = host(
        HostPointerKind::Moved,
        HostPointerPosition::Absolute {
            x: -500.0,
            y: 250.0,
        },
    );
    stale.generation = Generation::from_value(4);
    assert_eq!(normalize_pointer(stale, &transform), None);
    let primary = topology()
        .output_transform(monitor(1), GENERATION)
        .expect("primary");
    assert_eq!(
        normalize_pointer(
            host(
                HostPointerKind::Moved,
                HostPointerPosition::Absolute { x: 500.0, y: 250.0 }
            ),
            &primary
        ),
        None,
        "event attributed to another output"
    );

    let unavailable = normalize_pointer(
        host(
            HostPointerKind::FeedUnavailable,
            HostPointerPosition::Unknown,
        ),
        &transform,
    )
    .expect("feed loss is reported");
    assert_eq!(unavailable.kind, PointerEventKind::FeedUnavailable);
    assert_eq!(unavailable.position, None);
    assert_eq!(unavailable.confidence, Confidence::Unknown);
}

/// Maps one drained interaction step to the scene's feed availability.
fn scene_feed(step: &PointerStep) -> PointerFeed {
    if step.preview_only {
        PointerFeed::PreviewOnly
    } else if step
        .motion_event
        .is_some_and(|event| event.kind == PointerEventKind::FeedUnavailable)
    {
        PointerFeed::Unavailable
    } else {
        PointerFeed::Global
    }
}

fn button_events(step: &PointerStep) -> Vec<NormalizedButtonEvent> {
    step.transitions[..step.transition_count]
        .iter()
        .flatten()
        .filter_map(|event| {
            event.button.map(|button| {
                NormalizedButtonEvent::new(
                    button as u8,
                    event.kind == PointerEventKind::ButtonPressed,
                )
            })
        })
        .collect()
}

fn point(location: PointerLocation) -> NormalizedPoint {
    NormalizedPoint::new(location.x_q16(), location.y_q16())
}

#[test]
fn thousand_hz_feed_produces_one_bounded_update_per_simulation_step() {
    let topology = topology();
    let mut interaction = PointerInteraction::new();
    interaction.set_global_enabled(true, 0);
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    let mut simulation_steps = 0u64;
    let mut pressed_order = Vec::new();

    // Two seconds of 1000 Hz absolute samples sweeping across the mixed-DPI seam, with a
    // press/release pair every 100 ms.
    for millisecond in 1..=2_000u64 {
        let x = -900 + i32::try_from(millisecond % 1_800).expect("bounded");
        assert!(
            interaction.observe_global_position(
                millisecond,
                x,
                500,
                Confidence::High,
                &topology,
                GENERATION,
            ) || x == 0
                || x >= 900
        );
        if millisecond % 100 == 0 {
            interaction.observe_buttons(
                millisecond,
                1,
                Confidence::High,
                PointerInputSource::GlobalObserver,
            );
        } else if millisecond % 100 == 50 {
            interaction.observe_buttons(
                millisecond,
                0,
                Confidence::High,
                PointerInputSource::GlobalObserver,
            );
        }
        // Retained transitions stay bounded between steps.
        assert!(interaction.pending_step().transition_count <= MAX_POINTER_TRANSITIONS);

        if millisecond % STEP_MS == 0 {
            let step = interaction.take_step();
            let buttons = button_events(&step);
            for event in &buttons {
                pressed_order.push(event.pressed());
            }
            let feed = scene_feed(&step);
            let result = reactions.step(
                u32::try_from(STEP_MS).expect("step"),
                &PointerInput {
                    at_ms: millisecond,
                    feed,
                    output: step.output,
                    position: step.position.map(point),
                    buttons: &buttons,
                },
            );
            simulation_steps += 1;
            assert!(result.effects <= 4, "effects are rate limited per step");
            assert!(reactions.trail_len() <= 16);
        }
    }
    // 2000 host samples produced exactly 2000 / 16 simulation updates.
    assert_eq!(simulation_steps, 2_000 / STEP_MS);
    assert_eq!(reactions.stats().steps, simulation_steps);
    // Button edges kept their order: strictly alternating press/release.
    assert!(!pressed_order.is_empty());
    assert!(pressed_order.windows(2).all(|pair| pair[0] != pair[1]));
    // Crossing outputs reset the trail rather than interpolating across the seam.
    assert!(reactions.stats().trail_resets >= 2);
}

#[test]
fn stale_generation_and_revocation_remove_interaction_while_preview_still_works() {
    let topology = topology();
    let mut interaction = PointerInteraction::new();
    interaction.set_global_enabled(true, 0);
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    assert!(interaction.observe_global_position(
        5,
        100,
        100,
        Confidence::High,
        &topology,
        GENERATION
    ));
    interaction.observe_buttons(6, 1, Confidence::High, PointerInputSource::GlobalObserver);
    let step = interaction.take_step();
    let buttons = button_events(&step);
    reactions.step(
        16,
        &PointerInput {
            at_ms: 16,
            feed: PointerFeed::Global,
            output: step.output,
            position: step.position.map(point),
            buttons: &buttons,
        },
    );
    assert_eq!(reactions.held_buttons(), 1);

    // A sample under a newer topology generation cannot map through the old snapshot.
    assert!(!interaction.observe_global_position(
        20,
        100,
        100,
        Confidence::High,
        &topology,
        Generation::from_value(6),
    ));
    let step = interaction.take_step();
    assert_eq!(step.position, None);
    let feed = scene_feed(&step);
    assert_eq!(feed, PointerFeed::Unavailable);
    let cleared = reactions.step(
        16,
        &PointerInput {
            at_ms: 32,
            feed,
            output: None,
            position: None,
            buttons: &[],
        },
    );
    assert_eq!(cleared.trail_reset, Some(TrailReset::Cleared));
    assert_eq!(
        reactions.held_buttons(),
        0,
        "missed release cannot stick after withdrawal"
    );

    // Global observation revoked: synthetic editor preview still works and is labeled.
    interaction.set_global_enabled(false, 40);
    assert!(interaction.preview_position(50, monitor(1), PointerLocation::new(1_000, 2_000)));
    let step = interaction.take_step();
    assert!(step.preview_only);
    let preview = reactions.step(
        16,
        &PointerInput {
            at_ms: 50,
            feed: scene_feed(&step),
            output: step.output,
            position: step.position.map(point),
            buttons: &[],
        },
    );
    assert!(preview.preview_only);
    assert_eq!(preview.position, Some(NormalizedPoint::new(1_000, 2_000)));
}
