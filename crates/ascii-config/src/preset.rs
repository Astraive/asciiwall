//! Versioned presets, bounded inheritance, exact reset semantics and bounded
//! editor drafts (CFG-003).
//!
//! A [`Preset`] keeps portable (scope `P`) values and local-assignment
//! (scope `O`) values in physically separate maps and inherits from at most
//! one local parent. [`PresetLibrary`] enforces the depth bound and rejects
//! cycles transactionally. [`PresetLibrary::export_portable`] resolves
//! inheritance into a self-contained [`PortableSnapshot`] that carries no
//! local identifiers. Reset helpers only remove override entries, so the next
//! lower layer is revealed by the shared resolver and no default is written.
//! [`EditorDraft`] holds bounded undo/redo history for value edits only.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    model::{SettingKey, SettingScope, SettingValue},
    registry::Registry,
    resolve::{
        Constraints, ResolveError, SettingLayers, SettingSource, resolve_settings, validate_value,
    },
};

/// Maximum number of presets in one inheritance chain, including the preset
/// itself. A chain of four resolves; a fifth level is refused.
pub const MAX_INHERITANCE_DEPTH: usize = 4;
/// Maximum number of presets one library holds.
pub const MAX_PRESETS: usize = 256;
/// Maximum byte length of a preset id, name or provenance field.
pub const MAX_PRESET_TEXT_BYTES: usize = 128;
/// Maximum number of undoable commands retained by an [`EditorDraft`].
pub const MAX_EDIT_HISTORY: usize = 64;

/// Base identity and attribution preserved by local variants and exports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Provenance {
    base_id: String,
    attribution: String,
}

impl Provenance {
    /// Creates provenance. Both fields must be non-empty, bounded, single-line
    /// text that is not a local path.
    pub fn new(base_id: &str, attribution: &str) -> Result<Self, PresetError> {
        for text in [base_id, attribution] {
            if !portable_text(text) {
                return Err(PresetError::InvalidText);
            }
        }
        Ok(Self {
            base_id: base_id.to_owned(),
            attribution: attribution.to_owned(),
        })
    }

    /// Identity of the base package or preset the variant derives from.
    #[must_use]
    pub fn base_id(&self) -> &str {
        &self.base_id
    }

    /// Attribution text of the base work.
    #[must_use]
    pub fn attribution(&self) -> &str {
        &self.attribution
    }
}

fn portable_text(text: &str) -> bool {
    let bytes = text.as_bytes();
    let drive_path = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    !text.trim().is_empty()
        && text.len() <= MAX_PRESET_TEXT_BYTES
        && !text.chars().any(char::is_control)
        && !text.contains('\\')
        && !text.starts_with('/')
        && !drive_path
}

/// A named, versioned, partial setting set.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    id: String,
    name: String,
    version: u32,
    parent: Option<String>,
    provenance: Option<Provenance>,
    portable: BTreeMap<SettingKey, SettingValue>,
    local: BTreeMap<SettingKey, SettingValue>,
}

impl Preset {
    /// Creates an empty preset. `id` is a local identifier and is never
    /// exported.
    pub fn new(id: &str, name: &str, version: u32) -> Result<Self, PresetError> {
        if !portable_text(id) || !portable_text(name) {
            return Err(PresetError::InvalidText);
        }
        Ok(Self {
            id: id.to_owned(),
            name: name.to_owned(),
            version,
            parent: None,
            provenance: None,
            portable: BTreeMap::new(),
            local: BTreeMap::new(),
        })
    }

    /// Base identity and attribution, if recorded.
    #[must_use]
    pub fn provenance(&self) -> Option<&Provenance> {
        self.provenance.as_ref()
    }

    /// Sets the single local parent.
    #[must_use]
    pub fn with_parent(mut self, parent: &str) -> Self {
        self.parent = Some(parent.to_owned());
        self
    }

