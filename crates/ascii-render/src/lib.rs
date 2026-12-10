//! Bounded GPU presentation of immutable ASCII character frames.
#![forbid(unsafe_code)]

mod png_export;
mod renderer;
mod surface;

pub use png_export::PngExportError;
pub use renderer::{DeviceStatus, Error, PresenterStats, Renderer, SHADER_REVISION};
pub use surface::{PresentOutcome, RecoverableReason, RenderTarget, SkippedReason};
