//! Bounded, revisioned settings authority for AsciiWall.
//!
//! The crate owns descriptor metadata, layer authority, validation, schema
//! migration, and the only supported persisted writer. Assigned domain modules
//! contribute source-owned descriptors and semantic helpers. Applications
//! should construct their platform-specific `settings.toml` path and prepare
//! resources only from a validated immutable [`SettingsSnapshot`].
#![deny(unsafe_code)]

mod control_model;
mod controller;
mod conversion;
mod display;
mod document;
mod effects;
mod error;
mod export;
mod grid_font;
pub mod interaction;
mod later_controls;
mod migrate;
mod model;
pub mod playback_scene;
mod policy;
mod preset;
mod preset_store;
mod privacy;
mod registry;
mod resolve;
mod standard;
mod startup;
mod startup_settings;
mod storage_library;
mod store;
mod ui;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_acl;

#[cfg(test)]
mod property_tests;

pub use control_model::{
    ControlAvailability, ControlContext, ControlKind, ControlNote, IrrelevantReason, ResetTarget,
    SettingControl, SourceRepresentation, build_control, build_controls, unit_for,
};
pub use controller::{
    ControllerStatus, SettingChange, SettingsController, SettingsSnapshot, read_only_snapshot,
};
pub use conversion::descriptors as conversion_descriptors;
pub use display::{display_descriptors, effective_manual_scale};
pub use document::{
    CURRENT_SCHEMA_VERSION, DocumentError, MAX_CONFIG_BYTES, MAX_NESTING_DEPTH, MAX_SETTING_ENTRIES,
};
pub use effects::{
    descriptors as effects_descriptors, policy_constraints as effects_policy_constraints,
};
pub use error::ConfigError;
pub use export::{
    ExportBindError, ExportJobSnapshot, ExportLimits, RationalTime, export_descriptors,
};
pub use grid_font::{
    FontFaceError, GlyphRepertoireError, GridFontDescriptorError, GridMetrics, GridResolutionError,
    ResolvedGrid, grid_font_descriptors, normalize_custom_glyphs, resolve_grid, validate_font_face,
};
pub use interaction::descriptors as interaction_descriptors;
pub use later_controls::{
    NextEntry, PlanningState, later_control_descriptors, next_playlist_entry, planning_state,
};
pub use model::{
    DescriptorError, InvalidationClass, KeyError, Rgba8, RgbaError, SemanticValidator,
    SettingDescriptor, SettingFallback, SettingKey, SettingPhase, SettingScope, SettingType,
    SettingValue, TypeViolation, ValueError, ValueKind, parse_rgba8,
};
pub use policy::{
    POLICY_DESCRIPTOR_COUNT, PolicyCapabilities,
    policy_constraints as power_visibility_constraints, policy_descriptors,
};
pub use preset::{
    Confirmation, ConfirmationRequired, DraftError, EditCommand, EditorDraft, FlatPreset,
    MAX_EDIT_HISTORY, MAX_INHERITANCE_DEPTH, MAX_PRESET_TEXT_BYTES, MAX_PRESETS, PortableSnapshot,
    Preset, PresetError, PresetLibrary, Provenance, StorageArea, cache_clear_areas, factory_reset,
    reset_assignment, reset_control, reset_section,
};
pub use preset_store::{
    MAX_PRESET_FILE_BYTES, MAX_PRESET_VALUES, PRESET_SCHEMA_VERSION, PRESETS_FILE, PresetFileError,
    PresetStore, decode_presets, encode_presets,
};
pub use privacy::privacy_descriptors;
pub use registry::{Registry, RegistryError};
pub use resolve::{
    ConstraintReason, ConstraintRule, Constraints, EffectiveConstraint, EffectiveSettings,
    MAX_RULE_ID_BYTES, ResolveError, ResolvedValue, SettingLayers, SettingSource, resolve_settings,
};
pub use standard::{StandardRegistryError, standard_registry};
pub use startup::{RestoreFailureState, RestoreGateError, RestorePolicy, RestorePolicyError};
pub use startup_settings::{restore_policy, startup_recovery_diagnostics_descriptors};
pub use storage_library::storage_library_descriptors;
pub use store::{PersistStage, StoreError, StoreOperation};
pub use ui::{
    CloseBehavior, LanguageFallback, LanguageResolution, SystemPreference,
    accessibility_preference_active, close_behavior, multi_output_apply_needs_confirmation,
    resolve_language, ui_descriptors, valid_locale_tag,
};
