//! Export review wizard, exact job-plan preview and cancellable batch receipts (UIX-007).
//!
//! [`ExportWizard`] is the portable model behind the export dialog. It walks the documented
//! review order (mode, assets, rights, originals, private metadata, validation, destination,
//! review) and emits only [`ExportCommand`]s. It never uploads: the command set has no network,
//! sharing or publication variant, and community contribution is a separate workflow.
//!
//! * **Exact preview.** Every field the dialog shows comes from an [`ExportJobPlan`], the same
//!   value sent to the export service with [`ExportCommand::ValidatePlan`]. The preview is only
//!   available once the service has answered with an identical validated snapshot; any later
//!   edit makes that snapshot stale and hides the preview again.
//! * **Representation loss.** Choosing a baked mode first raises a pending mode change that names
//!   its [`RepresentationLoss`]es (text loses foreground/background richness, baked PNG/video
//!   lose editable character structure). The mode changes only after explicit confirmation.
//! * **Rights and privacy.** Originals are excluded until selected one by one; an original whose
//!   rights forbid redistribution cannot be selected. A local import is always labelled
//!   "redistribution not cleared". Diagnostics, path history, machine identifiers, app rules and
//!   permissions are excluded from every plan and listed in the review.
//! * **Warnings before Save.** Mode loss, rights, original inclusion (with its size consequence),
//!   font substitution and private-field exclusion are [`ExportWarning`]s. Save is refused until
//!   each current warning has been acknowledged and an existing destination has explicit
//!   overwrite consent.
//! * **Live assignment untouched.** The wizard copies the live assignment's output settings when
//!   it opens. Export grid/frame-rate edits change only that copy; no command can address the
//!   live assignment, the package or the source originals.
//!
//! [`run_batch`] exports several plans through the VID-014 transaction
//! ([`ascii_render::commit::export`]) with bounded concurrency, per-item destination naming,
//! explicit per-item overwrite consent and one [`BatchReceipt`]. Each output is checked against
//! its plan before it is committed, so a failed or canceled item never leaves a success-named
//! file; the transaction removes its staging file and keeps completed outputs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::progress::{CountSource, LongTask, ProgressError};
use ascii_core::CancellationToken;
use ascii_render::AnsiColorMode;
use ascii_render::commit::{
    Committer, ExportAdmission, ExportFailure, ExportProducer, ExportReceipt, ExportRequest,
    FailureOutcome, FailureReason, ProduceError, ProducedMetadata, TargetKind, ValidationReport,
    export,
};

/// Maximum items in one batch.
pub const MAX_BATCH_ITEMS: usize = 64;
/// Maximum simultaneous exports a batch may run.
pub const MAX_BATCH_CONCURRENCY: usize = 4;
/// Maximum assets an export source may list.
pub const MAX_EXPORT_ASSETS: usize = 256;
/// Maximum metadata fields an export source may list.
pub const MAX_METADATA_FIELDS: usize = 256;
/// Maximum bytes of a sanitized output file stem.
pub const MAX_OUTPUT_STEM_BYTES: usize = 96;
/// Largest character grid side an export plan accepts.
pub const MAX_EXPORT_GRID_SIDE: u32 = 4096;

/// What the export writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportMode {
    /// Portable `.asciiwall` source package: editable characters, settings and permitted assets.
    PortableSource,
    /// Plain text rows (glyphs only).
    BakedText,
    /// Text rows with ANSI SGR colors.
    BakedAnsi(AnsiColorMode),
    /// A still PNG image.
    BakedPng,
    /// A rendered video file.
    BakedVideo,
}

impl ExportMode {
    /// The VID-014 artifact kind this mode commits.
    #[must_use]
    pub const fn target(self) -> TargetKind {
        match self {
            Self::PortableSource => TargetKind::Package,
            Self::BakedText => TargetKind::Text,
            Self::BakedAnsi(_) => TargetKind::Ansi,
            Self::BakedPng => TargetKind::Png,
            Self::BakedVideo => TargetKind::Video,
        }
    }

    /// Whether this is a baked (non-editable) representation.
    #[must_use]
    pub const fn is_baked(self) -> bool {
        !matches!(self, Self::PortableSource)
    }

    /// Stable label shown in the preview.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PortableSource => "portable source (.asciiwall)",
            Self::BakedText => "baked text",
            Self::BakedAnsi(AnsiColorMode::Ansi16) => "baked ANSI (16 colors)",
            Self::BakedAnsi(AnsiColorMode::Ansi256) => "baked ANSI (256 colors)",
            Self::BakedAnsi(AnsiColorMode::TrueColor) => "baked ANSI (true color)",
            Self::BakedPng => "baked PNG still",
            Self::BakedVideo => "baked video",
        }
    }

    /// What this representation loses relative to the portable source.
    #[must_use]
    pub fn losses(self) -> Vec<RepresentationLoss> {
        match self {
            Self::PortableSource => Vec::new(),
            Self::BakedText => vec![
                RepresentationLoss::ForegroundBackgroundRichness,
                RepresentationLoss::LiveSceneBehavior,
            ],
            Self::BakedAnsi(AnsiColorMode::TrueColor) => {
                vec![RepresentationLoss::LiveSceneBehavior]
            }
            Self::BakedAnsi(_) => vec![
                RepresentationLoss::PaletteQuantization,
                RepresentationLoss::LiveSceneBehavior,
            ],
            Self::BakedPng => vec![
                RepresentationLoss::EditableCharacterStructure,
                RepresentationLoss::LiveSceneBehavior,
            ],
            Self::BakedVideo => vec![RepresentationLoss::EditableCharacterStructure],
        }
    }
}

/// A loss disclosed before changing representation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum RepresentationLoss {
    /// Text keeps glyphs only: per-cell foreground and background colors are dropped.
    ForegroundBackgroundRichness,
    /// Limited ANSI palettes quantize per-cell colors.
    PaletteQuantization,
    /// Pixels or video frames cannot be edited as characters again.
    EditableCharacterStructure,
    /// Scene time, reactions and settings are fixed into the output.
    LiveSceneBehavior,
}

impl RepresentationLoss {
    /// User-facing explanation.
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::ForegroundBackgroundRichness => {
                "Text export keeps characters only; foreground and background colors are lost."
            }
            Self::PaletteQuantization => "A limited ANSI palette approximates each cell's colors.",
            Self::EditableCharacterStructure => {
                "Baked pixels or video frames lose the editable character grid."
            }
            Self::LiveSceneBehavior => {
                "Scene animation, reactions and settings are fixed at export time."
            }
        }
    }
}

