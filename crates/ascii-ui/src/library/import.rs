//! Drag-and-drop and multi-file import with per-item receipts (UIX-004).
//!
//! * A dropped file reaches the controller only as the host's opaque [`PickedFile`] token. Its
//!   type is decided by the validation service ([`LibraryCommand::InspectFile`]); the file name
//!   and extension are display text only, so an executable renamed `photo.png` is rejected by
//!   the service receipt, not accepted by its name.
//! * A dropped external link is rejected at once: v1 accepts no live remote media.
//! * Each item keeps its own outcome. One bad item never hides another's receipt.
//! * Cancel stops queued and in-flight inspections. A store the service has already started is
//!   committed atomically and reported truthfully; completed imports are kept.
//! * Nothing here activates a wallpaper. [`ImportBatch::open_in_editor`] opens a draft; Apply is
//!   the editor's separate explicit step and reports [`ApplyReadiness`] blocking reasons.

use super::browse::{ApplyReadiness, OriginTrust};
use super::command::{ContentPin, LibraryCommand, MediaImportMode};
use super::{MAX_DETAIL_CHARS, MediaKind, PickedFile, bounded_text, display_basename};

/// Most items one drop may carry.
pub const MAX_BATCH_ITEMS: usize = 256;
/// Most inspections in flight at once.
pub const MAX_CONCURRENT_INSPECTIONS: usize = 2;
/// Display name of a dropped link; the link itself is not kept.
pub const DROPPED_LINK: &str = "(dropped link)";

/// One dropped thing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DropItem {
    /// A local file, as the host's single-use read token plus its display basename.
    File(PickedFile),
    /// An external URL. Not accepted as a live media source; the URL is not retained.
    ExternalLink,
}

/// Whether a package's required live features are available, per the package service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RequiredSupport {
    Supported,
    Unavailable {
        missing: Vec<String>,
        /// The service allows storing the package anyway.
        storage_allowed: bool,
        /// The service allows a static preview.
        static_preview: bool,
    },
}

/// Why the validation service rejected a file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InspectionRejection {
    /// Executable content, whatever its name or extension claims.
    ExecutableContent,
    /// Not a supported image, video or `.asciiwall` archive.
    UnsupportedType,
    /// A package or media file that does not parse.
    Malformed { detail: String },
    /// An archive whose bytes do not match its own recorded hashes.
    Corrupt { detail: String },
    /// The file could not be read.
    Unreadable,
}

/// The validation service's receipt for one inspected file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InspectionReceipt {
    /// A supported local image, animated image or video.
    Media {
        kind: MediaKind,
    },
    /// A valid `.asciiwall` archive.
    Package {
        pin: ContentPin,
        trust: OriginTrust,
        required: RequiredSupport,
        /// Optional effects (pointer, window) unavailable here. Never a rejection.
        optional_unavailable: Vec<String>,
    },
    Rejected(InspectionRejection),
}

/// The library service's receipt for a store, install or variant request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoreReceipt {
    /// New immutable content was committed.
    Stored {
        pin: ContentPin,
    },
    /// The same bytes (same hash) are already in the library; nothing new was stored.
    Deduplicated {
        existing: ContentPin,
    },
    /// The same ID and version exist with different bytes. Nothing was stored.
    IdentityConflict {
        existing: ContentPin,
        incoming: ContentPin,
    },
    Failed {
        detail: String,
    },
}

/// Why an item was not imported.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RejectReason {
    ExternalLink,
    Inspection(InspectionRejection),
    /// Required live features are unavailable and the service does not allow storage.
    RequiredFeaturesUnavailable {
        missing: Vec<String>,
    },
    /// The service returned a media receipt that is not an image or video.
    UnexpectedReceipt,
}

