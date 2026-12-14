//! Prototype fixtures for optional local signals (INT-006). Research only: nothing here opens
//! an audio device, microphone, loopback stream or system-load counter, and no adapter is enabled
//! at startup. These types pin the normalization, loss and policy behavior a future adapter must
//! preserve so the baseline wallpaper path stays independent of them.

/// Requested optional source. Only [`SignalSource::SelectedFile`] and [`SignalSource::Load`] are
/// ever candidates for a later adapter; capture sources need separate platform/permission/UI work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalSource {
    /// Amplitude/spectrum of an explicitly selected local file.
    SelectedFile,
    /// Bounded CPU/system-load measurement.
    Load,
    /// System loopback capture (research only).
    Loopback,
    /// Microphone capture (research only).
    Microphone,
}

/// Why an optional signal is not delivering values. Unavailable never disables baseline playback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    NotEnabled,
    NotImplemented,
    PermissionDenied,
    PausedOrLocked,
    NoSelection,
}

/// Explicit user policy; the default grants nothing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SignalPolicy {
    pub user_enabled: bool,
    pub permission_granted: bool,
    pub file_selected: bool,
    /// Separately stated explicit user policy allowing capture while paused/locked.
    pub allow_while_paused: bool,
}

/// Decide availability. Capture sources are never available (research only); rules cannot
/// escalate availability because this takes no rule input.
pub fn availability(
    source: SignalSource,
    policy: SignalPolicy,
    paused_or_locked: bool,
) -> Result<(), Unavailable> {
    if !policy.user_enabled {
        return Err(Unavailable::NotEnabled);
    }
    if matches!(source, SignalSource::Loopback | SignalSource::Microphone) {
        return Err(Unavailable::NotImplemented);
    }
    if source == SignalSource::SelectedFile && !policy.file_selected {
        return Err(Unavailable::NoSelection);
    }
    if !policy.permission_granted && source != SignalSource::SelectedFile {
        return Err(Unavailable::PermissionDenied);
    }
    if paused_or_locked && !policy.allow_while_paused {
        return Err(Unavailable::PausedOrLocked);
    }
    Ok(())
}

/// Clamp any sample to `[0, 1]`; NaN and infinities become neutral (0).
pub fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Smoothed level in `[0, 1]` that decays to neutral (0.0) when samples are missing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignalLevel {
    level: f32,
    attack: f32,
    decay: f32,
}

impl SignalLevel {
    /// `attack` and `decay` are per-step blend factors, clamped to `[0, 1]`.
    pub fn new(attack: f32, decay: f32) -> Self {
        Self {
            level: 0.0,
            attack: sanitize(attack),
            decay: sanitize(decay),
        }
    }

    pub fn level(&self) -> f32 {
        self.level
    }

    /// Feed one step; `None` is a missing sample and decays toward neutral.
    pub fn step(&mut self, sample: Option<f32>) -> f32 {
        let (target, rate) = match sample {
            Some(s) => {
                let s = sanitize(s);
                (
                    s,
                    if s >= self.level {
                        self.attack
                    } else {
                        self.decay
                    },
                )
            }
            None => (0.0, self.decay),
        };
        self.level = sanitize(self.level + (target - self.level) * rate);
        self.level
    }

    /// Pause/lock or denial: drop straight to neutral.
    pub fn reset(&mut self) {
        self.level = 0.0;
    }
}

/// Audio output ownership: muted by default, at most one playing output per source.
#[derive(Debug, Default)]
pub struct AudioPlayback {
    unmuted: bool,
    owner: Option<u32>,
}

impl AudioPlayback {
    pub fn is_muted(&self) -> bool {
        !self.unmuted
    }

    pub fn set_unmuted(&mut self, unmuted: bool) {
        self.unmuted = unmuted;
        if !unmuted {
            self.owner = None;
        }
    }

    /// Returns true if `output` now owns playback. Muted or already-owned returns false, so a
    /// second output never duplicates sound.
    pub fn try_play(&mut self, output: u32) -> bool {
        if !self.unmuted {
            return false;
        }
        match self.owner {
            None => {
                self.owner = Some(output);
                true
            }
            Some(o) => o == output,
        }
    }

    pub fn stop(&mut self, output: u32) {
        if self.owner == Some(output) {
            self.owner = None;
        }
    }

    pub fn owner(&self) -> Option<u32> {
        self.owner
    }
}
