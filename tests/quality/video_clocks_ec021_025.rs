//! QA-105: scenario evidence for video and clock edge cases EC-021 through EC-025.
//!
//! Scope of this run: the portable runtime clock (`ascii_runtime::clock`) and the bounded
//! frame handoff (`ascii_runtime::BoundedHandoff`). Fixtures are timestamp tables and pixel
//! bytes generated from source constants; no media files are used. EC-022 and EC-025 need the
//! native FFmpeg worker (`ascii-media` feature `video-ffmpeg`), which is not installed on the
//! recording host, so they are recorded as `not-run` with a safe-fallback receipt (see
//! `ec_022_and_ec_025_are_not_run_without_the_native_ffmpeg_worker`), never as a pass.
//! Each scenario prints one `QA-105 receipt` line with the SHA-256 of its fixture bytes.
//! Run: `cargo test -p ascii-runtime --test video_clocks_ec021_025 -- --nocapture`.

use std::fmt::Write as _;

use ascii_core::{
    AlphaMode, Budget, CancellationToken, ColorDescription, PixelFormat, RasterOrientation,
};
use ascii_runtime::clock::{
    ClockError, MediaClock, MonoTime, PlaybackRate, ScheduledFrame, TimeBase, TimestampNormalizer,
    newest_due_frame,
};
use ascii_runtime::{
    BoundedHandoff, RasterDescriptorMetadata, ResourceBudget, ResourceLimits, RuntimeError,
};
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
        out
    })
}

