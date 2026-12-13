// Inline synthetic fixture; settings SHA-256:
// 29ec448d7253872ceb92b8319a28e77684eae9ae6e4b79ba76a13a34230e98bf
use ascii_runtime::clock::{
    ClockError, MediaClock, MonoTime, OutputRateLimiter, PlaybackRate, Rational, TimeBase,
    TimestampNormalizer, newest_due_frame,
};

fn rate(numerator: u32, denominator: u32) -> PlaybackRate {
    PlaybackRate::new(numerator, denominator).unwrap()
}

fn tb(numerator: u32, denominator: u32) -> TimeBase {
    TimeBase::new(numerator, denominator).unwrap()
}

#[test]
fn rational_vfr_deadlines_and_latest_due_use_stream_pts_and_durations() {
    let mut timeline = TimestampNormalizer::new(tb(1, 90_000), 3_000).unwrap();
    let frames = [
        timeline.normalize(Some(0), Some(3_000)).unwrap(),
        timeline.normalize(Some(4_500), Some(1_500)).unwrap(),
        timeline.normalize(Some(12_000), Some(6_000)).unwrap(),
    ];
    assert_eq!(
        frames.map(|frame| (frame.pts_us(), frame.duration_us())),
        [(0, 33_334), (50_000, 16_667), (133_333, 66_667)]
    );
    assert_eq!(newest_due_frame(&frames, 49_999), Some(0));
    assert_eq!(newest_due_frame(&frames, 50_000), Some(1));
    assert_eq!(newest_due_frame(&frames, 133_332), Some(1));
    assert_eq!(newest_due_frame(&frames, 133_333), Some(2));

    let clock = MediaClock::new(0, MonoTime::from_nanos(7_000), rate(3, 2)).unwrap();
    let deadline = clock.deadline_for(frames[1].pts_us()).unwrap();
    assert_eq!(deadline, MonoTime::from_nanos(33_340_334));
    assert!(
        !clock
            .is_due(frames[1].pts_us(), MonoTime::from_nanos(33_340_333))
            .unwrap()
    );
    assert!(clock.is_due(frames[1].pts_us(), deadline).unwrap());
    assert_eq!(clock.media_time_at(deadline).unwrap(), 50_000);
}

#[test]
fn rational_validation_and_extreme_rescaling_fail_closed() {
    assert_eq!(TimeBase::new(1, 0), Err(ClockError::ZeroRationalComponent));
    assert_eq!(
        PlaybackRate::new(17, 1),
        Err(ClockError::InvalidPlaybackRate)
    );
    assert_eq!(
        PlaybackRate::new(1, 17),
        Err(ClockError::InvalidPlaybackRate)
    );
    assert_eq!(
        TimeBase::new(1, 1).unwrap().ticks_to_micros(i64::MAX),
        Err(ClockError::Overflow)
    );
    assert_eq!(
        TimeBase::new(u32::MAX, 1)
            .unwrap()
            .ticks_to_micros(i64::MAX),
        Err(ClockError::Overflow)
    );
    assert_eq!(
        MediaClock::new(0, MonoTime::from_nanos(u64::MAX), rate(1, 1))
            .unwrap()
            .deadline_for(1),
        Err(ClockError::Overflow)
    );
    assert_eq!(
        MediaClock::new(i64::MAX - 5, MonoTime::from_nanos(0), rate(16, 1))
            .unwrap()
            .media_time_at(MonoTime::from_nanos(u64::MAX)),
        Err(ClockError::Overflow)
    );
}

