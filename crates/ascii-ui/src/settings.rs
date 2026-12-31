//! Effective-setting inspector and Settings page sections.
//!
//! Every registry descriptor becomes exactly one [`ControlView`] that carries
//! its source, requested value, effective value and the overriding rule when
//! policy changed it. The inspector only reads a validated
//! [`EffectiveSettings`]: it never rewrites a request, so the original request
//! reappears unchanged when a policy constraint clears.

use ascii_config::{
    ConstraintReason, EffectiveSettings, Registry, SemanticValidator, SettingDescriptor,
    SettingKey, SettingPhase, SettingScope, SettingSource, SettingValue, planning_state,
};

use crate::capability::{CapabilityFact, HostCapabilities};
use crate::editor::{SeparateAction, separate_action};

/// Inspector group. The first seven are the Settings page sections; the rest
/// are shown on the Editor and Displays pages or in the planning list.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SettingsGroup {
    PerformancePower,
    Permissions,
    Storage,
    Accessibility,
    Startup,
    Diagnostics,
    Interface,
    Displays,
    Editor,
    Later,
}

impl SettingsGroup {
    /// Sections shown on the Settings page, in order.
    pub const SETTINGS_SECTIONS: [Self; 7] = [
        Self::PerformancePower,
        Self::Permissions,
        Self::Storage,
        Self::Accessibility,
        Self::Startup,
        Self::Diagnostics,
        Self::Interface,
    ];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::PerformancePower => "Performance and power",
            Self::Permissions => "Permissions",
            Self::Storage => "Storage",
            Self::Accessibility => "Accessibility",
            Self::Startup => "Startup",
            Self::Diagnostics => "Diagnostics",
            Self::Interface => "Interface",
            Self::Displays => "Displays",
            Self::Editor => "Editor",
            Self::Later => "Planned for later releases",
        }
    }

    /// Classifies a descriptor from its registry metadata.
    #[must_use]
    pub fn of(descriptor: &SettingDescriptor) -> Self {
        let key = descriptor.key().as_str();
        if descriptor.phase() == SettingPhase::Later || planning_state(key).is_some() {
            return Self::Later;
        }
        let prefix = key.split('.').next().unwrap_or_default();
        match prefix {
            "performance" | "power" | "visibility" => Self::PerformancePower,
            "privacy" if key == "privacy.diagnostics-detail" || key == "privacy.crash-upload" => {
                Self::Diagnostics
            }
            "privacy" => Self::Permissions,
            "storage" | "library" => Self::Storage,
            "accessibility" => Self::Accessibility,
            "startup" | "recovery" => Self::Startup,
            "diagnostics" => Self::Diagnostics,
            "display" => Self::Displays,
            "ui" => Self::Interface,
            _ => Self::Editor,
        }
    }
}

/// Where the requested value came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValueSource {
    Default,
    Package,
    Preset,
    Assignment,
    Application,
    Session,
}

impl ValueSource {
    #[must_use]
    pub const fn from_layer(source: Option<SettingSource>) -> Self {
        match source {
            None => Self::Default,
            Some(SettingSource::Package) => Self::Package,
            Some(SettingSource::Preset) => Self::Preset,
            Some(SettingSource::Assignment) => Self::Assignment,
            Some(SettingSource::Application) => Self::Application,
            Some(SettingSource::Session) => Self::Session,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "built-in default",
            Self::Package => "package suggestion",
            Self::Preset => "your preset",
            Self::Assignment => "this display's assignment",
            Self::Application => "your application settings",
            Self::Session => "this session",
        }
    }
}

/// The policy that made the effective value differ from the request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Override {
    pub reason: ConstraintReason,
    /// Exact overriding rule identifier, when the policy owner supplied one.
    pub rule: Option<String>,
    /// Exact missing capability for capability constraints.
    pub missing_capability: Option<String>,
}

