//! Library page: offline local library, safe import receipts and immutable-package management
//! (UIX-004), plus source repair and font resolution (UIX-005).
//!
//! UIX-004 lives in submodules re-exported here: [`LibraryBrowser`] and [`CatalogView`]
//! (offline list, filters, details, separately enabled static catalog), [`ImportBatch`]
//! (drag-and-drop and multi-file import with per-item service receipts and cancel) and
//! [`RemovalFlow`] (dependency-aware removal and the separately confirmed "Delete managed
//! copy"). They emit [`LibraryCommand`]s and consume service receipts; they never validate,
//! hash, read files or activate a wallpaper themselves.
//!
//! A moved or deleted local source is repaired only through a file the user picks:
//!
//! * [`MissingSource`] keeps the previous *basename* for display and drops the rest of the old
//!   location. Notices, prompts and errors never contain a full local path.
//! * [`SourceRepair::locate`] asks the host for its native single-file picker. Nothing here lists
//!   directories, walks drives or the home folder, hashes files or performs network lookups; the
//!   crate has no filesystem or network dependency at all.
//! * The chosen file reaches the controller only as an opaque [`PickedFile`] token and is
//!   inspected through the validated import service ([`RepairCommand::InspectReplacement`]).
//!   Cancel, a stale reply or an invalid file leaves the original reference and the assignment
//!   unchanged, emits nothing further and never re-inspects the file on its own.
//! * The last valid wallpaper (or the effective consented fallback) stays visible while the
//!   replacement validates and until the controller reports the repair as committed.
//! * A local reference is updated in place; a source inside a signed or immutable package is
//!   repaired by creating a local variant, so package bytes and user originals are never edited.
//!
//! Fonts resolve through [`resolve_font`], which reuses `ascii-config`'s
//! [`validate_font_face`]: `package-font` needs a declared, present and compatible asset, any
//! other face must be in the approved built-in inventory, and there is no system-path fallback.
//! A substitution is always visible as a notice, and [`FontRepair::export`] includes a package
//! font only with its rights and notice, or substitutes a built-in font only after a single-use
//! approval.

use ascii_config::{FontFaceError, validate_font_face};

mod browse;
mod command;
mod import;
mod remove;

pub use browse::{
    ApplyReadiness, CATALOG_CACHE_NOTICE, CATALOG_EXPIRED_NOTICE, CatalogError, CatalogFreshness,
    CatalogListing, CatalogSnapshot, CatalogStatus, CatalogTrust, CatalogView, Compatibility,
    CompatibilityClass, DetailRow, InstallStatus, Integrity, ItemState, LibraryBrowser,
    LibraryFilter, LibraryItem, LibrarySort, LocalUse, MotionLevel, OptionalCapability,
    OriginTrust, Ownership, PropertyFact, SourceMode,
};
pub use command::{ContentPin, LibraryCommand, MediaImportMode, StorageClass, cache_cleanup};
pub use import::{
    BatchItem, BatchSummary, ConflictChoice, ConflictPrompt, DROPPED_LINK, DropItem, ImportBatch,
    ImportError, ImportedItem, InspectionReceipt, InspectionRejection, ItemOutcome,
    MAX_BATCH_ITEMS, MAX_CONCURRENT_INSPECTIONS, RejectReason, RequiredSupport, StoreReceipt,
    StoredAs,
};
pub use remove::{
    DELETE_MANAGED_COPY_LABEL, DeletePrompt, DependencyFact, ManagedCopyOutcome,
    REMOVE_ENTRY_LABEL, REMOVE_REFERENCE_LABEL, RemovalChoice, RemovalError, RemovalFlow,
    RemovalOption, RemovalReceipt, RemovalStage, RemovalStep,
};

/// Maximum characters of a displayed basename.
pub const MAX_BASENAME_CHARS: usize = 96;
/// Maximum characters of a service-supplied rejection detail.
pub const MAX_DETAIL_CHARS: usize = 160;
/// Maximum characters of a font license or notice carried into an export.
pub const MAX_RIGHTS_CHARS: usize = 4096;
/// Display name used when a basename is empty after sanitizing.
pub const UNNAMED_FILE: &str = "(unnamed file)";
/// The `font.face` value that selects the manifest's declared font asset.
pub const PACKAGE_FONT: &str = "package-font";