impl RejectReason {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::ExternalLink => {
                "Links are not accepted as live media. Download the file and drop it instead."
                    .to_owned()
            }
            Self::Inspection(InspectionRejection::ExecutableContent) => {
                "Rejected: this file contains executable content, not an image or video".to_owned()
            }
            Self::Inspection(InspectionRejection::UnsupportedType) => {
                "Rejected: not a supported image, video or .asciiwall package".to_owned()
            }
            Self::Inspection(InspectionRejection::Malformed { detail }) => format!(
                "Rejected: the file is malformed ({})",
                bounded_text(detail, MAX_DETAIL_CHARS)
            ),
            Self::Inspection(InspectionRejection::Corrupt { detail }) => format!(
                "Integrity error: the package bytes do not match their hashes ({})",
                bounded_text(detail, MAX_DETAIL_CHARS)
            ),
            Self::Inspection(InspectionRejection::Unreadable) => {
                "The file could not be read. Check that you can open it.".to_owned()
            }
            Self::RequiredFeaturesUnavailable { missing } => format!(
                "Not stored: requires {} and cannot be stored on this machine",
                bounded_text(&missing.join(", "), MAX_DETAIL_CHARS)
            ),
            Self::UnexpectedReceipt => {
                "Rejected: the validation service returned an unexpected result".to_owned()
            }
        }
    }
}

/// How imported content was stored.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoredAs {
    /// Personal source referencing the user's original.
    Reference,
    /// Personal source copied into managed storage.
    LocalCopy,
    /// Immutable package content.
    ImmutablePackage,
    /// Explicit local variant of a conflicting ID/version.
    LocalVariant,
}

/// A completed import.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportedItem {
    pub pin: ContentPin,
    /// Media kind confirmed by the validation service.
    pub kind: MediaKind,
    pub stored_as: StoredAs,
    /// `None` for personal media.
    pub trust: Option<OriginTrust>,
    pub readiness: ApplyReadiness,
    pub static_preview: bool,
    pub optional_unavailable: Vec<String>,
}

/// Explicit local-variant decision for a same-ID/version, different-bytes archive, built from the
/// service's identity receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConflictPrompt {
    pub existing: ContentPin,
    pub incoming: ContentPin,
}

impl ConflictPrompt {
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "{} {} is already installed with different contents (installed sha256:{}…, dropped \
             sha256:{}…). Keep the installed version, or keep the dropped archive as a separate \
             local variant? The installed package is never overwritten.",
            self.existing.id,
            self.existing.version,
            self.existing.short_hash(),
            self.incoming.short_hash()
        )
    }
}

/// The user's answer to a [`ConflictPrompt`]. There is no "overwrite" choice: installed
/// immutable content is never replaced in place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictChoice {
    KeepInstalled,
    KeepAsLocalVariant,
}

/// Per-item state and receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ItemOutcome {
    Queued,
    Inspecting {
        ticket: u64,
    },
    Storing {
        ticket: u64,
    },
    Imported(ImportedItem),
    /// Same hash already in the library.
    AlreadyInLibrary {
        existing: ContentPin,
    },
    NeedsVariantDecision(ConflictPrompt),
    KeptInstalled {
        existing: ContentPin,
    },
    Rejected(RejectReason),
    Failed {
        detail: String,
    },
    Cancelled,
}

impl ItemOutcome {
    /// Whether this item has reached a final receipt.
    #[must_use]
    pub const fn is_final(&self) -> bool {
        !matches!(
            self,
            Self::Queued
                | Self::Inspecting { .. }
                | Self::Storing { .. }
                | Self::NeedsVariantDecision(_)
        )
    }

    /// One-line result for the batch summary.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Queued => "Waiting".to_owned(),
            Self::Inspecting { .. } => "Checking file…".to_owned(),
            Self::Storing { .. } => "Adding to library…".to_owned(),
            Self::Imported(item) => {
                let kind = item.kind.label();
                let mut line = match item.stored_as {
                    StoredAs::Reference => {
                        format!("Added {kind} (your original file stays where it is)")
                    }
                    StoredAs::LocalCopy => format!("Added {kind} as a managed copy"),
                    StoredAs::ImmutablePackage => "Installed package".to_owned(),
                    StoredAs::LocalVariant => "Installed package as a local variant".to_owned(),
                };
                if item.trust == Some(OriginTrust::Unverified) {
                    line.push_str("; unverified origin");
                }
                if let ApplyReadiness::Blocked { reason } = &item.readiness {
                    line.push_str("; ");
                    line.push_str(reason);
                    if item.static_preview {
                        line.push_str(" (static preview available)");
                    }
                }
                if !item.optional_unavailable.is_empty() {
                    line.push_str("; optional effects unavailable: ");
                    line.push_str(&bounded_text(
                        &item.optional_unavailable.join(", "),
                        MAX_DETAIL_CHARS,
                    ));
                }
                line
            }
            Self::AlreadyInLibrary { existing } => format!(
                "Already in library as {} {} (same contents)",
                existing.id, existing.version
            ),
            Self::NeedsVariantDecision(prompt) => prompt.message(),
            Self::KeptInstalled { existing } => format!(
                "Kept the installed {} {}; the dropped archive was not stored",
                existing.id, existing.version
            ),
            Self::Rejected(reason) => reason.message(),
            Self::Failed { detail } => format!(
                "Could not add to library: {}",
                bounded_text(detail, MAX_DETAIL_CHARS)
            ),
            Self::Cancelled => "Cancelled; nothing was stored".to_owned(),
        }
    }
}

