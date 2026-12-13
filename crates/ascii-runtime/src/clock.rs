//! Rational media-time normalization and monotonic playback scheduling.
//!
//! This module owns only portable arithmetic. It does not pace a decoder or perform I/O; callers
//! continue decoding reference frames and use [`OutputRateLimiter`] to bound presentation work.

/// A monotonic runtime instant measured in nanoseconds from an arbitrary process-local origin.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct MonoTime(u64);

impl MonoTime {
    #[must_use]
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }

    #[must_use]
    pub const fn as_nanos(self) -> u64 {
        self.0
    }
}

/// Positive rational value with a reduced, canonical representation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rational {
    numerator: u32,
    denominator: u32,
}

impl Rational {
    pub fn new(numerator: u32, denominator: u32) -> Result<Self, ClockError> {
        if numerator == 0 || denominator == 0 {
            return Err(ClockError::ZeroRationalComponent);
        }
        let divisor = gcd(numerator, denominator);
        Ok(Self {
            numerator: numerator / divisor,
            denominator: denominator / divisor,
        })
    }

    #[must_use]
    pub const fn numerator(self) -> u32 {
        self.numerator
    }
    #[must_use]
    pub const fn denominator(self) -> u32 {
        self.denominator
    }
}

/// Stream timestamp units: one timestamp tick is `numerator / denominator` seconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeBase(Rational);

impl TimeBase {
    pub fn new(numerator: u32, denominator: u32) -> Result<Self, ClockError> {
        Ok(Self(Rational::new(numerator, denominator)?))
    }

    #[must_use]
    pub const fn numerator(self) -> u32 {
        self.0.numerator
    }
    #[must_use]
    pub const fn denominator(self) -> u32 {
        self.0.denominator
    }

    /// Rescales one signed stream timestamp to the core's microsecond media time.
    /// Exact halves round away from zero; all other fractions round to nearest.
    pub fn ticks_to_micros(self, ticks: i64) -> Result<i64, ClockError> {
        let scaled = i128::from(ticks)
            .checked_mul(i128::from(self.numerator()))
            .and_then(|value| value.checked_mul(1_000_000))
            .ok_or(ClockError::Overflow)?;
        let rounded = round_nearest(scaled, i128::from(self.denominator()));
        i64::try_from(rounded).map_err(|_| ClockError::Overflow)
    }

    /// Rescales a positive stream duration to microseconds, rounding up so it is never shortened.
    pub fn duration_ticks_to_micros(self, ticks: i64) -> Result<i64, ClockError> {
        if ticks <= 0 {
            return Err(ClockError::InvalidDuration);
        }
        let scaled = i128::from(ticks)
            .checked_mul(i128::from(self.numerator()))
            .and_then(|value| value.checked_mul(1_000_000))
            .ok_or(ClockError::Overflow)?;
        let divisor = i128::from(self.denominator());
        let micros = scaled / divisor + i128::from(scaled % divisor != 0);
        i64::try_from(micros).map_err(|_| ClockError::Overflow)
    }
}

/// Failures that prevent authoritative media scheduling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockError {
    ZeroRationalComponent,
    InvalidPlaybackRate,
    InvalidDuration,
    NegativeTimestamp,
    NegativeMediaTime,
    ClockReversed,
    Paused,
    Overflow,
}

/// Playback speed is restricted to 1/16x through 16x, inclusive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaybackRate(Rational);

impl PlaybackRate {
    pub fn new(numerator: u32, denominator: u32) -> Result<Self, ClockError> {
        let rate =
            Rational::new(numerator, denominator).map_err(|_| ClockError::InvalidPlaybackRate)?;
        if u64::from(rate.numerator) * 16 < u64::from(rate.denominator)
            || u64::from(rate.numerator) > u64::from(rate.denominator) * 16
        {
            return Err(ClockError::InvalidPlaybackRate);
        }
        Ok(Self(rate))
    }

    #[must_use]
    pub const fn numerator(self) -> u32 {
        self.0.numerator
    }
    #[must_use]
    pub const fn denominator(self) -> u32 {
        self.0.denominator
    }
}

/// Monotonic mapping from signed media microseconds to runtime nanoseconds.
///
/// `pause` captures the exact current media position; `resume` rebases the runtime epoch. Seeking,
/// rate changes, and timestamp discontinuities likewise rebase at the supplied monotonic instant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MediaClock {
    media_epoch_us: i64,
    runtime_epoch: MonoTime,
    rate: PlaybackRate,
    paused: bool,
}

