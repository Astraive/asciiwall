//! QA-106: scenario evidence for video and clock edge cases EC-026 through EC-030.
//!
//! Every fixture is generated from source constants in this file; no third-party media is used.
//! Each scenario prints one `QA-106 receipt` line carrying the SHA-256 of the exact fixture
//! bytes (or of the canonical scenario parameters) and the observed outcome, so a run can be
//! turned into an evidence record with `scripts/evidence.py`.
//! Run: `cargo test -p ascii-runtime --test video_clocks -- --nocapture`.
//!
//! EC-030 is not exercised here: it needs the native FFmpeg worker and an OS confinement run,
//! neither of which is available on the reference host. See `tests/platform/video_playlist_denial.md`.

use std::fmt::Write as _;
use std::io::Cursor;
use std::time::Duration;

use ascii_config::{
    Constraints, Registry, ResolveError, SettingKey, SettingLayers, SettingSource, SettingValue,
    playback_scene, resolve_settings,
};
use ascii_core::{
    AlphaMode, Budget, CancellationToken, ColorDescription, PixelFormat, RasterOrientation,
};
use ascii_media::{AnimationLoops, DecodeLimits, DecodeResources, decode_animation};
use ascii_runtime::clock::{ClockError, MediaClock, MonoTime, PlaybackRate, TimestampNormalizer};
use ascii_runtime::clock::{TimeBase, newest_due_frame};
use ascii_runtime::{
    BufferPool, FrameQueue, RasterDescriptorMetadata, ResourceBudget, ResourceLimits,
};
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
        out
    })
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-106 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

fn rate(numerator: u32, denominator: u32) -> PlaybackRate {
    PlaybackRate::new(numerator, denominator).unwrap()
}

fn t(nanos: u64) -> MonoTime {
    MonoTime::from_nanos(nanos)
}

/// EC-026 (P1): an invalid loop region is rejected at settings resolution, before any playback
/// state exists, and the valid neighbours still resolve.
#[test]
fn ec_026_invalid_loop_start_end_is_rejected_before_playback() {
    let registry = Registry::new(playback_scene::descriptors()).expect("valid descriptors");
    let resolve = |start: i64, end: i64| {
        let mut layers = SettingLayers::default();
        for (key, value) in [
            ("playback.loop-start-ms", start),
            ("playback.loop-end-ms", end),
        ] {
            layers.set(
                SettingSource::Package,
                SettingKey::new(key).unwrap(),
                SettingValue::Integer(value),
            );
        }
        resolve_settings(&registry, &layers, &Constraints::default())
    };

    let rejected = [
        (5_000, 2_000),           // end before start
        (5_000, 4_999),           // end one millisecond before start
        (5_000, 5_000),           // empty region
        (-1, 1_000),              // negative start
        (0, 86_400_001),          // end beyond the documented bound
        (86_400_001, 86_400_001), // start beyond the documented bound
    ];
    let mut listing = String::new();
    for (start, end) in rejected {
        assert!(
            matches!(
                resolve(start, end),
                Err(ResolveError::SemanticViolation { .. } | ResolveError::InvalidValue { .. })
            ),
            "loop {start}..{end} must be rejected"
        );
        write!(listing, "{start}..{end};").unwrap();
    }
    // A rejected region yields no effective settings at all, so nothing can start playing it.
    for (start, end) in [(0, 0), (0, 1), (2_000, 5_000), (0, 86_400_000)] {
        let effective = resolve(start, end).expect("valid or open-ended loop region resolves");
        let end_value = effective.get_str("playback.loop-end-ms").unwrap();
        assert_eq!(end_value.effective(), &SettingValue::Integer(end));
    }

    receipt(
        "EC-026",
        &sha256(listing.as_bytes()),
        "six-invalid-regions-rejected;four-valid-regions-resolve",
    );
}