/// Media kind of a source; a replacement must keep it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MediaKind {
    Image,
    AnimatedImage,
    Video,
    Package,
}

impl MediaKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::AnimatedImage => "animated image",
            Self::Video => "video",
            Self::Package => "package",
        }
    }
}

/// Where the missing reference is stored, which decides how a repair is saved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceOrigin {
    /// A local import, override or variant the user owns: the reference itself is updated.
    LocalReference,
    /// A source inside a signed or immutable package: its bytes are never changed; the repair is
    /// saved as a new local variant of that package version.
    ImmutablePackage { package_id: String, version: String },
}

/// Display-safe file name: the last path component, without control or bidi-override
/// characters, bounded to [`MAX_BASENAME_CHARS`].
#[must_use]
pub fn display_basename(location: &str) -> String {
    let last = location
        .rsplit(['/', '\\'])
        .find(|part| !part.trim().is_empty())
        .unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .take(MAX_BASENAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        UNNAMED_FILE.to_owned()
    } else {
        cleaned.to_owned()
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn bounded_text(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .filter(|c| !is_bidi_control(*c))
        .take(max)
        .collect()
}

/// A source whose file was moved or deleted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissingSource {
    source_id: String,
    basename: String,
    kind: MediaKind,
    origin: SourceOrigin,
    revision: u64,
}

impl MissingSource {
    /// `previous_location` is reduced to its basename immediately; the full location is not kept.
    #[must_use]
    pub fn new(
        source_id: impl Into<String>,
        previous_location: &str,
        kind: MediaKind,
        origin: SourceOrigin,
        revision: u64,
    ) -> Self {
        Self {
            source_id: source_id.into(),
            basename: display_basename(previous_location),
            kind,
            origin,
            revision,
        }
    }

    /// Opaque library/assignment source identifier.
    #[must_use]
    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    #[must_use]
    pub fn basename(&self) -> &str {
        &self.basename
    }

    #[must_use]
    pub const fn kind(&self) -> MediaKind {
        self.kind
    }

    #[must_use]
    pub const fn origin(&self) -> &SourceOrigin {
        &self.origin
    }

    /// Revision of the reference the repair expects to replace.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }
}

/// The one file the user chose in the host's native picker. The token is the host's single-use
/// read grant for that file; the model never sees its path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PickedFile {
    token: u64,
    basename: String,
}

impl PickedFile {
    /// `display_name` is sanitized with [`display_basename`]; only that basename is kept.
    #[must_use]
    pub fn new(token: u64, display_name: &str) -> Self {
        Self {
            token,
            basename: display_basename(display_name),
        }
    }

    #[must_use]
    pub const fn token(&self) -> u64 {
        self.token
    }

    #[must_use]
    pub fn basename(&self) -> &str {
        &self.basename
    }
}

/// The import service's receipt for a validated replacement.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedReplacement {
    /// Identifier of the immutable import receipt the service created.
    pub import_id: String,
    pub kind: MediaKind,
    pub basename: String,
}

/// Why a replacement was not valid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InvalidReason {
    /// The replacement is a different kind of media than the missing source.
    KindChanged {
        expected: MediaKind,
        found: MediaKind,
    },
    /// The format is not supported by the import service.
    Unsupported,
    /// The validation service rejected the file; the detail is bounded and path-free.
    Rejected(String),
}

/// Font problems found while resolving or repairing a font.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontIssue {
    /// `package-font` is selected but the package declares no font asset.
    PackageFontNotDeclared,
    /// The declared package font asset is not present on this machine.
    PackageFontMissing,
    /// The declared package font asset failed validation (format or glyph coverage).
    PackageFontIncompatible,
    /// The face is not in the approved built-in inventory.
    UnapprovedFont,
    /// The face identifier is malformed (for example a path).
    InvalidIdentifier,
}

impl FontIssue {
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::PackageFontNotDeclared => "the package does not declare a font",
            Self::PackageFontMissing => "the package font is not available on this computer",
            Self::PackageFontIncompatible => "the package font is not a usable font",
            Self::UnapprovedFont => "it is not one of the built-in fonts",
            Self::InvalidIdentifier => "the font name is not valid",
        }
    }
}