/// One row of a batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchItem {
    name: String,
    file_token: Option<u64>,
    outcome: ItemOutcome,
    /// Inspection result kept until the store receipt arrives.
    pending: Option<InspectionReceipt>,
    /// The user chose to keep this archive as a local variant.
    variant: bool,
}

impl BatchItem {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub const fn outcome(&self) -> &ItemOutcome {
        &self.outcome
    }
}

/// Counts for the batch summary.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BatchSummary {
    pub imported: usize,
    pub already_in_library: usize,
    pub needs_decision: usize,
    pub kept_installed: usize,
    pub rejected: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub in_progress: usize,
}

/// Why a batch action was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportError {
    Empty,
    TooManyItems,
    UnknownItem,
    /// The item is not waiting for that action.
    WrongState,
}

/// A multi-file import.
#[derive(Clone, Debug)]
pub struct ImportBatch {
    items: Vec<BatchItem>,
    mode: MediaImportMode,
    next_ticket: u64,
    cancelled: bool,
}

impl ImportBatch {
    /// Starts a batch. Links are rejected immediately; files are queued and the first
    /// [`MAX_CONCURRENT_INSPECTIONS`] are sent for inspection.
    pub fn start(
        drop: Vec<DropItem>,
        mode: MediaImportMode,
    ) -> Result<(Self, Vec<LibraryCommand>), ImportError> {
        if drop.is_empty() {
            return Err(ImportError::Empty);
        }
        if drop.len() > MAX_BATCH_ITEMS {
            return Err(ImportError::TooManyItems);
        }
        let items = drop
            .into_iter()
            .map(|item| match item {
                DropItem::File(file) => BatchItem {
                    name: display_basename(file.basename()),
                    file_token: Some(file.token()),
                    outcome: ItemOutcome::Queued,
                    pending: None,
                    variant: false,
                },
                DropItem::ExternalLink => BatchItem {
                    name: DROPPED_LINK.to_owned(),
                    file_token: None,
                    outcome: ItemOutcome::Rejected(RejectReason::ExternalLink),
                    pending: None,
                    variant: false,
                },
            })
            .collect();
        let mut batch = Self {
            items,
            mode,
            next_ticket: 1,
            cancelled: false,
        };
        let commands = batch.pump();
        Ok((batch, commands))
    }

    #[must_use]
    pub fn items(&self) -> &[BatchItem] {
        &self.items
    }