impl MediaClock {
    pub fn new(
        media_epoch_us: i64,
        runtime_epoch: MonoTime,
        rate: PlaybackRate,
    ) -> Result<Self, ClockError> {
        if media_epoch_us < 0 {
            return Err(ClockError::NegativeMediaTime);
        }
        Ok(Self {
            media_epoch_us,
            runtime_epoch,
            rate,
            paused: false,
        })
    }

    #[must_use]
    pub const fn is_paused(self) -> bool {
        self.paused
    }
    #[must_use]
    pub const fn rate(self) -> PlaybackRate {
        self.rate
    }

    pub fn media_time_at(self, now: MonoTime) -> Result<i64, ClockError> {
        if self.paused {
            return Ok(self.media_epoch_us);
        }
        let elapsed_ns = now
            .0
            .checked_sub(self.runtime_epoch.0)
            .ok_or(ClockError::ClockReversed)?;
        let elapsed_us = u128::from(elapsed_ns)
            .checked_mul(u128::from(self.rate.numerator()))
            .ok_or(ClockError::Overflow)?
            / (1_000_u128 * u128::from(self.rate.denominator()));
        let elapsed_us = i64::try_from(elapsed_us).map_err(|_| ClockError::Overflow)?;
        self.media_epoch_us
            .checked_add(elapsed_us)
            .ok_or(ClockError::Overflow)
    }

    /// Returns the runtime deadline for a media timestamp; deadlines never wrap.
    pub fn deadline_for(self, media_time_us: i64) -> Result<MonoTime, ClockError> {
        if self.paused {
            return Err(ClockError::Paused);
        }
        let deadline = self.signed_deadline_for(media_time_us)?;
        let deadline = u64::try_from(deadline).map_err(|_| ClockError::Overflow)?;
        Ok(MonoTime(deadline))
    }

    fn signed_deadline_for(self, media_time_us: i64) -> Result<i128, ClockError> {
        let delta_us = i128::from(media_time_us) - i128::from(self.media_epoch_us);
        let numerator = delta_us
            .checked_mul(i128::from(self.rate.denominator()))
            .and_then(|value| value.checked_mul(1_000))
            .ok_or(ClockError::Overflow)?;
        let denominator = i128::from(self.rate.numerator());
        // Round deadlines toward the future so an early sub-nanosecond approximation cannot
        // present a frame before its media timestamp.
        let delta_ns = div_ceil_signed(numerator, denominator);
        i128::from(self.runtime_epoch.0)
            .checked_add(delta_ns)
            .ok_or(ClockError::Overflow)
    }

    /// Tests a timestamp against monotonic time without using the optional wall clock.
    /// A deadline before the monotonic origin is already due, even though it cannot be
    /// represented by [`MonoTime`] and `deadline_for` returns an overflow for it.
    pub fn is_due(self, media_time_us: i64, now: MonoTime) -> Result<bool, ClockError> {
        if self.paused {
            return Ok(media_time_us <= self.media_epoch_us);
        }
        let deadline = self.signed_deadline_for(media_time_us)?;
        if deadline > i128::from(u64::MAX) {
            return Err(ClockError::Overflow);
        }
        Ok(deadline <= i128::from(now.0))
    }

    pub fn seek(&mut self, media_time_us: i64, now: MonoTime) -> Result<(), ClockError> {
        if media_time_us < 0 {
            return Err(ClockError::NegativeMediaTime);
        }
        if self.paused {
            if now < self.runtime_epoch {
                return Err(ClockError::ClockReversed);
            }
        } else {
            let _ = self.media_time_at(now)?;
        }
        self.media_epoch_us = media_time_us;
        self.runtime_epoch = now;
        Ok(())
    }

    /// Rebase after an input timestamp discontinuity without changing the playback rate.
    pub fn rebase_discontinuity(
        &mut self,
        media_time_us: i64,
        now: MonoTime,
    ) -> Result<(), ClockError> {
        self.seek(media_time_us, now)
    }

    pub fn set_rate(&mut self, rate: PlaybackRate, now: MonoTime) -> Result<(), ClockError> {
        if !self.paused {
            self.media_epoch_us = self.media_time_at(now)?;
            self.runtime_epoch = now;
        }
        self.rate = rate;
        Ok(())
    }

    pub fn pause(&mut self, now: MonoTime) -> Result<(), ClockError> {
        if !self.paused {
            self.media_epoch_us = self.media_time_at(now)?;
            self.runtime_epoch = now;
            self.paused = true;
        }
        Ok(())
    }