/// Categorized repair failure. The original reference and the visible wallpaper are unchanged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RepairError {
    /// The chosen file no longer exists.
    MissingFile,
    /// The chosen file is not a valid replacement.
    InvalidReplacement(InvalidReason),
    /// The file could not be read with the permission the user granted.
    PermissionDenied,
    /// The replacement or its declared font is incompatible.
    FontIncompatible(FontIssue),
}

impl RepairError {
    /// Short, path-free explanation.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::MissingFile => "The chosen file no longer exists.".to_owned(),
            Self::InvalidReplacement(InvalidReason::KindChanged { expected, found }) => format!(
                "The chosen file is a {}, but this source needs a {}.",
                found.label(),
                expected.label()
            ),
            Self::InvalidReplacement(InvalidReason::Unsupported) => {
                "The chosen file's format is not supported.".to_owned()
            }
            Self::InvalidReplacement(InvalidReason::Rejected(detail)) => {
                format!("The chosen file is not valid: {detail}")
            }
            Self::PermissionDenied => {
                "AsciiWall is not allowed to read the chosen file.".to_owned()
            }
            Self::FontIncompatible(issue) => {
                format!("The font cannot be used: {}.", issue.reason())
            }
        }
    }

    /// The one useful action offered with the message.
    #[must_use]
    pub const fn action(&self) -> &'static str {
        match self {
            Self::MissingFile | Self::InvalidReplacement(_) => "Locate another file",
            Self::PermissionDenied => "Choose a file you can open, or check its permissions",
            Self::FontIncompatible(_) => "Use a built-in font",
        }
    }
}

/// Commands the repair flows emit for the controller.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RepairCommand {
    /// Show the host's native single-file picker filtered to `kind`. No directory listing.
    PickReplacement { ticket: u64, kind: MediaKind },
    /// Inspect exactly the chosen file through the validated import service.
    InspectReplacement {
        ticket: u64,
        source_id: String,
        file_token: u64,
        expected: MediaKind,
    },
    /// Retire an in-flight inspection; its late result is ignored.
    CancelInspection { ticket: u64 },
    /// Point a local reference at the validated replacement.
    UpdateLocalReference {
        ticket: u64,
        source_id: String,
        expected_revision: u64,
        import_id: String,
    },
    /// Save the repair as a local variant of an immutable package. Package bytes are unchanged.
    CreateRepairVariant {
        ticket: u64,
        package_id: String,
        version: String,
        source_id: String,
        import_id: String,
    },
    /// Store an explicit built-in font choice as a local override.
    SetFontOverride { face: String },
    /// Export with this font decision.
    ExportFont(ExportFont),
}

/// Stage of a source repair.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RepairStage {
    /// The source is missing; Locate is offered.
    Missing,
    /// The native picker is open.
    Picking { ticket: u64 },
    /// The chosen file is being validated.
    Validating { ticket: u64, basename: String },
    /// The validated replacement is being saved by the controller.
    Saving {
        ticket: u64,
        replacement: ValidatedReplacement,
    },
    /// The last attempt failed; Locate is offered again, never retried automatically.
    Failed(RepairError),
    /// The controller saved the repair.
    Repaired { content: String },
}

/// Why a repair action was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RepairFlowError {
    /// The repair already finished.
    AlreadyRepaired,
}

/// Locate flow for one missing source.
#[derive(Clone, Debug)]
pub struct SourceRepair {
    missing: MissingSource,
    visible: Option<String>,
    stage: RepairStage,
    next_ticket: u64,
    stale_ignored: u32,
}

impl SourceRepair {
    /// `visible` is the last valid wallpaper or the effective consented fallback, if any.
    #[must_use]
    pub fn new(missing: MissingSource, visible: Option<String>) -> Self {
        Self {
            missing,
            visible,
            stage: RepairStage::Missing,
            next_ticket: 1,
            stale_ignored: 0,
        }
    }

    #[must_use]
    pub const fn missing(&self) -> &MissingSource {
        &self.missing
    }

    #[must_use]
    pub const fn stage(&self) -> &RepairStage {
        &self.stage
    }