    #[must_use]
    pub const fn mode(&self) -> MediaImportMode {
        self.mode
    }

    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Every item has a final receipt.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.items.iter().all(|item| item.outcome.is_final())
    }

    #[must_use]
    pub fn summary(&self) -> BatchSummary {
        let mut summary = BatchSummary::default();
        for item in &self.items {
            match item.outcome {
                ItemOutcome::Queued
                | ItemOutcome::Inspecting { .. }
                | ItemOutcome::Storing { .. } => {
                    summary.in_progress += 1;
                }
                ItemOutcome::Imported(_) => summary.imported += 1,
                ItemOutcome::AlreadyInLibrary { .. } => summary.already_in_library += 1,
                ItemOutcome::NeedsVariantDecision(_) => summary.needs_decision += 1,
                ItemOutcome::KeptInstalled { .. } => summary.kept_installed += 1,
                ItemOutcome::Rejected(_) => summary.rejected += 1,
                ItemOutcome::Failed { .. } => summary.failed += 1,
                ItemOutcome::Cancelled => summary.cancelled += 1,
            }
        }
        summary
    }

    fn ticket(&mut self) -> u64 {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        ticket
    }

    fn position(&self, wanted: impl Fn(&ItemOutcome) -> bool) -> Option<usize> {
        self.items.iter().position(|item| wanted(&item.outcome))
    }

    /// Sends queued files for inspection up to the concurrency bound.
    fn pump(&mut self) -> Vec<LibraryCommand> {
        let mut commands = Vec::new();
        if self.cancelled {
            return commands;
        }
        loop {
            let in_flight = self
                .items
                .iter()
                .filter(|item| matches!(item.outcome, ItemOutcome::Inspecting { .. }))
                .count();
            if in_flight >= MAX_CONCURRENT_INSPECTIONS {
                break;
            }
            let Some(index) = self.position(|outcome| *outcome == ItemOutcome::Queued) else {
                break;
            };
            let ticket = self.ticket();
            let item = &mut self.items[index];
            item.outcome = ItemOutcome::Inspecting { ticket };
            if let Some(file_token) = item.file_token {
                commands.push(LibraryCommand::InspectFile { ticket, file_token });
            }
        }
        commands
    }

    /// The validation service's receipt for one inspection. Stale or cancelled tickets are
    /// ignored.
    pub fn inspected(&mut self, ticket: u64, receipt: InspectionReceipt) -> Vec<LibraryCommand> {
        let Some(index) = self.position(|outcome| *outcome == ItemOutcome::Inspecting { ticket })
        else {
            return Vec::new();
        };
        let mut commands = Vec::new();
        let file_token = self.items[index].file_token.unwrap_or_default();
        match receipt {
            InspectionReceipt::Rejected(rejection) => {
                self.items[index].outcome =
                    ItemOutcome::Rejected(RejectReason::Inspection(rejection));
            }
            InspectionReceipt::Media {
                kind: MediaKind::Package,
            } => {
                self.items[index].outcome = ItemOutcome::Rejected(RejectReason::UnexpectedReceipt);
            }
            InspectionReceipt::Media { kind } => {
                let store = self.ticket();
                self.items[index].outcome = ItemOutcome::Storing { ticket: store };
                self.items[index].pending = Some(InspectionReceipt::Media { kind });
                commands.push(LibraryCommand::StoreMedia {
                    ticket: store,
                    file_token,
                    kind,
                    mode: self.mode,
                });
            }
            InspectionReceipt::Package {
                pin,
                trust,
                required,
                optional_unavailable,
            } => {
                if let RequiredSupport::Unavailable {
                    missing,
                    storage_allowed: false,
                    ..
                } = &required
                {
                    self.items[index].outcome =
                        ItemOutcome::Rejected(RejectReason::RequiredFeaturesUnavailable {
                            missing: missing.clone(),
                        });
                } else {
                    let store = self.ticket();
                    self.items[index].outcome = ItemOutcome::Storing { ticket: store };
                    commands.push(LibraryCommand::InstallPackage {
                        ticket: store,
                        file_token,
                        expected: pin.clone(),
                    });
                    self.items[index].pending = Some(InspectionReceipt::Package {
                        pin,
                        trust,
                        required,
                        optional_unavailable,
                    });
                }
            }
        }
        commands.extend(self.pump());
        commands
    }

    /// The library service's receipt for a store, install or variant request.
    pub fn stored(&mut self, ticket: u64, receipt: StoreReceipt) -> Vec<LibraryCommand> {
        let Some(index) = self.position(|outcome| *outcome == ItemOutcome::Storing { ticket })
        else {
            return Vec::new();
        };
        let mode = self.mode;
        let item = &mut self.items[index];
        item.outcome = match receipt {
            StoreReceipt::Stored { pin } => {
                ItemOutcome::Imported(imported(pin, item.pending.take(), item.variant, mode))
            }
            StoreReceipt::Deduplicated { existing } => ItemOutcome::AlreadyInLibrary { existing },
            StoreReceipt::IdentityConflict { existing, incoming } => {
                ItemOutcome::NeedsVariantDecision(ConflictPrompt { existing, incoming })
            }
            StoreReceipt::Failed { detail } => ItemOutcome::Failed {
                detail: bounded_text(&detail, MAX_DETAIL_CHARS),
            },
        };
        self.pump()
    }

    /// Answers a conflict prompt for item `index`.
    pub fn resolve_conflict(
        &mut self,
        index: usize,
        choice: ConflictChoice,
    ) -> Result<Vec<LibraryCommand>, ImportError> {
        let item = self.items.get(index).ok_or(ImportError::UnknownItem)?;
        let ItemOutcome::NeedsVariantDecision(prompt) = &item.outcome else {
            return Err(ImportError::WrongState);
        };
        let prompt = prompt.clone();
        let ticket = self.ticket();
        let item = &mut self.items[index];
        match choice {
            ConflictChoice::KeepInstalled => {
                item.outcome = ItemOutcome::KeptInstalled {
                    existing: prompt.existing,
                };
                Ok(Vec::new())
            }
            ConflictChoice::KeepAsLocalVariant => {
                item.outcome = ItemOutcome::Storing { ticket };
                item.variant = true;
                Ok(vec![LibraryCommand::CreateLocalVariant {
                    ticket,
                    file_token: item.file_token.unwrap_or_default(),
                    conflicts_with: prompt.existing,
                    incoming: prompt.incoming,
                }])
            }
        }
    }

    /// Cancels the batch. Queued items and in-flight inspections become `Cancelled` (their late
    /// receipts are ignored). Stores already sent to the library service commit atomically and
    /// keep their truthful receipt. Unanswered conflict prompts store nothing. Completed items
    /// are unchanged.
    pub fn cancel(&mut self) -> Vec<LibraryCommand> {
        self.cancelled = true;
        let mut commands = Vec::new();
        for item in &mut self.items {
            match item.outcome {
                ItemOutcome::Queued | ItemOutcome::NeedsVariantDecision(_) => {
                    item.outcome = ItemOutcome::Cancelled;
                }
                ItemOutcome::Inspecting { ticket } => {
                    commands.push(LibraryCommand::CancelInspection { ticket });
                    item.outcome = ItemOutcome::Cancelled;
                }
                _ => {}
            }
        }
        commands
    }

    /// Opens a completed item in the editor as a draft. Never applies it.
    #[must_use]
    pub fn open_in_editor(&self, index: usize) -> Option<LibraryCommand> {
        let pin = match &self.items.get(index)?.outcome {
            ItemOutcome::Imported(item) => item.pin.clone(),
            ItemOutcome::AlreadyInLibrary { existing }
            | ItemOutcome::KeptInstalled { existing } => existing.clone(),
            _ => return None,
        };
        Some(LibraryCommand::OpenInEditor { pin })
    }
}