fn fixture_hash(label: &str, values: &[i64]) -> String {
    let mut digest = Sha256::new();
    digest.update(label.as_bytes());
    for value in values {
        digest.update(value.to_le_bytes());
    }
    hex(&digest.finalize())
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-105 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

fn tb(numerator: u32, denominator: u32) -> TimeBase {
    TimeBase::new(numerator, denominator).expect("valid time base")
}

fn rate(numerator: u32, denominator: u32) -> PlaybackRate {
    PlaybackRate::new(numerator, denominator).expect("valid rate")
}

/// EC-021 (P1): variable frame rate is scheduled by the stream timestamps, never by
/// `index / nominal_fps`.
#[test]
fn ec_021_variable_frame_rate_schedules_by_timestamps_not_index_over_nominal_fps() {
    // 90 kHz stream, nominal 30 fps (3000 ticks) but with 3000, 1500, 12000 and 3000 tick gaps.
    let pts_ticks = [0_i64, 3_000, 4_500, 16_500, 19_500];
    let mut timeline = TimestampNormalizer::new(tb(1, 90_000), 33_333).expect("normalizer");
    let frames: Vec<ScheduledFrame> = pts_ticks
        .iter()
        .map(|ticks| {
            timeline
                .normalize(Some(*ticks), None)
                .expect("monotonic pts")
        })
        .collect();
    let pts_us: Vec<i64> = frames.iter().map(|frame| frame.pts_us()).collect();
    assert_eq!(pts_us, [0, 33_333, 50_000, 183_333, 216_667]);

    // A nominal-FPS schedule would have placed frame 3 at 3 * 33_333 us; the timestamp-driven
    // schedule must differ and must keep the long gap.
    let nominal_frame3_us = 3 * 33_333;
    assert_ne!(pts_us[3], nominal_frame3_us);
    assert_eq!(newest_due_frame(&frames, nominal_frame3_us), Some(2));
    assert_eq!(newest_due_frame(&frames, 183_332), Some(2));
    assert_eq!(newest_due_frame(&frames, 183_333), Some(3));

    // Wall-clock deadlines follow the same irregular timestamps (rate 1x, origin 0).
    let clock = MediaClock::new(0, MonoTime::from_nanos(0), rate(1, 1)).expect("clock");
    let deadlines: Vec<u64> = frames
        .iter()
        .map(|frame| {
            clock
                .deadline_for(frame.pts_us())
                .expect("deadline")
                .as_nanos()
        })
        .collect();
    assert_eq!(
        deadlines,
        [0, 33_333_000, 50_000_000, 183_333_000, 216_667_000]
    );
    receipt(
        "EC-021",
        &fixture_hash("vfr-90khz-ticks", &pts_ticks),
        "deadlines-follow-source-pts-gap-12000-ticks-not-index-over-30fps",
    );
}

/// EC-023 (P1): missing or nonmonotonic timestamps are repaired by a documented rule or
/// rejected; the scheduler never produces a negative or wrapped deadline.
#[test]
fn ec_023_missing_or_nonmonotonic_timestamps_repair_or_reject_never_negative_sleep() {
    let input: [Option<i64>; 7] = [
        Some(100),
        None,
        Some(100),
        Some(90),
        Some(300),
        Some(250),
        Some(-1),
    ];
    let mut timeline = TimestampNormalizer::new(tb(1, 1_000), 40_000).expect("normalizer");
    let mut repaired: Vec<ScheduledFrame> = Vec::new();
    let mut rejected = 0;
    for pts in input {
        match timeline.normalize(pts, Some(40)) {
            Ok(frame) => repaired.push(frame),
            Err(error) => {
                assert_eq!(error, ClockError::NegativeTimestamp);
                rejected += 1;
            }
        }
    }
    assert_eq!(rejected, 1, "negative PTS is rejected, not scheduled");
    // Repaired timeline is strictly monotonic, source values are preserved, repairs flagged.
    let pts_us: Vec<i64> = repaired.iter().map(|frame| frame.pts_us()).collect();
    assert_eq!(
        pts_us,
        [100_000, 140_000, 180_000, 220_000, 300_000, 340_000]
    );
    assert!(pts_us.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(repaired[1].diagnostics().missing_pts());
    assert!(repaired[2].diagnostics().repeated_pts());
    assert!(repaired[3].diagnostics().backward_pts());
    assert_eq!(repaired[3].source_pts_ticks(), Some(90));
    assert!(repaired[5].diagnostics().backward_pts());

    // No sleep is negative: deadlines are monotonic `MonoTime`; a frame before the clock origin
    // is "already due" (zero wait) and `deadline_for` refuses to wrap instead of going negative.
    let clock = MediaClock::new(200_000, MonoTime::from_nanos(1_000), rate(1, 1)).expect("clock");
    assert_eq!(clock.is_due(100_000, MonoTime::from_nanos(1_000)), Ok(true));
    assert_eq!(clock.deadline_for(0), Err(ClockError::Overflow));
    let mut last = 0;
    for pts in &pts_us {
        if let Ok(deadline) = clock.deadline_for(*pts) {
            assert!(deadline.as_nanos() >= last);
            last = deadline.as_nanos();
        }
    }
    receipt(
        "EC-023",
        &fixture_hash("nonmonotonic-ms-ticks", &[100, -2, 100, 90, 300, 250, -1]),
        "repaired-monotonic-with-diagnostics-negative-pts-rejected-no-negative-deadline",
    );
}

fn raster(timestamp: u64) -> RasterDescriptorMetadata {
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

/// EC-024 (P0): a seek during conversion discards every frame of the old
/// generation, including queued descriptors and an outstanding lease.
#[test]
fn ec_024_seek_during_conversion_discards_old_generation_frames() {
    let resources = ResourceBudget::new(ResourceLimits::new(1, 1, 1, u64::MAX, u64::MAX));
    let limits = Budget::new(1 << 20, 1 << 20, 1 << 20);
    let token = CancellationToken::new();
    let handoff = BoundedHandoff::new(&resources, 1, 3, 3, 3, 1).expect("handoff");

    // Pre-seek conversion output: one frame already leased by the presenter, a newer one still queued.
    for stamp in [1_u64, 2, 3] {
        handoff
            .submit_frame(raster(stamp), &[stamp as u8, 0, 0], &limits, &token)
            .expect("old-generation frame");
    }
    let old_lease = handoff
        .receive_frame(&limits, &token)
        .expect("receive")
        .expect("frame");
    assert_eq!(old_lease.descriptor().generation, 1);
    handoff
        .submit_frame(raster(4), &[4, 0, 0], &limits, &token)
        .expect("queued old-generation frame");
    assert_eq!(handoff.queued_frames(), 1);

    // Seek: generation advances; nothing from generation 1 may be presented afterwards.
    let invalidated = handoff.invalidate_generation(2).expect("seek invalidation");
    assert!(invalidated >= 1);
    assert_eq!(handoff.queued_frames(), 0);
    assert_eq!(
        old_lease.with_pixels(|pixels| pixels.len()),
        Err(RuntimeError::StaleLease)
    );
    assert!(matches!(handoff.receive_frame(&limits, &token), Ok(None)));
    assert_eq!(
        handoff.invalidate_generation(2),
        Err(RuntimeError::StaleGeneration)
    );
    assert_eq!(
        handoff.invalidate_generation(1),
        Err(RuntimeError::StaleGeneration)
    );

    // A late old-generation conversion result cannot resurrect: only post-seek frames arrive.
    handoff
        .submit_frame(raster(90_000), &[0xA0, 0, 0], &limits, &token)
        .expect("new-generation frame");
    let new_lease = handoff
        .receive_frame(&limits, &token)
        .expect("receive")
        .expect("frame");
    assert_eq!(new_lease.descriptor().generation, 2);
    assert_eq!(new_lease.descriptor().media_timestamp_ns, 90_000);
    assert_eq!(new_lease.with_pixels(|pixels| pixels[0]), Ok(0xA0));

    // The media clock rebases at the seek instant so the new timeline starts at the target.
    let mut clock = MediaClock::new(0, MonoTime::from_nanos(0), rate(1, 1)).expect("clock");
    clock
        .seek(5_000_000, MonoTime::from_nanos(1_000_000))
        .expect("seek");
    assert_eq!(
        clock.media_time_at(MonoTime::from_nanos(1_000_000)),
        Ok(5_000_000)
    );
    receipt(
        "EC-024",
        &fixture_hash("seek-generation-1-to-2", &[1, 2, 3, 4, 90_000, 5_000_000]),
        "queued-and-leased-gen1-frames-discarded-only-gen2-frame-delivered",
    );
}

/// EC-022 (P0) and EC-025 (P1) need real packet/frame decoding (B-frame reordering, decoder
/// EAGAIN, seek to a non-keyframe boundary) through the FFmpeg-backed `ascii-media` worker, which
/// is absent on the recording host. This prints a not-run receipt and deliberately never a pass.
#[test]
fn ec_022_and_ec_025_are_not_run_without_the_native_ffmpeg_worker() {
    println!(
        "QA-105 receipt ec=EC-022,EC-025 result=not-run outcome=native-ffmpeg-worker-absent-on-host"
    );
}