/// Where the content being exported came from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceOrigin {
    /// An installed or draft package (immutable bytes).
    Package {
        /// Package identity.
        id: String,
    },
    /// A file the user imported locally; its redistribution rights are not cleared.
    LocalImport,
    /// A procedural scene with no media source.
    Procedural,
}

impl SourceOrigin {
    /// Stable label shown in the preview.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Package { .. } => "package",
            Self::LocalImport => "local import",
            Self::Procedural => "procedural scene",
        }
    }
}

/// Redistribution rights of one asset.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Rights {
    /// Redistributable under `license`; `attribution` must travel with it.
    Redistributable {
        /// SPDX identifier or license name.
        license: String,
        /// Required attribution text.
        attribution: String,
    },
    /// May be used locally but not redistributed.
    NotRedistributable {
        /// License or reason.
        license: String,
    },
    /// A local import whose rights nobody has reviewed. Never shown as cleared.
    LocalImportUncleared,
}

impl Rights {
    /// Whether the asset may be placed in a shareable portable package.
    #[must_use]
    pub const fn redistribution_cleared(&self) -> bool {
        matches!(self, Self::Redistributable { .. })
    }

    /// License-summary label.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Redistributable {
                license,
                attribution,
            } => format!("{license}; attribution: {attribution}"),
            Self::NotRedistributable { license } => {
                format!("{license}; not redistributable")
            }
            Self::LocalImportUncleared => "local import; redistribution not cleared".to_owned(),
        }
    }
}

/// Role of an asset in the source.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum AssetRole {
    /// A font file.
    Font,
    /// Image media.
    Image,
    /// Video media.
    Video,
    /// Palette or color table.
    Palette,
}

/// One asset of the export source, as reported by the package/library services.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceAsset {
    /// Stable asset identity inside the source.
    pub id: String,
    /// Role.
    pub role: AssetRole,
    /// Size in bytes.
    pub bytes: u64,
    /// Rights.
    pub rights: Rights,
    /// `true` for an original (full-resolution source media) that is optional in a package;
    /// `false` for an asset the portable output requires.
    pub original: bool,
    /// Whether the services resolved the asset's bytes.
    pub resolved: bool,
}

/// Category of a metadata field the draft carries.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum MetadataCategory {
    /// Resolved visual choices (grid, palette, effects).
    Visual,
    /// Attribution and provenance (base package identity).
    Attribution,
    /// Diagnostic logs.
    Diagnostics,
    /// Local path history.
    PathHistory,
    /// Machine or device identifiers.
    MachineIdentifier,
    /// Per-app wallpaper rules.
    AppRules,
    /// Permission grants and consent state.
    Permissions,
}

impl MetadataCategory {
    /// Whether a portable export may contain fields of this category.
    #[must_use]
    pub const fn exportable(self) -> bool {
        matches!(self, Self::Visual | Self::Attribution)
    }
}

/// One metadata field the draft carries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetadataField {
    /// Field key, for example `diagnostics.last-log`.
    pub key: String,
    /// Category deciding whether it may be exported.
    pub category: MetadataCategory,
}

/// A font that will be replaced in the output.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct FontSubstitution {
    /// Font the source asked for.
    pub requested: String,
    /// Font the output will use.
    pub used: String,
    /// Why (missing, not redistributable, unsupported).
    pub reason: String,
}

/// Output settings copied from the live assignment when the wizard opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputSettings {
    /// Character grid `(columns, rows)`.
    pub grid: (u32, u32),
    /// Pixel resolution for raster/video outputs.
    pub resolution: (u32, u32),
    /// Frame rate; `None` for still sources.
    pub fps: Option<u32>,
    /// Duration; `None` when the source does not know it (live scenes, streams).
    pub duration: Option<Duration>,
    /// Effective `color.mode` label.
    pub color_mode: String,
}

/// The live assignment snapshot the wizard copies from. The wizard only ever reads it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveAssignment {
    /// Saved-assignment revision.
    pub revision: u64,
    /// The live output settings.
    pub settings: OutputSettings,
}

/// Everything the services report about the source being exported.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportSource {
    /// Source origin.
    pub origin: SourceOrigin,
    /// Assets, required and original.
    pub assets: Vec<SourceAsset>,
    /// Metadata fields the draft carries.
    pub metadata: Vec<MetadataField>,
    /// Font substitutions the output needs.
    pub font_substitutions: Vec<FontSubstitution>,
    /// Estimated bytes of the output excluding assets.
    pub base_output_bytes: u64,
}

/// Facts about the host's export capabilities.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExportCapabilities {
    /// The video encoder available, as `(codec, container extension)`; `None` when no
    /// encoder is usable.
    pub video_encoder: Option<(String, String)>,
    /// Upper bound on one output's size in bytes; `0` means no extra bound beyond the service.
    pub max_output_bytes: u64,
}

/// One asset written into the output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IncludedAsset {
    /// Asset identity.
    pub id: String,
    /// Role.
    pub role: AssetRole,
    /// Size in bytes.
    pub bytes: u64,
    /// Whether it is an explicitly selected original.
    pub original: bool,
}

/// The export job snapshot shared by the wizard, the service and the preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportJobPlan {
    /// Output mode.
    pub mode: ExportMode,
    /// Source kind label.
    pub source_kind: &'static str,
    /// Character grid `(columns, rows)`.
    pub grid: (u32, u32),
    /// Pixel resolution for PNG/video; `None` for text and portable outputs.
    pub resolution: Option<(u32, u32)>,
    /// Frame rate; `None` for stills.
    pub fps: Option<u32>,
    /// Duration; `None` when unknown.
    pub duration: Option<Duration>,
    /// Color mode label.
    pub color_mode: String,
    /// Video codec/container when the mode is video.
    pub encoder: Option<(String, String)>,
    /// Assets written into the output.
    pub included_assets: Vec<IncludedAsset>,
    /// One line per source asset: `id: rights summary`.
    pub license_summary: Vec<String>,
    /// Metadata keys excluded from the output (private categories).
    pub excluded_metadata: Vec<String>,
    /// Font substitutions applied.
    pub font_substitutions: Vec<FontSubstitution>,
    /// Estimated output size in bytes.
    pub estimated_bytes: u64,
}

impl ExportJobPlan {
    /// File extension the output uses.
    #[must_use]
    pub fn extension(&self) -> &str {
        match self.mode {
            ExportMode::PortableSource => "asciiwall",
            ExportMode::BakedText => "txt",
            ExportMode::BakedAnsi(_) => "ans",
            ExportMode::BakedPng => "png",
            ExportMode::BakedVideo => self
                .encoder
                .as_ref()
                .map_or("video", |(_, container)| container.as_str()),
        }
    }

