//! Bounded GPU presentation and terminal-safe export of immutable ASCII character frames.
//!
//! Text and ANSI export return a complete bounded buffer without writing to a destination.
//! Wallpaper and editor preview share one render plan ([`RenderPlan`]); the wgpu presenter,
//! static CPU rasterizer and bounded shell bridge ([`FrameBridge`]) present the same frames.
#![forbid(unsafe_code)]

mod cpu_raster;
mod export;
mod png_export;
mod presenter;
mod preview;
mod renderer;
mod surface;

pub use cpu_raster::{StaticRaster, rasterize_static};
pub use export::{AnsiColorMode, ExportError, ExportOutput, ExportTarget, export};
pub use png_export::PngExportError;
pub use presenter::{
    BridgeCapabilities, BridgeEffects, BridgeError, BridgeFrame, BridgeStats, BridgeTransport,
    ClockReversed, FrameBridge, FrameRate, GLYPH_GRID_RECORD_BYTES, MAX_BRIDGE_PAYLOAD_BYTES,
    MAX_BRIDGE_QUEUE_DEPTH, MAX_FRAME_RATE_HZ, MonotonicInstant, PresentFeedback, PresenterRoute,
    RedrawDecision, RedrawReason, RedrawScheduler, SchedulerStats, SubmitReport,
};
pub use preview::{
    PreviewDisclosure, PreviewMode, ReducedPreviewLimits, RenderKey, RenderPlan, RenderPurpose,
    RenderQuality, VisualSettings,
};
pub use renderer::{
    AtlasCache, AtlasSamplingMode, DeviceStatus, Error, PresenterStats, Renderer, SHADER_REVISION,
};
pub use surface::{
    AlphaPreference, CapabilityError, FallbackMode, Generation, GpuUnavailable, Migration,
    PresentOutcome, RecoverableReason, RecoveryAction, RecoveryEvent, RecoveryPolicy,
    RecoveryStats, RenderTarget, SafeAssignment, SkippedReason, SurfaceRecovery, SurfaceSelection,
    required_device_limits,
};
