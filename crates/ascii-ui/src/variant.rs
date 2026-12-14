//! Local variants, preset sections and portable variant export (UIX-008).
//!
//! A customized wallpaper is saved as a new [`LocalVariant`]: the base package identity
//! (id, exact version, SHA-256 of the package bytes, attribution) plus a physically separate
//! [`OverrideDocument`] holding only portable (`P`) visual values. The base package bytes are only
//! ever read (to compute or verify the hash), never written.
//!
//! [`PresetSections`] shows a preset's portable visual section and its "this computer only"
//! assignment section separately. Saving a preset that would create an inheritance cycle, exceed
//! the depth of four or reference a missing parent returns an actionable [`InheritanceIssue`] and
//! leaves the preset library unchanged.
//!
//! [`export_variant`] produces a [`VariantExport`]: inheritance resolved into concrete values
//! through `ascii_config::PresetLibrary::export_portable`, the variant overrides on top, the base
//! identity and attribution, and only assets that pass review. Local identifiers (variant and
//! preset ids, parent links), assignment values, permissions, logs, machine details, paths and app
//! rules have no field in the export, so they cannot leak into it. Writing the export or the
//! variant to disk is the library owner's job (`ascii-library`); nothing here performs I/O.

use std::collections::BTreeMap;
use std::fmt;

use ascii_config::{
    Constraints, MAX_INHERITANCE_DEPTH, Preset, PresetError, PresetLibrary, Registry, ResolveError,
    SettingKey, SettingLayers, SettingScope, SettingSource, SettingValue, resolve_settings,
};
use sha2::{Digest, Sha256};

/// Maximum bytes of a variant name, id, package id, version or attribution.
pub const MAX_VARIANT_TEXT_BYTES: usize = 128;
/// Maximum assets reviewed for one export.
pub const MAX_EXPORT_ASSETS: usize = 256;
/// Maximum bytes of a package-relative asset path.
pub const MAX_ASSET_PATH_BYTES: usize = 240;

/// Title of the portable section in the preset UI.
pub const PORTABLE_SECTION_TITLE: &str = "Portable visual settings (included when you export)";
/// Title of the local assignment section in the preset UI.
pub const LOCAL_SECTION_TITLE: &str = "This computer only (never exported)";

/// A variant, preset or export request was refused. Nothing was changed.
#[derive(Clone, Debug, PartialEq)]
pub enum VariantError {
    /// Name, id, package id, version or attribution is empty, too long, multi-line or a path.
    InvalidText(&'static str),
    /// The base hash is not 64 lowercase hex digits.
    InvalidHash,
    /// A value is not a portable visual setting.
    NotPortable(SettingKey),
    /// A value failed validation.
    InvalidValue(SettingKey),
    /// The variant's preset chain is broken.
    Inheritance(InheritanceIssue),
    /// The base bytes no longer match the recorded identity.
    BaseChanged,
    /// Too many assets were offered for review.
    TooManyAssets,
}

impl fmt::Display for VariantError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidText(field) => write!(
                formatter,
                "the {field} must be short single-line text that is not a file path"
            ),
            Self::InvalidHash => formatter.write_str("the base package hash is not a SHA-256"),
            Self::NotPortable(key) => write!(
                formatter,
                "`{key}` is a local or application setting and cannot be part of a variant"
            ),
            Self::InvalidValue(key) => write!(formatter, "the value for `{key}` is not valid"),
            Self::Inheritance(issue) => formatter.write_str(&issue.message),
            Self::BaseChanged => formatter.write_str(
                "the installed base package no longer matches the variant's recorded hash",
            ),
            Self::TooManyAssets => write!(
                formatter,
                "an export may review at most {MAX_EXPORT_ASSETS} assets"
            ),
        }
    }
}

impl std::error::Error for VariantError {}

fn portable_text(text: &str, field: &'static str) -> Result<String, VariantError> {
    let bytes = text.as_bytes();
    let drive_path = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if text.trim().is_empty()
        || text.len() > MAX_VARIANT_TEXT_BYTES
        || text.chars().any(char::is_control)
        || text.contains('\\')
        || text.starts_with('/')
        || drive_path
    {
        return Err(VariantError::InvalidText(field));
    }
    Ok(text.to_owned())
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Identity and attribution of the immutable base package a variant derives from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BaseIdentity {
    package_id: String,
    version: String,
    sha256: String,
    attribution: String,
}

impl BaseIdentity {
    /// Identity from a recorded hash (for example the library index's archive hash).
    pub fn new(
        package_id: &str,
        version: &str,
        sha256: &str,
        attribution: &str,
    ) -> Result<Self, VariantError> {
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(VariantError::InvalidHash);
        }
        Ok(Self {
            package_id: portable_text(package_id, "package id")?,
            version: portable_text(version, "package version")?,
            sha256: sha256.to_owned(),
            attribution: portable_text(attribution, "attribution")?,
        })
    }

    /// Identity computed from the package bytes, which are only read.
    pub fn from_package_bytes(
        package_id: &str,
        version: &str,
        attribution: &str,
        bytes: &[u8],
    ) -> Result<Self, VariantError> {
        Self::new(package_id, version, &sha256_hex(bytes), attribution)
    }

    #[must_use]
    pub fn package_id(&self) -> &str {
        &self.package_id
    }

    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    #[must_use]
    pub fn attribution(&self) -> &str {
        &self.attribution
    }

    /// Whether `bytes` are still exactly the recorded base package.
    #[must_use]
    pub fn matches(&self, bytes: &[u8]) -> bool {
        sha256_hex(bytes) == self.sha256
    }
}

