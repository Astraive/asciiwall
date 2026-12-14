//! Portable view models for the AsciiWall desktop controls.
//!
//! This crate turns validated settings ([`ascii_config::EffectiveSettings`]),
//! registry descriptors and host capability facts into inspector, editor and
//! Displays models. It owns user flows and the commands they may emit; it does
//! not own settings validation (`ascii-config`), rule evaluation or host
//! observation (runtime and platform owners). Host and UI crates are leaves:
//! nothing depends on `ascii-ui`, and `ascii-ui` does not depend on
//! `ascii-platform`. The desktop application maps platform capability records
//! into [`capability::HostCapabilities`] before building these models.
//!
//! The shared-engine preview (UIX-003) lives in [`preview`], [`controls`], [`compare`] and
//! [`simulation`]. It holds no conversion, matching or rendering algorithm of its own: it
//! resolves settings through `ascii-config`, plans preview quality through `ascii-render`,
//! converts with `ascii-convert` and feeds preview-local simulated input to `ascii-scene`.
//!
//! The native shell (UIX-001) lives in [`shell`] (navigation, focus traversal, local shortcuts,
//! tray actions, close and relaunch), [`status`] (truthful persistent status), [`first_run`]
//! (offline first launch), [`errors`] (seven user-facing error categories) and [`progress`]
//! (cancellable phase-based progress).
//!
//! Localization and accessibility text (ACC-003) live in [`locale`] (keyed, parameterized,
//! plural/number/date-aware messages, `ui.language` resolution, safe user names) and
//! [`accessibility`] (announcements, wrapping at narrow/200-percent layouts, focus order).
//!
//! The accessibility policy (ACC-002) lives in [`access_policy`]: live reduced-motion, contrast,
//! preview-motion and independent UI scale models.
//!
//! The export review wizard and batch receipts (UIX-007) live in [`export`]. They plan exports
//! from the live assignment's copied settings and commit through the VID-014 transaction in
//! `ascii-render`; nothing there uploads or changes the live assignment.
//!
//! The Library page (UIX-004) lives in [`library`]: offline list, filters and details, the
//! separately enabled catalog view, per-item import receipts with cancel, ID/version conflicts
//! and dependency-aware removal. It also holds source and font repair (UIX-005).
//!
//! Scene-defined custom controls (UIX-008) live in [`custom_controls`]; local variants, preset
//! sections and portable variant export live in [`variant`].
//!
//! Nothing here renders widgets: a native egui front end binds to these models.
#![deny(unsafe_code)]

pub mod access_policy;
pub mod accessibility;
pub mod capability;
pub mod compare;
pub mod controls;
pub mod custom_controls;
pub mod displays;
pub mod editor;
pub mod errors;
pub mod export;
pub mod first_run;
pub mod gallery;
pub mod library;
pub mod locale;
pub mod preview;
pub mod progress;
pub mod reaction;
pub mod repertoire;
pub mod settings;
pub mod settings_page;
pub mod shell;
pub mod simulation;
pub mod status;
pub mod variant;

pub use compare::{
    BasisField, BeforeAfterComparison, CellInspection, ComparisonError, InspectError, MatchScore,
    MatcherComparison, OriginalAsciiComparison, basis_differences, compare_matchers, inspect_cell,
};
pub use controls::{
    Applicability, Availability, BasicItem, CONTROL_SPECS, CatalogError, ControlGroup,
    ControlInput, ControlSpec, ControlTier, EditorControl, EffectiveExplanation, EntryError,
    SliderKey, SourceKind, Unit, basic_panel, build_controls, control_spec, editor_registry,
};
pub use preview::{
    ComparisonBasis, ConversionPlan, DEFAULT_PREVIEW_MAX_CELLS, Delivery, Matcher, PreviewError,
    PreviewFidelity, PreviewFrame, PreviewJob, PreviewPolicy, PreviewRequest, PreviewScheduler,
    PreviewState, SceneTime, render_preview,
};
pub use repertoire::{ApplyError, RepertoireEditor, RepertoireRow, RepertoireSummary, RowState};
pub use simulation::{InteractionOrigin, SIMULATION_NOTICE, SimulatedInteraction};

/// Primary navigation pages (see `docs/ui/information-architecture.md`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Page {
    Library,
    Editor,
    Displays,
    Settings,
}

impl Page {
    /// All primary pages in navigation order.
    pub const ALL: [Self; 4] = [Self::Library, Self::Editor, Self::Displays, Self::Settings];
}

/// Primary navigation. No permission, capability or consent state can block
/// moving between pages: a denied observer only limits the controls that need
/// it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Navigation {
    current: Page,
}

impl Default for Navigation {
    fn default() -> Self {
        Self::new()
    }
}

impl Navigation {
    /// Starts on the Library page.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            current: Page::Library,
        }
    }

    #[must_use]
    pub const fn current(self) -> Page {
        self.current
    }

    /// Moves to `page`. Always succeeds.
    pub fn go(&mut self, page: Page) -> Page {
        self.current = page;
        page
    }
}