    /// Records base identity and attribution.
    #[must_use]
    pub fn with_provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = Some(provenance);
        self
    }

    /// Sets a portable (scope `P`) value.
    pub fn set_portable(&mut self, key: SettingKey, value: SettingValue) {
        self.portable.insert(key, value);
    }

    /// Sets a local-assignment (scope `O`) value.
    pub fn set_local(&mut self, key: SettingKey, value: SettingValue) {
        self.local.insert(key, value);
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    #[must_use]
    pub fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }

    #[must_use]
    pub fn portable(&self) -> &BTreeMap<SettingKey, SettingValue> {
        &self.portable
    }

    #[must_use]
    pub fn local(&self) -> &BTreeMap<SettingKey, SettingValue> {
        &self.local
    }
}

/// Typed preset diagnostics.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PresetError {
    /// Id, name or provenance text is empty, too long, multi-line or a path.
    InvalidText,
    /// A preset with this id already exists.
    Duplicate(String),
    /// The library is full.
    LibraryFull,
    /// The named preset or parent does not exist.
    UnknownPreset(String),
    /// Inheritance contains a cycle through this preset.
    Cycle(String),
    /// The chain would exceed [`MAX_INHERITANCE_DEPTH`] presets.
    TooDeep(String),
    /// A key is in the wrong section for its descriptor scope.
    WrongSection(SettingKey),
    /// The shared resolver rejected a value.
    Invalid(ResolveError),
    /// Removing the preset would orphan children.
    HasChildren(String),
}

impl std::fmt::Display for PresetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for PresetError {}

/// Local preset store. Every mutation is validated first, so a rejected
/// change leaves existing presets untouched.
#[derive(Clone, Debug, Default)]
pub struct PresetLibrary {
    presets: BTreeMap<String, Preset>,
}

impl PresetLibrary {
    /// Inserts or replaces a preset after validating sections, values,
    /// parent existence, cycles and depth against the registry.
    pub fn insert(&mut self, registry: &Registry, preset: Preset) -> Result<(), PresetError> {
        if !self.presets.contains_key(&preset.id) && self.presets.len() >= MAX_PRESETS {
            return Err(PresetError::LibraryFull);
        }
        validate_sections(registry, &preset)?;
        if let Some(parent) = &preset.parent
            && !self.presets.contains_key(parent)
            && parent != &preset.id
        {
            return Err(PresetError::UnknownPreset(parent.clone()));
        }
        let mut candidate = self.presets.clone();
        candidate.insert(preset.id.clone(), preset.clone());
        // Existing descendants of a replaced preset must stay within bounds.
        for id in candidate.keys() {
            chain_ids(&candidate, id)?;
        }
        self.presets = candidate;
        Ok(())
    }

    /// Builds a library from a whole set of presets at once (for example a persisted
    /// preset file), validating the inheritance graph before anything else: the set size,
    /// duplicate ids, unknown parents, cycles and the depth bound are all checked before
    /// any value is validated or any setting is resolved. Only then are sections and
    /// values validated against the registry. All-or-nothing: on error no library exists.
    ///
    /// # Errors
    ///
    /// [`PresetError::LibraryFull`], [`PresetError::Duplicate`],
    /// [`PresetError::UnknownPreset`], [`PresetError::Cycle`], [`PresetError::TooDeep`],
    /// then [`PresetError::WrongSection`] / [`PresetError::Invalid`].
    pub fn from_presets(registry: &Registry, presets: Vec<Preset>) -> Result<Self, PresetError> {
        let presets = Self::graph_checked(presets)?;
        for preset in presets.values() {
            validate_sections(registry, preset)?;
        }
        Ok(Self { presets })
    }

    /// The structural half of [`Self::from_presets`]: inheritance graph only, no registry.
    ///
    /// # Errors
    ///
    /// As [`Self::from_presets`] without the value errors.
    pub fn check_graph(presets: &[Preset]) -> Result<(), PresetError> {
        Self::graph_checked(presets.to_vec()).map(drop)
    }