/// Why a control is or is not directly editable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlState {
    /// Ordinary editable control.
    Editable,
    /// Editable request whose effect depends on a feature the host does not
    /// currently provide. Only this control is limited.
    CapabilityLimited(CapabilityFact),
    /// A v1 policy that is enforced, not an opt-out; shown read-only.
    EnforcedPolicy(&'static str),
    /// A later-release control; its stored value is kept but nothing acts on it.
    Planning(&'static str),
    /// Changed only through its own confirmed action, never through Apply.
    SeparateAction(SeparateAction),
}

/// One inspected setting.
#[derive(Clone, Debug, PartialEq)]
pub struct ControlView {
    pub key: SettingKey,
    pub group: SettingsGroup,
    pub scope: SettingScope,
    pub source: ValueSource,
    pub requested: SettingValue,
    pub effective: SettingValue,
    pub override_rule: Option<Override>,
    pub state: ControlState,
}

impl ControlView {
    /// Whether the editor accepts a draft edit for this control.
    #[must_use]
    pub const fn draft_editable(&self) -> bool {
        matches!(
            self.state,
            ControlState::Editable | ControlState::CapabilityLimited(_)
        )
    }

    /// Plain-language explanation of source, request, effect and override.
    #[must_use]
    pub fn explain(&self) -> String {
        let mut text = format!(
            "Requested {} from {}",
            format_value(&self.requested),
            self.source.label()
        );
        if let Some(applied) = &self.override_rule {
            text.push_str(&format!(
                "; effective {} because of {}",
                format_value(&self.effective),
                reason_label(applied.reason)
            ));
            if let Some(rule) = &applied.rule {
                text.push_str(&format!(" (rule `{rule}`)"));
            }
            if let Some(capability) = &applied.missing_capability {
                text.push_str(&format!("; missing capability `{capability}`"));
            }
            text.push_str(". Your request is kept and returns when the policy clears.");
        } else {
            text.push_str(&format!("; effective {}.", format_value(&self.effective)));
        }
        match &self.state {
            ControlState::Editable => {}
            ControlState::CapabilityLimited(fact) => {
                text.push(' ');
                text.push_str(&fact.explain());
                text.push('.');
            }
            ControlState::EnforcedPolicy(reason) | ControlState::Planning(reason) => {
                text.push(' ');
                text.push_str(reason);
            }
            ControlState::SeparateAction(action) => {
                text.push(' ');
                text.push_str(action.explanation());
            }
        }
        text
    }
}

/// Inspector over every registry descriptor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inspector {
    controls: Vec<ControlView>,
}

impl Inspector {
    /// Builds one control per descriptor. Descriptors missing from
    /// `effective` (a snapshot from a different registry) are skipped.
    #[must_use]
    pub fn build(
        registry: &Registry,
        effective: &EffectiveSettings,
        capabilities: &HostCapabilities,
    ) -> Self {
        let controls = registry
            .descriptors()
            .filter_map(|descriptor| {
                let resolved = effective.get(descriptor.key())?;
                let override_rule = resolved.constraint_reason().map(|reason| Override {
                    reason,
                    rule: resolved
                        .constraint_rule()
                        .map(|rule| rule.rule().to_owned()),
                    missing_capability: resolved
                        .constraint_rule()
                        .and_then(|rule| rule.missing_capability())
                        .map(str::to_owned),
                });
                Some(ControlView {
                    key: descriptor.key().clone(),
                    group: SettingsGroup::of(descriptor),
                    scope: descriptor.scope(),
                    source: ValueSource::from_layer(resolved.source()),
                    requested: resolved.requested().clone(),
                    effective: resolved.effective().clone(),
                    override_rule,
                    state: control_state(descriptor, capabilities),
                })
            })
            .collect();
        Self { controls }
    }

    #[must_use]
    pub fn controls(&self) -> &[ControlView] {
        &self.controls
    }

    #[must_use]
    pub fn control(&self, key: &str) -> Option<&ControlView> {
        self.controls
            .iter()
            .find(|control| control.key.as_str() == key)
    }

