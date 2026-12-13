//! Displays page model and local app-rule controls.
//!
//! Outputs are identified only by local runtime [`MonitorId`]s. An assignment
//! whose output is not in the current topology is reported as unresolved; it
//! is never silently moved to another output. Diagnostic output scale (what
//! the host reports and any manual wallpaper scale) is kept apart from the
//! application's UI scale. Nothing in this module is portable data.
//!
//! App rules are runtime-owned: the runtime supplies [`AppRuleDescriptor`]s
//! for the rules it can evaluate on this host, and the UI can only toggle those
//! descriptors. Selectors and evaluation stay in the runtime, and no window
//! titles or screenshots are ever part of a rule shown or emitted here.

use ascii_config::{EffectiveSettings, SettingValue, effective_manual_scale};
use ascii_core::{MonitorId, MonitorIdentity};

use crate::capability::{CapabilityConfidence, HostCapabilities};
use crate::editor::UiCommand;

/// Maximum outputs shown.
pub const MAX_OUTPUTS: usize = 16;
/// Maximum runtime app-rule descriptors accepted.
pub const MAX_APP_RULES: usize = 32;
/// Maximum bytes in a runtime-supplied rule label.
pub const MAX_RULE_LABEL_BYTES: usize = 64;

/// Multi-output assignment mode (`display.assignment-mode`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssignmentMode {
    Independent,
    Mirror,
    Span,
    Synchronized,
}

impl AssignmentMode {
    #[must_use]
    pub fn from_setting(value: &SettingValue) -> Option<Self> {
        match value {
            SettingValue::Text(text) => match text.as_ref() {
                "independent" => Some(Self::Independent),
                "mirror" => Some(Self::Mirror),
                "span" => Some(Self::Span),
                "synchronized" => Some(Self::Synchronized),
                _ => None,
            },
            _ => None,
        }
    }

    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::Independent => {
                "Each display has its own wallpaper, fitted to that display on its own."
            }
            Self::Mirror => "The same wallpaper is fitted separately to each display.",
            Self::Span => "One wallpaper is stretched across the combined desktop area.",
            Self::Synchronized => {
                "Each display renders its own fit, with playback time kept in step."
            }
        }
    }
}

/// One output currently reported by the host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputFact {
    pub identity: MonitorIdentity,
    pub primary: bool,
    /// Scale factor the host reports for this output; diagnostic only.
    pub host_scale: Option<f64>,
}

/// A saved assignment of content to a local output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssignmentFact {
    pub output: MonitorId,
    pub content_label: String,
}

/// Diagnostic scale for one output, separate from the UI scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiagnosticScale {
    pub host_reported: Option<f64>,
    /// Effective manual wallpaper scale, when `display.output-scale` is manual.
    pub manual: Option<f64>,
}

/// One row of the Displays page.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputRow {
    pub output: MonitorId,
    /// Positional label such as `Display 1 (primary)`.
    pub label: String,
    pub assignment: Option<String>,
    pub scale: DiagnosticScale,
}

/// A saved assignment whose output is not connected now.
#[derive(Clone, Debug, PartialEq)]
pub struct UnresolvedAssignment {
    pub output: MonitorId,
    pub content_label: String,
    /// Effective `display.on-disconnect` policy text.
    pub on_disconnect: String,
}

impl UnresolvedAssignment {
    #[must_use]
    pub fn explain(&self) -> String {
        format!(
            "`{}` is assigned to a display that is not connected. Disconnect policy: {}. It \
             is not applied to any other display.",
            self.content_label, self.on_disconnect
        )
    }
}

/// Why a Displays action was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DisplayError {
    /// The output is not in the current topology.
    OutputNotConnected(MonitorId),
    TooManyOutputs,
}

/// The Displays page.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplaysView {
    pub mode: AssignmentMode,
    pub outputs: Vec<OutputRow>,
    pub unresolved: Vec<UnresolvedAssignment>,
    /// Effective `accessibility.ui-scale`; affects the controls only, never a wallpaper.
    pub ui_scale: Option<f64>,
}

impl DisplaysView {
    pub fn build(
        outputs: &[OutputFact],
        assignments: &[AssignmentFact],
        effective: &EffectiveSettings,
    ) -> Result<Self, DisplayError> {
        if outputs.len() > MAX_OUTPUTS {
            return Err(DisplayError::TooManyOutputs);
        }
        let mode = effective
            .get_str("display.assignment-mode")
            .and_then(|value| AssignmentMode::from_setting(value.effective()))
            .unwrap_or(AssignmentMode::Independent);
        let manual = effective_manual_scale(effective);
        let rows = outputs
            .iter()
            .enumerate()
            .map(|(index, output)| {
                let id = output.identity.id();
                OutputRow {
                    output: id,
                    label: format!(
                        "Display {}{}",
                        index + 1,
                        if output.primary { " (primary)" } else { "" }
                    ),
                    assignment: assignments
                        .iter()
                        .find(|assignment| assignment.output == id)
                        .map(|assignment| assignment.content_label.clone()),
                    scale: DiagnosticScale {
                        host_reported: output.host_scale,
                        manual,
                    },
                }
            })
            .collect();
        let on_disconnect = match effective
            .get_str("display.on-disconnect")
            .map(|value| value.effective())
        {
            Some(SettingValue::Text(text)) => text.to_string(),
            _ => "park".to_owned(),
        };
        let unresolved = assignments
            .iter()
            .filter(|assignment| {
                !outputs
                    .iter()
                    .any(|output| output.identity.id() == assignment.output)
            })
            .map(|assignment| UnresolvedAssignment {
                output: assignment.output,
                content_label: assignment.content_label.clone(),
                on_disconnect: on_disconnect.clone(),
            })
            .collect();
        let ui_scale = match effective
            .get_str("accessibility.ui-scale")
            .map(|value| value.effective())
        {
            Some(SettingValue::Number(scale)) => Some(*scale),
            _ => None,
        };
        Ok(Self {
            mode,
            outputs: rows,
            unresolved,
            ui_scale,
        })
    }