    /// What stays on screen: the last valid wallpaper until the repair is saved.
    #[must_use]
    pub fn visible(&self) -> Option<&str> {
        self.visible.as_deref()
    }

    /// Late or retired completions that were ignored.
    #[must_use]
    pub const fn stale_ignored(&self) -> u32 {
        self.stale_ignored
    }

    /// Status text and announcement. Contains only basenames.
    #[must_use]
    pub fn announcement(&self) -> String {
        let name = self.missing.basename();
        let keep = match &self.visible {
            Some(_) => " The current wallpaper stays until a valid replacement is saved.",
            None => "",
        };
        match &self.stage {
            RepairStage::Missing => {
                format!("`{name}` was moved or deleted. Choose Locate to pick it again.{keep}")
            }
            RepairStage::Picking { .. } => format!("Choose a file to replace `{name}`."),
            RepairStage::Validating { basename, .. } => {
                format!("Checking `{basename}` as a replacement for `{name}`.{keep}")
            }
            RepairStage::Saving { replacement, .. } => {
                format!(
                    "Saving `{}` as the replacement for `{name}`.",
                    replacement.basename
                )
            }
            RepairStage::Failed(error) => format!(
                "`{name}` was not repaired. {} {}.{keep}",
                error.message(),
                error.action()
            ),
            RepairStage::Repaired { .. } => format!("`{name}` was repaired."),
        }
    }

    fn take_ticket(&mut self) -> u64 {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        ticket
    }

    fn in_flight_inspection(&self) -> Option<u64> {
        match self.stage {
            RepairStage::Validating { ticket, .. } => Some(ticket),
            _ => None,
        }
    }

    /// Opens the native picker. Retires any inspection still in flight.
    ///
    /// # Errors
    /// [`RepairFlowError::AlreadyRepaired`] after the repair was saved.
    pub fn locate(&mut self) -> Result<Vec<RepairCommand>, RepairFlowError> {
        if matches!(self.stage, RepairStage::Repaired { .. }) {
            return Err(RepairFlowError::AlreadyRepaired);
        }
        let mut commands = Vec::new();
        if let Some(ticket) = self.in_flight_inspection() {
            commands.push(RepairCommand::CancelInspection { ticket });
        }
        let ticket = self.take_ticket();
        self.stage = RepairStage::Picking { ticket };
        commands.push(RepairCommand::PickReplacement {
            ticket,
            kind: self.missing.kind,
        });
        Ok(commands)
    }

    /// The picker closed. `None` is a cancel: the reference stays as it was and nothing is
    /// inspected. `Some` sends exactly that file to the validated import service.
    pub fn picker_closed(&mut self, ticket: u64, chosen: Option<PickedFile>) -> Vec<RepairCommand> {
        if self.stage != (RepairStage::Picking { ticket }) {
            self.stale_ignored += 1;
            return Vec::new();
        }
        let Some(file) = chosen else {
            self.stage = RepairStage::Missing;
            return Vec::new();
        };
        self.stage = RepairStage::Validating {
            ticket,
            basename: file.basename.clone(),
        };
        vec![RepairCommand::InspectReplacement {
            ticket,
            source_id: self.missing.source_id.clone(),
            file_token: file.token,
            expected: self.missing.kind,
        }]
    }

    /// Cancels an open picker or an in-flight inspection. The reference is unchanged.
    pub fn cancel(&mut self) -> Vec<RepairCommand> {
        let commands = match self.stage {
            RepairStage::Validating { ticket, .. } => {
                vec![RepairCommand::CancelInspection { ticket }]
            }
            RepairStage::Picking { .. } => Vec::new(),
            _ => return Vec::new(),
        };
        self.stage = RepairStage::Missing;
        commands
    }