    /// The preview rows, derived only from this plan.
    #[must_use]
    pub fn preview_fields(&self) -> Vec<(&'static str, String)> {
        let resolution = self
            .resolution
            .map_or_else(|| "n/a".to_owned(), |(w, h)| format!("{w}x{h} px"));
        let fps = self
            .fps
            .map_or_else(|| "still".to_owned(), |fps| format!("{fps} fps"));
        let duration = match (self.fps, self.duration) {
            (None, _) => "still".to_owned(),
            (Some(_), Some(duration)) => format!("{} ms", duration.as_millis()),
            (Some(_), None) => "unknown".to_owned(),
        };
        let assets = if self.included_assets.is_empty() {
            "none".to_owned()
        } else {
            self.included_assets
                .iter()
                .map(|asset| {
                    let kind = if asset.original { " (original)" } else { "" };
                    format!("{}{kind} {} B", asset.id, asset.bytes)
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut fields = vec![
            ("Mode", self.mode.label().to_owned()),
            ("Source", self.source_kind.to_owned()),
            ("Grid", format!("{} x {} cells", self.grid.0, self.grid.1)),
            ("Resolution", resolution),
            ("Frame rate", fps),
            ("Duration", duration),
            ("Color", self.color_mode.clone()),
            ("Included assets", assets),
            ("License", self.license_summary.join("; ")),
            ("Estimated size", format!("{} B", self.estimated_bytes)),
        ];
        if let Some((codec, container)) = &self.encoder {
            fields.push(("Encoder", format!("{codec} in .{container}")));
        }
        fields
    }

    /// Blocking problems that must be fixed before any output is written.
    #[must_use]
    pub fn issues(&self, capabilities: &ExportCapabilities) -> Vec<PlanIssue> {
        let mut issues = Vec::new();
        let (columns, rows) = self.grid;
        if columns == 0
            || rows == 0
            || columns > MAX_EXPORT_GRID_SIDE
            || rows > MAX_EXPORT_GRID_SIDE
        {
            issues.push(PlanIssue::GridOutOfRange(self.grid));
        }
        if self.mode == ExportMode::BakedVideo {
            if capabilities.video_encoder.is_none() {
                issues.push(PlanIssue::UnsupportedEncoder(
                    "no usable video encoder is available on this system".to_owned(),
                ));
            }
            if self.fps.is_none() {
                issues.push(PlanIssue::UnsupportedFeature(
                    "video export needs an animated source with a frame rate".to_owned(),
                ));
            }
        }
        if capabilities.max_output_bytes > 0 && self.estimated_bytes > capabilities.max_output_bytes
        {
            issues.push(PlanIssue::OversizedTarget {
                estimated: self.estimated_bytes,
                limit: capabilities.max_output_bytes,
            });
        }
        issues
    }
}

/// A problem that blocks Save; reported before anything is written.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlanIssue {
    /// A required asset could not be resolved.
    UnresolvedAsset(String),
    /// The grid is empty or too large.
    GridOutOfRange((u32, u32)),
    /// The required encoder is unavailable.
    UnsupportedEncoder(String),
    /// The source cannot produce this output.
    UnsupportedFeature(String),
    /// The estimate exceeds the output bound.
    OversizedTarget {
        /// Estimated bytes.
        estimated: u64,
        /// Allowed bytes.
        limit: u64,
    },
    /// No local destination is chosen.
    NoDestination,
}

impl fmt::Display for PlanIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnresolvedAsset(id) => write!(f, "required asset {id} is missing"),
            Self::GridOutOfRange((c, r)) => {
                write!(f, "grid {c}x{r} is outside 1..={MAX_EXPORT_GRID_SIDE}")
            }
            Self::UnsupportedEncoder(why) | Self::UnsupportedFeature(why) => f.write_str(why),
            Self::OversizedTarget { estimated, limit } => {
                write!(
                    f,
                    "estimated {estimated} B exceeds the {limit} B output limit"
                )
            }
            Self::NoDestination => f.write_str("choose a local destination"),
        }
    }
}

/// A warning that must be acknowledged before Save.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum ExportWarning {
    /// The chosen mode loses this.
    ModeLoss(RepresentationLoss),
    /// A contributing asset is not cleared for redistribution.
    RightsNotCleared {
        /// Asset identity.
        asset: String,
        /// Rights summary.
        rights: String,
    },
    /// An original is included: its size and rights travel with the output.
    OriginalIncluded {
        /// Asset identity.
        asset: String,
        /// Bytes added to the output.
        bytes: u64,
        /// Rights summary.
        rights: String,
    },
    /// A font is substituted.
    FontSubstitution(FontSubstitution),
    /// These private fields are excluded from the output.
    PrivateFieldsExcluded(Vec<String>),
}

/// Wizard pages in review order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum WizardStep {
    /// Portable source or baked mode.
    Mode,
    /// Resolve required assets.
    Assets,
    /// Rights and attribution.
    Rights,
    /// Explicit original selection.
    Originals,
    /// Private metadata review.
    Privacy,
    /// Service validation of the job plan.
    Validate,
    /// Local destination.
    Destination,
    /// Exact summary, warnings and Save.
    Review,
    /// Output committed and revalidated (or failed).
    Done,
}

impl WizardStep {
    const ORDER: [Self; 9] = [
        Self::Mode,
        Self::Assets,
        Self::Rights,
        Self::Originals,
        Self::Privacy,
        Self::Validate,
        Self::Destination,
        Self::Review,
        Self::Done,
    ];

    fn index(self) -> usize {
        Self::ORDER
            .iter()
            .position(|step| *step == self)
            .unwrap_or(0)
    }
}

/// Phases of one export. Progress for a single export is phase-based: like every long task
/// ([`crate::progress`]), no percentage is derived from a media duration, so an unknown or
/// untrusted duration never produces a fabricated fraction.
pub const EXPORT_PHASES: [&str; 4] = ["Preparing", "Producing", "Validating", "Publishing"];

/// Phase of a running export, indexing [`EXPORT_PHASES`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ExportPhase {
    /// Preparing resources.
    Preparing,
    /// Producing output.
    Producing,
    /// Target-reader validation.
    Validating,
    /// Atomic publication.
    Publishing,
}

