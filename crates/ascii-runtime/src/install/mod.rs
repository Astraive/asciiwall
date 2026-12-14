//! Per-user installation, removal and portable mode (REL-003, REL-007).
//!
//! - [`registry`]: the injectable per-user registry port, an in-memory implementation and an
//!   [`AutostartStore`](crate::startup::AutostartStore) over it.
//! - [`surfaces`]: the exact registry values of the Apps & Features entry, the consent-gated
//!   `.asciiwall` association and the consent-gated sign-in entry.
//! - [`payload`]: verification of a staged payload (inventory, hashes, PE architecture, optional
//!   detached Ed25519 signature) before anything is copied.
//! - [`engine`]: install/upgrade with rollback and data-safe uninstall of an active or crashed app.
//! - [`portable`]: portable-mode detection with an explicit writable data root and the storage
//!   limit report the app displays.
//!
//! Nothing here needs administrator rights: every registry key is per-user and every file lives in
//! a per-user folder or the portable root.

pub mod engine;
pub mod payload;
pub mod portable;
pub mod registry;
pub mod surfaces;

pub use engine::{
    Consent, InstallError, InstallOptions, InstallRecord, InstallReport, OwnedProcess,
    ProcessError, ProcessPort, StopOutcome, UninstallReport, UninstallRequest, ValueOutcome,
    install, stop_owned_processes, uninstall,
};
pub use payload::{Architecture, PayloadError, PayloadTrust, VerifiedPayload, verify_payload};
pub use portable::{StorageLimits, StorageMode, StorageReport, StorageUsage, measure_usage};
pub use registry::{
    MemoryRegistry, RegistryAutostartStore, RegistryError, RegistryPort, RegistryValue,
};

/// Application identifier used for per-user storage roots.
pub const APP_ID: &str = "AsciiWall";
