//! The desktop Settings page (CFG-010 to CFG-016) bound to the real settings file.
//!
//! [`SettingsFile`] is the page's single writer: the same `settings.toml` and
//! [`SettingsController`] the `asciiwall config` CLI uses. Each Save is one revision-checked
//! batch. A write made elsewhere (the CLI, another window) is noticed by polling the file bytes
//! and reported to the page, which follows it when clean and raises a conflict when dirty.
//! [`SettingsHost`] projects [`SettingsPage`] into a native [`PagePlan`], one family (section) at
//! a time, and turns native events into page edits.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ascii_config::{
    ConfigError, ControlKind, ControllerStatus, Registry, SettingChange, SettingKey, SettingValue,
    SettingsController, SettingsSnapshot,
};
use ascii_ui::access_policy::AccessibilityPolicy;
use ascii_ui::accessibility::model::AccessNode;
use ascii_ui::capability::HostCapabilities;
use ascii_ui::controls::SliderKey;
use ascii_ui::editor::ConflictChoice;
use ascii_ui::settings_page::{
    CommitError, PageContext, PageStatus, SettingsFamily, SettingsField, SettingsPage,
    SettingsStore,
};

use super::UiEvent;
use super::plan::{PagePlan, PlannedControl, SliderScale, WidgetKind};

/// Largest settings file the change poll reads (the controller enforces its own limit too).
const MAX_POLL_BYTES: u64 = 1024 * 1024;

/// The settings file and its controller.
pub struct SettingsFile {
    path: PathBuf,
    registry: Arc<Registry>,
    controller: RefCell<SettingsController>,
    /// File bytes last seen by the change poll.
    seen: RefCell<Option<Vec<u8>>>,
}

impl SettingsFile {
    /// Opens (or starts empty at) `path`. The parent directory is created on first save.
    pub fn open(path: &Path, registry: Arc<Registry>) -> Result<Self, ConfigError> {
        let controller = SettingsController::open(path, Arc::clone(&registry))?;
        Ok(Self {
            path: path.to_owned(),
            registry,
            controller: RefCell::new(controller),
            seen: RefCell::new(read_bounded(path)),
        })
    }

    #[must_use]
    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// The published snapshot of the open controller.
    pub fn snapshot(&self) -> Result<Arc<SettingsSnapshot>, ConfigError> {
        self.controller.borrow().snapshot()
    }

    fn save_blocked(&self) -> Option<&'static str> {
        match self.controller.borrow().status() {
            Ok(ControllerStatus::Ready) => None,
            Ok(ControllerStatus::ReadOnlyFutureSchema { .. }) => {
                Some("This settings file requires a newer version of AsciiWall.")
            }
            Ok(ControllerStatus::RepairRequired(_)) => {
                Some("Repair the settings file before saving.")
            }
            Ok(ControllerStatus::ReadOnlyUnclassifiableDocument(_)) => {
                Some("AsciiWall cannot safely write this settings file.")
            }
            Ok(ControllerStatus::ReadOnlyRevisionOverflow) => {
                Some("The settings file has reached its maximum revision.")
            }
            Err(_) => Some("The settings file is unavailable."),
        }
    }

    /// Reopens the controller from disk.
    fn reopen(&self) -> Result<Arc<SettingsSnapshot>, ConfigError> {
        let controller = SettingsController::open(&self.path, Arc::clone(&self.registry))?;
        let snapshot = controller.snapshot()?;
        *self.controller.borrow_mut() = controller;
        *self.seen.borrow_mut() = read_bounded(&self.path);
        Ok(snapshot)
    }

    /// Returns the newly published snapshot when another writer changed the file since the
    /// last poll, save or reload.
    pub fn poll_external(&self) -> Option<Arc<SettingsSnapshot>> {
        let bytes = read_bounded(&self.path);
        if *self.seen.borrow() == bytes {
            return None;
        }
        self.reopen().ok()
    }
}

impl SettingsStore for SettingsFile {
    /// The current published snapshot, re-read from disk so a conflict resolves against what
    /// another writer actually saved.
    fn current(&self) -> Result<Arc<SettingsSnapshot>, ConfigError> {
        self.reopen()
    }

