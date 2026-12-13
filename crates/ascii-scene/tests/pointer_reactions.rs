//! INT-001 scene-side pointer reactions: per-step coalescing, bounded history, stall clamp,
//! teleport/output/resume trail resets, missed-release recovery, rate-limited effects and
//! preview-only labeling.

use ascii_core::MonitorId;
use ascii_scene::{
    MAX_TRAIL_POINTS, NormalizedButtonEvent, NormalizedPoint, PointerFeed, PointerInput,
    PointerReactionConfig, PointerReactionError, PointerReactions, TrailReset,
};

const STEP_MS: u32 = 16;
const LEFT: u8 = 1;
const RIGHT: u8 = 2;

fn output(byte: u8) -> MonitorId {
    MonitorId::new([byte; 16]).expect("nonzero id")
}

fn at(x: u16, y: u16) -> NormalizedPoint {
    NormalizedPoint::new(x, y)
}

fn input(
    at_ms: u64,
    position: Option<NormalizedPoint>,
    buttons: &[NormalizedButtonEvent],
) -> PointerInput<'_> {
    PointerInput {
        at_ms,
        feed: PointerFeed::Global,
        output: position.map(|_| output(1)),
        position,
        buttons,
    }
}

fn press(button: u8) -> NormalizedButtonEvent {
    NormalizedButtonEvent::new(button, true)
}

fn release(button: u8) -> NormalizedButtonEvent {
    NormalizedButtonEvent::new(button, false)
}

#[test]
fn configuration_bounds_are_validated() {
    assert_eq!(
        PointerReactionConfig::new(0, 1, 1, 1, 1, 1),
        Err(PointerReactionError::TrailLength)
    );
    assert_eq!(
        PointerReactionConfig::new(MAX_TRAIL_POINTS + 1, 1, 1, 1, 1, 1),
        Err(PointerReactionError::TrailLength)
    );
    assert_eq!(
        PointerReactionConfig::new(4, 0, 1, 1, 1, 1),
        Err(PointerReactionError::ZeroLimit)
    );
    assert_eq!(
        PointerReactionConfig::new(4, 1, 1, 1, 0, 1),
        Err(PointerReactionError::ZeroBurst)
    );
    assert!(PointerReactionConfig::new(4, 1, 1, 1, 1, 1).is_ok());
}

#[test]
fn one_step_per_simulation_tick_regardless_of_host_rate_with_bounded_trail() {
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    // One second of 1000 Hz motion is coalesced by the host into 62 fixed 16 ms steps; the
    // reaction state advances once per step and its trail never exceeds its bound.
    let mut x = 1_000u16;
    let mut steps = 0;
    for tick in 0..62u64 {
        x += 64; // 16 samples * 4 q16 per sample, coalesced to the latest
        let step = reactions.step(STEP_MS, &input(tick * 16, Some(at(x, 2_000)), &[]));
        steps += 1;
        if tick > 0 {
            assert_eq!(step.trail_reset, None);
            // Integrated over the fixed step: 64 q16 per 16 ms = 4000 q16 per second.
            assert_eq!(step.velocity_q16_per_second, (4_000, 0));
        }
        assert!(reactions.trail_len() <= 16);
    }
    assert_eq!(reactions.stats().steps, steps);
    assert_eq!(reactions.trail_len(), 16);
    let trail: Vec<_> = reactions.trail().collect();
    assert_eq!(
        trail.last().copied(),
        Some(at(x, 2_000)),
        "newest point last"
    );
    assert!(
        trail.windows(2).all(|w| w[0].x_q16() < w[1].x_q16()),
        "oldest first"
    );
}

#[test]
fn velocity_is_clamped_and_stalls_reset_instead_of_jumping() {
    let config = PointerReactionConfig::new(8, 10_000, 100, 60_000, 4, 8).expect("config");
    let mut reactions = PointerReactions::new(config);
    reactions.step(STEP_MS, &input(0, Some(at(0, 0)), &[]));
    // A fast but continuous move is clamped to the configured speed.
    let fast = reactions.step(STEP_MS, &input(16, Some(at(20_000, 0)), &[]));
    assert_eq!(fast.velocity_q16_per_second, (10_000, 0));
    // After a long stall, the next sample resets the trail and contributes no velocity.
    let stalled = reactions.step(STEP_MS, &input(5_000, Some(at(21_000, 0)), &[]));
    assert_eq!(stalled.trail_reset, Some(TrailReset::Stall));
    assert_eq!(stalled.velocity_q16_per_second, (0, 0));
    assert_eq!(reactions.trail_len(), 1);
}