    pub fn resume(&mut self, now: MonoTime) -> Result<(), ClockError> {
        if self.paused {
            if now < self.runtime_epoch {
                return Err(ClockError::ClockReversed);
            }
            self.runtime_epoch = now;
            self.paused = false;
        }
        Ok(())
    }
}

/// Diagnostic flags describing timestamp normalization without erasing source values.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TimestampDiagnostics(u8);

impl TimestampDiagnostics {
    const MISSING_PTS: u8 = 1;
    const REPEATED_PTS: u8 = 2;
    const BACKWARD_PTS: u8 = 4;
    const MISSING_DURATION: u8 = 8;
    const INVALID_DURATION: u8 = 16;
    const OVERLAPPING_PTS: u8 = 32;

    #[must_use]
    pub const fn missing_pts(self) -> bool {
        self.0 & Self::MISSING_PTS != 0
    }
    #[must_use]
    pub const fn repeated_pts(self) -> bool {
        self.0 & Self::REPEATED_PTS != 0
    }
    #[must_use]
    pub const fn backward_pts(self) -> bool {
        self.0 & Self::BACKWARD_PTS != 0
    }
    #[must_use]
    pub const fn missing_duration(self) -> bool {
        self.0 & Self::MISSING_DURATION != 0
    }
    #[must_use]
    pub const fn invalid_duration(self) -> bool {
        self.0 & Self::INVALID_DURATION != 0
    }

    #[must_use]
    pub const fn overlapping_pts(self) -> bool {
        self.0 & Self::OVERLAPPING_PTS != 0
    }
}

/// Source timing retained beside the monotonic scheduling values used by the runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScheduledFrame {
    source_pts_ticks: Option<i64>,
    source_duration_ticks: Option<i64>,
    pts_us: i64,
    duration_us: i64,
    diagnostics: TimestampDiagnostics,
}

impl ScheduledFrame {
    #[must_use]
    pub const fn source_pts_ticks(self) -> Option<i64> {
        self.source_pts_ticks
    }
    #[must_use]
    pub const fn source_duration_ticks(self) -> Option<i64> {
        self.source_duration_ticks
    }
    #[must_use]
    pub const fn pts_us(self) -> i64 {
        self.pts_us
    }
    #[must_use]
    pub const fn duration_us(self) -> i64 {
        self.duration_us
    }
    #[must_use]
    pub const fn diagnostics(self) -> TimestampDiagnostics {
        self.diagnostics
    }
    fn end_us(self) -> Result<i64, ClockError> {
        self.pts_us
            .checked_add(self.duration_us)
            .ok_or(ClockError::Overflow)
    }
}

/// Deterministic timestamp repair: missing PTS starts at zero or the prior frame end; repeated or
/// backward source PTS is moved to the prior frame end. Increasing source PTS is preserved even if
/// it overlaps the prior duration, with a diagnostic; if it would reorder a frame placed by a
/// missing-PTS repair, it is moved to the prior end and diagnosed. Negative PTS is rejected.
/// Missing/nonpositive duration uses the configured positive fallback. Source ticks are retained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimestampNormalizer {
    time_base: TimeBase,
    fallback_duration_us: i64,
    previous: Option<ScheduledFrame>,
    previous_source_pts_ticks: Option<i64>,
}

impl TimestampNormalizer {
    pub fn new(time_base: TimeBase, fallback_duration_us: i64) -> Result<Self, ClockError> {
        if fallback_duration_us <= 0 {
            return Err(ClockError::InvalidDuration);
        }
        Ok(Self {
            time_base,
            fallback_duration_us,
            previous: None,
            previous_source_pts_ticks: None,
        })
    }

