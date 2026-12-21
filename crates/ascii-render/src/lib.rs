//! Bounded GPU presentation and terminal-safe export of immutable ASCII character frames.
//!
//! Text and ANSI export return a complete bounded buffer without writing to a destination.
//! Wallpaper and editor preview share one render plan ([`RenderPlan`]); the wgpu presenter,
//! static CPU rasterizer and bounded shell bridge ([`FrameBridge`]) present the same frames.
#![forbid(unsafe_code)]

mod color;
pub mod commit;
mod commit_targets;
mod cpu_raster;
mod export;
mod layout;
mod media_targets;
mod package_target;
mod png_export;
mod presenter;
mod preview;
mod renderer;
mod software;
mod surface;
pub mod transitions;
mod video_export;

pub use color::{
    COLOR_POLICY, Coverage, GPU_MAX_CHANNEL_DELTA, GPU_MEAN_CHANNEL_DELTA, Opacity,
    PremultipliedLinear, REFERENCE_MAX_CHANNEL_DELTA, composite_cell, linear_to_srgb,
    reference_cell_pixel, srgb_to_linear,
};
pub use commit_targets::{PngExportProducer, TextExportProducer};
pub use cpu_raster::{StaticRaster, rasterize_static, rasterize_viewport};
pub use export::{AnsiColorMode, ExportError, ExportOutput, ExportTarget, export};
pub use layout::{
    CellGeometry, LayoutError, MAX_SCALE_PERCENT, MAX_TARGET_EXTENT, MIN_SCALE_PERCENT,
    PlacementPolicy, ScaleFactor,
};
pub use media_targets::{
    AnimatedContainer, AsciiFrameSequence, ClipExportProducer, SequenceExportError,
    SequenceExportSpec, VideoExportProducer,
};
pub use package_target::PackageExportProducer;
pub use png_export::{PNG_FIDELITY_NOTE, PngColorTarget, PngExportError, PngExportReceipt};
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
pub use software::{PixelRect, SoftwareCanvas, SoftwareGlyphs};
pub use surface::{
    AlphaPreference, CapabilityError, FallbackMode, Generation, GpuUnavailable, Migration,
    PresentOutcome, RecoverableReason, RecoveryAction, RecoveryEvent, RecoveryPolicy,
    RecoveryStats, RenderTarget, SafeAssignment, SkippedReason, SurfaceRecovery, SurfaceSelection,
    required_device_limits,
};
pub use video_export::{
    ByteLedger, CancelSignal, MAX_VIDEO_EXPORT_EXTENT, Reservation, VIDEO_EXPORT_NOTICE,
    VideoExportBudget, VideoExportError, VideoExportReceipt, VideoExportRequest, VideoFrameSource,
    VideoProbe, VideoTarget, export_video,
};