fn imported(
    pin: ContentPin,
    pending: Option<InspectionReceipt>,
    variant: bool,
    mode: MediaImportMode,
) -> ImportedItem {
    match pending {
        Some(InspectionReceipt::Package {
            trust,
            required,
            optional_unavailable,
            ..
        }) => {
            let stored_as = if variant {
                StoredAs::LocalVariant
            } else {
                StoredAs::ImmutablePackage
            };
            let (readiness, static_preview) = match required {
                RequiredSupport::Supported => (ApplyReadiness::Ready, false),
                RequiredSupport::Unavailable {
                    missing,
                    static_preview,
                    ..
                } => (
                    ApplyReadiness::Blocked {
                        reason: format!(
                            "Apply is blocked: requires {}",
                            bounded_text(&missing.join(", "), MAX_DETAIL_CHARS)
                        ),
                    },
                    static_preview,
                ),
            };
            ImportedItem {
                pin,
                kind: MediaKind::Package,
                stored_as,
                trust: Some(trust),
                readiness,
                static_preview,
                optional_unavailable,
            }
        }
        Some(InspectionReceipt::Media { kind }) => media(pin, kind, mode),
        // Unreachable in practice: every store follows an accepted inspection.
        Some(InspectionReceipt::Rejected(_)) | None => media(pin, MediaKind::Image, mode),
    }
}

fn media(pin: ContentPin, kind: MediaKind, mode: MediaImportMode) -> ImportedItem {
    ImportedItem {
        pin,
        kind,
        stored_as: match mode {
            MediaImportMode::Reference => StoredAs::Reference,
            MediaImportMode::LocalCopy => StoredAs::LocalCopy,
        },
        trust: None,
        readiness: ApplyReadiness::Ready,
        static_preview: false,
        optional_unavailable: Vec::new(),
    }
}