/// The user's portable visual overrides, stored apart from the base package.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverrideDocument {
    values: BTreeMap<SettingKey, SettingValue>,
}

impl OverrideDocument {
    /// Validates `values`: every key must be a registered portable (`P`) setting with a valid
    /// value. Local, application and session keys are refused rather than silently stored.
    pub fn new(
        registry: &Registry,
        values: impl IntoIterator<Item = (SettingKey, SettingValue)>,
    ) -> Result<Self, VariantError> {
        let mut layers = SettingLayers::default();
        let mut map = BTreeMap::new();
        for (key, value) in values {
            let descriptor = registry
                .get(&key)
                .ok_or_else(|| VariantError::NotPortable(key.clone()))?;
            if descriptor.scope() != SettingScope::P {
                return Err(VariantError::NotPortable(key));
            }
            layers.set(SettingSource::Preset, key.clone(), value.clone());
            map.insert(key, value);
        }
        if let Err(error) = resolve_settings(registry, &layers, &Constraints::default()) {
            let key = match error {
                ResolveError::UnknownKey(key)
                | ResolveError::InvalidConstraint(key)
                | ResolveError::UnauthorizedSource { key, .. }
                | ResolveError::InvalidValue { key, .. }
                | ResolveError::SemanticViolation { key, .. } => key,
            };
            return Err(VariantError::InvalidValue(key));
        }
        Ok(Self { values: map })
    }

    #[must_use]
    pub fn values(&self) -> &BTreeMap<SettingKey, SettingValue> {
        &self.values
    }
}

/// A user-owned customization of one exact base package.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalVariant {
    local_id: String,
    name: String,
    base: BaseIdentity,
    preset: Option<String>,
    overrides: OverrideDocument,
}

impl LocalVariant {
    /// Saves a customization as a new local variant. `values` are the draft's portable values
    /// (as carried by `UiCommand::SaveVariant`); `preset` is an optional local preset the variant
    /// builds on, whose chain is checked now so a broken chain is reported at save time.
    pub fn save(
        registry: &Registry,
        presets: &PresetLibrary,
        local_id: &str,
        name: &str,
        base: BaseIdentity,
        preset: Option<&str>,
        values: impl IntoIterator<Item = (SettingKey, SettingValue)>,
    ) -> Result<Self, VariantError> {
        let local_id = portable_text(local_id, "variant id")?;
        let name = portable_text(name, "variant name")?;
        if let Some(preset) = preset {
            presets.chain(preset).map_err(|error| {
                VariantError::Inheritance(InheritanceIssue::new(preset, None, &error))
            })?;
        }
        Ok(Self {
            local_id,
            name,
            base,
            preset: preset.map(str::to_owned),
            overrides: OverrideDocument::new(registry, values)?,
        })
    }

    /// Local identifier; never exported.
    #[must_use]
    pub fn local_id(&self) -> &str {
        &self.local_id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub const fn base(&self) -> &BaseIdentity {
        &self.base
    }

    /// Local preset id; never exported (its values are resolved instead).
    #[must_use]
    pub fn preset(&self) -> Option<&str> {
        self.preset.as_deref()
    }

    #[must_use]
    pub const fn overrides(&self) -> &OverrideDocument {
        &self.overrides
    }

    /// Verifies that the installed base package bytes still match the recorded hash.
    pub fn verify_base(&self, bytes: &[u8]) -> Result<(), VariantError> {
        if self.base.matches(bytes) {
            Ok(())
        } else {
            Err(VariantError::BaseChanged)
        }
    }

    /// String overlay for the library's variant record (`ascii_library::Variant::overlay`):
    /// setting key to a canonical value text.
    #[must_use]
    pub fn overlay(&self) -> BTreeMap<String, String> {
        self.overrides
            .values
            .iter()
            .map(|(key, value)| (key.as_str().to_owned(), value_text(value)))
            .collect()
    }
}

fn value_text(value: &SettingValue) -> String {
    match value {
        SettingValue::Boolean(value) => value.to_string(),
        SettingValue::Integer(value) => value.to_string(),
        SettingValue::Number(value) => value.to_string(),
        SettingValue::Text(text) => text.to_string(),
    }
}

/// What is wrong with a preset's inheritance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InheritanceProblem {
    /// The parent chain loops back.
    Cycle,
    /// The chain would be longer than [`MAX_INHERITANCE_DEPTH`] presets.
    TooDeep,
    /// The parent (or the preset itself) is not in the local library.
    MissingParent,
    /// A value is in the wrong section (portable vs this-computer-only) or invalid.
    InvalidSection,
    /// The preset still has children and cannot be removed.
    HasChildren,
    /// The library is full or the text is invalid.
    Other,
}

