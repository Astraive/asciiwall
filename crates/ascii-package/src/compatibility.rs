//! Pure, explainable compatibility query (PKG-004).
//!
//! Structural validation, archive import, and scene semantics live elsewhere. This
//! module answers one question for the index, UI and Apply: given already-validated
//! package facts and a snapshot of the host, what can be done with the package and
//! why? Stored validity, activation compatibility and trust are returned as distinct
//! states; every refusal carries a typed reason with a stable code. Nothing here
//! requests consent, grants a capability, parses clip bytes or mutates settings.
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::{Capability, Manifest, Scene, SceneFeedState, SceneNode, Source, ValidatedManifest};

const MAX_VERSION_BYTES: usize = 256;

/// Identifier of a pre-release component.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreReleaseId {
    Numeric(u64),
    Alpha(String),
}

/// Why a SemVer or `major.minor` string was rejected. Never echoes input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VersionError {
    Empty,
    TooLong,
    Malformed,
    LeadingZero,
    Overflow,
}

impl fmt::Display for VersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "version is empty",
            Self::TooLong => "version is too long",
            Self::Malformed => "version is malformed",
            Self::LeadingZero => "version has a numeric component with a leading zero",
            Self::Overflow => "version component is too large",
        })
    }
}

impl std::error::Error for VersionError {}

/// Semantic Version 2.0.0 value. `==` compares build metadata too; use
/// [`SemVer::precedence`] for ordering, which ignores it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre_release: Vec<PreReleaseId>,
    pub build: Vec<String>,
}

fn numeric(part: &str) -> Result<u64, VersionError> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(VersionError::Malformed);
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err(VersionError::LeadingZero);
    }
    part.parse().map_err(|_| VersionError::Overflow)
}

fn ident_chars(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl SemVer {
    /// Strict SemVer 2.0.0 parse (no `v` prefix, no whitespace, no partial versions).
    pub fn parse(text: &str) -> Result<Self, VersionError> {
        if text.is_empty() {
            return Err(VersionError::Empty);
        }
        if text.len() > MAX_VERSION_BYTES {
            return Err(VersionError::TooLong);
        }
        let (rest, build) = match text.split_once('+') {
            Some((rest, build)) => (rest, Some(build)),
            None => (text, None),
        };
        let (core, pre) = match rest.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (rest, None),
        };
        let mut nums = core.split('.');
        let (Some(major), Some(minor), Some(patch), None) =
            (nums.next(), nums.next(), nums.next(), nums.next())
        else {
            return Err(VersionError::Malformed);
        };
        let pre_release = match pre {
            None => Vec::new(),
            Some(pre) => pre
                .split('.')
                .map(|id| {
                    if !ident_chars(id) {
                        Err(VersionError::Malformed)
                    } else if id.bytes().all(|b| b.is_ascii_digit()) {
                        numeric(id).map(PreReleaseId::Numeric)
                    } else {
                        Ok(PreReleaseId::Alpha(id.to_owned()))
                    }
                })
                .collect::<Result<_, _>>()?,
        };
        let build = match build {
            None => Vec::new(),
            Some(build) => build
                .split('.')
                .map(|id| {
                    if ident_chars(id) {
                        Ok(id.to_owned())
                    } else {
                        Err(VersionError::Malformed)
                    }
                })
                .collect::<Result<_, _>>()?,
        };
        Ok(Self {
            major: numeric(major)?,
            minor: numeric(minor)?,
            patch: numeric(patch)?,
            pre_release,
            build,
        })
    }

    /// SemVer precedence: numeric core, then a pre-release sorts below its release;
    /// numeric identifiers sort below alphanumeric ones; build metadata is ignored.
    pub fn precedence(&self, other: &Self) -> Ordering {
        let core =
            (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if core != Ordering::Equal {
            return core;
        }
        match (self.pre_release.is_empty(), other.pre_release.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Greater,
            (false, true) => return Ordering::Less,
            (false, false) => {}
        }
        for (a, b) in self.pre_release.iter().zip(&other.pre_release) {
            let ord = match (a, b) {
                (PreReleaseId::Numeric(a), PreReleaseId::Numeric(b)) => a.cmp(b),
                (PreReleaseId::Numeric(_), PreReleaseId::Alpha(_)) => Ordering::Less,
                (PreReleaseId::Alpha(_), PreReleaseId::Numeric(_)) => Ordering::Greater,
                (PreReleaseId::Alpha(a), PreReleaseId::Alpha(b)) => a.cmp(b),
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        self.pre_release.len().cmp(&other.pre_release.len())
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        for (i, id) in self.pre_release.iter().enumerate() {
            f.write_str(if i == 0 { "-" } else { "." })?;
            match id {
                PreReleaseId::Numeric(n) => write!(f, "{n}")?,
                PreReleaseId::Alpha(s) => f.write_str(s)?,
            }
        }
        for (i, id) in self.build.iter().enumerate() {
            f.write_str(if i == 0 { "+" } else { "." })?;
            f.write_str(id)?;
        }
        Ok(())
    }
}

/// `major.minor` version used by the package format, scene and clip binary tracks.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct FormatVersion {
    pub major: u32,
    pub minor: u32,
}

impl FormatVersion {
    pub fn parse(text: &str) -> Result<Self, VersionError> {
        if text.is_empty() {
            return Err(VersionError::Empty);
        }
        if text.len() > MAX_VERSION_BYTES {
            return Err(VersionError::TooLong);
        }
        let Some((major, minor)) = text.split_once('.') else {
            return Err(VersionError::Malformed);
        };
        let narrow = |part: &str| u32::try_from(numeric(part)?).map_err(|_| VersionError::Overflow);
        Ok(Self {
            major: narrow(major)?,
            minor: narrow(minor)?,
        })
    }
}

impl fmt::Display for FormatVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// A parser generation the host really has: one major, up to a highest minor.
/// Anything newer is never handed to this parser.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FormatSupport {
    pub major: u32,
    pub max_minor: u32,
}

fn supported(list: &[FormatSupport], version: FormatVersion) -> bool {
    list.iter()
        .any(|s| s.major == version.major && version.minor <= s.max_minor)
}

/// Decoder builds a package may need. A build that is merely compiled but disabled
/// is not listed in [`HostProfile::codecs`].
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum CodecKind {
    ImageDecode,
    VideoDecode,
}

/// Device resource ceilings. Exceeding the asset ceiling blocks activation; the
/// grid ceiling only makes the requested setting ineffective.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceBudgets {
    pub max_total_asset_bytes: u64,
    pub max_grid_columns: u64,
}