    /// The import service finished inspecting the chosen file.
    pub fn inspection_finished(
        &mut self,
        ticket: u64,
        outcome: Result<ValidatedReplacement, RepairError>,
    ) -> Vec<RepairCommand> {
        if self.in_flight_inspection() != Some(ticket) {
            self.stale_ignored += 1;
            return Vec::new();
        }
        let replacement = match outcome {
            Ok(replacement) if replacement.kind != self.missing.kind => {
                self.stage = RepairStage::Failed(RepairError::InvalidReplacement(
                    InvalidReason::KindChanged {
                        expected: self.missing.kind,
                        found: replacement.kind,
                    },
                ));
                return Vec::new();
            }
            Ok(mut replacement) => {
                replacement.basename = display_basename(&replacement.basename);
                replacement
            }
            Err(error) => {
                self.stage = RepairStage::Failed(sanitize_error(error));
                return Vec::new();
            }
        };
        let command = match &self.missing.origin {
            SourceOrigin::LocalReference => RepairCommand::UpdateLocalReference {
                ticket,
                source_id: self.missing.source_id.clone(),
                expected_revision: self.missing.revision,
                import_id: replacement.import_id.clone(),
            },
            SourceOrigin::ImmutablePackage {
                package_id,
                version,
            } => RepairCommand::CreateRepairVariant {
                ticket,
                package_id: package_id.clone(),
                version: version.clone(),
                source_id: self.missing.source_id.clone(),
                import_id: replacement.import_id.clone(),
            },
        };
        self.stage = RepairStage::Saving {
            ticket,
            replacement,
        };
        vec![command]
    }

    /// The controller saved the repair; `content` is the repaired assignment now shown.
    pub fn repair_saved(&mut self, ticket: u64, content: impl Into<String>) {
        if !matches!(self.stage, RepairStage::Saving { ticket: t, .. } if t == ticket) {
            self.stale_ignored += 1;
            return;
        }
        let content = content.into();
        self.visible = Some(content.clone());
        self.stage = RepairStage::Repaired { content };
    }

    /// The controller could not save the repair (for example a stale revision or permission
    /// denial). The reference and the visible wallpaper are unchanged.
    pub fn repair_failed(&mut self, ticket: u64, error: RepairError) {
        if !matches!(self.stage, RepairStage::Saving { ticket: t, .. } if t == ticket) {
            self.stale_ignored += 1;
            return;
        }
        self.stage = RepairStage::Failed(sanitize_error(error));
    }
}

fn sanitize_error(error: RepairError) -> RepairError {
    match error {
        RepairError::InvalidReplacement(InvalidReason::Rejected(detail)) => {
            RepairError::InvalidReplacement(InvalidReason::Rejected(redact_paths(&detail)))
        }
        other => other,
    }
}

/// Bounds a service detail and reduces anything from the first path-like word onwards to the
/// basename of its last component, so no directory names reach the message.
fn redact_paths(detail: &str) -> String {
    let bounded = bounded_text(detail, MAX_DETAIL_CHARS).replace('\n', " ");
    let words: Vec<&str> = bounded.split(' ').collect();
    let Some(first_path) = words.iter().position(|word| word.contains(['/', '\\'])) else {
        return bounded;
    };
    let mut kept = words[..first_path].join(" ");
    let tail = words[first_path..].join(" ");
    if !kept.is_empty() {
        kept.push(' ');
    }
    kept.push_str(&display_basename(&tail));
    kept
}

/// Rights that travel with a font asset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FontRights {
    /// License identifier or text.
    pub license: String,
    /// Required attribution or notice text.
    pub notice: String,
    /// Whether the license allows the asset to be included in a portable export.
    pub redistributable: bool,
}

/// A font asset declared by the package manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageFont {
    pub name: String,
    pub rights: FontRights,
    /// The asset is present in the installed package on this machine.
    pub present: bool,
    /// The asset passed font validation.
    pub compatible: bool,
}

/// Effective font after resolution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FontResolution {
    /// The requested face is used as is.
    Requested { face: String },
    /// The requested face is unavailable; a built-in font is shown instead.
    Substituted {
        requested: String,
        effective: String,
        issue: FontIssue,
    },
}

impl FontResolution {
    #[must_use]
    pub fn effective(&self) -> &str {
        match self {
            Self::Requested { face } => face,
            Self::Substituted { effective, .. } => effective,
        }
    }

    /// Visible notice describing the substitution; `None` when nothing was substituted.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        match self {
            Self::Requested { .. } => None,
            Self::Substituted {
                requested,
                effective,
                issue,
            } => Some(format!(
                "Font `{}` is not used because {}. Showing built-in font `{effective}` instead. \
                 The saved choice is unchanged.",
                display_font(requested),
                issue.reason()
            )),
        }
    }
}