/// EC-027 (P0): a long suspend or a clock jump never produces unbounded catch-up. A paused clock
/// ignores the suspended interval, a discontinuity rebases without moving media time backwards,
/// a reversed host clock is an error rather than a negative step, and after a jump at most one
/// frame is selected for presentation.
#[test]
fn ec_027_long_suspend_and_clock_jump_rebase_without_unbounded_catch_up() {
    const HOUR_NS: u64 = 3_600_000_000_000;
    let mut parameters = String::new();

    // Suspend: pause before sleep, resume after a one hour suspend; media time does not advance.
    let mut clock = MediaClock::new(0, t(1_000_000_000), rate(1, 1)).unwrap();
    assert_eq!(clock.media_time_at(t(2_000_000_000)), Ok(1_000_000));
    clock.pause(t(2_000_000_000)).unwrap();
    clock.resume(t(2_000_000_000 + HOUR_NS)).unwrap();
    assert_eq!(
        clock.media_time_at(t(2_000_000_000 + HOUR_NS)),
        Ok(1_000_000),
        "the suspended hour must not be replayed"
    );
    assert_eq!(
        clock.media_time_at(t(2_000_000_000 + HOUR_NS + 500_000_000)),
        Ok(1_500_000)
    );

    // Forward clock jump without a pause: an explicit rebase pins media time to the last
    // presented position instead of jumping an hour ahead.
    let mut clock = MediaClock::new(0, t(0), rate(1, 1)).unwrap();
    let before = clock.media_time_at(t(1_000_000_000)).unwrap();
    assert_eq!(
        clock.media_time_at(t(1_000_000_000 + HOUR_NS)),
        Ok(before + 3_600_000_000),
        "without rebase the raw clock would demand an hour of catch-up"
    );
    clock
        .rebase_discontinuity(before, t(1_000_000_000 + HOUR_NS))
        .unwrap();
    let after = clock.media_time_at(t(1_000_000_000 + HOUR_NS)).unwrap();
    assert_eq!(after, before);
    assert!(after >= before, "rebase must not move media time backwards");
    assert_eq!(
        clock.media_time_at(t(1_000_000_000 + HOUR_NS + 40_000_000)),
        Ok(before + 40_000)
    );

    // Backward clock jump: reported, never a negative step, state unchanged.
    let snapshot = clock;
    assert_eq!(
        clock.media_time_at(t(1_000_000_000)),
        Err(ClockError::ClockReversed)
    );
    assert_eq!(clock, snapshot);

    // Catch-up is bounded: after a long stall only the newest due frame is selected, the
    // skipped frames are dropped rather than presented in a burst.
    let mut timeline =
        TimestampNormalizer::new(TimeBase::new(1, 1_000).unwrap(), 33).expect("timeline");
    let frames: Vec<_> = (0..1_000_i64)
        .map(|index| timeline.normalize(Some(index * 33), Some(33)).unwrap())
        .collect();
    let presented: Vec<_> = [0_i64, 33_000_000]
        .into_iter()
        .map(|media_time_us| newest_due_frame(&frames, media_time_us))
        .collect();
    assert_eq!(presented, [Some(0), Some(999)]);
    assert_eq!(
        newest_due_frame(&frames, 33_000_000 + 10 * 3_600_000_000),
        Some(999)
    );
    write!(
        parameters,
        "suspend_ns={HOUR_NS};frames=1000;stall_selects=1;"
    )
    .unwrap();

    receipt(
        "EC-027",
        &sha256(parameters.as_bytes()),
        "suspend-not-replayed;rebase-monotonic;reversed-clock-error;stall-selects-one-newest-frame",
    );
}

fn metadata(timestamp: u64) -> RasterDescriptorMetadata {
    RasterDescriptorMetadata {
        width: 1,
        height: 1,
        row_stride: 3,
        format: PixelFormat::rgb8(),
        color: ColorDescription::srgb(AlphaMode::Opaque),
        orientation: RasterOrientation::TopDown,
        media_timestamp_ns: timestamp,
    }
}