/// Value of the `font.face` setting that selects the package's own font asset.
pub const PACKAGE_FONT_FACE: &str = "package-font";

/// Snapshot of what this build on this machine can really do. Compile success
/// is not support: callers list only features, codecs and fonts that are enabled.
#[derive(Clone, Debug)]
pub struct HostProfile {
    pub app_version: SemVer,
    pub package_formats: Vec<FormatSupport>,
    pub scene_versions: Vec<FormatSupport>,
    pub clip_binary_versions: Vec<FormatSupport>,
    /// Catalog schema, settings/config and IPC versions are separate tracks. They
    /// are recorded for diagnostics and never compared with package versions.
    pub catalog_schema_version: u32,
    pub config_version: u32,
    pub ipc_version: u32,
    pub features: BTreeSet<String>,
    pub codecs: BTreeSet<CodecKind>,
    pub builtin_fonts: BTreeSet<String>,
    pub package_font_supported: bool,
    pub budgets: DeviceBudgets,
    /// Missing entries are [`SceneFeedState::Unknown`], which is not support.
    pub capabilities: BTreeMap<Capability, SceneFeedState>,
    /// Limited hosts may preview a package whose required interaction is absent.
    pub preview_only_on_missing_interaction: bool,
}

impl HostProfile {
    fn capability(&self, capability: Capability) -> SceneFeedState {
        self.capabilities
            .get(&capability)
            .copied()
            .unwrap_or(SceneFeedState::Unknown)
    }
}

/// Exact installed identity retained by assignments; reports echo it unchanged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackagePin {
    pub id: String,
    pub version: String,
    pub sha256: String,
}

/// Source discriminator without payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceKind {
    Scene,
    Image,
    Video,
    AsciiClip,
    RenderedVideo,
}

impl SourceKind {
    fn implied_feature(self) -> &'static str {
        match self {
            Self::Scene => "scene-v1",
            Self::Image => "image-v1",
            Self::Video => "video-v1",
            Self::AsciiClip => "ascii-clip-v1",
            Self::RenderedVideo => "rendered-video-v1",
        }
    }
}

