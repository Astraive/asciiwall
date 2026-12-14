//! Engine host profile (INT-007): what this build really executes, as the package
//! compatibility query consumes it.
//!
//! A feature is advertised only when the engine has a generator behind it: `scene-v1` for the
//! declarative scene graph, plus each reviewed scene extension feature whose node kind the
//! activation boundary maps to a generator. Scene document versions are probed from the shared
//! validator itself, so the profile can never claim a version the parser rejects. Source kinds
//! other than scenes (image, video, clip) and codecs are host decisions, so the caller adds them
//! explicitly when its live path can play them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use ascii_package::{
    Capability, DeviceBudgets, ExtractLimits, FormatSupport, HostProfile,
    SCENE_EXTENSION_DESCRIPTORS, SceneFeedState, SemVer, validate_scene,
};

use crate::params::MAX_GRID_DIMENSION;

/// Feature implied by every scene package: the declarative scene graph.
pub const SCENE_FEATURE: &str = "scene-v1";

/// Reviewed extension node kinds that [`crate::activate_from_scene`] maps to a generator.
///
/// A test compares this list with the package registry's extension descriptors, so a new
/// extension node cannot be advertised before it has an activation path, and an implemented one
/// cannot be forgotten.
pub const ACTIVATABLE_EXTENSION_KINDS: [&str; 2] = ["event-horizon", "event-horizon-v2"];

/// Package format generations the package parser accepts.
pub const SUPPORTED_PACKAGE_FORMATS: [FormatSupport; 1] = [FormatSupport {
    major: 1,
    max_minor: 0,
}];

/// Highest scene minor version probed against the validator.
const MAX_PROBED_SCENE_MINOR: u32 = 32;

/// Engine features this build executes: `scene-v1` plus every activatable extension feature.
#[must_use]
pub fn engine_features() -> BTreeSet<String> {
    let mut features = BTreeSet::from([SCENE_FEATURE.to_owned()]);
    features.extend(
        SCENE_EXTENSION_DESCRIPTORS
            .iter()
            .filter(|descriptor| ACTIVATABLE_EXTENSION_KINDS.contains(&descriptor.kind))
            .filter_map(|descriptor| descriptor.required_feature)
            .map(str::to_owned),
    );
    features
}

/// Scene document versions the shared validator accepts, as `1.0..=1.N`.
///
/// Probed once per process with a minimal `solid` document per minor version, so the profile
/// follows the validator instead of a second hand-maintained list.
#[must_use]
pub fn supported_scene_versions() -> FormatSupport {
    static SUPPORT: OnceLock<FormatSupport> = OnceLock::new();
    *SUPPORT.get_or_init(|| {
        let mut max_minor = 0;
        for minor in 0..=MAX_PROBED_SCENE_MINOR {
            let document = format!(
                r##"{{"scene_version":"1.{minor}","seed":0,"nodes":[{{"id":"probe","kind":"solid","params":{{"color":"#000000ff"}}}}],"edges":[],"output":"probe","controls":[]}}"##
            );
            if validate_scene(document.as_bytes()).is_err() {
                break;
            }
            max_minor = minor;
        }
        FormatSupport {
            major: 1,
            max_minor,
        }
    })
}

/// Host-specific facts layered over the engine's own support.
#[derive(Clone, Debug, Default)]
pub struct HostSupport {
    /// Non-scene source features the host's live path really plays (`image-v1`, ...).
    pub source_features: BTreeSet<String>,
    /// Decoder builds enabled for the live path.
    pub codecs: BTreeSet<ascii_package::CodecKind>,
    /// Built-in font faces a package may select with `font.face`.
    pub builtin_fonts: BTreeSet<String>,
    /// Whether the host renders a package's own font asset.
    pub package_font_supported: bool,
    /// Capability feeds the host can supply; absent entries are unknown, which is not support.
    pub capabilities: BTreeMap<Capability, SceneFeedState>,
    /// Limited hosts may preview a package whose required interaction is absent.
    pub preview_only_on_missing_interaction: bool,
}

/// Builds the compatibility profile for `app_version` and the host's own facts.
#[must_use]
pub fn engine_host_profile(app_version: SemVer, host: HostSupport) -> HostProfile {
    let mut features = engine_features();
    features.extend(host.source_features);
    HostProfile {
        app_version,
        package_formats: SUPPORTED_PACKAGE_FORMATS.to_vec(),
        scene_versions: vec![supported_scene_versions()],
        clip_binary_versions: Vec::new(),
        catalog_schema_version: 1,
        config_version: 1,
        ipc_version: 1,
        features,
        codecs: host.codecs,
        builtin_fonts: host.builtin_fonts,
        package_font_supported: host.package_font_supported,
        budgets: DeviceBudgets {
            max_total_asset_bytes: ExtractLimits::default().total_expanded_bytes,
            max_grid_columns: u64::from(MAX_GRID_DIMENSION),
        },
        capabilities: host.capabilities,
        preview_only_on_missing_interaction: host.preview_only_on_missing_interaction,
    }
}