impl ExportPhase {
    /// Index into [`EXPORT_PHASES`] for [`LongTask::enter_phase`].
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// A cancellable, phase-based progress task for one export of `plan`.
///
/// # Errors
/// Propagates [`ProgressError`] from [`LongTask::start`].
pub fn export_task(id: u64, plan: &ExportJobPlan) -> Result<LongTask, ProgressError> {
    LongTask::start(id, format!("Export {}", plan.mode.label()), &EXPORT_PHASES)
}

/// A cancellable batch task whose only measured count is items the application enumerated.
///
/// # Errors
/// Propagates [`ProgressError`] when the task cannot start or `items` is zero.
pub fn batch_task(id: u64, items: usize) -> Result<LongTask, ProgressError> {
    let mut task = LongTask::start(id, "Batch export", &["Exporting items"])?;
    task.measure(0, items as u64, CountSource::LocalItems)?;
    Ok(task)
}

/// Every command the wizard can emit. None uploads, shares, publishes or touches the live
/// assignment, a package or a source original.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportCommand {
    /// Ask the export service to validate this exact plan and answer with its job snapshot.
    ValidatePlan(ExportJobPlan),
    /// Write the validated plan to its local destination through the atomic export service.
    SaveLocal {
        /// The validated plan.
        plan: ExportJobPlan,
        /// Local destination chosen after validation.
        destination: PathBuf,
        /// Explicit overwrite consent for an existing destination.
        overwrite: bool,
    },
    /// Re-read the saved output and compare it with the receipt digest and length. The
    /// controller performs the hashing; this crate deliberately has no hashing dependency.
    RevalidateOutput {
        /// Saved path.
        path: PathBuf,
        /// SHA-256 the receipt recorded.
        output_digest: [u8; 32],
        /// Length the receipt recorded.
        output_bytes: u64,
    },
    /// Cancel the running save; completed outputs stay, staging files are removed.
    CancelSave,
}

impl ExportCommand {
    /// Every command kind, for audits that no upload/share command exists.
    pub const KINDS: [&'static str; 4] = [
        "validate-plan",
        "save-local",
        "revalidate-output",
        "cancel-save",
    ];

    /// Stable kind name.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::ValidatePlan(_) => Self::KINDS[0],
            Self::SaveLocal { .. } => Self::KINDS[1],
            Self::RevalidateOutput { .. } => Self::KINDS[2],
            Self::CancelSave => Self::KINDS[3],
        }
    }
}

/// User or service input to the wizard.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WizardAction {
    /// Request a mode. A lossy change waits for [`Self::ConfirmModeChange`].
    ChooseMode(ExportMode),
    /// Accept the pending lossy mode change.
    ConfirmModeChange,
    /// Keep the current mode.
    DeclineModeChange,
    /// Export-only grid; the live assignment is not changed.
    SetGrid(u32, u32),
    /// Export-only frame rate; the live assignment is not changed.
    SetFps(Option<u32>),
    /// Include one original.
    IncludeOriginal(String),
    /// Exclude one original again.
    ExcludeOriginal(String),
    /// Acknowledge one shown warning.
    Acknowledge(ExportWarning),
    /// Choose a local destination; `exists` is the controller's check of the path.
    ChooseDestination {
        /// Local path.
        path: PathBuf,
        /// Whether a file already exists there.
        exists: bool,
    },
    /// Explicitly consent to replacing the existing destination.
    ApproveOverwrite,
    /// Withdraw overwrite consent.
    DeclineOverwrite,
    /// Move to the next page (only when the current page is complete).
    Next,
    /// Move back one page.
    Back,
    /// Ask the service to validate the current plan.
    Validate,
    /// The service's validated job snapshot.
    PlanValidated(ExportJobPlan),
    /// The service refused the plan.
    PlanRejected(Vec<PlanIssue>),
    /// Save the validated plan.
    Save,
    /// Cancel the running save.
    Cancel,
    /// The save committed.
    Saved(SavedOutput),
    /// The save failed or was canceled; nothing success-named was written.
    SaveFailed(String),
    /// Result of re-reading the saved output.
    Revalidated(bool),
}

/// Summary of a committed export receipt the wizard keeps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedOutput {
    /// Saved path.
    pub path: PathBuf,
    /// SHA-256 of the committed bytes.
    pub output_digest: [u8; 32],
    /// Committed length.
    pub output_bytes: u64,
    /// Target-reader validation that passed before commit.
    pub validation: String,
}

impl From<&ExportReceipt> for SavedOutput {
    fn from(receipt: &ExportReceipt) -> Self {
        Self {
            path: receipt.target_path.clone(),
            output_digest: receipt.output_digest,
            output_bytes: receipt.output_bytes,
            validation: format!(
                "{}: {}",
                receipt.validation.reader, receipt.validation.detail
            ),
        }
    }
}

/// Why a wizard action was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WizardError {
    /// The current page is not complete.
    StepIncomplete(WizardStep),
    /// No pending mode change exists.
    NoPendingModeChange,
    /// A mode change is pending confirmation.
    ModeChangePending,
    /// Unknown asset identity or not an original.
    UnknownOriginal(String),
    /// The original's rights forbid redistribution.
    NotRedistributable(String),
    /// The warning is not currently shown.
    UnknownWarning,
    /// Too many assets or metadata fields.
    SourceTooLarge,
    /// The grid is outside the accepted range.
    GridOutOfRange,
    /// No existing destination needs overwrite consent.
    NoOverwriteNeeded,
    /// Save needs a validated, current plan.
    NotValidated,
    /// The service snapshot differs from the current plan.
    StaleValidation,
    /// Warnings remain unacknowledged.
    UnacknowledgedWarnings(Vec<ExportWarning>),
    /// Plan issues block Save.
    Blocked(Vec<PlanIssue>),
    /// The destination exists and overwrite was not approved.
    OverwriteNotApproved,
    /// A save is already running or none is running.
    SaveState,
}

/// The export review wizard model.
#[derive(Clone, Debug)]
pub struct ExportWizard {
    source: ExportSource,
    live: LiveAssignment,
    capabilities: ExportCapabilities,
    mode: ExportMode,
    pending_mode: Option<ExportMode>,
    settings: OutputSettings,
    originals: BTreeSet<String>,
    acknowledged: BTreeSet<ExportWarning>,
    destination: Option<(PathBuf, bool)>,
    overwrite_approved: bool,
    validated: Option<ExportJobPlan>,
    rejected: Vec<PlanIssue>,
    step: WizardStep,
    saving: bool,
    saved: Option<SavedOutput>,
    revalidated: Option<bool>,
    failure: Option<String>,
}

