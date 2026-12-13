//! Export job settings and independent job snapshots (CFG-015).
//!
//! The seven `export.*` descriptors are application-policy (`A`) scope with the
//! `job` change class: they are never eligible for portable package or preset
//! data. [`ExportJobSnapshot::bind`] copies the effective export request into
//! an owned, validated value and never reads or writes live grid/FPS settings,
//! so starting or editing an export cannot mutate live assignments. This
//! module supplies descriptors, pure validation and rational timestamps only;
//! it adds no encoder, output writer, rights review, or UI.

use crate::model::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};
use crate::resolve::EffectiveSettings;

/// Source-owned `export.*` descriptors for CFG-015, ordered as in the
/// settings reference. Consumers combine them with the other domain fragments.
#[must_use]
pub fn export_descriptors() -> [SettingDescriptor; 7] {
    [
        integer("export.columns", 240, 32, 1024),
        integer("export.width-px", 1920, 64, 8192),
        integer("export.height-px", 1080, 64, 8192),
        integer("export.fps", 30, 1, 120),
        boolean("export.include-original", false),
        boolean("export.overwrite", false),
        boolean("export.deterministic", true),
    ]
}

fn integer(name: &str, default: i64, min: i64, max: i64) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::Integer(default),
        SettingType::Integer { min, max },
    )
}

fn boolean(name: &str, default: bool) -> SettingDescriptor {
    descriptor(name, SettingValue::Boolean(default), SettingType::Boolean)
}

fn descriptor(name: &str, default: SettingValue, value_type: SettingType) -> SettingDescriptor {
    SettingDescriptor::new(
        SettingKey::new(name).expect("CFG-015 declares valid static setting keys"),
        default,
        value_type,
        SettingScope::A,
        SettingPhase::V1,
        None,
        InvalidationClass::Job,
        SemanticValidator::None,
    )
    .expect("CFG-015 export descriptor metadata is valid")
}

/// Caller-supplied resource caps for one export job. No defaults are invented:
/// the owning render/export service chooses them from its measured budgets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExportLimits {
    /// Maximum `width * height` of one frame.
    pub max_frame_pixels: u64,
    /// Maximum bytes of one tight RGBA8 frame (4 bytes per pixel).
    pub max_frame_bytes: u64,
    /// Maximum `frame pixels * frame count`, bounding total work.
    pub max_total_pixel_work: u64,
}

/// Why an export request cannot become a job snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportBindError {
    /// An export descriptor is absent or holds a value of the wrong kind.
    MissingOrMistyped(&'static str),
    /// `width * height` exceeds the caller's pixel cap although each axis is in range.
    FramePixelsExceeded { pixels: u64, limit: u64 },
    /// One RGBA8 frame exceeds the caller's memory cap.
    FrameBytesExceeded { bytes: u64, limit: u64 },
    /// Frames over the requested duration, times pixels, exceeds the work cap.
    WorkExceeded { work: u128, limit: u64 },
    /// The job needs zero frames (zero duration).
    EmptyDuration,
    /// `export.include-original` is on without a recorded rights/size review.
    OriginalRequiresRightsReview,
    /// The destination exists and `export.overwrite` is off.
    DestinationExists,
}

impl std::fmt::Display for ExportBindError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "export job rejected: {self:?}")
    }
}

impl std::error::Error for ExportBindError {}

/// A reduced rational `numerator / denominator` of seconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RationalTime {
    pub numerator: u64,
    pub denominator: u32,
}

/// Owned, validated copy of the effective export request. It holds no
/// reference to settings, so later setting changes cannot alter a running job
/// and creating it cannot alter live grid or frame-rate assignments.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExportJobSnapshot {
    columns: u32,
    width_px: u32,
    height_px: u32,
    fps: u32,
    include_original: bool,
    overwrite: bool,
    deterministic: bool,
    frame_count: u64,
}