    pub fn group(&self, group: SettingsGroup) -> impl Iterator<Item = &ControlView> {
        self.controls
            .iter()
            .filter(move |control| control.group == group)
    }

    /// Settings page sections that contain at least one control.
    #[must_use]
    pub fn settings_sections(&self) -> Vec<SettingsGroup> {
        SettingsGroup::SETTINGS_SECTIONS
            .into_iter()
            .filter(|section| self.group(*section).next().is_some())
            .collect()
    }

    /// Searchable detailed settings: controls whose key or group title contains every
    /// whitespace-separated term of `query` (case-insensitive; `.`, `-` and `_` in keys match
    /// spaces). An empty query matches nothing, so the page shows its sections instead.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&ControlView> {
        let terms = search_terms(query);
        if terms.is_empty() {
            return Vec::new();
        }
        self.controls
            .iter()
            .filter(|control| matches_search(control.key.as_str(), control.group, &terms))
            .collect()
    }

    /// Controls whose effective value differs from the request.
    pub fn overridden(&self) -> impl Iterator<Item = &ControlView> {
        self.controls
            .iter()
            .filter(|control| control.override_rule.is_some())
    }
}

pub(crate) fn search_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .take(8)
        .map(str::to_lowercase)
        .collect()
}

pub(crate) fn matches_search(key: &str, group: SettingsGroup, terms: &[String]) -> bool {
    let key = key.to_lowercase();
    let words = key.replace(['.', '-', '_'], " ");
    let group = group.title().to_lowercase();
    terms.iter().all(|term| {
        key.contains(term.as_str())
            || words.contains(term.as_str())
            || group.contains(term.as_str())
    })
}

/// The state a descriptor's control is shown in.
#[must_use]
pub fn control_state(
    descriptor: &SettingDescriptor,
    capabilities: &HostCapabilities,
) -> ControlState {
    let key = descriptor.key().as_str();
    if let Some(planning) = planning_state(key) {
        return ControlState::Planning(planning.reason);
    }
    if descriptor.phase() == SettingPhase::Later {
        return ControlState::Planning(
            "Planned for a later release; this value is stored but nothing acts on it.",
        );
    }
    match descriptor.semantic_validator() {
        SemanticValidator::MustBeTrue | SemanticValidator::MustBeFalse => {
            return ControlState::EnforcedPolicy(enforced_explanation(key));
        }
        _ => {}
    }
    if let Some(action) = separate_action(key) {
        return ControlState::SeparateAction(action);
    }
    if let Some(feature) = descriptor.capability() {
        let fact = capabilities.fact(feature);
        if !fact.is_available() {
            return ControlState::CapabilityLimited(fact);
        }
    }
    ControlState::Editable
}

fn enforced_explanation(key: &str) -> &'static str {
    match key {
        "privacy.crash-upload" => {
            "Enforced in v1: crash reports are never uploaded. This is a fixed policy, not an \
             opt-out switch."
        }
        "power.pause-on-lock" => {
            "Enforced in v1: wallpapers always pause while the session is locked. This is a \
             fixed policy, not an opt-out switch."
        }
        _ => "Enforced in v1 by policy; this value cannot be changed here.",
    }
}

#[must_use]
pub const fn reason_label(reason: ConstraintReason) -> &'static str {
    match reason {
        ConstraintReason::CapabilityUnavailable => "a missing capability",
        ConstraintReason::ResourceLimit => "a resource limit",
        ConstraintReason::AccessibilityPolicy => "your accessibility settings",
        ConstraintReason::PowerPolicy => "the power policy",
        ConstraintReason::SafetyPolicy => "a safety limit",
    }
}

/// Formats a setting value for display.
#[must_use]
pub fn format_value(value: &SettingValue) -> String {
    match value {
        SettingValue::Boolean(true) => "on".to_owned(),
        SettingValue::Boolean(false) => "off".to_owned(),
        SettingValue::Integer(number) => number.to_string(),
        SettingValue::Number(number) => number.to_string(),
        SettingValue::Text(text) => format!("\"{text}\""),
    }
}