impl ExportWizard {
    /// Opens the wizard on a copy of the live assignment's output settings, in portable mode
    /// with every original excluded.
    ///
    /// # Errors
    /// [`WizardError::SourceTooLarge`] when the source lists too many assets or fields.
    pub fn open(
        source: ExportSource,
        live: &LiveAssignment,
        capabilities: ExportCapabilities,
    ) -> Result<Self, WizardError> {
        if source.assets.len() > MAX_EXPORT_ASSETS || source.metadata.len() > MAX_METADATA_FIELDS {
            return Err(WizardError::SourceTooLarge);
        }
        Ok(Self {
            settings: live.settings.clone(),
            live: live.clone(),
            source,
            capabilities,
            mode: ExportMode::PortableSource,
            pending_mode: None,
            originals: BTreeSet::new(),
            acknowledged: BTreeSet::new(),
            destination: None,
            overwrite_approved: false,
            validated: None,
            rejected: Vec::new(),
            step: WizardStep::Mode,
            saving: false,
            saved: None,
            revalidated: None,
            failure: None,
        })
    }

    /// Current page.
    #[must_use]
    pub const fn step(&self) -> WizardStep {
        self.step
    }

    /// Current mode.
    #[must_use]
    pub const fn mode(&self) -> ExportMode {
        self.mode
    }

    /// The lossy mode awaiting confirmation and the losses it would cause.
    #[must_use]
    pub fn pending_mode_change(&self) -> Option<(ExportMode, Vec<RepresentationLoss>)> {
        self.pending_mode.map(|mode| (mode, mode.losses()))
    }

    /// The live assignment snapshot the wizard was opened from (never modified).
    #[must_use]
    pub const fn live(&self) -> &LiveAssignment {
        &self.live
    }

    /// Selected originals.
    #[must_use]
    pub const fn originals(&self) -> &BTreeSet<String> {
        &self.originals
    }

    /// Whether the chosen destination exists and still lacks overwrite consent.
    #[must_use]
    pub fn overwrite_needed(&self) -> bool {
        matches!(self.destination, Some((_, true))) && !self.overwrite_approved
    }

    /// Issues the service reported for the last validation.
    #[must_use]
    pub fn rejected(&self) -> &[PlanIssue] {
        &self.rejected
    }

    /// The committed output, once saved.
    #[must_use]
    pub const fn saved(&self) -> Option<&SavedOutput> {
        self.saved.as_ref()
    }

    /// Whether the saved output re-read matched its receipt.
    #[must_use]
    pub const fn revalidated(&self) -> Option<bool> {
        self.revalidated
    }

    /// The last save failure, if any.
    #[must_use]
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Required assets the services could not resolve.
    #[must_use]
    pub fn unresolved_assets(&self) -> Vec<String> {
        if self.mode.is_baked() {
            return Vec::new();
        }
        self.source
            .assets
            .iter()
            .filter(|asset| !asset.original && !asset.resolved)
            .map(|asset| asset.id.clone())
            .collect()
    }

    /// The job plan built from the current choices. This is the value sent for validation and
    /// the only input of the preview.
    #[must_use]
    pub fn plan(&self) -> ExportJobPlan {
        let mut included = Vec::new();
        if self.mode == ExportMode::PortableSource {
            for asset in &self.source.assets {
                if (!asset.original && asset.resolved) || self.originals.contains(&asset.id) {
                    included.push(IncludedAsset {
                        id: asset.id.clone(),
                        role: asset.role,
                        bytes: asset.bytes,
                        original: asset.original,
                    });
                }
            }
        }
        let estimated_bytes = included
            .iter()
            .fold(self.source.base_output_bytes, |sum, asset| {
                sum.saturating_add(asset.bytes)
            });
        let license_summary = self
            .source
            .assets
            .iter()
            .filter(|asset| !asset.original || self.originals.contains(&asset.id))
            .map(|asset| format!("{}: {}", asset.id, asset.rights.summary()))
            .collect();
        let excluded_metadata = self
            .source
            .metadata
            .iter()
            .filter(|field| !field.category.exportable())
            .map(|field| field.key.clone())
            .collect();
        let (resolution, fps, duration) = match self.mode {
            ExportMode::PortableSource => (None, self.settings.fps, self.settings.duration),
            ExportMode::BakedText | ExportMode::BakedAnsi(_) => (None, None, None),
            ExportMode::BakedPng => (Some(self.settings.resolution), None, None),
            ExportMode::BakedVideo => (
                Some(self.settings.resolution),
                self.settings.fps,
                self.settings.duration,
            ),
        };
        let color_mode = match self.mode {
            ExportMode::BakedText => "none (glyphs only)".to_owned(),
            ExportMode::BakedAnsi(_) => self.mode.label().to_owned(),
            _ => self.settings.color_mode.clone(),
        };
        ExportJobPlan {
            mode: self.mode,
            source_kind: self.source.origin.label(),
            grid: self.settings.grid,
            resolution,
            fps,
            duration,
            color_mode,
            encoder: if self.mode == ExportMode::BakedVideo {
                self.capabilities.video_encoder.clone()
            } else {
                None
            },
            included_assets: included,
            license_summary,
            excluded_metadata,
            font_substitutions: self.source.font_substitutions.clone(),
            estimated_bytes,
        }
    }

    /// Blocking issues of the current plan, including unresolved assets.
    #[must_use]
    pub fn issues(&self) -> Vec<PlanIssue> {
        let mut issues: Vec<PlanIssue> = self
            .unresolved_assets()
            .into_iter()
            .map(PlanIssue::UnresolvedAsset)
            .collect();
        issues.extend(self.plan().issues(&self.capabilities));
        issues
    }

    /// Warnings shown on the review page for the current plan.
    #[must_use]
    pub fn warnings(&self) -> Vec<ExportWarning> {
        let mut warnings: Vec<ExportWarning> = self
            .mode
            .losses()
            .into_iter()
            .map(ExportWarning::ModeLoss)
            .collect();
        for asset in &self.source.assets {
            let contributes = !asset.original || self.originals.contains(&asset.id);
            if contributes && !asset.rights.redistribution_cleared() {
                warnings.push(ExportWarning::RightsNotCleared {
                    asset: asset.id.clone(),
                    rights: asset.rights.summary(),
                });
            }
            if asset.original && self.originals.contains(&asset.id) {
                warnings.push(ExportWarning::OriginalIncluded {
                    asset: asset.id.clone(),
                    bytes: asset.bytes,
                    rights: asset.rights.summary(),
                });
            }
        }
        warnings.extend(
            self.source
                .font_substitutions
                .iter()
                .cloned()
                .map(ExportWarning::FontSubstitution),
        );
        let excluded = self.plan().excluded_metadata;
        if !excluded.is_empty() {
            warnings.push(ExportWarning::PrivateFieldsExcluded(excluded));
        }
        warnings
    }