    fn apply_batch(
        &self,
        expected_revision: u64,
        changes: &[(SettingKey, SettingChange)],
    ) -> Result<Arc<SettingsSnapshot>, ConfigError> {
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|error| {
                ConfigError::Storage(ascii_config::StoreError::Io {
                    operation: ascii_config::StoreOperation::CreateDirectory,
                    kind: error.kind(),
                    message: "cannot create the settings directory".to_owned(),
                })
            })?;
        }
        let snapshot = self
            .controller
            .borrow()
            .apply_batch(expected_revision, changes)?;
        *self.seen.borrow_mut() = read_bounded(&self.path);
        Ok(snapshot)
    }
}

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.len() > MAX_POLL_BYTES {
        // Too large to compare cheaply: report a change marker of the length alone.
        return Some(metadata.len().to_le_bytes().to_vec());
    }
    fs::read(path).ok()
}

/// What a handled event changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsOutcome {
    Unchanged,
    /// The page changed; re-plan.
    Changed,
    /// A save published a new snapshot; every window re-reads the effective settings.
    Saved,
}

/// The Settings page host.
pub struct SettingsHost {
    page: SettingsPage,
    family: SettingsFamily,
    /// The last refusal per key, shown under the control until it changes.
    errors: std::collections::BTreeMap<String, String>,
    message: Option<String>,
}

const SECTION_ID: &str = "settings.section";
const STATUS_ID: &str = "settings.status";
const SAVE_ID: &str = "settings.save";
const DISCARD_ID: &str = "settings.discard";
const RESET_SECTION_ID: &str = "settings.reset-section";
const RELOAD_ID: &str = "settings.reload";
const KEEP_ID: &str = "settings.keep";

impl SettingsHost {
    pub fn new(
        store: &SettingsFile,
        capabilities: HostCapabilities,
        context: PageContext,
    ) -> Result<Self, ConfigError> {
        let snapshot = store.snapshot()?;
        Ok(Self {
            page: SettingsPage::new(Arc::clone(store.registry()), snapshot, capabilities)
                .with_context(context),
            family: SettingsFamily::AccessibilityInterface,
            errors: std::collections::BTreeMap::new(),
            message: None,
        })
    }

    #[must_use]
    pub fn page(&self) -> &SettingsPage {
        &self.page
    }

    pub fn set_family(&mut self, family: SettingsFamily) {
        self.family = family;
    }

    pub fn set_capabilities(&mut self, capabilities: HostCapabilities) {
        self.page.set_capabilities(capabilities);
    }

    /// The host's tray availability changed (UIX-001).
    pub fn set_has_tray(&mut self, has_tray: bool) {
        self.page.set_has_tray(has_tray);
    }

    /// Another writer published `snapshot`.
    pub fn external_change(&mut self, snapshot: Arc<SettingsSnapshot>) {
        let dirty = self.page.is_dirty();
        self.page.external_change(snapshot);
        if dirty {
            self.message = Some(
                "Settings were changed elsewhere. Nothing was overwritten: reload, or keep your \
                 edits on the new revision and review them."
                    .to_owned(),
            );
        }
    }

