#![deny(unsafe_code)]

mod capability;
mod consent;
mod events;
mod host;
#[cfg(windows)]
mod observer;
mod pointer;
#[cfg(windows)]
mod probe;
mod reaction_scope;
mod static_wallpaper;
mod support_promotion;
#[cfg(windows)]
mod windows_display;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_host;

pub use static_wallpaper::{
    MAX_STATIC_WALLPAPER_UNITS, RestoreOutcome, RestoreSkip, StaticWallpaperConsent,
    StaticWallpaperSelection, plan_restore, restore_static_wallpaper_with,
};
#[cfg(windows)]
pub use static_wallpaper::{capture_static_wallpaper, restore_static_wallpaper};

#[cfg(windows)]
pub use windows_display::{
    MAX_WINDOWS_OUTPUTS, WindowsDisplayError, WindowsOutputBounds, WindowsOutputDescriptor,
    WindowsSurfaceWindow, build_windows_topology, ensure_windows_generation,
    enumerate_active_windows_topology,
};

pub use capability::{
    AdapterVersion, CAPABILITY_CONTRACT_VERSION, CapabilityAvailability, CapabilityChange,
    CapabilityChangeSet, CapabilityError, CapabilityFeature, CapabilityReason, CapabilityRecord,
    CapabilityResolution, CapabilityScope, CapabilitySet, CapabilitySnapshot, Confidence,
    ContractVersion, DowngradeReason, EffectiveCapability, Freshness, FreshnessState, HostHealth,
    HostIdentity, HostRestrictions, MAX_CAPABILITY_RECORDS, PresentationMode, PresentationRequest,
    PresentationResolution, PresentationRoute, resolve_capability, resolve_presentation,
};
pub use consent::{
    Admission, AdmissionSummary, ConsentDisabledReason, ConsentFeature, ConsentGate, ConsentState,
    ConsentStatus, ConsentTransition, FeatureSet, MAX_TRANSIENT_WINDOWS, OsGrant, TransientHistory,
};
pub use events::{
    BatteryUpdate, FeedEvent, HostEvent, HostEventBatch, HostEventQueue, HostStateSnapshot,
    HostStateSnapshotError, MAX_HOST_EVENTS, MAX_RECONCILIATION_FEEDS, MAX_RECONCILIATION_LEASES,
    PointerButtons, PointerButtonsUpdate, PointerPosition, SessionLockState, StaticWallpaperUpdate,
    WindowIdentity, WindowRectangle, WindowState,
};
pub use host::{
    HostAdapter, ReconciliationError, SurfaceLease, SurfaceLeaseError, SurfaceLeaseRegistry,
    SurfaceLeaseRetirementBatch, SurfaceRetirementReason,
};
#[cfg(windows)]
pub use observer::{
    DesktopClickBatch, DesktopClickObservation, DesktopHitClassification, FullscreenCandidate,
    MAX_DESKTOP_CLICK_OBSERVATIONS, MAX_FULLSCREEN_OBSERVATIONS, MAX_WINDOWS_OBSERVED,
    ObservedWindowBounds, WindowBoundsSource, WindowsObserver, WindowsObserverConsent,
    WindowsObserverError, WindowsObserverSnapshot,
};
pub use pointer::{
    HostPointerEvent, HostPointerKind, HostPointerPosition, MAX_POINTER_TRANSITIONS, PointerButton,
    PointerEvent, PointerEventKind, PointerInputSource, PointerInteraction, PointerLocation,
    PointerStep, normalize_pointer,
};
#[cfg(windows)]
pub use probe::{
    Architecture, EnvironmentTuple, GateObservations, GpuBackend, HierarchyObservation,
    HierarchySummary, HostProbeReport, Observation, ObservationReason, ProbeStatus, SessionKind,
    WindowClass, WindowsVersion, probe_host,
};
pub use reaction_scope::{
    HIT_CLASSIFICATION_MAX_AGE_MS, HitObservation, HitTarget, ObserverState,
    ObserverUnavailableReason, ReactionButton, ReactionButtons, ReactionDecision, ReactionEvent,
    ReactionIntent, ReactionScope, ReactionScopePolicy, ScopeControls, SuppressionReason,
};
pub use support_promotion::{
    BenchmarkRef, CapabilityEvidence, CapabilityStatus, DEFAULT_MAX_RECEIPT_AGE_DAYS, EvidenceKind,
    HostFamily, MAX_EVIDENCE_ENTRIES, MatrixEntry, NativeEvidenceSet, OBSERVER_FEATURES, Outcome,
    Priority, PromotionError, Receipt, Regression, Signoff, SupportClaim, SupportTier,
    SupportTuple, evaluate_matrix, promote_support, windows_alpha_verified,
};
#[cfg(windows)]
pub use windows_host::{
    DisplayInfo, DisplaySnapshot, MAX_WINDOWS_HOST_DISPLAYS, SurfacePlacement,
    WallpaperPresentation, WindowsHost, WindowsHostConfig, WindowsHostError,
};