/// Package facts consumed by the query. Versions stay as text so a package from a
/// newer format can still be described, without any attempt to parse its body.
#[derive(Clone, Debug)]
pub struct PackageFacts {
    pub pin: PackagePin,
    pub format_version: String,
    pub min_engine_version: String,
    pub declared_features: Vec<String>,
    pub source: SourceKind,
    pub scene_version: Option<String>,
    /// Binary version read from the clip header by the caller; this module never
    /// opens clip bytes.
    pub clip_binary_version: Option<String>,
    /// Features implied by the source and scene nodes, in addition to those declared.
    pub implied_features: BTreeSet<String>,
    pub codecs: BTreeSet<CodecKind>,
    pub required_capabilities: Vec<Capability>,
    pub optional_capabilities: Vec<Capability>,
    pub font_face: Option<String>,
    pub total_asset_bytes: u64,
    pub requested_grid_columns: Option<u64>,
    /// Declared static image fallback path, if any.
    pub fallback_path: Option<String>,
    /// Caller confirmed the fallback exists in the inventory and decoded as an image.
    pub fallback_validated: bool,
}

impl PackageFacts {
    /// Derive facts from a structurally validated manifest (and its scene, when the
    /// source is a scene). Clip version and fallback validation are caller evidence
    /// and are set on the returned value.
    pub fn from_validated(
        validated: &ValidatedManifest,
        scene: Option<&Scene>,
        package_sha256: &str,
    ) -> Self {
        Self::from_manifest(&validated.manifest, scene, package_sha256)
    }

    pub fn from_manifest(manifest: &Manifest, scene: Option<&Scene>, package_sha256: &str) -> Self {
        let source = match manifest.source {
            Source::Scene { .. } => SourceKind::Scene,
            Source::Image { .. } => SourceKind::Image,
            Source::Video { .. } => SourceKind::Video,
            Source::AsciiClip { .. } => SourceKind::AsciiClip,
            Source::RenderedVideo { .. } => SourceKind::RenderedVideo,
        };
        let mut implied = BTreeSet::from([source.implied_feature().to_owned()]);
        let mut codecs = BTreeSet::new();
        match source {
            SourceKind::Image => {
                codecs.insert(CodecKind::ImageDecode);
            }
            SourceKind::Video | SourceKind::RenderedVideo => {
                codecs.insert(CodecKind::VideoDecode);
            }
            SourceKind::Scene | SourceKind::AsciiClip => {}
        }
        if let Some(scene) = scene.filter(|_| source == SourceKind::Scene) {
            for node in &scene.nodes {
                match node {
                    SceneNode::ImageSource { .. } => {
                        implied.insert(SourceKind::Image.implied_feature().to_owned());
                        codecs.insert(CodecKind::ImageDecode);
                    }
                    SceneNode::VideoSource { .. } => {
                        implied.insert(SourceKind::Video.implied_feature().to_owned());
                        codecs.insert(CodecKind::VideoDecode);
                    }
                    _ => {}
                }
            }
            // Extension nodes imply their engine feature even when the manifest omits it.
            implied.extend(
                crate::required_scene_features(scene)
                    .into_iter()
                    .map(str::to_owned),
            );
        }
        Self {
            pin: PackagePin {
                id: manifest.id.clone(),
                version: manifest.version.clone(),
                sha256: package_sha256.to_owned(),
            },
            format_version: manifest.format_version.clone(),
            min_engine_version: manifest.engine.min_version.clone(),
            declared_features: manifest.engine.features_required.clone(),
            source,
            scene_version: scene
                .filter(|_| source == SourceKind::Scene)
                .map(|s| s.scene_version.clone()),
            clip_binary_version: None,
            implied_features: implied,
            codecs,
            required_capabilities: manifest.capabilities.required.clone(),
            optional_capabilities: manifest.capabilities.optional.clone(),
            font_face: manifest
                .settings
                .get("font.face")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            total_asset_bytes: manifest
                .assets
                .iter()
                .fold(0u64, |sum, a| sum.saturating_add(a.size)),
            requested_grid_columns: manifest
                .settings
                .get("grid.columns")
                .and_then(serde_json::Value::as_u64),
            fallback_path: manifest.fallback.as_ref().map(|f| f.path.clone()),
            fallback_validated: false,
        }
    }
}

/// Trust is supplied by the caller's verification layer. A package can never
/// declare or raise its own trust.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Trust {
    Unverified,
    Verified,
}

/// Whether the package can be kept in the library.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoredValidity {
    /// Understood by this engine's package-format parser.
    Valid,
    /// Newer package format: only declared metadata may be shown, read-only.
    MetadataOnly,
}

/// Whether live activation (Apply) is possible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Activation {
    Live,
    /// Required interaction is missing on a limited host; preview only, no Apply.
    PreviewOnly,
    Blocked,
}

