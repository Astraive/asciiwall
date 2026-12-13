//! The authoritative settings registry assembled from every source-owned domain.

use crate::{
    DescriptorError, GridFontDescriptorError, Registry, RegistryError, SettingDescriptor,
    conversion_descriptors, display_descriptors, effects_descriptors, export_descriptors,
    grid_font_descriptors, interaction_descriptors, later_control_descriptors, playback_scene,
    policy_descriptors, privacy_descriptors, startup_recovery_diagnostics_descriptors,
    storage_library_descriptors, ui_descriptors,
};

/// A domain descriptor set could not be built or the sets do not compose.
#[derive(Clone, Debug, PartialEq)]
pub enum StandardRegistryError {
    Descriptor(DescriptorError),
    GridFont(GridFontDescriptorError),
    Registry(RegistryError),
}

impl std::fmt::Display for StandardRegistryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "invalid standard settings registry: {self:?}")
    }
}

impl std::error::Error for StandardRegistryError {}

impl From<DescriptorError> for StandardRegistryError {
    fn from(error: DescriptorError) -> Self {
        Self::Descriptor(error)
    }
}

impl From<GridFontDescriptorError> for StandardRegistryError {
    fn from(error: GridFontDescriptorError) -> Self {
        Self::GridFont(error)
    }
}

impl From<RegistryError> for StandardRegistryError {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error)
    }
}

/// Builds the registry containing every source-owned domain descriptor, so a
/// full application `settings.toml` validates in one place.
///
/// Consumers that only need a few keys (for example the headless CLI reading
/// the saved network preference) still validate the whole document against the
/// same authority rather than a private parser.
pub fn standard_registry() -> Result<Registry, StandardRegistryError> {
    let mut descriptors: Vec<SettingDescriptor> = Vec::new();
    descriptors.extend(conversion_descriptors()?);
    descriptors.extend(display_descriptors());
    descriptors.extend(effects_descriptors()?);
    descriptors.extend(export_descriptors());
    descriptors.extend(grid_font_descriptors()?);
    descriptors.extend(interaction_descriptors());
    descriptors.extend(later_control_descriptors());
    descriptors.extend(playback_scene::descriptors());
    descriptors.extend(policy_descriptors()?);
    descriptors.extend(privacy_descriptors());
    descriptors.extend(startup_recovery_diagnostics_descriptors());
    descriptors.extend(storage_library_descriptors());
    descriptors.extend(ui_descriptors());
    Ok(Registry::new(descriptors)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_compose_without_key_collisions() {
        let registry = standard_registry().expect("every domain composes");
        for key in [
            "privacy.network-enabled",
            "conversion.matcher",
            "color.mode",
            "color.foreground",
        ] {
            assert!(registry.get_str(key).is_some(), "{key}");
        }
        assert!(registry.len() > 100);
    }
}