    /// The native plan for the current section.
    #[must_use]
    pub fn plan(&self, store: &SettingsFile, policy: Option<&AccessibilityPolicy>) -> PagePlan {
        let blocked = store.save_blocked();
        let mut controls = Vec::new();
        controls.push(PlannedControl::heading("settings.title", "Settings"));
        controls.push(PlannedControl::text(
            "settings.where",
            "Saved on this computer in settings.toml, shared with the asciiwall command line. \
             Package-exported values are marked; session-only values are never written.",
        ));
        let titles: Vec<String> = SettingsFamily::ALL
            .iter()
            .map(|family| format!("{} ({})", family.title(), family.ticket()))
            .collect();
        let selected = SettingsFamily::ALL.iter().position(|f| *f == self.family);
        let mut section = PlannedControl::from_node(
            &AccessNode::new(
                SECTION_ID,
                ascii_ui::accessibility::model::ControlClass::Choice,
                "Settings section",
                0,
            )
            .with_value(self.family.title()),
            WidgetKind::Choice {
                options: titles,
                selected,
            },
        );
        section.focus_order = Some(0);
        controls.push(section);
        let status = if let Some(reason) = blocked {
            format!("Read-only. {reason}")
        } else {
            self.status_text()
        };
        controls.push(PlannedControl::status(STATUS_ID, "Status", &status));
        if self.family == SettingsFamily::AccessibilityInterface
            && let Some(policy) = policy
        {
            for row in policy.rows() {
                let mut text = format!("requested {}, effective {}", row.requested, row.effective);
                if let Some(reason) = row.reason {
                    text.push_str(&format!(" ({reason})"));
                }
                controls.push(PlannedControl::status(
                    &format!("policy.{}", row.key),
                    &format!(
                        "In use now: {}",
                        ascii_ui::settings_page::label_for(&row.key)
                    ),
                    &text,
                ));
            }
        }
        controls.push(PlannedControl::heading(
            "settings.family",
            self.family.title(),
        ));
        for field in self.page.fields_in(self.family) {
            controls.extend(self.field_controls(&field));
        }
        let conflict = matches!(self.page.status(), PageStatus::Conflict { .. });
        let dirty = self.page.is_dirty();
        let actions = if conflict {
            vec![
                PlannedControl::button(RELOAD_ID, "Reload saved settings", 0, None),
                PlannedControl::button(KEEP_ID, "Keep my edits", 0, None),
                PlannedControl::button(DISCARD_ID, "Discard changes", 0, None),
            ]
        } else {
            let nothing = (!dirty).then(|| "There are no changes to save.".to_owned());
            vec![
                PlannedControl::button(
                    SAVE_ID,
                    "Save",
                    0,
                    blocked.map(str::to_owned).or_else(|| nothing.clone()),
                ),
                PlannedControl::button(DISCARD_ID, "Discard changes", 0, nothing),
                PlannedControl::button(
                    RESET_SECTION_ID,
                    &format!("Reset {}", self.family.title()),
                    0,
                    None,
                ),
            ]
        };
        let mut plan = PagePlan {
            title: "AsciiWall Settings".to_owned(),
            controls,
            actions,
            private_titles: Vec::new(),
        };
        plan.renumber_focus(1);
        plan
    }

    fn status_text(&self) -> String {
        let status = match self.page.status() {
            PageStatus::Clean => format!("All changes saved (revision {}).", self.page.revision()),
            PageStatus::Dirty { edits } => format!(
                "{edits} unsaved {} on revision {}.",
                if edits == 1 { "change" } else { "changes" },
                self.page.revision()
            ),
            PageStatus::Conflict {
                base_revision,
                current_revision,
            } => format!(
                "Conflict: you edited revision {base_revision}, but revision \
                 {current_revision} was saved elsewhere. Nothing was overwritten."
            ),
        };
        match (&self.message, self.page.issue()) {
            (_, Some(issue)) => format!("{status} Needs attention: {}", issue.message),
            (Some(message), None) => format!("{status} {message}"),
            (None, None) => status,
        }
    }

    fn field_controls(&self, field: &SettingsField) -> Vec<PlannedControl> {
        let nodes = field.access_nodes(0);
        let key = field.key.as_str();
        let mut out = Vec::with_capacity(nodes.len());
        let error = self.errors.get(key);
        for node in &nodes {
            let control = if node.id == key {
                let kind = match &field.kind {
                    ControlKind::Toggle => WidgetKind::Toggle {
                        checked: matches!(field.requested, SettingValue::Boolean(true)),
                    },
                    ControlKind::Choice { options } => {
                        let current = match &field.requested {
                            SettingValue::Text(text) => Some(text.as_ref()),
                            _ => None,
                        };
                        WidgetKind::Choice {
                            options: options.iter().map(|o| o.to_string()).collect(),
                            selected: options.iter().position(|o| Some(o.as_ref()) == current),
                        }
                    }
                    ControlKind::Integer { .. } | ControlKind::Number { .. } => {
                        let integer = matches!(field.kind, ControlKind::Integer { .. });
                        let (min, max) = field.bounds().unwrap_or((0.0, 1.0));
                        match SliderScale::new(min, max, integer) {
                            Some(scale) => WidgetKind::Slider {
                                position: scale.position(numeric(&field.requested)),
                                scale,
                            },
                            // Degenerate bounds: the typed entry below still edits the value.
                            None => WidgetKind::Status,
                        }
                    }
                    ControlKind::Text { .. } => WidgetKind::TextEntry,
                };
                let mut control = PlannedControl::from_node(node, kind);
                // The visible help states markers, provenance and any limitation in text.
                let mut help = format!(
                    "{}. {}",
                    capitalize(&field.marker_text()),
                    field.provenance_text()
                );
                if let Some(state) = field.state_text() {
                    help.push(' ');
                    help.push_str(&state);
                }
                if let Some(issue) = &field.issue {
                    help.push_str(&format!(" Needs attention: {}", issue.message));
                }
                if let Some(error) = error {
                    help.push_str(&format!(" Not accepted: {error}"));
                }
                control.help = Some(help);
                control
            } else if node.id.ends_with(".entry") {
                let mut control = PlannedControl::from_node(node, WidgetKind::NumberEntry);
                if control.enabled {
                    control.help =
                        Some(format!("{}. {}", field.bounds_text(), field.default_text()));
                }
                control
            } else {
                let mut control = PlannedControl::from_node(node, WidgetKind::Button);
                if control.enabled {
                    control.help = node.description.clone();
                }
                control
            };
            out.push(control);
        }
        out
    }