#[test]
fn timestamp_policy_preserves_source_and_marks_missing_repeated_and_backward_pts() {
    let mut timeline = TimestampNormalizer::new(tb(1, 1_000), 40_000).unwrap();
    let first = timeline.normalize(Some(100), Some(40)).unwrap();
    let missing = timeline.normalize(None, None).unwrap();
    let repeated = timeline.normalize(Some(100), Some(20)).unwrap();
    let backwards = timeline.normalize(Some(90), Some(20)).unwrap();

    assert_eq!((first.pts_us(), first.duration_us()), (100_000, 40_000));
    assert_eq!(missing.source_pts_ticks(), None);
    assert_eq!(missing.pts_us(), 140_000);
    assert!(missing.diagnostics().missing_pts());
    assert!(missing.diagnostics().missing_duration());
    assert_eq!(repeated.source_pts_ticks(), Some(100));
    assert_eq!(repeated.pts_us(), 180_000);
    assert!(repeated.diagnostics().repeated_pts());
    assert!(!repeated.diagnostics().backward_pts());
    assert_eq!(backwards.source_pts_ticks(), Some(90));
    assert_eq!(backwards.pts_us(), 200_000);
    assert!(backwards.diagnostics().backward_pts());
    assert!(!backwards.diagnostics().repeated_pts());
    assert_eq!(
        timeline.normalize(Some(-1), Some(20)),
        Err(ClockError::NegativeTimestamp)
    );
    assert!(
        timeline
            .normalize(Some(220), Some(0))
            .unwrap()
            .diagnostics()
            .invalid_duration()
    );
}

#[test]
fn forward_pts_is_preserved_and_duration_overlap_is_diagnosed() {
    let mut timeline = TimestampNormalizer::new(tb(1, 1_000), 40_000).unwrap();
    let first = timeline.normalize(Some(100), Some(40)).unwrap();
    let overlapping = timeline.normalize(Some(120), Some(40)).unwrap();

    assert_eq!(first.pts_us(), 100_000);
    assert_eq!(first.duration_us(), 40_000);
    assert_eq!(overlapping.source_pts_ticks(), Some(120));
    assert_eq!(overlapping.pts_us(), 120_000);
    assert!(overlapping.diagnostics().overlapping_pts());
    assert!(!overlapping.diagnostics().repeated_pts());
    assert!(!overlapping.diagnostics().backward_pts());
    assert_eq!(newest_due_frame(&[first, overlapping], 119_999), Some(0));
    assert_eq!(newest_due_frame(&[first, overlapping], 120_000), Some(1));
}

#[test]
fn pause_rate_change_seek_and_wall_clock_independence_rebase_without_drift() {
    let mut clock = MediaClock::new(2_000_000, MonoTime::from_nanos(10_000), rate(1, 1)).unwrap();
    assert_eq!(
        clock.media_time_at(MonoTime::from_nanos(1_010_000)),
        Ok(2_001_000)
    );
    clock.pause(MonoTime::from_nanos(10_000_000)).unwrap();
    // 10,000,000ns - 10,000ns = exactly 9,990us at 1x playback.
    assert!(clock.is_paused());
    let frozen = clock
        .media_time_at(MonoTime::from_nanos(90_000_000_000))
        .unwrap();
    assert_eq!(frozen, 2_009_990);
    assert!(
        clock
            .is_due(2_009_989, MonoTime::from_nanos(90_000_000_000))
            .unwrap()
    );
    assert!(
        !clock
            .is_due(2_009_991, MonoTime::from_nanos(90_000_000_000))
            .unwrap()
    );
    assert_eq!(clock.deadline_for(2_010_001), Err(ClockError::Paused));
    clock
        .set_rate(rate(3, 2), MonoTime::from_nanos(90_000_000_000))
        .unwrap();
    clock.resume(MonoTime::from_nanos(100_000_000_000)).unwrap();
    // (102s - 100s) × 1.5 = 3s = 3,000,000us; add the frozen 2,009,990us.
    assert_eq!(
        clock.media_time_at(MonoTime::from_nanos(102_000_000_000)),
        Ok(5_009_990)
    );
    clock
        .seek(9_000_000, MonoTime::from_nanos(103_000_000_000))
        .unwrap();
    assert_eq!(
        clock.media_time_at(MonoTime::from_nanos(103_000_000_000)),
        Ok(9_000_000)
    );
    clock
        .rebase_discontinuity(50_000, MonoTime::from_nanos(104_000_000_000))
        .unwrap();
    assert_eq!(
        clock.media_time_at(MonoTime::from_nanos(104_000_000_000)),
        Ok(50_000)
    );
    assert_eq!(
        clock.media_time_at(MonoTime::from_nanos(103_000_000_000)),
        Err(ClockError::ClockReversed)
    );
}

