//! User-facing error categories (UIX-001).
//!
//! The main interface separates seven failure categories, each with a short, safe explanation
//! and exactly one useful action (`docs/ui/information-architecture.md`, "Error design"). Raw
//! native detail (OS error text, decoder output, stack traces, paths) never reaches
//! [`UserError::message`]: it is sanitized, bounded and kept only for the local diagnostics
//! view behind [`UserError::diagnostic_detail`].

use crate::editor::ApplyFailure;

/// Maximum bytes of native detail retained for the diagnostics view.
pub const MAX_DIAGNOSTIC_DETAIL_BYTES: usize = 512;

/// The seven error categories the main interface distinguishes.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ErrorCategory {
    /// The file is not a supported image, video or package, or it is damaged.
    InvalidMedia,
    /// This host does not provide a capability the content needs.
    UnsupportedCapability,
    /// A referenced file was moved or deleted.
    MissingFile,
    /// The user or the operating system denied a permission.
    PermissionDenied,
    /// The isolated decoder stopped unexpectedly.
    DecoderCrash,
    /// The graphics device or presentation failed.
    GraphicsFailure,
    /// The package collides with an installed package or version.
    PackageConflict,
}

impl ErrorCategory {
    /// Every category, in display order.
    pub const ALL: [Self; 7] = [
        Self::InvalidMedia,
        Self::UnsupportedCapability,
        Self::MissingFile,
        Self::PermissionDenied,
        Self::DecoderCrash,
        Self::GraphicsFailure,
        Self::PackageConflict,
    ];

    /// Short title shown as the error heading.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::InvalidMedia => "Unsupported or damaged file",
            Self::UnsupportedCapability => "Not available on this system",
            Self::MissingFile => "File not found",
            Self::PermissionDenied => "Permission denied",
            Self::DecoderCrash => "Decoder stopped",
            Self::GraphicsFailure => "Graphics problem",
            Self::PackageConflict => "Package already installed",
        }
    }

    /// Safe, short explanation. Never contains native detail.
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::InvalidMedia => {
                "This file is not a supported image, video or package, or it is damaged. Nothing \
                 was changed."
            }
            Self::UnsupportedCapability => {
                "This system does not provide a feature this content needs. The rest of AsciiWall \
                 keeps working and the content can run with its safe fallback."
            }
            Self::MissingFile => {
                "The file was moved, renamed or deleted. The current wallpaper stays on screen."
            }
            Self::PermissionDenied => {
                "Permission was denied. Only the feature that needs it is off; everything else \
                 keeps working."
            }
            Self::DecoderCrash => {
                "The decoder stopped while reading this file. It ran isolated, so the current \
                 wallpaper stays on screen."
            }
            Self::GraphicsFailure => {
                "The graphics device stopped responding. The last working wallpaper or a static \
                 image stays on screen."
            }
            Self::PackageConflict => {
                "A package with the same identity is already installed. Nothing was replaced."
            }
        }
    }

    /// The one useful action offered with this category.
    #[must_use]
    pub const fn action(self) -> RecoveryAction {
        match self {
            Self::InvalidMedia => RecoveryAction::ChooseAnotherFile,
            Self::UnsupportedCapability => RecoveryAction::UseFallback,
            Self::MissingFile => RecoveryAction::LocateFile,
            Self::PermissionDenied => RecoveryAction::ReviewPermissions,
            Self::DecoderCrash => RecoveryAction::RetryDecode,
            Self::GraphicsFailure => RecoveryAction::RefreshRepair,
            Self::PackageConflict => RecoveryAction::CompareInstalled,
        }
    }
}

/// The single action an error offers. Each maps to a local flow; none downloads, asks for an
/// account or requests a global-input permission on its own.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum RecoveryAction {
    /// Open the import picker again.
    ChooseAnotherFile,
    /// Keep the content with its documented safe fallback.
    UseFallback,
    /// Ask the user where the file is now.
    LocateFile,
    /// Open Settings > Permissions (no OS prompt is raised from here).
    ReviewPermissions,
    /// Decode again in a fresh isolated decoder.
    RetryDecode,
    /// Rebuild surfaces and graphics resources (the tray's Refresh/Repair).
    RefreshRepair,
    /// Show the installed and incoming package side by side.
    CompareInstalled,
}

impl RecoveryAction {
    /// Button label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ChooseAnotherFile => "Choose another file",
            Self::UseFallback => "Use safe fallback",
            Self::LocateFile => "Locate file",
            Self::ReviewPermissions => "Review permissions",
            Self::RetryDecode => "Try again",
            Self::RefreshRepair => "Refresh and repair",
            Self::CompareInstalled => "Compare with installed",
        }
    }
}

/// A categorized error ready for the main interface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserError {
    category: ErrorCategory,
    detail: Option<String>,
}

impl UserError {
    /// Categorized error without native detail.
    #[must_use]
    pub const fn new(category: ErrorCategory) -> Self {
        Self {
            category,
            detail: None,
        }
    }

    /// Categorized error that keeps `native` (OS text, decoder output, a backtrace) for the
    /// diagnostics view only. Control characters are replaced, only the first line is kept and
    /// the text is truncated to [`MAX_DIAGNOSTIC_DETAIL_BYTES`] on a character boundary.
    #[must_use]
    pub fn with_native_detail(category: ErrorCategory, native: &str) -> Self {
        let first_line = native.lines().next().unwrap_or_default();
        let mut detail = String::new();
        for character in first_line.chars() {
            let character = if character.is_control() {
                ' '
            } else {
                character
            };
            if detail.len() + character.len_utf8() > MAX_DIAGNOSTIC_DETAIL_BYTES {
                break;
            }
            detail.push(character);
        }
        let detail = detail.trim().to_owned();
        Self {
            category,
            detail: (!detail.is_empty()).then_some(detail),
        }
    }

    /// Categorizes a controller Apply failure. Validation failures are invalid media; a
    /// preparation failure (decode or conversion in the isolated worker) is reported as a
    /// decoder stop; a failed attach or switch is a graphics failure. The controller's text is
    /// kept for diagnostics only.
    #[must_use]
    pub fn from_apply_failure(failure: &ApplyFailure) -> Self {
        let (category, detail) = match failure {
            ApplyFailure::Validation(detail) => (ErrorCategory::InvalidMedia, detail),
            ApplyFailure::Preparation(detail) => (ErrorCategory::DecoderCrash, detail),
            ApplyFailure::Transition(detail) => (ErrorCategory::GraphicsFailure, detail),
        };
        Self::with_native_detail(category, detail)
    }

    #[must_use]
    pub const fn category(&self) -> ErrorCategory {
        self.category
    }

    /// Main-interface text: title and safe explanation. Never includes native detail.
    #[must_use]
    pub fn message(&self) -> String {
        format!("{}. {}", self.category.title(), self.category.explanation())
    }

    /// The single offered action.
    #[must_use]
    pub const fn action(&self) -> RecoveryAction {
        self.category.action()
    }

    /// Sanitized native detail for the local diagnostics view only.
    #[must_use]
    pub fn diagnostic_detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }
}
