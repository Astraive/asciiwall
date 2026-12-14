//! Dependency-aware removal and the separately confirmed "Delete managed copy" (UIX-004).
//!
//! * Removal first lists every active assignment, local variant and in-use report that depends
//!   on the exact pinned version. While any remain, removal is refused: stop or replace those
//!   assignments, or retain the content until no references remain.
//! * "Remove from library" removes the library entry only. For a referenced personal source the
//!   user's original photograph or video is never touched (no command carries a path), and for
//!   managed content the managed bytes are kept.
//! * "Delete managed copy" is a separately labelled destructive action with its own single-use
//!   confirmation. It is not offered for referenced originals.
//! * Removal targets one exact `(id, version, sha256)`; previous immutable versions stay
//!   installed under the local retention policy.

use super::browse::{LibraryItem, Ownership};
use super::command::{ContentPin, LibraryCommand};
use super::{MAX_DETAIL_CHARS, bounded_text};

/// Something that depends on the content, as reported by the library service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DependencyFact {
    /// An output's active assignment pins this content (directly or through a variant).
    Assignment {
        output: String,
        variant: Option<String>,
    },
    /// A local variant derives from this content.
    Variant { variant: String },
    /// The activation owner reports the content in use.
    InUse { reason: String },
}

impl DependencyFact {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Assignment {
                output,
                variant: None,
            } => format!("Active on {}", bounded_text(output, MAX_DETAIL_CHARS)),
            Self::Assignment {
                output,
                variant: Some(variant),
            } => format!(
                "Active on {} through local variant {}",
                bounded_text(output, MAX_DETAIL_CHARS),
                bounded_text(variant, MAX_DETAIL_CHARS)
            ),
            Self::Variant { variant } => format!(
                "Local variant {} is based on it",
                bounded_text(variant, MAX_DETAIL_CHARS)
            ),
            Self::InUse { reason } => {
                format!("In use: {}", bounded_text(reason, MAX_DETAIL_CHARS))
            }
        }
    }
}

/// A removal choice offered to the user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemovalChoice {
    /// Remove the library entry; keep the original or managed bytes.
    RemoveFromLibrary,
    /// Destructive: delete the app-managed copy. Never offered for referenced originals.
    DeleteManagedCopy,
}

/// A labelled choice for the removal dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemovalOption {
    pub choice: RemovalChoice,
    pub label: &'static str,
    pub destructive: bool,
}

/// Label of the non-destructive removal of a referenced personal source.
pub const REMOVE_REFERENCE_LABEL: &str = "Remove from library (your original file is kept)";
/// Label of the non-destructive removal of managed content.
pub const REMOVE_ENTRY_LABEL: &str = "Remove from library (keep managed copy)";
/// Label of the destructive managed-copy deletion.
pub const DELETE_MANAGED_COPY_LABEL: &str = "Delete managed copy";

/// What the removal dialog shows next.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemovalStep {
    /// Send these commands.
    Commands(Vec<LibraryCommand>),
    /// Ask for the separate destructive confirmation first.
    Confirm(DeletePrompt),
}

/// Confirmation for "Delete managed copy".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletePrompt {
    pub ticket: u64,
    pub message: String,
}

/// Why a removal action was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemovalError {
    /// Stop or replace these first, or retain the content.
    Blocked(Vec<DependencyFact>),
    /// The entry references the user's original; there is no managed copy to delete.
    NotManaged,
    /// No such pending confirmation (declined, reused or stale).
    NoPendingConfirmation,
    /// A removal is already running or finished.
    WrongState,
}

/// What happened to the managed bytes, per the library service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManagedCopyOutcome {
    Deleted,
    Kept,
    /// Another entry still uses the same bytes.
    Shared,
    Absent,
    DeleteFailed,
}

/// The library service's removal receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemovalReceipt {
    Removed {
        managed_copy: ManagedCopyOutcome,
    },
    /// Nothing changed: these dependencies appeared since the dialog opened.
    Refused {
        dependencies: Vec<DependencyFact>,
    },
}

/// Removal stage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemovalStage {
    Reviewing,
    AwaitingConfirmation {
        ticket: u64,
    },
    Removing {
        ticket: u64,
    },
    Removed {
        managed_copy: ManagedCopyOutcome,
    },
    /// The user chose to keep the content until its references clear.
    Retained,
}

/// Removal dialog for one exact library entry.
#[derive(Clone, Debug)]
pub struct RemovalFlow {
    pin: ContentPin,
    ownership: Ownership,
    dependencies: Vec<DependencyFact>,
    stage: RemovalStage,
    next_ticket: u64,
}

impl RemovalFlow {
    /// Opens the dialog with the service's current dependency list for `item`.
    #[must_use]
    pub fn new(item: &LibraryItem, dependencies: Vec<DependencyFact>) -> Self {
        Self {
            pin: item.pin.clone(),
            ownership: item.ownership(),
            dependencies,
            stage: RemovalStage::Reviewing,
            next_ticket: 1,
        }
    }

    #[must_use]
    pub const fn pin(&self) -> &ContentPin {
        &self.pin
    }

    #[must_use]
    pub const fn stage(&self) -> &RemovalStage {
        &self.stage
    }