    fn graph_checked(presets: Vec<Preset>) -> Result<BTreeMap<String, Preset>, PresetError> {
        if presets.len() > MAX_PRESETS {
            return Err(PresetError::LibraryFull);
        }
        let mut map = BTreeMap::new();
        for preset in presets {
            if map.contains_key(&preset.id) {
                return Err(PresetError::Duplicate(preset.id));
            }
            map.insert(preset.id.clone(), preset);
        }
        for preset in map.values() {
            if let Some(parent) = &preset.parent
                && !map.contains_key(parent)
            {
                return Err(PresetError::UnknownPreset(parent.clone()));
            }
        }
        for id in map.keys() {
            chain_ids(&map, id)?;
        }
        Ok(map)
    }

    /// All presets, ordered by id.
    pub fn iter(&self) -> impl Iterator<Item = &Preset> {
        self.presets.values()
    }

    /// Removes a leaf preset.
    pub fn remove(&mut self, id: &str) -> Result<Preset, PresetError> {
        if self
            .presets
            .values()
            .any(|p| p.parent.as_deref() == Some(id))
        {
            return Err(PresetError::HasChildren(id.to_owned()));
        }
        self.presets
            .remove(id)
            .ok_or_else(|| PresetError::UnknownPreset(id.to_owned()))
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Preset> {
        self.presets.get(id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.presets.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.presets.is_empty()
    }

    /// Ids from the root ancestor down to `id`.
    pub fn chain(&self, id: &str) -> Result<Vec<String>, PresetError> {
        chain_ids(&self.presets, id)
    }

    /// Resolves inheritance: child values override ancestors per key. Returns
    /// the portable and local maps separately.
    pub fn flatten(&self, id: &str) -> Result<FlatPreset, PresetError> {
        let mut flat = FlatPreset::default();
        for ancestor in self.chain(id)? {
            let preset = &self.presets[&ancestor];
            flat.portable
                .extend(preset.portable.iter().map(|(k, v)| (k.clone(), v.clone())));
            flat.local
                .extend(preset.local.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        Ok(flat)
    }

    /// Loads a preset's inherited values into the `Preset` layer of `layers`,
    /// replacing any previous preset layer content.
    pub fn apply_to_layers(&self, id: &str, layers: &mut SettingLayers) -> Result<(), PresetError> {
        let flat = self.flatten(id)?;
        let existing: Vec<SettingKey> = layers
            .values(SettingSource::Preset)
            .keys()
            .cloned()
            .collect();
        for key in existing {
            layers.remove(SettingSource::Preset, &key);
        }
        for (key, value) in flat.portable.into_iter().chain(flat.local) {
            layers.set(SettingSource::Preset, key, value);
        }
        Ok(())
    }

    /// Exports a self-contained portable snapshot: inheritance resolved, only
    /// scope `P` values, no ids, parent link, local section or app state.
    pub fn export_portable(
        &self,
        registry: &Registry,
        id: &str,
    ) -> Result<PortableSnapshot, PresetError> {
        let flat = self.flatten(id)?;
        let mut layers = SettingLayers::default();
        for (key, value) in &flat.portable {
            layers.set(SettingSource::Preset, key.clone(), value.clone());
        }
        resolve_settings(registry, &layers, &Constraints::default())
            .map_err(PresetError::Invalid)?;
        let own = &self.presets[id];
        // Provenance comes from the nearest ancestor that records it.
        let provenance = self
            .chain(id)?
            .iter()
            .rev()
            .find_map(|ancestor| self.presets[ancestor].provenance.clone());
        Ok(PortableSnapshot {
            name: own.name.clone(),
            version: own.version,
            provenance,
            values: flat.portable,
        })
    }
}

fn chain_ids(presets: &BTreeMap<String, Preset>, id: &str) -> Result<Vec<String>, PresetError> {
    let mut seen = BTreeSet::new();
    let mut chain = Vec::new();
    let mut current = Some(id.to_owned());
    while let Some(next) = current {
        let preset = presets
            .get(&next)
            .ok_or_else(|| PresetError::UnknownPreset(next.clone()))?;
        if !seen.insert(next.clone()) {
            return Err(PresetError::Cycle(next));
        }
        chain.push(next);
        if chain.len() > MAX_INHERITANCE_DEPTH {
            return Err(PresetError::TooDeep(id.to_owned()));
        }
        current = preset.parent.clone();
    }
    chain.reverse();
    Ok(chain)
}

fn validate_sections(registry: &Registry, preset: &Preset) -> Result<(), PresetError> {
    for (section, expected) in [
        (&preset.portable, SettingScope::P),
        (&preset.local, SettingScope::O),
    ] {
        for (key, value) in section {
            let descriptor = registry
                .get(key)
                .ok_or_else(|| PresetError::Invalid(ResolveError::UnknownKey(key.clone())))?;
            if descriptor.scope != expected {
                return Err(PresetError::WrongSection(key.clone()));
            }
            validate_value(descriptor, value).map_err(PresetError::Invalid)?;
        }
    }
    Ok(())
}

/// Inheritance-resolved values, still in separate sections.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlatPreset {
    pub portable: BTreeMap<SettingKey, SettingValue>,
    pub local: BTreeMap<SettingKey, SettingValue>,
}

/// Shareable export of a preset.
#[derive(Clone, Debug, PartialEq)]
pub struct PortableSnapshot {
    name: String,
    version: u32,
    provenance: Option<Provenance>,
    values: BTreeMap<SettingKey, SettingValue>,
}

impl PortableSnapshot {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    #[must_use]
    pub fn provenance(&self) -> Option<&Provenance> {
        self.provenance.as_ref()
    }

    #[must_use]
    pub fn values(&self) -> &BTreeMap<SettingKey, SettingValue> {
        &self.values
    }
}

/// Removes one control's override from `source`, revealing the next lower
/// layer on the next resolve. Returns whether an override existed.
pub fn reset_control(layers: &mut SettingLayers, source: SettingSource, key: &SettingKey) -> bool {
    layers.remove(source, key).is_some()
}

/// Removes every override in `source` whose key starts with `section.`.
/// Returns the number removed.
pub fn reset_section(layers: &mut SettingLayers, source: SettingSource, section: &str) -> usize {
    let prefix = format!("{section}.");
    let keys: Vec<SettingKey> = layers
        .values(source)
        .keys()
        .filter(|key| key.as_str().starts_with(&prefix))
        .cloned()
        .collect();
    for key in &keys {
        layers.remove(source, key);
    }
    keys.len()
}

/// Clears assignment and session overrides so the assignment's chosen
/// preset/package shows again.
pub fn reset_assignment(layers: &mut SettingLayers) -> usize {
    let mut removed = 0;
    for source in [SettingSource::Assignment, SettingSource::Session] {
        let keys: Vec<SettingKey> = layers.values(source).keys().cloned().collect();
        for key in keys {
            layers.remove(source, &key);
            removed += 1;
        }
    }
    removed
}

/// Storage areas a reset or clear may touch.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum StorageArea {
    AppConfig,
    Cache,
    Presets,
    Library,
    Assets,
    UserFiles,
}

/// Explicit user confirmation, required before a factory reset.
#[derive(Clone, Copy, Debug)]
pub struct Confirmation(());

impl Confirmation {
    /// Call only after the user confirmed in the UI.
    #[must_use]
    pub const fn user_confirmed() -> Self {
        Self(())
    }
}

/// Factory reset was requested without confirmation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConfirmationRequired;

/// Clears application configuration (application, assignment and session
/// layers) after confirmation. Packages, presets, library, assets and user
/// files are untouched. Returns the areas that changed.
pub fn factory_reset(
    layers: &mut SettingLayers,
    confirmation: Option<Confirmation>,
) -> Result<BTreeSet<StorageArea>, ConfirmationRequired> {
    if confirmation.is_none() {
        return Err(ConfirmationRequired);
    }
    for source in [
        SettingSource::Application,
        SettingSource::Assignment,
        SettingSource::Session,
    ] {
        let keys: Vec<SettingKey> = layers.values(source).keys().cloned().collect();
        for key in keys {
            layers.remove(source, &key);
        }
    }
    Ok(BTreeSet::from([StorageArea::AppConfig]))
}

/// Areas a cache clear touches: the cache only, never configuration.
#[must_use]
pub fn cache_clear_areas() -> BTreeSet<StorageArea> {
    BTreeSet::from([StorageArea::Cache])
}

/// A value edit. This is the only kind of command in editor history; grants,
/// deletion, downloads and autostart have no variant here.
#[derive(Clone, Debug, PartialEq)]
pub enum EditCommand {
    Set {
        key: SettingKey,
        value: SettingValue,
    },
    Reset {
        key: SettingKey,
    },
}

/// Draft edit rejected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftError {
    /// Application-scope settings (permissions, autostart, downloads and other
    /// policy) are changed by explicit actions, never by draft edits.
    ApplicationScope(SettingKey),
    Invalid(ResolveError),
    NothingToUndo,
    NothingToRedo,
}

/// Bounded, transactional editor draft over one layer.
#[derive(Clone, Debug)]
pub struct EditorDraft {
    source: SettingSource,
    committed: SettingLayers,
    draft: SettingLayers,
    revision: u64,
    undo: Vec<(SettingKey, Option<SettingValue>)>,
    redo: Vec<(SettingKey, Option<SettingValue>)>,
}

impl EditorDraft {
    /// Starts a draft editing `source` (not the application layer).
    #[must_use]
    pub fn new(source: SettingSource, layers: SettingLayers) -> Self {
        Self {
            source,
            committed: layers.clone(),
            draft: layers,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Applies a command to the draft after registry validation.
    pub fn execute(&mut self, registry: &Registry, command: EditCommand) -> Result<(), DraftError> {
        let (key, new) = match command {
            EditCommand::Set { key, value } => (key, Some(value)),
            EditCommand::Reset { key } => (key, None),
        };
        let descriptor = registry
            .get(&key)
            .ok_or_else(|| DraftError::Invalid(ResolveError::UnknownKey(key.clone())))?;
        if descriptor.scope == SettingScope::A || self.source == SettingSource::Application {
            return Err(DraftError::ApplicationScope(key));
        }
        if let Some(value) = &new {
            let mut probe = SettingLayers::default();
            probe.set(self.source, key.clone(), value.clone());
            resolve_settings(registry, &probe, &Constraints::default())
                .map_err(DraftError::Invalid)?;
        }
        let previous = self.draft.values(self.source).get(&key).cloned();
        match new {
            Some(value) => self.draft.set(self.source, key.clone(), value),
            None => {
                self.draft.remove(self.source, &key);
            }
        }
        if self.undo.len() == MAX_EDIT_HISTORY {
            self.undo.remove(0);
        }
        self.undo.push((key, previous));
        self.redo.clear();
        Ok(())
    }

    fn swap(&mut self, key: &SettingKey, value: Option<SettingValue>) -> Option<SettingValue> {
        let current = self.draft.values(self.source).get(key).cloned();
        match value {
            Some(value) => self.draft.set(self.source, key.clone(), value),
            None => {
                self.draft.remove(self.source, key);
            }
        }
        current
    }

    pub fn undo(&mut self) -> Result<(), DraftError> {
        let (key, value) = self.undo.pop().ok_or(DraftError::NothingToUndo)?;
        let current = self.swap(&key, value);
        self.redo.push((key, current));
        Ok(())
    }

    pub fn redo(&mut self) -> Result<(), DraftError> {
        let (key, value) = self.redo.pop().ok_or(DraftError::NothingToRedo)?;
        let current = self.swap(&key, value);
        self.undo.push((key, current));
        Ok(())
    }

    /// Commits the draft as a new revision and clears history.
    pub fn apply(&mut self) -> u64 {
        self.committed = self.draft.clone();
        self.revision += 1;
        self.undo.clear();
        self.redo.clear();
        self.revision
    }

    /// Drops uncommitted edits.
    pub fn cancel(&mut self) {
        self.draft = self.committed.clone();
        self.undo.clear();
        self.redo.clear();
    }

    #[must_use]
    pub fn draft(&self) -> &SettingLayers {
        &self.draft
    }

    #[must_use]
    pub fn committed(&self) -> &SettingLayers {
        &self.committed
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }
}