/// An actionable, non-destructive explanation of a preset inheritance failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InheritanceIssue {
    pub problem: InheritanceProblem,
    /// The preset being saved, removed or exported.
    pub preset: String,
    pub message: String,
}

impl InheritanceIssue {
    fn new(preset: &str, parent: Option<&str>, error: &PresetError) -> Self {
        let nothing = "Nothing was changed.";
        let (problem, message) = match error {
            PresetError::Cycle(_) => (
                InheritanceProblem::Cycle,
                format!(
                    "Preset \"{preset}\" cannot inherit from \"{}\": that chain leads back to \
                     \"{preset}\". Choose a parent that does not inherit from it, or remove the \
                     parent. {nothing}",
                    parent.unwrap_or(preset)
                ),
            ),
            PresetError::TooDeep(_) => (
                InheritanceProblem::TooDeep,
                format!(
                    "Preset \"{preset}\" would make an inheritance chain longer than \
                     {MAX_INHERITANCE_DEPTH} presets. Choose a parent closer to the top of the \
                     chain, or save it without a parent. {nothing}"
                ),
            ),
            PresetError::UnknownPreset(missing) => (
                InheritanceProblem::MissingParent,
                format!(
                    "Preset \"{missing}\" is not on this computer, so \"{preset}\" cannot use it. \
                     Choose another parent or remove the link. {nothing}"
                ),
            ),
            PresetError::WrongSection(key) => (
                InheritanceProblem::InvalidSection,
                format!(
                    "`{key}` is in the wrong section of preset \"{preset}\": visual settings go \
                     in the portable section and display assignment settings in the \
                     this-computer-only section. {nothing}"
                ),
            ),
            PresetError::Invalid(_) => (
                InheritanceProblem::InvalidSection,
                format!("Preset \"{preset}\" contains an invalid value. {nothing}"),
            ),
            PresetError::HasChildren(_) => (
                InheritanceProblem::HasChildren,
                format!(
                    "Preset \"{preset}\" is a parent of other presets. Change or remove those \
                     presets first. {nothing}"
                ),
            ),
            PresetError::InvalidText | PresetError::Duplicate(_) | PresetError::LibraryFull => (
                InheritanceProblem::Other,
                format!("Preset \"{preset}\" could not be saved: {error}. {nothing}"),
            ),
        };
        Self {
            problem,
            preset: preset.to_owned(),
            message,
        }
    }
}

/// Saves (inserts or replaces) a preset. On failure the library is unchanged and the issue says
/// what to do.
pub fn save_preset(
    presets: &mut PresetLibrary,
    registry: &Registry,
    preset: Preset,
) -> Result<(), InheritanceIssue> {
    let id = preset.id().to_owned();
    let parent = preset.parent().map(str::to_owned);
    presets
        .insert(registry, preset)
        .map_err(|error| InheritanceIssue::new(&id, parent.as_deref(), &error))
}

/// The preset editor's two explicit sections.
#[derive(Clone, Debug, PartialEq)]
pub struct PresetSections {
    pub name: String,
    pub portable_title: &'static str,
    /// Inherited and own portable values, resolved.
    pub portable: Vec<(SettingKey, SettingValue)>,
    pub local_title: &'static str,
    /// Inherited and own local assignment values, resolved.
    pub local: Vec<(SettingKey, SettingValue)>,
    /// Ancestor names from the root down to (and including) this preset.
    pub inherits: Vec<String>,
}

/// Builds the two-section view of a preset with inheritance resolved.
pub fn preset_sections(
    presets: &PresetLibrary,
    id: &str,
) -> Result<PresetSections, InheritanceIssue> {
    let issue = |error: PresetError| InheritanceIssue::new(id, None, &error);
    let chain = presets.chain(id).map_err(issue)?;
    let flat = presets.flatten(id).map_err(issue)?;
    let name = presets
        .get(id)
        .map(|preset| preset.name().to_owned())
        .unwrap_or_default();
    Ok(PresetSections {
        name,
        portable_title: PORTABLE_SECTION_TITLE,
        portable: flat.portable.into_iter().collect(),
        local_title: LOCAL_SECTION_TITLE,
        local: flat.local.into_iter().collect(),
        inherits: chain
            .iter()
            .filter_map(|ancestor| presets.get(ancestor).map(|preset| preset.name().to_owned()))
            .collect(),
    })
}