fn display_font(face: &str) -> String {
    bounded_text(face, MAX_BASENAME_CHARS).replace('\n', " ")
}

/// Failure to find any usable font.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontResolveError {
    /// The fallback is not an approved built-in font.
    FallbackNotApproved,
}

/// Resolves `requested` against the package's declared font and the approved built-in
/// inventory. Anything unusable falls back to `fallback`, which must itself be approved.
///
/// # Errors
/// [`FontResolveError::FallbackNotApproved`] when the fallback is not an approved built-in.
pub fn resolve_font(
    requested: &str,
    approved_builtins: &[&str],
    package_font: Option<&PackageFont>,
    fallback: &str,
) -> Result<FontResolution, FontResolveError> {
    if fallback == PACKAGE_FONT
        || validate_font_face(fallback, approved_builtins.iter().copied(), false).is_err()
    {
        return Err(FontResolveError::FallbackNotApproved);
    }
    let issue = match validate_font_face(
        requested,
        approved_builtins.iter().copied(),
        package_font.is_some(),
    ) {
        Err(FontFaceError::PackageAssetMissing) => Some(FontIssue::PackageFontNotDeclared),
        Err(FontFaceError::UnapprovedFont) => Some(FontIssue::UnapprovedFont),
        Err(FontFaceError::InvalidIdentifier) => Some(FontIssue::InvalidIdentifier),
        Ok(()) if requested == PACKAGE_FONT => match package_font {
            Some(font) if !font.present => Some(FontIssue::PackageFontMissing),
            Some(font) if !font.compatible => Some(FontIssue::PackageFontIncompatible),
            _ => None,
        },
        Ok(()) => None,
    };
    Ok(match issue {
        None => FontResolution::Requested {
            face: requested.to_owned(),
        },
        Some(issue) => FontResolution::Substituted {
            requested: requested.to_owned(),
            effective: fallback.to_owned(),
            issue,
        },
    })
}

/// Font decision carried into a portable export.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportFont {
    /// Include the declared package font asset with its license and notice.
    PackageAsset {
        name: String,
        license: String,
        notice: String,
    },
    /// The requested face is an approved built-in font.
    BuiltIn { face: String },
    /// The user approved substituting a built-in font. The reason and the original font's
    /// notice travel with the export.
    ApprovedSubstitute {
        requested: String,
        builtin: String,
        reason: SubstituteReason,
        notice: String,
    },
}

/// Why the export needs a substitute instead of the requested font.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubstituteReason {
    /// The font itself is unavailable or unusable.
    Unavailable(FontIssue),
    /// The package font's license does not allow redistribution.
    NotRedistributable,
}

/// Single-use approval prompt for exporting with a substitute built-in font.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubstitutePrompt {
    id: u64,
    pub requested: String,
    pub builtin: String,
    pub reason: SubstituteReason,
}

impl SubstitutePrompt {
    #[must_use]
    pub fn message(&self) -> String {
        let why = match self.reason {
            SubstituteReason::Unavailable(issue) => issue.reason(),
            SubstituteReason::NotRedistributable => "its license does not allow sharing it",
        };
        format!(
            "The export cannot include font `{}` because {why}. Export with built-in font `{}` \
             instead?",
            display_font(&self.requested),
            self.builtin
        )
    }
}

/// Why a font export step was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FontExportError {
    /// The approval does not match the current prompt or was already used.
    StaleApproval,
}

/// Missing-font notice, explicit built-in fallback and export decision for one assignment.
#[derive(Clone, Debug)]
pub struct FontRepair {
    resolution: FontResolution,
    package_font: Option<PackageFont>,
    fallback: String,
    pending: Option<SubstitutePrompt>,
    next_prompt: u64,
}