    /// Warnings not yet acknowledged.
    #[must_use]
    pub fn unacknowledged(&self) -> Vec<ExportWarning> {
        self.warnings()
            .into_iter()
            .filter(|warning| !self.acknowledged.contains(warning))
            .collect()
    }

    /// The exact preview: available only when the service validated the current plan.
    #[must_use]
    pub fn preview(&self) -> Option<Vec<(&'static str, String)>> {
        self.current_validation().map(ExportJobPlan::preview_fields)
    }

    fn current_validation(&self) -> Option<&ExportJobPlan> {
        self.validated.as_ref().filter(|plan| **plan == self.plan())
    }

    fn step_complete(&self) -> bool {
        match self.step {
            WizardStep::Mode => self.pending_mode.is_none(),
            WizardStep::Assets => self.unresolved_assets().is_empty(),
            WizardStep::Rights | WizardStep::Originals | WizardStep::Privacy => true,
            WizardStep::Validate => self.current_validation().is_some(),
            WizardStep::Destination => self.destination.is_some() && !self.overwrite_needed(),
            WizardStep::Review | WizardStep::Done => false,
        }
    }

    fn invalidate(&mut self) {
        self.validated = None;
        self.rejected.clear();
        if self.step > WizardStep::Validate && self.step < WizardStep::Done {
            self.step = WizardStep::Validate;
        }
    }

    /// Applies one action and returns the commands it emits.
    ///
    /// # Errors
    /// Returns [`WizardError`] when the action is not allowed in the current state; the wizard
    /// is unchanged.
    #[allow(clippy::too_many_lines)]
    pub fn dispatch(&mut self, action: WizardAction) -> Result<Vec<ExportCommand>, WizardError> {
        if self.saving
            && !matches!(
                action,
                WizardAction::Cancel | WizardAction::Saved(_) | WizardAction::SaveFailed(_)
            )
        {
            return Err(WizardError::SaveState);
        }
        match action {
            WizardAction::ChooseMode(mode) => {
                if mode == self.mode {
                    self.pending_mode = None;
                } else if mode.losses().is_empty() {
                    self.mode = mode;
                    self.pending_mode = None;
                    self.invalidate();
                } else {
                    self.pending_mode = Some(mode);
                }
            }
            WizardAction::ConfirmModeChange => {
                let mode = self
                    .pending_mode
                    .take()
                    .ok_or(WizardError::NoPendingModeChange)?;
                self.mode = mode;
                // Confirming the change is the acknowledgement of its losses.
                self.acknowledged
                    .extend(mode.losses().into_iter().map(ExportWarning::ModeLoss));
                self.invalidate();
            }
            WizardAction::DeclineModeChange => {
                self.pending_mode
                    .take()
                    .ok_or(WizardError::NoPendingModeChange)?;
            }
            WizardAction::SetGrid(columns, rows) => {
                if columns == 0
                    || rows == 0
                    || columns > MAX_EXPORT_GRID_SIDE
                    || rows > MAX_EXPORT_GRID_SIDE
                {
                    return Err(WizardError::GridOutOfRange);
                }
                self.settings.grid = (columns, rows);
                self.invalidate();
            }
            WizardAction::SetFps(fps) => {
                self.settings.fps = fps;
                self.invalidate();
            }
            WizardAction::IncludeOriginal(id) => {
                let asset = self
                    .source
                    .assets
                    .iter()
                    .find(|asset| asset.id == id && asset.original)
                    .ok_or_else(|| WizardError::UnknownOriginal(id.clone()))?;
                if matches!(asset.rights, Rights::NotRedistributable { .. }) {
                    return Err(WizardError::NotRedistributable(id));
                }
                self.originals.insert(id);
                self.invalidate();
            }
            WizardAction::ExcludeOriginal(id) => {
                if !self.originals.remove(&id) {
                    return Err(WizardError::UnknownOriginal(id));
                }
                self.invalidate();
            }
            WizardAction::Acknowledge(warning) => {
                if !self.warnings().contains(&warning) {
                    return Err(WizardError::UnknownWarning);
                }
                self.acknowledged.insert(warning);
            }
            WizardAction::ChooseDestination { path, exists } => {
                // The destination is not part of the validated content plan.
                self.destination = Some((path, exists));
                self.overwrite_approved = false;
            }
            WizardAction::ApproveOverwrite => {
                if !matches!(self.destination, Some((_, true))) {
                    return Err(WizardError::NoOverwriteNeeded);
                }
                self.overwrite_approved = true;
            }
            WizardAction::DeclineOverwrite => {
                self.overwrite_approved = false;
            }
            WizardAction::Next => {
                if self.pending_mode.is_some() {
                    return Err(WizardError::ModeChangePending);
                }
                if !self.step_complete() {
                    return Err(WizardError::StepIncomplete(self.step));
                }
                self.step = WizardStep::ORDER[self.step.index() + 1];
            }
            WizardAction::Back => {
                if self.step != WizardStep::Done {
                    self.step = WizardStep::ORDER[self.step.index().saturating_sub(1)];
                }
            }
            WizardAction::Validate => {
                if self.pending_mode.is_some() {
                    return Err(WizardError::ModeChangePending);
                }
                self.rejected.clear();
                return Ok(vec![ExportCommand::ValidatePlan(self.plan())]);
            }
            WizardAction::PlanValidated(snapshot) => {
                if snapshot != self.plan() {
                    return Err(WizardError::StaleValidation);
                }
                self.validated = Some(snapshot);
                self.rejected.clear();
            }
            WizardAction::PlanRejected(issues) => {
                self.validated = None;
                self.rejected = issues;
            }
            WizardAction::Save => return self.save(),
            WizardAction::Cancel => {
                if !self.saving {
                    return Err(WizardError::SaveState);
                }
                return Ok(vec![ExportCommand::CancelSave]);
            }
            WizardAction::Saved(output) => {
                if !self.saving {
                    return Err(WizardError::SaveState);
                }
                self.saving = false;
                self.step = WizardStep::Done;
                let command = ExportCommand::RevalidateOutput {
                    path: output.path.clone(),
                    output_digest: output.output_digest,
                    output_bytes: output.output_bytes,
                };
                self.saved = Some(output);
                return Ok(vec![command]);
            }
            WizardAction::SaveFailed(why) => {
                if !self.saving {
                    return Err(WizardError::SaveState);
                }
                self.saving = false;
                self.failure = Some(why);
            }
            WizardAction::Revalidated(matches) => {
                if self.saved.is_none() {
                    return Err(WizardError::SaveState);
                }
                self.revalidated = Some(matches);
            }
        }
        Ok(Vec::new())
    }