    /// Applies one native event.
    pub fn handle(&mut self, event: &UiEvent, store: &SettingsFile) -> SettingsOutcome {
        let result = match event {
            UiEvent::Choose(id, index) if id == SECTION_ID => {
                if let Some(family) = SettingsFamily::ALL.get(*index) {
                    self.family = *family;
                    return SettingsOutcome::Changed;
                }
                return SettingsOutcome::Unchanged;
            }
            UiEvent::Activate(id) => match id.as_str() {
                SAVE_ID => return self.save(store),
                DISCARD_ID => {
                    self.page.discard();
                    self.errors.clear();
                    self.message = Some("Changes discarded.".to_owned());
                    if matches!(self.page.status(), PageStatus::Conflict { .. }) {
                        return self.resolve(store, ConflictChoice::Reload);
                    }
                    return SettingsOutcome::Changed;
                }
                RESET_SECTION_ID => self
                    .page
                    .reset_family(self.family)
                    .map(|staged| {
                        self.message = Some(format!(
                            "{staged} {} staged; Save to apply.",
                            if staged == 1 { "reset" } else { "resets" }
                        ));
                    })
                    .map_err(|error| (String::new(), error.to_string())),
                RELOAD_ID => return self.resolve(store, ConflictChoice::Reload),
                KEEP_ID => return self.resolve(store, ConflictChoice::KeepEditsOnCurrent),
                other => match other.strip_suffix(".reset") {
                    Some(key) => self
                        .page
                        .reset(key)
                        .map_err(|error| (key.to_owned(), error.to_string())),
                    None => return SettingsOutcome::Unchanged,
                },
            },
            UiEvent::Toggle(key, checked) => self
                .page
                .set(key, SettingValue::Boolean(*checked))
                .map_err(|error| (key.clone(), error.to_string())),
            UiEvent::Choose(key, index) => {
                let Some(field) = self.page.field(key) else {
                    return SettingsOutcome::Unchanged;
                };
                let Some(option) = field.options().get(*index).map(|o| (*o).to_owned()) else {
                    return SettingsOutcome::Unchanged;
                };
                self.page
                    .set(key, SettingValue::text(&option))
                    .map_err(|error| (key.clone(), error.to_string()))
            }
            UiEvent::Slide(key, position) => {
                let Some(field) = self.page.field(key) else {
                    return SettingsOutcome::Unchanged;
                };
                let integer = matches!(field.kind, ControlKind::Integer { .. });
                let Some((min, max)) = field.bounds() else {
                    return SettingsOutcome::Unchanged;
                };
                let Some(scale) = SliderScale::new(min, max, integer) else {
                    return SettingsOutcome::Unchanged;
                };
                if scale.position(numeric(&field.requested)) == *position {
                    return SettingsOutcome::Unchanged;
                }
                let value = scale.value(*position);
                #[allow(clippy::cast_possible_truncation)]
                let value = if integer {
                    SettingValue::Integer(value as i64)
                } else {
                    SettingValue::Number(value)
                };
                self.page
                    .set(key, value)
                    .map_err(|error| (key.clone(), error.to_string()))
            }
            UiEvent::Step(id, delta) => {
                let key = id.strip_suffix(".entry").unwrap_or(id);
                let slider = if *delta > 0 {
                    SliderKey::Increase
                } else {
                    SliderKey::Decrease
                };
                self.page
                    .adjust(key, slider)
                    .map_err(|error| (key.to_owned(), error.to_string()))
            }
            UiEvent::Commit(id, text) => {
                let key = id.strip_suffix(".entry").unwrap_or(id);
                let Some(field) = self.page.field(key) else {
                    return SettingsOutcome::Unchanged;
                };
                if field.value_text(&field.requested) == *text
                    || plain_value(&field.requested) == text.trim()
                {
                    return SettingsOutcome::Unchanged;
                }
                self.page
                    .enter_text(key, text.trim())
                    .map_err(|error| (key.to_owned(), error.to_string()))
            }
            _ => return SettingsOutcome::Unchanged,
        };
        match result {
            Ok(()) => {
                if let Some(key) = event.target().map(|id| {
                    id.strip_suffix(".entry")
                        .or_else(|| id.strip_suffix(".reset"))
                        .unwrap_or(id)
                        .to_owned()
                }) {
                    self.errors.remove(&key);
                }
            }
            Err((key, error)) if key.is_empty() => self.message = Some(error),
            Err((key, error)) => {
                self.errors.insert(key, error);
            }
        }
        SettingsOutcome::Changed
    }