impl FontRepair {
    /// `fallback` is the approved built-in shown (and offered for export) when the requested
    /// font cannot be used.
    ///
    /// # Errors
    /// [`FontResolveError::FallbackNotApproved`] when the fallback is not an approved built-in.
    pub fn new(
        requested: &str,
        approved_builtins: &[&str],
        package_font: Option<PackageFont>,
        fallback: &str,
    ) -> Result<Self, FontResolveError> {
        let package_font = package_font.map(|mut font| {
            font.rights.license = bounded_text(&font.rights.license, MAX_RIGHTS_CHARS);
            font.rights.notice = bounded_text(&font.rights.notice, MAX_RIGHTS_CHARS);
            font
        });
        let resolution = resolve_font(
            requested,
            approved_builtins,
            package_font.as_ref(),
            fallback,
        )?;
        Ok(Self {
            resolution,
            package_font,
            fallback: fallback.to_owned(),
            pending: None,
            next_prompt: 1,
        })
    }

    #[must_use]
    pub const fn resolution(&self) -> &FontResolution {
        &self.resolution
    }

    /// Visible substitution notice, if any.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        self.resolution.notice()
    }

    /// The font error shown beside the font control, if any.
    #[must_use]
    pub fn error(&self) -> Option<RepairError> {
        match &self.resolution {
            FontResolution::Substituted { issue, .. } => {
                Some(RepairError::FontIncompatible(*issue))
            }
            FontResolution::Requested { .. } => None,
        }
    }

    /// Explicitly keeps the shown built-in font as a local override. `None` when nothing was
    /// substituted. Package bytes are not changed.
    #[must_use]
    pub fn use_builtin_fallback(&self) -> Option<RepairCommand> {
        match &self.resolution {
            FontResolution::Substituted { effective, .. } => Some(RepairCommand::SetFontOverride {
                face: effective.clone(),
            }),
            FontResolution::Requested { .. } => None,
        }
    }

    /// Plans the export font. Returns the command directly when the requested font can be
    /// exported as is: an approved built-in, or a redistributable package font with its license
    /// and notice.
    ///
    /// # Errors
    /// A [`SubstitutePrompt`] the user must approve with [`Self::approve_substitute`] before a
    /// built-in substitute is exported.
    pub fn export(&mut self) -> Result<RepairCommand, SubstitutePrompt> {
        self.pending = None;
        let (requested, reason) = match &self.resolution {
            FontResolution::Substituted {
                requested, issue, ..
            } => (requested.clone(), SubstituteReason::Unavailable(*issue)),
            FontResolution::Requested { face } if face == PACKAGE_FONT => {
                match &self.package_font {
                    Some(font) if font.rights.redistributable => {
                        return Ok(RepairCommand::ExportFont(ExportFont::PackageAsset {
                            name: font.name.clone(),
                            license: font.rights.license.clone(),
                            notice: font.rights.notice.clone(),
                        }));
                    }
                    _ => (face.clone(), SubstituteReason::NotRedistributable),
                }
            }
            FontResolution::Requested { face } => {
                return Ok(RepairCommand::ExportFont(ExportFont::BuiltIn {
                    face: face.clone(),
                }));
            }
        };
        let prompt = SubstitutePrompt {
            id: self.next_prompt,
            requested,
            builtin: self.fallback.clone(),
            reason,
        };
        self.next_prompt += 1;
        self.pending = Some(prompt.clone());
        Err(prompt)
    }

    /// Approves the current substitute prompt once and emits the export command, carrying the
    /// substitution reason and the original package font's notice.
    ///
    /// # Errors
    /// [`FontExportError::StaleApproval`] if `prompt` is not the current, unused prompt.
    pub fn approve_substitute(
        &mut self,
        prompt: &SubstitutePrompt,
    ) -> Result<RepairCommand, FontExportError> {
        if self.pending.as_ref() != Some(prompt) {
            return Err(FontExportError::StaleApproval);
        }
        self.pending = None;
        let notice = self
            .package_font
            .as_ref()
            .filter(|_| prompt.requested == PACKAGE_FONT)
            .map(|font| font.rights.notice.clone())
            .unwrap_or_default();
        Ok(RepairCommand::ExportFont(ExportFont::ApprovedSubstitute {
            requested: prompt.requested.clone(),
            builtin: prompt.builtin.clone(),
            reason: prompt.reason,
            notice,
        }))
    }

    /// Declines the substitute; nothing is exported.
    pub fn decline_substitute(&mut self) {
        self.pending = None;
    }
}
