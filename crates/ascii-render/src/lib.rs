//! Bounded GPU presentation and terminal-safe export of immutable ASCII character frames.
//!
//! Text and ANSI export return a complete bounded buffer without writing to a destination.
#![forbid(unsafe_code)]

mod export;
mod png_export;
mod renderer;
mod surface;

pub use export::{AnsiColorMode, ExportError, ExportOutput, ExportTarget, export};
pub use png_export::PngExportError;
pub use renderer::{
    AtlasCache, AtlasSamplingMode, DeviceStatus, Error, PresenterStats, Renderer, SHADER_REVISION,
};
pub use surface::{
    AlphaPreference, CapabilityError, FallbackMode, Generation, GpuUnavailable, Migration,
    PresentOutcome, RecoverableReason, RecoveryAction, RecoveryEvent, RecoveryPolicy,
    RecoveryStats, RenderTarget, SafeAssignment, SkippedReason, SurfaceRecovery, SurfaceSelection,
    required_device_limits,
};
