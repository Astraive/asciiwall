use ascii_convert::{
    TemporalCandidate, TemporalFrameContext, TemporalOptions, TemporalReset, TemporalScratch,
};
use ascii_core::{Budget, BudgetKind, CancellationToken, Error, MalformedReason};

const RAMP_NS: u64 = 1_000_000_000;
const GAP_NS: u64 = 2_000_000_000;
const BUDGET: Budget = Budget::new(1, 64, 8);

fn frame(generation: u64, time: u64, width: u32) -> TemporalFrameContext {
    TemporalFrameContext::new(generation, time, width, 1, [1; 32], [2; 32], [3; 32])
}

fn candidate(glyph_id: u32, improvement: f64, motion: f64) -> TemporalCandidate {
    TemporalCandidate {
        glyph_id,
        best_score: 0.25,
        previous_score: 0.25 + improvement,
        motion,
    }
}

fn options() -> TemporalOptions {
    TemporalOptions::new(1.0, 0.25, GAP_NS).expect("valid fixture settings")
}

#[test]
fn motion_response_uses_local_motion_and_a_strict_media_time_threshold() {
    let token = CancellationToken::new();
    let initial = [candidate(1, 0.0, 0.0); 4];
    let changed = [
        candidate(2, 0.125, 0.0),
        candidate(2, 0.125, 0.5),
        candidate(2, 0.125, 0.75),
        candidate(2, 0.0, 1.0),
    ];
    for (elapsed, expected) in [
        (RAMP_NS / 4, [2, 2, 2, 2]),
        (RAMP_NS / 2, [2, 2, 2, 2]),
        (RAMP_NS, [1, 2, 2, 2]),
    ] {
        let mut state = TemporalScratch::default();
        state
            .stabilize(frame(7, 0, 4), &initial, options(), &BUDGET, &token)
            .expect("seed history");
        assert_eq!(
            state.stabilize(frame(7, elapsed, 4), &changed, options(), &BUDGET, &token),
            Ok(expected.as_slice()),
            "elapsed media time {elapsed} ns"
        );
        let no_margin = TemporalOptions::new(1.0, 0.0, GAP_NS).expect("valid zero margin");
        assert_eq!(
            state.stabilize(
                frame(7, elapsed + RAMP_NS, 4),
                &initial,
                no_margin,
                &BUDGET,
                &token
            ),
            Ok([1; 4].as_slice()),
            "zero margin must select the independent tie winner"
        );
    }
}

#[test]
fn stale_completion_cannot_roll_back_the_generation_or_erase_current_history() {
    let token = CancellationToken::new();
    let mut state = TemporalScratch::default();
    state.invalidate(8);
    state
        .stabilize(
            frame(8, 0, 1),
            &[candidate(10, 0.0, 0.0)],
            options(),
            &BUDGET,
            &token,
        )
        .expect("new-generation history");

    state.invalidate(7);
    state.invalidate(8);
    assert_eq!(
        state.stabilize(
            frame(7, RAMP_NS, 1).with_reset(TemporalReset::Seek),
            &[],
            options(),
            &BUDGET,
            &token,
        ),
        Err(Error::Cancelled),
        "reject an older generation before applying its reset or validating its payload"
    );
    let stale_source = TemporalFrameContext::new(7, 0, 1, 1, [9; 32], [2; 32], [3; 32]);
    assert_eq!(
        state.stabilize(
            stale_source,
            &[candidate(99, 0.0, 0.0)],
            options(),
            &BUDGET,
            &token,
        ),
        Err(Error::Cancelled),
        "reject a stale frame even if it would imply an automatic reset"
    );
    assert_eq!(
        state.stabilize(
            frame(8, RAMP_NS, 1),
            &[candidate(11, 0.125, 0.0)],
            options(),
            &BUDGET,
            &token,
        ),
        Ok([10].as_slice())
    );
}

#[test]
fn reset_matrix_cancelled_cut_still_discards_history() {
    let token = CancellationToken::new();
    let mut state = TemporalScratch::default();
    state
        .stabilize(
            frame(7, 0, 1),
            &[candidate(1, 0.0, 0.0)],
            options(),
            &BUDGET,
            &token,
        )
        .expect("seed history");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        state.stabilize(
            frame(7, RAMP_NS / 2, 1).with_reset(TemporalReset::HardCut),
            &[candidate(2, 0.0, 0.0)],
            options(),
            &BUDGET,
            &cancelled,
        ),
        Err(Error::Cancelled)
    );
    assert_eq!(
        state.stabilize(
            frame(7, RAMP_NS, 1),
            &[candidate(3, 0.0, 0.0)],
            options(),
            &BUDGET,
            &token,
        ),
        Ok([3].as_slice()),
        "the next frame must not hold a glyph from the previous scene"
    );
}