    fn save(&mut self, store: &SettingsFile) -> SettingsOutcome {
        if store.save_blocked().is_some() {
            return SettingsOutcome::Unchanged;
        }
        match self.page.commit(store) {
            Ok(receipt) => {
                let mut message = format!(
                    "Saved revision {}: {} saved on this computer",
                    receipt.revision,
                    receipt.persisted.len()
                );
                if !receipt.session.is_empty() {
                    message.push_str(&format!(
                        ", {} kept for this session only",
                        receipt.session.len()
                    ));
                }
                message.push('.');
                if !receipt.restart_required.is_empty() {
                    let names: Vec<String> = receipt
                        .restart_required
                        .iter()
                        .map(|key| ascii_ui::settings_page::label_for(key.as_str()))
                        .collect();
                    message.push_str(&format!(
                        " Takes effect after AsciiWall restarts: {}.",
                        names.join(", ")
                    ));
                }
                self.errors.clear();
                self.message = Some(message);
                SettingsOutcome::Saved
            }
            Err(CommitError::NothingToCommit) => SettingsOutcome::Unchanged,
            Err(error) => {
                self.message = Some(error.to_string());
                SettingsOutcome::Changed
            }
        }
    }

    fn resolve(&mut self, store: &SettingsFile, choice: ConflictChoice) -> SettingsOutcome {
        match self.page.resolve_conflict(store, choice) {
            Ok(revision) => {
                self.message = Some(match choice {
                    ConflictChoice::Reload => format!("Reloaded revision {revision}."),
                    ConflictChoice::KeepEditsOnCurrent => format!(
                        "Your edits now apply to revision {revision}. Review them, then Save."
                    ),
                });
                SettingsOutcome::Saved
            }
            Err(error) => {
                self.message = Some(format!("Settings could not be reloaded: {error}"));
                SettingsOutcome::Changed
            }
        }
    }
}

fn numeric(value: &SettingValue) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    match value {
        SettingValue::Integer(value) => *value as f64,
        SettingValue::Number(value) => *value,
        _ => f64::NAN,
    }
}