/// A typed incompatibility, each with a stable machine code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IncompatibilityReason {
    InvalidEngineVersion,
    EngineTooOld {
        required: SemVer,
        installed: SemVer,
    },
    UnknownRequiredFeature {
        feature: String,
    },
    UnsupportedPackageFormat {
        found: String,
    },
    UnsupportedSceneVersion {
        found: Option<String>,
    },
    UnsupportedClipVersion {
        found: Option<String>,
    },
    CodecDisabled {
        codec: CodecKind,
    },
    FontUnavailable {
        face: String,
    },
    BudgetExceeded {
        budget: BudgetKind,
        requested: u64,
        limit: u64,
    },
    RequiredCapabilityUnavailable {
        capability: Capability,
        state: SceneFeedState,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetKind {
    TotalAssetBytes,
}

impl IncompatibilityReason {
    /// Stable, bounded identifier suitable for logs, tests and UI lookup.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidEngineVersion => "engine-version-invalid",
            Self::EngineTooOld { .. } => "engine-too-old",
            Self::UnknownRequiredFeature { .. } => "feature-unknown",
            Self::UnsupportedPackageFormat { .. } => "package-format-unsupported",
            Self::UnsupportedSceneVersion { .. } => "scene-version-unsupported",
            Self::UnsupportedClipVersion { .. } => "clip-version-unsupported",
            Self::CodecDisabled { .. } => "codec-disabled",
            Self::FontUnavailable { .. } => "font-unavailable",
            Self::BudgetExceeded { .. } => "budget-exceeded",
            Self::RequiredCapabilityUnavailable { .. } => "capability-required-unavailable",
        }
    }
}

/// Non-blocking facts the UI must disclose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompatibilityNote {
    /// The optional observer is not available; its effect passes through and no
    /// observation support is claimed.
    OptionalEffectPassThrough { capability: Capability },
    /// A resource cap makes the request ineffective; the stored request is unchanged.
    SettingCapped {
        key: &'static str,
        requested: u64,
        effective: u64,
    },
}

impl CompatibilityNote {
    pub fn code(&self) -> &'static str {
        match self {
            Self::OptionalEffectPassThrough { .. } => "optional-effect-pass-through",
            Self::SettingCapped { .. } => "setting-capped",
        }
    }
}

/// Distinct states plus the explanations behind them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompatibilityReport {
    pub pin: PackagePin,
    pub stored: StoredValidity,
    pub activation: Activation,
    pub trust: Trust,
    /// Ordered by the compatibility algorithm; empty exactly when activation is Live.
    pub reasons: Vec<IncompatibilityReason>,
    pub notes: Vec<CompatibilityNote>,
    /// Clip bytes may be given to this engine's clip parser. False for any clip
    /// binary version newer than (or unknown to) the installed parser.
    pub clip_parser_invocable: bool,
    /// Read-only static export is safe (package format understood, no unreadable clip).
    pub static_export_safe: bool,
}

impl CompatibilityReport {
    /// Apply means live activation; fallback and preview are never Apply.
    pub fn can_apply(&self) -> bool {
        self.activation == Activation::Live
    }

    pub fn reason_codes(&self) -> Vec<&'static str> {
        self.reasons
            .iter()
            .map(IncompatibilityReason::code)
            .collect()
    }
}

fn is_interaction(capability: Capability) -> bool {
    matches!(
        capability,
        Capability::PointerPosition | Capability::PointerButtons
    )
}