    /// Resolves an Apply target. Only a connected output is accepted; an
    /// unknown or disconnected identity is never mapped to another output.
    pub fn target(&self, output: MonitorId) -> Result<MonitorId, DisplayError> {
        self.outputs
            .iter()
            .find(|row| row.output == output)
            .map(|row| row.output)
            .ok_or(DisplayError::OutputNotConnected(output))
    }

    #[must_use]
    pub fn mode_explanation(&self) -> &'static str {
        self.mode.explanation()
    }
}

/// Where a local app rule applies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuleScope {
    /// Chosen by the user for every output.
    AllOutputs,
    /// One connected output.
    Output(MonitorId),
}

/// A rule the runtime can evaluate on this host. The label is a runtime-chosen
/// category (for example "fullscreen applications"), never a window title.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppRuleDescriptor {
    id: String,
    label: String,
    all_outputs: bool,
    per_output: bool,
    /// Capability the runtime needs to see matching windows.
    visibility_feature: String,
}

impl AppRuleDescriptor {
    /// Builds a descriptor; `None` for an invalid id/label or no scope.
    #[must_use]
    pub fn new(
        id: &str,
        label: &str,
        all_outputs: bool,
        per_output: bool,
        visibility_feature: &str,
    ) -> Option<Self> {
        let id_valid = !id.is_empty()
            && id.len() <= MAX_RULE_LABEL_BYTES
            && id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte));
        let label_valid = !label.trim().is_empty()
            && label.len() <= MAX_RULE_LABEL_BYTES
            && !label.chars().any(char::is_control);
        (id_valid && label_valid && (all_outputs || per_output) && !visibility_feature.is_empty())
            .then(|| Self {
                id: id.to_owned(),
                label: label.to_owned(),
                all_outputs,
                per_output,
                visibility_feature: visibility_feature.to_owned(),
            })
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// Why an app-rule change was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuleError {
    /// The runtime did not describe this rule on this host.
    UnsupportedRule(String),
    /// The rule does not support the chosen scope.
    ScopeUnsupported,
    OutputNotConnected(MonitorId),
    TooManyRules,
}

/// Inspected view of one runtime rule.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppRuleView {
    pub descriptor: AppRuleDescriptor,
    pub visibility_confidence: CapabilityConfidence,
    pub visibility_available: bool,
    pub explanation: String,
}

/// Local app rules exposed only through runtime-supplied descriptors.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AppRules {
    descriptors: Vec<AppRuleDescriptor>,
}

impl AppRules {
    pub fn from_runtime(descriptors: Vec<AppRuleDescriptor>) -> Result<Self, RuleError> {
        if descriptors.len() > MAX_APP_RULES {
            return Err(RuleError::TooManyRules);
        }
        Ok(Self { descriptors })
    }

    /// Explanation shown when the runtime describes no rules.
    #[must_use]
    pub const fn none_supported_explanation() -> &'static str {
        "This system's runtime reports no app rules, so none can be added here. AsciiWall does \
         not assume app-rule support on an unknown platform."
    }

    /// Explains the `visibility.global-app-rule` switch versus per-output rules.
    #[must_use]
    pub const fn scope_explanation() -> &'static str {
        "The global switch applies one rule to all displays at once. A per-display rule affects \
         only the display you pick. Rules see window state and bounds only, never titles or \
         screen contents."
    }

    /// One view per descriptor with visibility confidence from the host.
    #[must_use]
    pub fn views(&self, capabilities: &HostCapabilities) -> Vec<AppRuleView> {
        self.descriptors
            .iter()
            .map(|descriptor| {
                let fact = capabilities.fact(&descriptor.visibility_feature);
                let scopes = match (descriptor.all_outputs, descriptor.per_output) {
                    (true, true) => "all displays or one display",
                    (true, false) => "all displays only",
                    _ => "one display at a time",
                };
                AppRuleView {
                    descriptor: descriptor.clone(),
                    visibility_confidence: fact.confidence(),
                    visibility_available: fact.is_available(),
                    explanation: format!(
                        "{}: applies to {scopes}. Window visibility: {}.",
                        descriptor.label,
                        fact.explain()
                    ),
                }
            })
            .collect()
    }

    /// Builds the command for a rule change. Only described rules and scopes
    /// are accepted, and per-output scope requires a connected output.
    pub fn command(
        &self,
        rule_id: &str,
        enabled: bool,
        scope: RuleScope,
        displays: &DisplaysView,
    ) -> Result<UiCommand, RuleError> {
        let descriptor = self
            .descriptors
            .iter()
            .find(|descriptor| descriptor.id == rule_id)
            .ok_or_else(|| RuleError::UnsupportedRule(rule_id.to_owned()))?;
        match scope {
            RuleScope::AllOutputs if !descriptor.all_outputs => {
                return Err(RuleError::ScopeUnsupported);
            }
            RuleScope::Output(_) if !descriptor.per_output => {
                return Err(RuleError::ScopeUnsupported);
            }
            RuleScope::Output(output) => {
                displays
                    .target(output)
                    .map_err(|_| RuleError::OutputNotConnected(output))?;
            }
            RuleScope::AllOutputs => {}
        }
        Ok(UiCommand::SetAppRule {
            rule_id: descriptor.id.clone(),
            enabled,
            scope,
        })
    }
}