#[test]
fn teleport_output_change_and_feed_resume_reset_the_trail() {
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    assert_eq!(
        reactions
            .step(STEP_MS, &input(0, Some(at(100, 100)), &[]))
            .trail_reset,
        Some(TrailReset::FeedResumed)
    );
    reactions.step(STEP_MS, &input(16, Some(at(200, 100)), &[]));
    let teleport = reactions.step(STEP_MS, &input(32, Some(at(60_000, 60_000)), &[]));
    assert_eq!(teleport.trail_reset, Some(TrailReset::Teleport));
    assert_eq!(teleport.velocity_q16_per_second, (0, 0));
    assert_eq!(reactions.trail_len(), 1);

    let mut other = input(48, Some(at(60_010, 60_000)), &[]);
    other.output = Some(output(2));
    assert_eq!(
        reactions.step(STEP_MS, &other).trail_reset,
        Some(TrailReset::OutputChanged)
    );

    // Withdrawal clears everything; the next sample is a resume, never interpolated.
    let mut withdrawn = input(64, None, &[]);
    withdrawn.feed = PointerFeed::Unavailable;
    let cleared = reactions.step(STEP_MS, &withdrawn);
    assert_eq!(cleared.trail_reset, Some(TrailReset::Cleared));
    assert_eq!(cleared.position, None);
    assert_eq!(reactions.trail_len(), 0);
    assert_eq!(
        reactions
            .step(STEP_MS, &input(80, Some(at(10, 10)), &[]))
            .trail_reset,
        Some(TrailReset::FeedResumed)
    );
}

#[test]
fn unknown_position_never_becomes_a_scene_location() {
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    reactions.step(STEP_MS, &input(0, Some(at(500, 500)), &[]));
    let unknown = reactions.step(STEP_MS, &input(16, None, &[]));
    assert_eq!(unknown.position, None);
    assert_eq!(unknown.trail_reset, Some(TrailReset::Cleared));
    assert_eq!(reactions.trail_len(), 0);
    // Buttons still work without a position, but create no positional state.
    let pressed = reactions.step(STEP_MS, &input(32, None, &[press(LEFT)]));
    assert_eq!(pressed.position, None);
    assert_eq!(pressed.held_buttons, LEFT);
}

#[test]
fn pause_lock_and_reattach_reset_remove_stale_interaction_and_buttons() {
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    reactions.step(STEP_MS, &input(0, Some(at(500, 500)), &[press(LEFT)]));
    reactions.step(STEP_MS, &input(16, Some(at(520, 500)), &[]));
    assert_eq!(reactions.held_buttons(), LEFT);
    assert!(reactions.reset(), "state was retained");
    assert!(!reactions.reset(), "second reset is a no-op");
    assert_eq!(
        reactions.held_buttons(),
        0,
        "a release missed during lock cannot stick"
    );
    assert_eq!(reactions.trail_len(), 0);
    let resumed = reactions.step(STEP_MS, &input(10_000, Some(at(520, 500)), &[]));
    assert_eq!(resumed.trail_reset, Some(TrailReset::FeedResumed));
    assert_eq!(resumed.velocity_q16_per_second, (0, 0));
}

#[test]
fn button_order_is_retained_and_missed_releases_recover() {
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    let step = reactions.step(
        STEP_MS,
        &input(
            0,
            Some(at(1, 1)),
            &[press(LEFT), press(RIGHT), release(LEFT)],
        ),
    );
    assert_eq!(step.held_buttons, RIGHT);
    assert_eq!(step.effects, 2);
    // RIGHT is pressed again without an observed release: recovered, not stuck or doubled.
    let step = reactions.step(STEP_MS, &input(16, Some(at(1, 1)), &[press(RIGHT)]));
    assert_eq!(step.recovered_releases, 1);
    assert_eq!(step.held_buttons, RIGHT);
    // Malformed buttons are ignored rather than retained.
    let step = reactions.step(
        STEP_MS,
        &input(32, Some(at(1, 1)), &[press(0), press(3), press(0x40)]),
    );
    assert_eq!(step.effects, 0);
    assert_eq!(step.effects_suppressed, 3);
    assert_eq!(step.held_buttons, RIGHT);
}

#[test]
fn effect_creation_is_rate_limited_by_simulation_time_not_click_count() {
    let config = PointerReactionConfig::new(4, 65_536, 250, 32_768, 2, 10).expect("config");
    let mut reactions = PointerReactions::new(config);
    // A storm of 40 clicks in one step: only the burst creates effects.
    let storm: Vec<_> = (0..20).flat_map(|_| [press(LEFT), release(LEFT)]).collect();
    let step = reactions.step(STEP_MS, &input(0, Some(at(1, 1)), &storm));
    assert_eq!(step.effects, 2);
    assert_eq!(
        step.effects_suppressed, 18,
        "14 rate-limited presses plus 4 beyond the 32-event step bound"
    );
    // Refill is by simulation time: 10 per second = one effect per 100 ms of steps.
    let mut effects = 0u32;
    for tick in 1..=62u64 {
        let step = reactions.step(
            STEP_MS,
            &input(tick * 16, Some(at(1, 1)), &[press(LEFT), release(LEFT)]),
        );
        effects += u32::from(step.effects);
    }
    assert!(
        (9..=11).contains(&effects),
        "about 10 effects in ~1 s, got {effects}"
    );
    assert!(reactions.stats().effects_suppressed > 0);
}

#[test]
fn preview_only_input_is_labeled_and_works_without_global_feed() {
    let mut reactions = PointerReactions::new(PointerReactionConfig::standard());
    let buttons = [press(LEFT)];
    let mut preview = input(0, Some(at(300, 300)), &buttons);
    preview.feed = PointerFeed::PreviewOnly;
    let step = reactions.step(STEP_MS, &preview);
    assert!(step.preview_only);
    assert_eq!(step.position, Some(at(300, 300)));
    assert_eq!(step.effects, 1);
    let global = reactions.step(STEP_MS, &input(16, Some(at(310, 300)), &[]));
    assert!(!global.preview_only);
}