/// Evaluate compatibility in the documented order: engine minimum, union of declared
/// and implied features, package/scene/clip versions, codec and font builds, budgets,
/// then required/optional host capabilities. Pure and deterministic.
pub fn evaluate_compatibility(
    facts: &PackageFacts,
    host: &HostProfile,
    trust: Trust,
) -> CompatibilityReport {
    let mut reasons = Vec::new();
    let mut notes = Vec::new();

    match SemVer::parse(&facts.min_engine_version) {
        Err(_) => reasons.push(IncompatibilityReason::InvalidEngineVersion),
        Ok(required) if required.precedence(&host.app_version) == Ordering::Greater => {
            reasons.push(IncompatibilityReason::EngineTooOld {
                required,
                installed: host.app_version.clone(),
            });
        }
        Ok(_) => {}
    }

    let features: BTreeSet<&String> = facts
        .declared_features
        .iter()
        .chain(&facts.implied_features)
        .collect();
    for feature in features {
        if !host.features.contains(feature) {
            reasons.push(IncompatibilityReason::UnknownRequiredFeature {
                feature: feature.clone(),
            });
        }
    }

    let format_ok = FormatVersion::parse(&facts.format_version)
        .is_ok_and(|v| supported(&host.package_formats, v));
    if !format_ok {
        reasons.push(IncompatibilityReason::UnsupportedPackageFormat {
            found: bounded(&facts.format_version),
        });
    }
    if facts.source == SourceKind::Scene {
        let ok = facts
            .scene_version
            .as_deref()
            .and_then(|v| FormatVersion::parse(v).ok())
            .is_some_and(|v| supported(&host.scene_versions, v));
        if !ok {
            reasons.push(IncompatibilityReason::UnsupportedSceneVersion {
                found: facts.scene_version.as_deref().map(bounded),
            });
        }
    }
    let mut clip_parser_invocable = true;
    if facts.source == SourceKind::AsciiClip {
        let ok = facts
            .clip_binary_version
            .as_deref()
            .and_then(|v| FormatVersion::parse(v).ok())
            .is_some_and(|v| supported(&host.clip_binary_versions, v));
        if !ok {
            clip_parser_invocable = false;
            reasons.push(IncompatibilityReason::UnsupportedClipVersion {
                found: facts.clip_binary_version.as_deref().map(bounded),
            });
        }
    }

    for codec in &facts.codecs {
        if !host.codecs.contains(codec) {
            reasons.push(IncompatibilityReason::CodecDisabled { codec: *codec });
        }
    }
    if let Some(face) = &facts.font_face {
        let available = if face == PACKAGE_FONT_FACE {
            host.package_font_supported
        } else {
            host.builtin_fonts.contains(face)
        };
        if !available {
            reasons.push(IncompatibilityReason::FontUnavailable {
                face: bounded(face),
            });
        }
    }

    if facts.total_asset_bytes > host.budgets.max_total_asset_bytes {
        reasons.push(IncompatibilityReason::BudgetExceeded {
            budget: BudgetKind::TotalAssetBytes,
            requested: facts.total_asset_bytes,
            limit: host.budgets.max_total_asset_bytes,
        });
    }
    if let Some(requested) = facts.requested_grid_columns
        && requested > host.budgets.max_grid_columns
    {
        notes.push(CompatibilityNote::SettingCapped {
            key: "grid.columns",
            requested,
            effective: host.budgets.max_grid_columns,
        });
    }

    for &capability in &facts.required_capabilities {
        let state = host.capability(capability);
        if state != SceneFeedState::Supported {
            reasons
                .push(IncompatibilityReason::RequiredCapabilityUnavailable { capability, state });
        }
    }
    for &capability in &facts.optional_capabilities {
        if host.capability(capability) != SceneFeedState::Supported {
            notes.push(CompatibilityNote::OptionalEffectPassThrough { capability });
        }
    }

    let activation = if reasons.is_empty() {
        Activation::Live
    } else if host.preview_only_on_missing_interaction
        && reasons.iter().all(|r| {
            matches!(r, IncompatibilityReason::RequiredCapabilityUnavailable { capability, .. }
                if is_interaction(*capability))
        })
    {
        Activation::PreviewOnly
    } else {
        Activation::Blocked
    };

    let stored = if format_ok {
        StoredValidity::Valid
    } else {
        StoredValidity::MetadataOnly
    };
    CompatibilityReport {
        pin: facts.pin.clone(),
        stored,
        activation,
        trust,
        reasons,
        notes,
        clip_parser_invocable,
        static_export_safe: format_ok && clip_parser_invocable,
    }
}

fn bounded(text: &str) -> String {
    text.chars().take(32).collect()
}

/// Explicit user action regarding the static fallback; never inferred.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FallbackConsent {
    NotGiven,
    Given,
}

/// Fallback activation is a different outcome from live success.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FallbackDecision {
    /// Live activation works, or no validated static fallback exists.
    NotOffered,
    /// A fallback exists; nothing may be shown until the user consents.
    ConsentRequired { path: String },
    /// Show the static image, labelled as a fallback and not as live success.
    ShowStatic { path: String, label: FallbackLabel },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FallbackLabel {
    StaticFallbackNotLive,
}

/// Decide whether the declared static fallback may be displayed.
pub fn decide_fallback(
    facts: &PackageFacts,
    report: &CompatibilityReport,
    consent: FallbackConsent,
) -> FallbackDecision {
    let Some(path) = facts.fallback_path.as_ref() else {
        return FallbackDecision::NotOffered;
    };
    if report.activation == Activation::Live
        || !facts.fallback_validated
        || report.stored != StoredValidity::Valid
    {
        return FallbackDecision::NotOffered;
    }
    match consent {
        FallbackConsent::NotGiven => FallbackDecision::ConsentRequired { path: path.clone() },
        FallbackConsent::Given => FallbackDecision::ShowStatic {
            path: path.clone(),
            label: FallbackLabel::StaticFallbackNotLive,
        },
    }
}