    fn save(&mut self) -> Result<Vec<ExportCommand>, WizardError> {
        if self.pending_mode.is_some() {
            return Err(WizardError::ModeChangePending);
        }
        let mut issues = self.issues();
        if self.destination.is_none() {
            issues.push(PlanIssue::NoDestination);
        }
        if !issues.is_empty() {
            return Err(WizardError::Blocked(issues));
        }
        let plan = self
            .current_validation()
            .cloned()
            .ok_or(if self.validated.is_some() {
                WizardError::StaleValidation
            } else {
                WizardError::NotValidated
            })?;
        let pending = self.unacknowledged();
        if !pending.is_empty() {
            return Err(WizardError::UnacknowledgedWarnings(pending));
        }
        if self.overwrite_needed() {
            return Err(WizardError::OverwriteNotApproved);
        }
        let destination = self
            .destination
            .as_ref()
            .map(|(path, _)| path.clone())
            .ok_or(WizardError::Blocked(vec![PlanIssue::NoDestination]))?;
        self.saving = true;
        self.failure = None;
        self.step = WizardStep::Review;
        Ok(vec![ExportCommand::SaveLocal {
            plan,
            destination,
            overwrite: self.overwrite_approved,
        }])
    }
}

/// Why an output name was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NameError {
    /// Nothing usable remained after sanitizing.
    Empty,
    /// Too many items for one batch.
    TooManyItems,
}

const RESERVED_STEMS: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Turns a display name into a portable file stem: no separators, drive letters, control
/// characters, leading/trailing dots or spaces, or reserved device names.
///
/// # Errors
/// [`NameError::Empty`] when nothing usable remains.
pub fn sanitize_stem(name: &str) -> Result<String, NameError> {
    let mut stem = String::new();
    for character in name.chars() {
        let keep = character.is_alphanumeric() || matches!(character, ' ' | '-' | '_' | '.');
        let next = if keep { character } else { '-' };
        if stem.len() + next.len_utf8() > MAX_OUTPUT_STEM_BYTES {
            break;
        }
        stem.push(next);
    }
    let stem = stem.trim_matches(|c: char| c == '.' || c == ' ' || c == '-');
    if stem.is_empty() {
        return Err(NameError::Empty);
    }
    let device = stem.split('.').next().unwrap_or(stem).trim_end();
    if RESERVED_STEMS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(device))
    {
        // Windows reserves the device name before the first dot, whatever follows it.
        return Ok(format!("{device}_{}", &stem[device.len()..]));
    }
    Ok(stem.to_owned())
}

/// Per-item destinations in `directory`: sanitized stems, mode extensions and case-insensitive
/// de-duplication (`name`, `name-2`, ...). Existing files are not renamed around: they are
/// reported by [`run_batch`] and need explicit overwrite consent.
///
/// # Errors
/// [`NameError`] for an unusable name or an oversized batch.
pub fn batch_destinations(
    directory: &Path,
    items: &[(&str, &ExportJobPlan)],
) -> Result<Vec<PathBuf>, NameError> {
    if items.len() > MAX_BATCH_ITEMS {
        return Err(NameError::TooManyItems);
    }
    let mut taken = BTreeSet::new();
    let mut destinations = Vec::with_capacity(items.len());
    for (name, plan) in items {
        let stem = sanitize_stem(name)?;
        let extension = plan.extension();
        let mut candidate = format!("{stem}.{extension}");
        let mut suffix = 2_usize;
        while !taken.insert(candidate.to_lowercase()) {
            candidate = format!("{stem}-{suffix}.{extension}");
            suffix += 1;
        }
        destinations.push(directory.join(candidate));
    }
    Ok(destinations)
}

/// One batch item: a validated plan, its destination and the producer that writes it.
pub struct BatchItem<'a> {
    /// Display name for the receipt.
    pub name: String,
    /// The validated plan.
    pub plan: ExportJobPlan,
    /// Where the output is committed (see [`batch_destinations`]).
    pub destination: PathBuf,
    /// Producer for the plan's target kind.
    pub producer: &'a (dyn ExportProducer + Sync),
}

/// Batch options.
#[derive(Clone, Debug)]
pub struct BatchOptions {
    /// Simultaneous exports, clamped to `1..=MAX_BATCH_CONCURRENCY`.
    pub concurrency: usize,
    /// Per-output byte bound passed to the export service.
    pub max_output_bytes: u64,
    /// Destinations the user explicitly agreed to replace.
    pub overwrite_consent: BTreeSet<PathBuf>,
}

/// Final state of one batch item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ItemOutcome {
    /// Committed and validated.
    Saved {
        /// Committed path.
        path: PathBuf,
        /// SHA-256 of the committed bytes.
        output_digest: [u8; 32],
        /// Committed length.
        output_bytes: u64,
        /// Whether an existing file was replaced (only with consent).
        replaced_existing: bool,
        /// Target-reader validation.
        validation: String,
    },
    /// Not committed because of an error; any previous file there is unchanged.
    Failed {
        /// Cause.
        reason: String,
        /// Whether a file existed there before and is unchanged.
        existing_preserved: bool,
    },
    /// Canceled while running; nothing was committed and staging was removed.
    Canceled,
    /// Never started because the batch was canceled first.
    NotStarted,
    /// Refused before any work: overwrite consent missing or a plan issue.
    Refused(String),
}

impl ItemOutcome {
    /// Whether the item committed an output.
    #[must_use]
    pub const fn is_saved(&self) -> bool {
        matches!(self, Self::Saved { .. })
    }
}

/// Per-item batch receipt entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchItemReceipt {
    /// Item display name.
    pub name: String,
    /// Destination.
    pub destination: PathBuf,
    /// Outcome.
    pub outcome: ItemOutcome,
}

/// Receipt for a whole batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchReceipt {
    /// One entry per item, in input order.
    pub items: Vec<BatchItemReceipt>,
    /// Concurrency limit applied.
    pub concurrency: usize,
    /// Highest number of exports observed running at once.
    pub peak_running: usize,
    /// Whether cancellation was requested.
    pub canceled: bool,
}

impl BatchReceipt {
    /// Counts by outcome: `(saved, failed, canceled, not_started, refused)`.
    #[must_use]
    pub fn summary(&self) -> BTreeMap<&'static str, usize> {
        let mut summary = BTreeMap::from([
            ("saved", 0),
            ("failed", 0),
            ("canceled", 0),
            ("not-started", 0),
            ("refused", 0),
        ]);
        for item in &self.items {
            let key = match item.outcome {
                ItemOutcome::Saved { .. } => "saved",
                ItemOutcome::Failed { .. } => "failed",
                ItemOutcome::Canceled => "canceled",
                ItemOutcome::NotStarted => "not-started",
                ItemOutcome::Refused(_) => "refused",
            };
            *summary.entry(key).or_default() += 1;
        }
        summary
    }
}

