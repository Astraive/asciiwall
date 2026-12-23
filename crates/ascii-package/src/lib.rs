//! Shared draft v1 package contracts. Structural validation is deliberately
//! separate from archive, graph, compatibility, and capability semantics.
mod archive;
mod authoring_inputs;
mod compatibility;
mod content_role;
mod export;
mod extract;
mod install;
mod manifest;
mod manifest_semantics;
mod migrate;
mod pack;
mod scene_layout;
mod scene_registry;
mod semantic;
mod settings;
mod staging;
mod unique_json;
mod validate_resources;
mod validation;
pub mod worker_process;
pub mod worker_protocol;

pub use archive::{
    ArchiveError, ArchiveErrorCode, ArchivePlan, CompressionMethod, EntryKind, InspectedEntry,
    MANIFEST_PATH, MAX_ARCHIVE_BYTES, MAX_ARCHIVE_ENTRIES, MAX_ASSET_BYTES, MAX_EXPANDED_BYTES,
    MAX_FONT_BYTES, MAX_PATH_CHARS, MAX_PATH_COMPONENTS, MAX_PREVIEW_BYTES, PathError,
    inspect_archive, sniff_forbidden_content, validate_portable_path,
};
pub use authoring_inputs::{SCENE_SOURCE_MAP_FORMAT, authoring_input_reason, is_scene_source_map};
pub use compatibility::{
    Activation, BudgetKind, CodecKind, CompatibilityNote, CompatibilityReport, DeviceBudgets,
    FallbackConsent, FallbackDecision, FallbackLabel, FormatSupport, FormatVersion, HostProfile,
    IncompatibilityReason, PACKAGE_FONT_FACE, PackageFacts, PackagePin, PreReleaseId, SemVer,
    SourceKind, StoredValidity, Trust, VersionError, decide_fallback, evaluate_compatibility,
};
pub use content_role::{
    ActivationReadyManifest, ContentKind, RoleEvidence, sniff_content, verify_content_roles,
};
pub use export::{
    BakedAlternative, BakedKind, BlockCode, EditabilityLoss, ExportBlock, ExportPlan,
    ExportPurpose, MetadataPreview, PackOptions, PackageSource, PlannedFile, Redistribution,
    RepairAction, Review, Role, SourceFile, SourceMode, plan_export,
};
pub use extract::{
    CancelToken, ExtractError, ExtractErrorCode, ExtractLimits, ExtractOptions, SCENE_PATH,
    STREAM_BUFFER_BYTES, StagedFile, StagedPackage, extract_archive,
};
pub use install::{
    CompatibilitySummary, FaultAction, IdentityGuard, ImportDisposition, ImportError,
    ImportErrorCode, ImportHook, ImportOptions, ImportOutcome, ImportPhase, ImportReceipt,
    ImportTrust, LibraryRoot, PackageMetadata, RECEIPT_FILE, ReceiptFile, RecoveryReport,
    display_safe, import_archive, import_archive_detailed, preview_archive, recover_library,
    release_descriptor, verify_installed,
};
pub use manifest::*;
pub use migrate::{
    Assessment, MIGRATION_RECEIPT_VERSION, MigrationError, MigrationErrorCode, MigrationHook,
    MigrationOptions, MigrationPhase, MigrationReceipt, MigrationRegistry, MigrationRequest,
    OverrideSet, SourceVersions, UnsupportedReason, UnsupportedVersion, VersionAxis,
    inspect_versions, migrate_installed,
};
pub use pack::{
    BuiltPackage, DirContents, PACKER_VERSION, PackContents, PackControl, PackError, PackErrorCode,
    PackageDigest, PackedEntry, TOOLCHAIN_PROFILE, build_package, pack, pack_controlled,
    verify_package_archive,
};
pub use scene_layout::{
    LayoutAnchor, LayoutBreakpoint, LayoutMediaQuery, MAX_LAYOUT_BREAKPOINTS, MAX_LAYOUT_OVERRIDES,
    SCENE_LAYOUT_VERSION, SceneLayout, ValidatedSceneDocument,
};
pub use scene_registry::{
    EVENT_HORIZON_FEATURE, EVENT_HORIZON_V2_FEATURE, SCENE_EXTENSION_DESCRIPTORS,
    SCENE_EXTENSION_V2_VERSION, SCENE_EXTENSION_VERSION, SCENE_NODE_DESCRIPTORS,
    SCENE_PROGRAM_DESCRIPTORS, SCENE_PROGRAM_FEATURE, SCENE_PROGRAM_VERSION,
    SCENE_REGISTRY_VERSION, SceneArity, SceneNodeDescriptor, ScenePortType, descriptor_for_node,
    parameter_schema, required_scene_features,
};
pub use semantic::{
    MAX_DECODED_IMAGE_BYTES, MAX_DECODED_IMAGE_PIXELS, MAX_SCENE_EDGES,
    MAX_SCENE_FEED_REASON_CODE_BYTES, MAX_SCENE_NODES, SceneCapabilityPlan, SceneFeedDecision,
    SceneFeedReason, SceneFeedReasonError, SceneFeedState, SceneFeedStatus, SceneFeeds,
    ScenePolicy, SceneResourceEstimate, SceneResourceInputs, SceneResourceLimits,
    SceneSemanticError, SceneValidationPlan, SourceResource, estimate_scene_resources,
    validate_graph, validate_scene_capabilities, validate_scene_features, validate_scene_semantics,
    validate_scene_source_refs,
};
pub use settings::{RegistryComparisonError, RegistryDrift, compare_portable_settings};
pub use staging::{
    Confinement, StagingDir, StagingError, cleanup_abandoned_staging, platform_confinement,
};
pub use validate_resources::{
    ApprovedFiles, ClipReport, FontReport, InProcessDecoder, IsolationState, MediaOrigin,
    RasterReport, Rejection, ResourceError, ResourceErrorCode, ResourceEvidence, ResourceLimits,
    ResourceOptions, ResourceRecord, ResourceRole, ResourceWorker, ValidatedResources, VideoReport,
    WorkerFailure, WorkerReply, WorkerRequest, validate_resources, validate_staged_resources,
};
pub use validation::{
    Error, ErrorKind, MAX_JSON_DEPTH, MAX_MANIFEST_BYTES, MAX_SCENE_BYTES, MAX_SCENE_MINOR_VERSION,
    validate_manifest, validate_scene, validate_scene_document,
};
pub use worker_process::{
    ProcessResourceWorker, ProcessWorkerConfig, RESOURCE_WORKER_EXE, RunError, RunOutput,
    WorkerSandbox, default_resource_worker,
};