/// Where an asset offered for export came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssetOrigin {
    /// Shipped inside the base package.
    BasePackage,
    /// Added by the user with consent to share.
    UserShared,
    /// A local file the user has not agreed to share.
    LocalOnly,
}

/// An asset the variant references, offered for export review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssetCandidate {
    /// Package-relative path (forward slashes).
    pub path: String,
    pub origin: AssetOrigin,
    /// Whether the asset's license permits redistribution.
    pub redistributable: bool,
}

/// Why an asset was left out of an export.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssetExclusion {
    /// Absolute, drive, UNC, parent-relative or otherwise non-portable path.
    LocalPath,
    /// The license does not permit redistribution.
    NotRedistributable,
    /// A local file the user has not agreed to share.
    NotShared,
}

/// Result of reviewing one asset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssetReview {
    Included(String),
    Excluded {
        /// Path as offered, bounded for display; never written to the export.
        path: String,
        reason: AssetExclusion,
    },
}

fn review_asset(asset: &AssetCandidate) -> AssetReview {
    let path = asset.path.as_str();
    let bytes = path.as_bytes();
    let non_portable = path.is_empty()
        || path.len() > MAX_ASSET_PATH_BYTES
        || path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || (bytes.len() >= 2 && bytes[1] == b':')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    let reason = if non_portable {
        Some(AssetExclusion::LocalPath)
    } else if asset.origin == AssetOrigin::LocalOnly {
        Some(AssetExclusion::NotShared)
    } else if !asset.redistributable {
        Some(AssetExclusion::NotRedistributable)
    } else {
        None
    };
    match reason {
        None => AssetReview::Included(path.to_owned()),
        Some(reason) => AssetReview::Excluded {
            path: path.chars().take(MAX_ASSET_PATH_BYTES).collect(),
            reason,
        },
    }
}

/// A portable variant export. It has no field for local ids, preset ids, parent links, assignment
/// values, permissions, logs, machine details, paths or app rules.
#[derive(Clone, Debug, PartialEq)]
pub struct VariantExport {
    pub name: String,
    pub base_package_id: String,
    pub base_version: String,
    pub base_sha256: String,
    pub attribution: String,
    /// Resolved portable visual values (preset chain, then variant overrides).
    pub values: BTreeMap<SettingKey, SettingValue>,
    /// Package-relative assets that passed review.
    pub assets: Vec<String>,
    /// Assets left out, shown to the user before export; not part of the written export.
    pub excluded: Vec<AssetReview>,
}

impl VariantExport {
    /// Canonical text form of what would be written, for review and tests.
    #[must_use]
    pub fn manifest(&self) -> String {
        let mut text = format!(
            "name = {}\nbase = {}@{}\nbase-sha256 = {}\nattribution = {}\n",
            self.name, self.base_package_id, self.base_version, self.base_sha256, self.attribution
        );
        for (key, value) in &self.values {
            text.push_str(&format!("{key} = {}\n", value_text(value)));
        }
        for asset in &self.assets {
            text.push_str(&format!("asset = {asset}\n"));
        }
        text
    }
}

/// Exports a variant as a resolved portable snapshot. A broken preset chain is an actionable
/// error, never an exported reference to a local preset.
pub fn export_variant(
    registry: &Registry,
    presets: &PresetLibrary,
    variant: &LocalVariant,
    assets: &[AssetCandidate],
) -> Result<VariantExport, VariantError> {
    if assets.len() > MAX_EXPORT_ASSETS {
        return Err(VariantError::TooManyAssets);
    }
    let mut values = BTreeMap::new();
    if let Some(preset) = variant.preset() {
        let snapshot = presets.export_portable(registry, preset).map_err(|error| {
            VariantError::Inheritance(InheritanceIssue::new(preset, None, &error))
        })?;
        values.extend(
            snapshot
                .values()
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
    values.extend(
        variant
            .overrides
            .values
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    // Re-validate the merged set and keep portable keys only (defensive: both inputs are P-only).
    let resolved = OverrideDocument::new(registry, values)?;
    let mut included = Vec::new();
    let mut excluded = Vec::new();
    for asset in assets {
        match review_asset(asset) {
            AssetReview::Included(path) => included.push(path),
            review @ AssetReview::Excluded { .. } => excluded.push(review),
        }
    }
    Ok(VariantExport {
        name: variant.name.clone(),
        base_package_id: variant.base.package_id.clone(),
        base_version: variant.base.version.clone(),
        base_sha256: variant.base.sha256.clone(),
        attribution: variant.base.attribution.clone(),
        values: resolved.values,
        assets: included,
        excluded,
    })
}