fn plain_value(value: &SettingValue) -> String {
    match value {
        SettingValue::Integer(value) => value.to_string(),
        SettingValue::Number(value) => value.to_string(),
        SettingValue::Text(text) => text.to_string(),
        SettingValue::Boolean(value) => value.to_string(),
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ascii_config::standard_registry;
    use ascii_ui::capability::{
        CapabilityConfidence, CapabilityFact, CapabilityScope, CapabilityState,
    };

    fn registry() -> Arc<Registry> {
        Arc::new(standard_registry().unwrap())
    }

    fn capabilities() -> HostCapabilities {
        let mut capabilities = HostCapabilities::default();
        capabilities
            .insert(
                CapabilityFact::new(
                    "lock-state",
                    CapabilityState::Available,
                    CapabilityConfidence::High,
                    CapabilityScope::Session,
                )
                .unwrap(),
            )
            .unwrap();
        capabilities
    }

    fn host(path: &Path) -> (SettingsFile, SettingsHost) {
        let store = SettingsFile::open(path, registry()).unwrap();
        let host = SettingsHost::new(&store, capabilities(), PageContext::default()).unwrap();
        (store, host)
    }

    #[test]
    fn every_section_plans_a_valid_native_page_with_focus_in_model_order() {
        let dir = tempfile::tempdir().unwrap();
        let (store, mut host) = host(&dir.path().join("config").join("settings.toml"));
        let mut keys = 0;
        for family in SettingsFamily::ALL {
            host.set_family(family);
            let plan = host.plan(&store, None);
            plan.validate()
                .unwrap_or_else(|error| panic!("{family:?}: {error:?}"));
            let fields = host.page().fields_in(family);
            keys += fields.len();
            for field in &fields {
                let control = plan.find(field.key.as_str()).expect("typed control");
                let help = control.help.as_deref().unwrap();
                assert!(help.contains("Requested"), "{help}");
                assert!(plan.find(&format!("{}.reset", field.key)).is_some());
                if field.bounds().is_some() {
                    let entry = plan.find(&format!("{}.entry", field.key)).unwrap();
                    assert_eq!(entry.kind, WidgetKind::NumberEntry);
                    assert_eq!(entry.bounds, field.bounds());
                }
                if !field.editable() {
                    assert!(!control.enabled);
                    assert!(control.help.is_some());
                }
            }
        }
        assert!(keys >= 80, "all CFG-010..016 keys are rendered ({keys})");
    }

    #[test]
    fn native_edits_save_one_batch_to_the_settings_file_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config").join("settings.toml");
        let (store, mut host) = host(&path);
        // Choice, toggle, slider and typed entry, exactly as the native controls report them.
        let field = host.page().field("accessibility.high-contrast").unwrap();
        let on = field.options().iter().position(|o| *o == "on").unwrap();
        assert_eq!(
            host.handle(
                &UiEvent::Choose("accessibility.high-contrast".into(), on),
                &store
            ),
            SettingsOutcome::Changed
        );
        host.handle(
            &UiEvent::Toggle("accessibility.preview-motion".into(), true),
            &store,
        );
        let scale = SliderScale::new(0.75, 2.5, false).unwrap();
        host.handle(
            &UiEvent::Slide("accessibility.ui-scale".into(), scale.position(2.0)),
            &store,
        );
        host.handle(
            &UiEvent::Commit("ui.preview-fps.entry".into(), "30".into()),
            &store,
        );
        assert_eq!(host.page().pending().len(), 4);
        assert!(!path.exists(), "nothing is written before Save");
        assert_eq!(
            host.handle(&UiEvent::Activate(SAVE_ID.into()), &store),
            SettingsOutcome::Saved
        );
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("high-contrast"), "{text}");
        assert!(text.contains("ui-scale"));
        let reopened = SettingsFile::open(&path, registry()).unwrap();
        let effective = reopened.snapshot().unwrap();
        let get = |key: &str| {
            effective
                .effective()
                .get_str(key)
                .unwrap()
                .effective()
                .clone()
        };
        assert_eq!(get("accessibility.high-contrast"), SettingValue::text("on"));
        assert_eq!(get("accessibility.ui-scale"), SettingValue::Number(2.0));
        assert_eq!(
            get("accessibility.preview-motion"),
            SettingValue::Boolean(true)
        );
        assert_eq!(get("ui.preview-fps"), SettingValue::Integer(30));
        assert!(
            host.plan(&store, None)
                .find(STATUS_ID)
                .unwrap()
                .value
                .contains("Saved revision 1")
        );
    }

    #[test]
    fn invalid_entry_is_refused_visibly_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let (store, mut host) = host(&path);
        for text in ["99999", "NaN", "abc", "-1"] {
            host.handle(
                &UiEvent::Commit("ui.preview-fps.entry".into(), text.into()),
                &store,
            );
            assert!(host.page().pending().is_empty(), "{text} refused");
            let help = host
                .plan(&store, None)
                .find("ui.preview-fps")
                .unwrap()
                .help
                .clone()
                .unwrap();
            assert!(help.contains("Not accepted"), "{help}");
        }
        assert_eq!(
            host.handle(&UiEvent::Activate(SAVE_ID.into()), &store),
            SettingsOutcome::Unchanged
        );
        assert!(!path.exists());
    }

    #[test]
    fn external_cli_write_while_dirty_raises_a_conflict_and_overwrites_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let (store, mut host) = host(&path);
        host.handle(
            &UiEvent::Toggle("accessibility.preview-motion".into(), true),
            &store,
        );
        // Another writer (the CLI) saves revision 1.
        let cli = SettingsController::open(&path, registry()).unwrap();
        cli.apply_batch(
            0,
            &[(
                SettingKey::new("ui.preview-fps").unwrap(),
                SettingChange::Set(SettingValue::Integer(12)),
            )],
        )
        .unwrap();
        let snapshot = store.poll_external().expect("external write noticed");
        host.external_change(snapshot);
        let plan = host.plan(&store, None);
        assert!(plan.find(RELOAD_ID).is_some() && plan.find(KEEP_ID).is_some());
        assert!(plan.find(STATUS_ID).unwrap().value.contains("Conflict"));
        // Keep my edits rebases on revision 1, then Save writes revision 2 with both changes.
        assert_eq!(
            host.handle(&UiEvent::Activate(KEEP_ID.into()), &store),
            SettingsOutcome::Saved
        );
        assert_eq!(
            host.handle(&UiEvent::Activate(SAVE_ID.into()), &store),
            SettingsOutcome::Saved
        );
        let reopened = SettingsFile::open(&path, registry())
            .unwrap()
            .snapshot()
            .unwrap();
        assert_eq!(reopened.revision(), 2);
        assert_eq!(
            reopened
                .effective()
                .get_str("ui.preview-fps")
                .unwrap()
                .effective(),
            &SettingValue::Integer(12),
            "the CLI value survived"
        );
        assert_eq!(
            reopened
                .effective()
                .get_str("accessibility.preview-motion")
                .unwrap()
                .effective(),
            &SettingValue::Boolean(true)
        );
    }

    #[test]
    fn clean_page_follows_an_external_write_and_reset_section_restores_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let (store, mut host) = host(&path);
        let cli = SettingsController::open(&path, registry()).unwrap();
        cli.apply_batch(
            0,
            &[(
                SettingKey::new("accessibility.ui-scale").unwrap(),
                SettingChange::Set(SettingValue::Number(1.5)),
            )],
        )
        .unwrap();
        host.external_change(store.poll_external().unwrap());
        assert_eq!(host.page().revision(), 1);
        assert!(store.poll_external().is_none(), "seen once");
        host.handle(&UiEvent::Activate(RESET_SECTION_ID.into()), &store);
        assert!(!host.page().pending().is_empty());
        host.handle(&UiEvent::Activate(SAVE_ID.into()), &store);
        let snapshot = SettingsFile::open(&path, registry())
            .unwrap()
            .snapshot()
            .unwrap();
        assert_eq!(
            snapshot
                .effective()
                .get_str("accessibility.ui-scale")
                .unwrap()
                .effective(),
            &SettingValue::Number(1.0)
        );
    }

    #[test]
    fn a_future_schema_file_disables_save_and_preserves_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let (store, mut host) = host(&path);
        host.handle(
            &UiEvent::Toggle("accessibility.preview-motion".into(), true),
            &store,
        );
        assert!(host.plan(&store, None).find(SAVE_ID).unwrap().enabled);
        let future = b"schema_version = 999\nrevision = 0\n[new_settings]\nsample = true\n";
        fs::write(&path, future).unwrap();
        host.external_change(store.poll_external().unwrap());
        let plan = host.plan(&store, None);
        let save = plan.find(SAVE_ID).unwrap();
        assert!(!save.enabled);
        assert!(
            save.help
                .as_ref()
                .unwrap()
                .contains("requires a newer version")
        );
        assert!(
            plan.find(STATUS_ID)
                .unwrap()
                .value
                .starts_with("Read-only.")
        );
        assert_eq!(
            host.handle(&UiEvent::Activate(SAVE_ID.into()), &store),
            SettingsOutcome::Unchanged
        );
        assert_eq!(fs::read(&path).unwrap(), future);
        assert!(host.page().is_dirty(), "the draft was not lost");
    }

    #[test]
    fn planned_and_enforced_controls_are_disabled_with_reasons_and_refuse_edits() {
        let dir = tempfile::tempdir().unwrap();
        let (store, mut host) = host(&dir.path().join("settings.toml"));
        host.set_family(SettingsFamily::Later);
        let plan = host.plan(&store, None);
        let fields = host.page().fields_in(SettingsFamily::Later);
        assert!(!fields.is_empty());
        for field in fields {
            let control = plan.find(field.key.as_str()).unwrap();
            assert!(!control.enabled, "{} is planned for later", field.key);
            assert!(control.help.as_deref().is_some_and(|h| !h.is_empty()));
            host.handle(&UiEvent::Toggle(field.key.to_string(), true), &store);
        }
        assert!(host.page().pending().is_empty());
    }
}