#[test]
fn paused_seek_and_discontinuity_reject_reversed_time_without_mutation() {
    let mut clock = MediaClock::new(10, MonoTime::from_nanos(0), rate(1, 1)).unwrap();
    clock.pause(MonoTime::from_nanos(100)).unwrap();
    let paused = clock;
    assert_eq!(
        clock.seek(20, MonoTime::from_nanos(50)),
        Err(ClockError::ClockReversed)
    );
    assert_eq!(clock, paused);
    assert_eq!(
        clock.rebase_discontinuity(30, MonoTime::from_nanos(99)),
        Err(ClockError::ClockReversed)
    );
    assert_eq!(clock, paused);
    assert_eq!(
        clock.resume(MonoTime::from_nanos(50)),
        Err(ClockError::ClockReversed)
    );
    assert_eq!(clock, paused);

    clock.seek(20, MonoTime::from_nanos(100)).unwrap();
    assert!(clock.is_paused());
    assert_eq!(clock.media_time_at(MonoTime::from_nanos(200)), Ok(20));
    clock
        .rebase_discontinuity(30, MonoTime::from_nanos(200))
        .unwrap();
    let rebased = clock;
    assert_eq!(
        clock.resume(MonoTime::from_nanos(199)),
        Err(ClockError::ClockReversed)
    );
    assert_eq!(clock, rebased);
    clock.resume(MonoTime::from_nanos(200)).unwrap();
    assert_eq!(clock.media_time_at(MonoTime::from_nanos(1_200)), Ok(31));
}

#[test]
fn already_due_frames_can_precede_the_monotonic_origin_after_seek() {
    let mut clock = MediaClock::new(0, MonoTime::from_nanos(0), rate(1, 1)).unwrap();
    clock.seek(5_000_000, MonoTime::from_nanos(0)).unwrap();
    assert_eq!(clock.deadline_for(0), Err(ClockError::Overflow));
    assert_eq!(clock.is_due(0, MonoTime::from_nanos(0)), Ok(true));
    assert_eq!(
        clock.is_due(5_000_001, MonoTime::from_nanos(999)),
        Ok(false)
    );
    assert_eq!(
        clock.is_due(5_000_001, MonoTime::from_nanos(1_000)),
        Ok(true)
    );

    // At 3/2 speed a timestamp one microsecond earlier has a -666 ns
    // ceiling-rounded offset. Exercise deadlines on both sides of zero.
    for (epoch_ns, deadline, due_at_zero) in [
        (665, Err(ClockError::Overflow), true),
        (666, Ok(MonoTime::from_nanos(0)), true),
        (667, Ok(MonoTime::from_nanos(1)), false),
    ] {
        let mut clock = MediaClock::new(0, MonoTime::from_nanos(0), rate(3, 2)).unwrap();
        clock
            .rebase_discontinuity(1, MonoTime::from_nanos(epoch_ns))
            .unwrap();
        assert_eq!(clock.deadline_for(0), deadline);
        assert_eq!(clock.is_due(0, MonoTime::from_nanos(0)), Ok(due_at_zero));
    }

    let extreme = MediaClock::new(0, MonoTime::from_nanos(u64::MAX), rate(1, 1)).unwrap();
    assert_eq!(
        extreme.is_due(1, MonoTime::from_nanos(u64::MAX)),
        Err(ClockError::Overflow)
    );
}

#[test]
fn presentation_limiter_bounds_work_without_changing_decode_timeline() {
    let mut limiter = OutputRateLimiter::new(Rational::new(30, 1).unwrap()).unwrap();
    assert!(limiter.should_present(MonoTime::from_nanos(0)).unwrap());
    assert!(!limiter.should_present(MonoTime::from_nanos(1)).unwrap());
    assert!(
        limiter
            .should_present(MonoTime::from_nanos(33_333_334))
            .unwrap()
    );
    assert!(
        limiter
            .should_present(MonoTime::from_nanos(66_666_668))
            .unwrap()
    );
    assert_eq!(
        limiter.should_present(MonoTime::from_nanos(66_666_667)),
        Err(ClockError::ClockReversed)
    );
}