/// EC-028 (P0): a producer that outruns the presenter cannot grow the queue; late frames are
/// evicted oldest-first, reclaimed to the pool, and the newest frame survives.
#[test]
fn ec_028_slow_presenter_drops_late_work_and_queues_stay_bounded() {
    const CAPACITY: usize = 2;
    const PRODUCED: u64 = 500;
    let budget = ResourceBudget::new(ResourceLimits::new(1, 1, 1, u64::MAX, u64::MAX));
    // Fewer slots than frames produced: slots can only be recycled through eviction.
    let pool = BufferPool::new(&budget, 1, CAPACITY + 2, 3).unwrap();
    let queue = FrameQueue::new(&budget, CAPACITY).unwrap();
    let limits = Budget::new(1 << 20, 1 << 20, 1 << 20);
    let cancel = CancellationToken::new();

    let mut evicted_total = 0_u64;
    let mut max_len = 0_usize;
    for timestamp in 0..PRODUCED {
        let mut fill = pool.begin_fill().expect("a slot is always recyclable");
        fill.write(&[timestamp as u8, 2, 3]).unwrap();
        let descriptor = fill.publish(metadata(timestamp), &limits, &cancel).unwrap();
        if let Some(evicted) = queue.push_latest(descriptor) {
            assert_eq!(evicted.media_timestamp_ns, evicted_total, "oldest first");
            assert!(pool.discard(&evicted).unwrap());
            assert_eq!(pool.reclaim_released(), 1);
            evicted_total += 1;
        }
        max_len = max_len.max(queue.len());
        assert!(queue.len() <= CAPACITY);
    }
    assert_eq!(max_len, CAPACITY);
    assert_eq!(evicted_total, PRODUCED - CAPACITY as u64);
    // The slow consumer sees only the newest frames, in order.
    let first = queue.try_recv().unwrap();
    let second = queue.try_recv().unwrap();
    assert_eq!(
        (first.media_timestamp_ns, second.media_timestamp_ns),
        (PRODUCED - 2, PRODUCED - 1)
    );
    assert!(queue.try_recv().is_none());

    receipt(
        "EC-028",
        &sha256(format!("capacity={CAPACITY};produced={PRODUCED}").as_bytes()),
        "queue-never-exceeded-capacity;498-late-frames-evicted-oldest-first;newest-two-retained",
    );
}

fn partial_disposal_gif() -> Vec<u8> {
    let palette = [0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
    let mut encoded = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut encoded, 2, 1, &palette).unwrap();
        encoder.set_repeat(gif::Repeat::Finite(1)).unwrap();
        let mut frame = gif::Frame::from_indexed_pixels(2, 1, vec![1, 1], None);
        frame.delay = 0;
        encoder.write_frame(&frame).unwrap();
        let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![2], None);
        frame.left = 1;
        frame.dispose = gif::DisposalMethod::Previous;
        frame.delay = 1;
        encoder.write_frame(&frame).unwrap();
        let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![3], None);
        frame.left = 1;
        frame.dispose = gif::DisposalMethod::Background;
        frame.delay = 2;
        encoder.write_frame(&frame).unwrap();
        let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![0], Some(0));
        frame.dispose = gif::DisposalMethod::Any;
        frame.delay = 0;
        encoder.write_frame(&frame).unwrap();
    }
    encoded
}

/// EC-029 (P1): partial-rectangle GIF frames with keep/previous/background disposal composite
/// onto the full canvas and keep their own durations (zero delays use the decoder's minimum).
#[test]
fn ec_029_animated_gif_disposal_and_partial_frames_composite_with_own_durations() {
    let encoded = partial_disposal_gif();
    let resources = DecodeResources::new(1, 1 << 20);
    let limits = DecodeLimits::new(
        Budget::new(1 << 20, 1 << 20, 1 << 20),
        resources.clone(),
        8,
        8,
        1 << 20,
        1 << 20,
    );
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits,
        &CancellationToken::new(),
    )
    .expect("synthetic GIF decodes");
    let frames = animation.frames();
    assert_eq!(frames.len(), 4);
    assert_eq!(animation.loops(), AnimationLoops::Finite(2));
    let durations: Vec<_> = frames.iter().map(|frame| frame.duration()).collect();
    assert_eq!(
        durations,
        [10, 10, 20, 10].map(Duration::from_millis),
        "each frame keeps its own duration"
    );
    assert_eq!(animation.loop_duration(), Duration::from_millis(50));
    // Frame 1 draws green over the right pixel only; frame 2 restores the previous canvas
    // before drawing blue; frame 3 clears the background rectangle (transparent black).
    assert_eq!(
        frames[0].image().pixels(),
        &[255, 0, 0, 255, 255, 0, 0, 255]
    );
    assert_eq!(
        frames[1].image().pixels(),
        &[255, 0, 0, 255, 0, 255, 0, 255]
    );
    assert_eq!(
        frames[2].image().pixels(),
        &[255, 0, 0, 255, 0, 0, 255, 255]
    );
    assert_eq!(frames[3].image().pixels(), &[255, 0, 0, 255, 0, 0, 0, 255]);
    // Wall-clock lookup follows the per-frame timeline across the loop boundary.
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(60))
            .image()
            .pixels(),
        frames[1].image().pixels()
    );
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);

    receipt(
        "EC-029",
        &sha256(&encoded),
        "four-frames-composited;durations-10-10-20-10ms;resources-released",
    );
}