    /// Everything that must be resolved before removal, listed before any removal is sent.
    #[must_use]
    pub fn blockers(&self) -> &[DependencyFact] {
        &self.dependencies
    }

    /// Outputs whose active assignment must be stopped or replaced.
    #[must_use]
    pub fn affected_outputs(&self) -> Vec<&str> {
        self.dependencies
            .iter()
            .filter_map(|dependency| match dependency {
                DependencyFact::Assignment { output, .. } => Some(output.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The choices for this entry. Referenced originals never get "Delete managed copy".
    #[must_use]
    pub fn options(&self) -> Vec<RemovalOption> {
        match self.ownership {
            Ownership::ReferencedOriginal => vec![RemovalOption {
                choice: RemovalChoice::RemoveFromLibrary,
                label: REMOVE_REFERENCE_LABEL,
                destructive: false,
            }],
            Ownership::ManagedCopy => vec![
                RemovalOption {
                    choice: RemovalChoice::RemoveFromLibrary,
                    label: REMOVE_ENTRY_LABEL,
                    destructive: false,
                },
                RemovalOption {
                    choice: RemovalChoice::DeleteManagedCopy,
                    label: DELETE_MANAGED_COPY_LABEL,
                    destructive: true,
                },
            ],
        }
    }

    /// Stops one affected output's assignment (the controller reports the new dependency list).
    #[must_use]
    pub fn stop_assignment(&self, output: &str) -> Option<LibraryCommand> {
        self.affected_outputs()
            .contains(&output)
            .then(|| LibraryCommand::StopAssignment {
                output: output.to_owned(),
            })
    }

    /// Opens the replacement chooser for one affected output.
    #[must_use]
    pub fn replace_assignment(&self, output: &str) -> Option<LibraryCommand> {
        self.affected_outputs()
            .contains(&output)
            .then(|| LibraryCommand::ChooseReplacement {
                output: output.to_owned(),
            })
    }

    /// The service's refreshed dependency list (after a stop or replace).
    pub fn dependencies_updated(&mut self, dependencies: Vec<DependencyFact>) {
        self.dependencies = dependencies;
    }

    /// Keeps the content until its references clear. Emits nothing.
    pub fn retain(&mut self) {
        self.stage = RemovalStage::Retained;
    }

    fn ticket(&mut self) -> u64 {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        ticket
    }

    /// Requests a removal choice.
    pub fn request(&mut self, choice: RemovalChoice) -> Result<RemovalStep, RemovalError> {
        if !matches!(self.stage, RemovalStage::Reviewing | RemovalStage::Retained) {
            return Err(RemovalError::WrongState);
        }
        if !self.dependencies.is_empty() {
            return Err(RemovalError::Blocked(self.dependencies.clone()));
        }
        match choice {
            RemovalChoice::RemoveFromLibrary => {
                let ticket = self.ticket();
                self.stage = RemovalStage::Removing { ticket };
                Ok(RemovalStep::Commands(vec![LibraryCommand::RemoveEntry {
                    ticket,
                    pin: self.pin.clone(),
                    delete_managed_copy: false,
                }]))
            }
            RemovalChoice::DeleteManagedCopy => {
                if self.ownership == Ownership::ReferencedOriginal {
                    return Err(RemovalError::NotManaged);
                }
                let ticket = self.ticket();
                self.stage = RemovalStage::AwaitingConfirmation { ticket };
                Ok(RemovalStep::Confirm(DeletePrompt {
                    ticket,
                    message: format!(
                        "Delete the managed copy of {} {}? This permanently removes the app's \
                         copy of these bytes. Files you exported and other versions are kept.",
                        self.pin.id, self.pin.version
                    ),
                }))
            }
        }
    }

    /// Confirms a pending "Delete managed copy". Single use.
    pub fn confirm_delete(&mut self, ticket: u64) -> Result<Vec<LibraryCommand>, RemovalError> {
        if self.stage != (RemovalStage::AwaitingConfirmation { ticket }) {
            return Err(RemovalError::NoPendingConfirmation);
        }
        if !self.dependencies.is_empty() {
            self.stage = RemovalStage::Reviewing;
            return Err(RemovalError::Blocked(self.dependencies.clone()));
        }
        let ticket = self.ticket();
        self.stage = RemovalStage::Removing { ticket };
        Ok(vec![LibraryCommand::RemoveEntry {
            ticket,
            pin: self.pin.clone(),
            delete_managed_copy: true,
        }])
    }

    /// Declines a pending confirmation. Nothing is deleted.
    pub fn decline_delete(&mut self) {
        if matches!(self.stage, RemovalStage::AwaitingConfirmation { .. }) {
            self.stage = RemovalStage::Reviewing;
        }
    }

    /// The library service's receipt. Stale tickets are ignored.
    pub fn removal_finished(&mut self, ticket: u64, receipt: RemovalReceipt) {
        if self.stage != (RemovalStage::Removing { ticket }) {
            return;
        }
        match receipt {
            RemovalReceipt::Removed { managed_copy } => {
                self.stage = RemovalStage::Removed { managed_copy };
            }
            RemovalReceipt::Refused { dependencies } => {
                self.dependencies = dependencies;
                self.stage = RemovalStage::Reviewing;
            }
        }
    }
}
