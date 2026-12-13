//! Portable editor model for AsciiWall: control catalog, shared-engine preview with
//! generation-aware cancellation, honest comparisons, a paused-frame inspector and preview-local
//! simulated interaction.
//!
//! This crate holds no conversion, matching or rendering algorithm of its own. It resolves
//! settings through `ascii-config`, plans preview quality through `ascii-render`, converts with
//! `ascii-convert` and feeds simulated input to `ascii-scene`. It has no platform dependency, so
//! it cannot request global input observation or OS window geometry. Native widgets bind to
//! these models; they do not reimplement them.
#![deny(unsafe_code)]

pub mod compare;
pub mod controls;
pub mod preview;
pub mod simulation;

pub use compare::{
    BasisField, BeforeAfterComparison, CellInspection, ComparisonError, InspectError, MatchScore,
    MatcherComparison, OriginalAsciiComparison, basis_differences, compare_matchers, inspect_cell,
};
pub use controls::{
    Applicability, Availability, BasicItem, CONTROL_SPECS, CatalogError, ControlGroup,
    ControlInput, ControlSpec, ControlTier, EditorControl, EffectiveExplanation, EntryError,
    SourceKind, Unit, basic_panel, build_controls, control_spec, editor_registry,
};
pub use preview::{
    ComparisonBasis, ConversionPlan, DEFAULT_PREVIEW_MAX_CELLS, Delivery, Matcher, PreviewError,
    PreviewFidelity, PreviewFrame, PreviewJob, PreviewPolicy, PreviewRequest, PreviewScheduler,
    PreviewState, SceneTime, render_preview,
};
pub use simulation::{InteractionOrigin, SIMULATION_NOTICE, SimulatedInteraction};