impl ExportJobSnapshot {
    /// Binds `export.*` effective values for a job lasting `duration_ms`
    /// milliseconds. `original_rights_reviewed` records that the user reviewed
    /// rights and size for explicitly selected originals. Only pure checks run;
    /// the destination is checked separately by [`Self::check_destination`].
    pub fn bind(
        effective: &EffectiveSettings,
        duration_ms: u64,
        limits: &ExportLimits,
        original_rights_reviewed: bool,
    ) -> Result<Self, ExportBindError> {
        let columns = int(effective, "export.columns")?;
        let width_px = int(effective, "export.width-px")?;
        let height_px = int(effective, "export.height-px")?;
        let fps = int(effective, "export.fps")?;
        let include_original = flag(effective, "export.include-original")?;
        let overwrite = flag(effective, "export.overwrite")?;
        let deterministic = flag(effective, "export.deterministic")?;

        let pixels = u64::from(width_px) * u64::from(height_px);
        if pixels > limits.max_frame_pixels {
            return Err(ExportBindError::FramePixelsExceeded {
                pixels,
                limit: limits.max_frame_pixels,
            });
        }
        let bytes = pixels * 4;
        if bytes > limits.max_frame_bytes {
            return Err(ExportBindError::FrameBytesExceeded {
                bytes,
                limit: limits.max_frame_bytes,
            });
        }
        let frame_count = (u128::from(duration_ms) * u128::from(fps)).div_ceil(1000);
        if frame_count == 0 {
            return Err(ExportBindError::EmptyDuration);
        }
        let work = frame_count * u128::from(pixels);
        if work > u128::from(limits.max_total_pixel_work) {
            return Err(ExportBindError::WorkExceeded {
                work,
                limit: limits.max_total_pixel_work,
            });
        }
        if include_original && !original_rights_reviewed {
            return Err(ExportBindError::OriginalRequiresRightsReview);
        }
        Ok(Self {
            columns,
            width_px,
            height_px,
            fps,
            include_original,
            overwrite,
            deterministic,
            frame_count: u64::try_from(frame_count).expect("frame count bounded by work cap"),
        })
    }

    /// Refuses to replace an existing destination unless `export.overwrite`
    /// was requested. Writers must still use atomic temporary output.
    pub fn check_destination(&self, destination_exists: bool) -> Result<(), ExportBindError> {
        if destination_exists && !self.overwrite {
            Err(ExportBindError::DestinationExists)
        } else {
            Ok(())
        }
    }

    /// Presentation time of frame `index` as an exact reduced rational
    /// (`index / fps` seconds); never a float accumulation.
    #[must_use]
    pub fn frame_time(&self, index: u64) -> RationalTime {
        let divisor = gcd(index, u64::from(self.fps));
        RationalTime {
            numerator: index / divisor,
            denominator: u32::try_from(u64::from(self.fps) / divisor)
                .expect("denominator is at most fps"),
        }
    }

    #[must_use]
    pub fn columns(&self) -> u32 {
        self.columns
    }
    #[must_use]
    pub fn width_px(&self) -> u32 {
        self.width_px
    }
    #[must_use]
    pub fn height_px(&self) -> u32 {
        self.height_px
    }
    #[must_use]
    pub fn fps(&self) -> u32 {
        self.fps
    }
    #[must_use]
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }
    #[must_use]
    pub fn include_original(&self) -> bool {
        self.include_original
    }
    #[must_use]
    pub fn overwrite(&self) -> bool {
        self.overwrite
    }
    #[must_use]
    pub fn deterministic(&self) -> bool {
        self.deterministic
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if a == 0 {
        return b;
    }
    let (mut a, mut b) = (a, b);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn int(effective: &EffectiveSettings, key: &'static str) -> Result<u32, ExportBindError> {
    match effective.get_str(key).map(|value| value.effective()) {
        Some(SettingValue::Integer(value)) => {
            u32::try_from(*value).map_err(|_| ExportBindError::MissingOrMistyped(key))
        }
        _ => Err(ExportBindError::MissingOrMistyped(key)),
    }
}

fn flag(effective: &EffectiveSettings, key: &'static str) -> Result<bool, ExportBindError> {
    match effective.get_str(key).map(|value| value.effective()) {
        Some(SettingValue::Boolean(value)) => Ok(*value),
        _ => Err(ExportBindError::MissingOrMistyped(key)),
    }
}