#[derive(Debug)]
struct PlanMismatch(String);

impl fmt::Display for PlanMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "output does not match the validated plan: {}", self.0)
    }
}

impl std::error::Error for PlanMismatch {}

/// Holds the producer to its plan: an output whose grid differs from the plan is never
/// committed.
struct PlanChecked<'a> {
    inner: &'a (dyn ExportProducer + Sync),
    plan: &'a ExportJobPlan,
}

impl ExportProducer for PlanChecked<'_> {
    fn target(&self) -> TargetKind {
        self.inner.target()
    }

    fn produce(
        &self,
        out: &mut dyn Write,
        cancel: &CancellationToken,
    ) -> Result<ProducedMetadata, ProduceError> {
        let metadata = self.inner.produce(out, cancel)?;
        if let Some(grid) = metadata.grid
            && grid != self.plan.grid
        {
            return Err(ProduceError::Failed(Box::new(PlanMismatch(format!(
                "grid {}x{} instead of {}x{}",
                grid.0, grid.1, self.plan.grid.0, self.plan.grid.1
            )))));
        }
        Ok(metadata)
    }

    fn validate(
        &self,
        file: &mut File,
        metadata: &ProducedMetadata,
        cancel: &CancellationToken,
    ) -> Result<ValidationReport, String> {
        self.inner.validate(file, metadata, cancel)
    }
}

fn outcome_of(result: Result<ExportReceipt, ExportFailure>) -> ItemOutcome {
    match result {
        Ok(receipt) => ItemOutcome::Saved {
            path: receipt.target_path,
            output_digest: receipt.output_digest,
            output_bytes: receipt.output_bytes,
            replaced_existing: receipt.replaced_existing,
            validation: format!(
                "{}: {}",
                receipt.validation.reader, receipt.validation.detail
            ),
        },
        Err(failure) if failure.outcome == FailureOutcome::Canceled => ItemOutcome::Canceled,
        Err(failure) => {
            if matches!(failure.reason, FailureReason::Cancelled) {
                return ItemOutcome::Canceled;
            }
            ItemOutcome::Failed {
                reason: failure.to_string(),
                existing_preserved: failure.existing_output_preserved,
            }
        }
    }
}

fn refusal(
    item: &BatchItem<'_>,
    options: &BatchOptions,
    capabilities: &ExportCapabilities,
) -> Option<String> {
    let destination = &item.destination;
    if destination.as_os_str().is_empty() {
        return Some(PlanIssue::NoDestination.to_string());
    }
    if item.producer.target() != item.plan.mode.target() {
        return Some(format!(
            "producer writes {} but the plan is {}",
            item.producer.target().name(),
            item.plan.mode.target().name()
        ));
    }
    if let Some(issue) = item.plan.issues(capabilities).first() {
        return Some(issue.to_string());
    }
    if destination.exists() && !options.overwrite_consent.contains(destination) {
        return Some("destination exists; explicit overwrite consent is required".to_owned());
    }
    None
}

/// Runs a batch through the VID-014 export transaction with bounded concurrency.
///
/// Items are refused up front (no work, existing files untouched) when a destination is
/// duplicated, exists without consent, or the plan has a blocking issue. Running items commit
/// only after their target reader validates the output against the plan. When `cancel` fires,
/// completed outputs stay, running items end canceled with staging removed, and queued items
/// are reported as not started.
#[must_use]
pub fn run_batch(
    items: &[BatchItem<'_>],
    options: &BatchOptions,
    capabilities: &ExportCapabilities,
    committer: &(dyn Committer + Sync),
    cancel: &CancellationToken,
) -> BatchReceipt {
    let concurrency = options.concurrency.clamp(1, MAX_BATCH_CONCURRENCY);
    let mut outcomes: Vec<Option<ItemOutcome>> = vec![None; items.len()];
    let mut seen = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        if index >= MAX_BATCH_ITEMS {
            outcomes[index] = Some(ItemOutcome::Refused("batch item limit reached".to_owned()));
            continue;
        }
        let duplicate = !seen.insert(item.destination.to_string_lossy().to_lowercase());
        if duplicate {
            outcomes[index] = Some(ItemOutcome::Refused(
                "another item already writes this destination".to_owned(),
            ));
        } else if let Some(why) = refusal(item, options, capabilities) {
            outcomes[index] = Some(ItemOutcome::Refused(why));
        }
    }
    let runnable: Vec<usize> = (0..items.len())
        .filter(|index| outcomes[*index].is_none())
        .collect();
    let admission = ExportAdmission::new(concurrency);
    let next = AtomicUsize::new(0);
    let running = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, ItemOutcome)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..concurrency.min(runnable.len()) {
            scope.spawn(|| {
                loop {
                    let slot = next.fetch_add(1, Ordering::AcqRel);
                    let Some(&index) = runnable.get(slot) else {
                        break;
                    };
                    let item = &items[index];
                    let outcome = if cancel.is_cancelled() {
                        ItemOutcome::NotStarted
                    } else {
                        let now = running.fetch_add(1, Ordering::AcqRel) + 1;
                        peak.fetch_max(now, Ordering::AcqRel);
                        let checked = PlanChecked {
                            inner: item.producer,
                            plan: &item.plan,
                        };
                        let destination = item.destination.clone();
                        let request = ExportRequest {
                            overwrite: options.overwrite_consent.contains(&destination),
                            destination,
                            producer: &checked,
                            committer,
                            admission: &admission,
                            max_output_bytes: options.max_output_bytes,
                        };
                        let outcome = outcome_of(export(&request, cancel));
                        running.fetch_sub(1, Ordering::AcqRel);
                        outcome
                    };
                    results
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((index, outcome));
                }
            });
        }
    });
    for (index, outcome) in results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        outcomes[index] = Some(outcome);
    }
    BatchReceipt {
        items: items
            .iter()
            .zip(outcomes)
            .map(|(item, outcome)| BatchItemReceipt {
                name: item.name.clone(),
                destination: item.destination.clone(),
                outcome: outcome.unwrap_or(ItemOutcome::NotStarted),
            })
            .collect(),
        concurrency,
        peak_running: peak.load(Ordering::Acquire),
        canceled: cancel.is_cancelled(),
    }
}