#[test]
fn reset_matrix_implicit_discontinuities_survive_failed_frames() {
    let token = CancellationToken::new();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let forward = RAMP_NS + RAMP_NS / 2;
    let backwards = frame(7, RAMP_NS - 1, 1);
    let changed_source = TemporalFrameContext::new(7, forward, 1, 1, [9; 32], [2; 32], [3; 32]);
    let invalid_grid = TemporalFrameContext::new(7, forward, 0, 1, [9; 32], [2; 32], [3; 32]);
    let candidate_payload = [candidate(2, 0.0, 0.0)];
    let valid = candidate_payload.as_slice();
    let small_budget = Budget::new(1, 7, 1);
    let malformed = Error::Malformed(MalformedReason::InvalidConfiguration);
    for (context, payload, budget, cancel, error, next_glyph) in [
        (
            changed_source,
            valid,
            &BUDGET,
            &cancelled,
            Error::Cancelled,
            3,
        ),
        (
            backwards,
            valid,
            &small_budget,
            &token,
            Error::BudgetExceeded(BudgetKind::RasterBytes),
            3,
        ),
        (changed_source, &[], &BUDGET, &token, malformed, 3),
        (invalid_grid, &[], &BUDGET, &token, malformed, 1),
    ] {
        let mut state = TemporalScratch::default();
        state
            .stabilize(
                frame(7, RAMP_NS, 1),
                &[candidate(1, 0.0, 0.0)],
                options(),
                &BUDGET,
                &token,
            )
            .expect("seed original source history");
        assert_eq!(
            state.stabilize(context, payload, options(), budget, cancel),
            Err(error)
        );
        assert_eq!(
            state.stabilize(
                frame(7, 2 * RAMP_NS, 1),
                &[candidate(3, 0.0, 0.0)],
                options(),
                &BUDGET,
                &token,
            ),
            Ok([next_glyph].as_slice()),
            "only valid observed discontinuities may erase old history: {context:?}"
        );
    }
}

#[test]
fn reset_matrix_time_discontinuities_reseed_history() {
    let token = CancellationToken::new();
    let mut state = TemporalScratch::default();
    let time = RAMP_NS;
    let frames = [
        (time, 1, 1),
        (time, 2, 2),
        (time - 1, 3, 3),
        (time - 1 + GAP_NS, 4, 3),
        (time + 2 * GAP_NS, 5, 5),
    ];
    for (time, glyph, expected) in frames {
        assert_eq!(
            state.stabilize(
                frame(7, time, 1),
                &[candidate(glyph, 0.0, 0.0)],
                options(),
                &BUDGET,
                &token,
            ),
            Ok([expected].as_slice()),
            "at media time {time} ns"
        );
    }
}

#[test]
fn smaller_grid_fits_its_own_budget_after_larger_buffers_were_used() {
    let token = CancellationToken::new();
    let mut state = TemporalScratch::default();
    for time in [0, 1] {
        state
            .stabilize(
                frame(7, time, 8),
                &[candidate(1, 0.0, 0.0); 8],
                options(),
                &BUDGET,
                &token,
            )
            .expect("populate both larger buffers");
    }
    let small_budget = Budget::new(1, 16, 2);
    let small_frame = frame(7, RAMP_NS, 2);
    let small = [candidate(2, 0.0, 0.0); 2];
    assert_eq!(
        state.stabilize(small_frame, &small, options(), &small_budget, &token),
        Ok([2; 2].as_slice())
    );
    let next = frame(7, RAMP_NS + 1, 2);
    assert_eq!(
        state.stabilize(next, &small, options(), &Budget::new(1, 16, 1), &token),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    assert_eq!(
        state.stabilize(
            next,
            &[candidate(3, 0.0, 1.0), candidate(3, 0.0, f64::NAN)],
            options(),
            &small_budget,
            &token,
        ),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    assert_eq!(
        state.stabilize(
            next,
            &[candidate(4, 0.0, 0.0); 2],
            options(),
            &small_budget,
            &token
        ),
        Ok([2; 2].as_slice()),
        "a rejected partial frame must preserve the smaller committed history"
    );
}
