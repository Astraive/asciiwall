//! Reserved later audio, system-signal and playlist control contracts (CFG-016).
//!
//! The eight descriptors are application (`A`) scope and phase `Later`: they
//! reserve exact source keys, types, defaults and bounds so the registry
//! rejects malformed requests, never exports them to portable packages and
//! persists them only as local application overrides. No audio engine, CPU
//! sampler or playlist scheduler exists; [`planning_state`] lets a settings
//! surface show these keys as unavailable planning entries without touching
//! the stored request, and [`next_playlist_entry`] is the pure, bounded
//! selection contract a later playlist runner must honour.

use crate::model::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};

/// Source-owned `audio.*`, `signals.cpu.*` and `playlist.*` descriptors for
/// CFG-016, ordered as in the settings reference.
#[must_use]
pub fn later_control_descriptors() -> [SettingDescriptor; 8] {
    use SettingType::{Boolean, Enum, Integer, Number};
    [
        descriptor(
            "audio.playback-enabled",
            SettingValue::Boolean(false),
            Boolean,
        ),
        descriptor(
            "audio.volume",
            SettingValue::Number(0.0),
            Number { min: 0.0, max: 1.0 },
        ),
        descriptor(
            "audio.analysis-source",
            SettingValue::text("none"),
            Enum {
                values: ["none", "selected-file", "system-loopback", "microphone"]
                    .map(Into::into)
                    .to_vec(),
            },
        ),
        descriptor(
            "audio.smoothing-ms",
            SettingValue::Integer(120),
            Integer { min: 0, max: 2000 },
        ),
        descriptor("signals.cpu.enabled", SettingValue::Boolean(false), Boolean),
        descriptor(
            "signals.cpu.interval-ms",
            SettingValue::Integer(1000),
            Integer {
                min: 250,
                max: 10000,
            },
        ),
        descriptor("playlist.shuffle", SettingValue::Boolean(false), Boolean),
        descriptor(
            "playlist.entry-seconds",
            SettingValue::Integer(300),
            Integer {
                min: 10,
                max: 86400,
            },
        ),
    ]
}

fn descriptor(name: &str, default: SettingValue, value_type: SettingType) -> SettingDescriptor {
    SettingDescriptor::new(
        SettingKey::new(name).expect("static later-control setting key"),
        default,
        value_type,
        SettingScope::A,
        SettingPhase::Later,
        None,
        InvalidationClass::Runtime,
        SemanticValidator::None,
    )
    .expect("valid later-control setting descriptor")
}

/// Why a later control is shown as planning-only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlanningState {
    /// Always `false` while no implementation exists.
    pub available: bool,
    /// Actionable, user-visible reason; the stored request is never altered.
    pub reason: &'static str,
}

/// Returns the planning/unavailable state for a reserved later control, or
/// `None` for any other key. The state is a display fact only: callers must
/// keep showing the unmodified request and effective value beside it.
#[must_use]
pub fn planning_state(key: &str) -> Option<PlanningState> {
    let reason = match key {
        "audio.playback-enabled" | "audio.volume" | "audio.smoothing-ms" => {
            "Planned for a later release: no audio engine exists, wallpapers stay muted."
        }
        "audio.analysis-source" => {
            "Planned for a later release: file, loopback and microphone analysis will each \
             need separate platform support and consent; none is available."
        }
        "signals.cpu.enabled" | "signals.cpu.interval-ms" => {
            "Planned for a later release: no CPU utilization observer exists."
        }
        "playlist.shuffle" | "playlist.entry-seconds" => {
            "Planned for a later release: no playlist scheduler exists."
        }
        _ => return None,
    };
    Some(PlanningState {
        available: false,
        reason,
    })
}

/// Outcome of choosing the next playlist entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NextEntry {
    /// A valid entry index.
    Entry(usize),
    /// No valid entry was found within the retry bound (or the list is empty).
    Exhausted,
}

/// Picks the next playlist entry deterministically from `seed`.
///
/// With `shuffle` the scan starts at a seed-derived index, otherwise just after
/// `previous`. Entries rejected by `is_valid` are skipped; at most
/// `max_retries + 1` candidates are validated (and never more than `count`), so an
/// all-invalid list always terminates. The previous entry is avoided whenever
/// another entry exists.
pub fn next_playlist_entry(
    count: usize,
    previous: Option<usize>,
    seed: u64,
    shuffle: bool,
    max_retries: u32,
    mut is_valid: impl FnMut(usize) -> bool,
) -> NextEntry {
    if count == 0 {
        return NextEntry::Exhausted;
    }
    let start = if shuffle {
        (splitmix64(seed) % count as u64) as usize
    } else {
        previous.map_or(0, |last| (last + 1) % count)
    };
    let mut probes_left = (max_retries as usize).saturating_add(1);
    for offset in 0..count {
        let candidate = (start + offset) % count;
        if count > 1 && previous == Some(candidate) {
            continue;
        }
        if is_valid(candidate) {
            return NextEntry::Entry(candidate);
        }
        probes_left -= 1;
        if probes_left == 0 {
            break;
        }
    }
    NextEntry::Exhausted
}

fn splitmix64(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