    pub fn normalize(
        &mut self,
        pts_ticks: Option<i64>,
        duration_ticks: Option<i64>,
    ) -> Result<ScheduledFrame, ClockError> {
        let mut diagnostics = TimestampDiagnostics::default();
        let candidate_us = match pts_ticks {
            Some(ticks) => {
                if ticks < 0 {
                    return Err(ClockError::NegativeTimestamp);
                }
                Some(self.time_base.ticks_to_micros(ticks)?)
            }
            None => {
                diagnostics.0 |= TimestampDiagnostics::MISSING_PTS;
                None
            }
        };
        let duration_us = match duration_ticks {
            Some(ticks) if ticks > 0 => self.time_base.duration_ticks_to_micros(ticks)?,
            Some(_) => {
                diagnostics.0 |= TimestampDiagnostics::INVALID_DURATION;
                self.fallback_duration_us
            }
            None => {
                diagnostics.0 |= TimestampDiagnostics::MISSING_DURATION;
                self.fallback_duration_us
            }
        };
        let previous_end = self.previous.map(ScheduledFrame::end_us).transpose()?;
        let pts_us = match (candidate_us, previous_end, self.previous) {
            (Some(value), Some(end), Some(previous)) => {
                match (pts_ticks, self.previous_source_pts_ticks) {
                    (Some(ticks), Some(previous_ticks)) if ticks == previous_ticks => {
                        diagnostics.0 |= TimestampDiagnostics::REPEATED_PTS;
                        end
                    }
                    (Some(ticks), Some(previous_ticks)) if ticks < previous_ticks => {
                        diagnostics.0 |= TimestampDiagnostics::BACKWARD_PTS;
                        end
                    }
                    _ if value < previous.pts_us => {
                        diagnostics.0 |= TimestampDiagnostics::OVERLAPPING_PTS;
                        end
                    }
                    _ => {
                        if value < end {
                            diagnostics.0 |= TimestampDiagnostics::OVERLAPPING_PTS;
                        }
                        value
                    }
                }
            }
            (Some(value), _, _) => value,
            (None, Some(end), _) => end,
            (None, None, _) => 0,
        };
        let frame = ScheduledFrame {
            source_pts_ticks: pts_ticks,
            source_duration_ticks: duration_ticks,
            pts_us,
            duration_us,
            diagnostics,
        };
        let _ = frame.end_us()?;
        self.previous = Some(frame);

        if let Some(source_pts_ticks) = pts_ticks {
            self.previous_source_pts_ticks = Some(source_pts_ticks);
        }
        Ok(frame)
    }
}

/// Finds the newest frame whose actual scheduled PTS is due; no nominal-FPS synthesis is used.
#[must_use]
pub fn newest_due_frame(frames: &[ScheduledFrame], media_time_us: i64) -> Option<usize> {
    let mut newest = None;
    for (index, frame) in frames.iter().enumerate() {
        if frame.pts_us <= media_time_us
            && newest.is_none_or(|previous: usize| frames[previous].pts_us <= frame.pts_us)
        {
            newest = Some(index);
        }
    }
    newest
}

/// Bounds presentation/conversion frequency only. It never authorizes dropping compressed decode
/// references; invoke it after decoding has made a frame available to present.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputRateLimiter {
    period_ns: u64,
    next_allowed: Option<MonoTime>,
    last_now: Option<MonoTime>,
}

impl OutputRateLimiter {
    pub fn new(max_fps: Rational) -> Result<Self, ClockError> {
        if u64::from(max_fps.numerator) > u64::from(max_fps.denominator) * 1_000 {
            return Err(ClockError::InvalidPlaybackRate);
        }
        let numerator = 1_000_000_000_u128 * u128::from(max_fps.denominator);
        let period = numerator / u128::from(max_fps.numerator)
            + u128::from(!numerator.is_multiple_of(u128::from(max_fps.numerator)));
        let period_ns = u64::try_from(period).map_err(|_| ClockError::Overflow)?;
        Ok(Self {
            period_ns,
            next_allowed: None,
            last_now: None,
        })
    }

    pub fn should_present(&mut self, now: MonoTime) -> Result<bool, ClockError> {
        if self.last_now.is_some_and(|last| now < last) {
            return Err(ClockError::ClockReversed);
        }
        self.last_now = Some(now);
        if self.next_allowed.is_some_and(|next| now < next) {
            return Ok(false);
        }
        self.next_allowed = Some(MonoTime(
            now.0
                .checked_add(self.period_ns)
                .ok_or(ClockError::Overflow)?,
        ));
        Ok(true)
    }
}

fn gcd(mut left: u32, mut right: u32) -> u32 {
    while right != 0 {
        let remainder = left % right;
        left = right;
        right = remainder;
    }
    left
}

fn round_nearest(value: i128, divisor: i128) -> i128 {
    let quotient = value / divisor;
    let remainder = value % divisor;
    if remainder.abs() * 2 >= divisor {
        quotient + value.signum()
    } else {
        quotient
    }
}

fn div_ceil_signed(numerator: i128, denominator: i128) -> i128 {
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    if remainder > 0 {
        quotient + 1
    } else {
        quotient
    }
}
