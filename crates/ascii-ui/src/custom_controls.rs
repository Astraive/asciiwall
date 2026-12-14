//! Scene-defined custom controls (UIX-008).
//!
//! A scene may expose labelled controls mapped to allowlisted built-in parameters
//! (`docs/settings/settings-precedence-and-presets.md`, "Custom UI parameters"). The descriptor is
//! untrusted package metadata: it names a target, a value kind, optional bounds, step and default,
//! a group label and help text. It cannot create native widgets, execute code, request permissions
//! or point at application, assignment or session settings.
//!
//! Validation happens before anything is shown:
//!
//! * the target must be a core visual control from [`CONTROL_SPECS`] (scope `P`) or a built-in
//!   scene node parameter from [`ascii_scene::GENERATOR_DESCRIPTOR`] mapped to its `scene.*` key;
//! * the descriptor kind must match the registry type (and node parameter kind);
//! * the descriptor bounds are intersected with the registry bounds (and node bounds); an empty or
//!   inverted intersection, a zero or negative step and a default outside the intersection are
//!   rejected;
//! * fields that describe widgets, scripts, commands, handlers, URLs or permissions are rejected
//!   as executable definitions, and any other unknown field is rejected;
//! * label, group and help are bounded plain text without control or bidirectional-override
//!   characters. They are rendered as plain text, never markup or links.
//!
//! A validated descriptor becomes a [`CustomControl`] that uses the same typed numeric entry,
//! keyboard semantics ([`SliderKey`]), default marker, reset value, effective-value explanation and
//! availability rules as an ordinary [`crate::controls::EditorControl`]. Edits leave the control
//! only as an ordinary [`EditorAction::Edit`] for the mapped setting key, so they go through the
//! editor's generation-aware draft, preview and Apply pipeline. Nothing in this module performs I/O.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ascii_config::{
    EffectiveSettings, Registry, SemanticValidator, SettingKey, SettingPhase, SettingScope,
    SettingType, SettingValue, planning_state,
};
use ascii_scene::{GENERATOR_DESCRIPTOR, ParameterKind};

use crate::controls::{
    Applicability, Availability, CONTROL_SPECS, ControlInput, EffectiveExplanation, EntryError,
    SliderKey, SourceKind, Unit, availability_for, control_spec, explanation_for, input_for,
    keyboard_value, parse_numeric_entry,
};
use crate::editor::{EditorAction, separate_action};

/// Maximum custom controls one scene may declare.
pub const MAX_SCENE_CONTROLS: usize = 32;
/// Maximum fields in one descriptor.
pub const MAX_DESCRIPTOR_FIELDS: usize = 16;
/// Maximum bytes of one descriptor field value.
pub const MAX_FIELD_BYTES: usize = 512;
/// Maximum characters of a control label.
pub const MAX_LABEL_CHARS: usize = 64;
/// Maximum characters of a group label.
pub const MAX_GROUP_CHARS: usize = 48;
/// Maximum characters of help text.
pub const MAX_HELP_CHARS: usize = 280;

/// Built-in scene node parameters and the settings key each one is edited through.
pub const NODE_PARAMETER_KEYS: &[(&str, &str)] = &[
    ("seed", "scene.seed"),
    ("time_scale", "scene.time-scale"),
    ("max_particles", "scene.max-particles"),
    ("simulation_hz", "scene.simulation-hz"),
    ("background_motion", "scene.background-motion"),
];

/// Descriptor field names that would describe a widget, code, command, link or permission. A
/// descriptor carrying any of them is rejected as an executable definition.
const EXECUTABLE_FIELDS: &[&str] = &[
    "widget",
    "native",
    "native-widget",
    "component",
    "script",
    "code",
    "eval",
    "command",
    "exec",
    "run",
    "shell",
    "action",
    "handler",
    "callback",
    "on-change",
    "on_change",
    "onchange",
    "on-click",
    "on_click",
    "onclick",
    "url",
    "href",
    "link",
    "plugin",
    "library",
    "dll",
    "path",
    "permission",
    "permissions",
    "prompt",
    "capability",
    "consent",
];

/// Kind names that ask for something other than a typed value control.
const EXECUTABLE_KINDS: &[&str] = &[
    "widget",
    "native",
    "script",
    "code",
    "command",
    "button",
    "webview",
    "html",
    "plugin",
    "custom",
    "file",
    "path",
    "permission",
];

/// Value kind a descriptor declares.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CustomKind {
    Integer,
    Number,
    Toggle,
    Choice,
}

impl CustomKind {
    fn parse(kind: &str) -> Result<Self, CustomControlError> {
        Ok(match kind {
            "integer" => Self::Integer,
            "number" => Self::Number,
            "toggle" | "boolean" => Self::Toggle,
            "choice" => Self::Choice,
            other if EXECUTABLE_KINDS.contains(&other) => {
                return Err(CustomControlError::ExecutableDefinition {
                    field: format!("kind={other}"),
                });
            }
            other => {
                return Err(CustomControlError::UnsupportedKind {
                    kind: other.to_owned(),
                });
            }
        })
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Toggle => "toggle",
            Self::Choice => "choice",
        }
    }
}

/// A parsed but not yet validated scene control descriptor.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneControlDescriptor {
    pub label: String,
    /// `setting:<key>` or `node:<parameter>`.
    pub target: String,
    pub kind: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    /// Default as text; interpreted against the validated kind.
    pub default: Option<String>,
    pub group: Option<String>,
    pub help: String,
}

impl SceneControlDescriptor {
    /// Parses untrusted scene metadata fields. Unknown fields are rejected; fields that would
    /// describe widgets, code, commands, links or permissions are rejected as executable
    /// definitions. Nothing is executed or looked up here.
    pub fn from_fields(fields: &[(String, String)]) -> Result<Self, CustomControlError> {
        if fields.len() > MAX_DESCRIPTOR_FIELDS {
            return Err(malformed("descriptor", "has too many fields"));
        }
        let mut map: BTreeMap<&str, &str> = BTreeMap::new();
        for (name, value) in fields {
            let name = name.as_str();
            let lowered = name.to_ascii_lowercase();
            if EXECUTABLE_FIELDS.contains(&lowered.as_str()) {
                return Err(CustomControlError::ExecutableDefinition {
                    field: bounded(name),
                });
            }
            if !matches!(
                name,
                "label" | "target" | "kind" | "min" | "max" | "step" | "default" | "group" | "help"
            ) {
                return Err(CustomControlError::UnknownField {
                    field: bounded(name),
                });
            }
            if value.len() > MAX_FIELD_BYTES {
                return Err(malformed(name, "is too long"));
            }
            if map.insert(name, value.as_str()).is_some() {
                return Err(malformed(name, "appears more than once"));
            }
        }
        let required = |name: &'static str| {
            map.get(name)
                .map(|value| (*value).to_owned())
                .ok_or_else(|| malformed(name, "is required"))
        };
        let number = |name: &'static str| -> Result<Option<f64>, CustomControlError> {
            map.get(name)
                .map(|text| {
                    text.trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|value| value.is_finite())
                        .ok_or_else(|| malformed(name, "must be a finite number"))
                })
                .transpose()
        };
        Ok(Self {
            label: required("label")?,
            target: required("target")?,
            kind: required("kind")?,
            min: number("min")?,
            max: number("max")?,
            step: number("step")?,
            default: map.get("default").map(|value| (*value).to_owned()),
            group: map.get("group").map(|value| (*value).to_owned()),
            help: required("help")?,
        })
    }
}

/// What a custom control edits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CustomTarget {
    /// A core visual control from [`CONTROL_SPECS`].
    Setting(SettingKey),
    /// A built-in scene node parameter, edited through its `scene.*` settings key.
    NodeParameter {
        parameter: &'static str,
        key: SettingKey,
    },
}

impl CustomTarget {
    /// The settings key edits are written to.
    #[must_use]
    pub const fn key(&self) -> &SettingKey {
        match self {
            Self::Setting(key) | Self::NodeParameter { key, .. } => key,
        }
    }
}

/// A descriptor that passed validation against the registry and node semantics.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedDescriptor {
    pub label: String,
    pub group: String,
    pub help: String,
    pub target: CustomTarget,
    /// Input with the intersected bounds.
    pub input: ControlInput,
    /// Keyboard step; `None` for toggles and choices.
    pub step: Option<f64>,
    /// The descriptor default (or the registry default when none was given).
    pub default: SettingValue,
}

/// Why a scene control descriptor was rejected. Rejection shows no control and emits nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum CustomControlError {
    /// A field is missing, duplicated, too long or unparsable.
    Malformed { field: String, reason: &'static str },
    /// The descriptor tries to define a widget, code, command, link or permission.
    ExecutableDefinition { field: String },
    /// A field this schema does not define.
    UnknownField { field: String },
    /// A kind this version does not support (for example `text` or `color`).
    UnsupportedKind { kind: String },
    /// The target is not `setting:<key>`/`node:<parameter>` or names nothing that exists.
    UnknownTarget { target: String },
    /// The target is an application, assignment or session setting.
    PolicyTarget { key: String, scope: SettingScope },
    /// The target exists and is portable but is not an allowlisted core visual control.
    NotAllowlisted { key: String },
    /// The declared kind does not match the target's type.
    IncompatibleType { key: String, kind: &'static str },
    /// Bounds or step were given for a kind that has none.
    BoundsNotAllowed,
    /// The descriptor's minimum is above its maximum.
    InvertedBounds { min: f64, max: f64 },
    /// The descriptor bounds do not overlap the target's safe range.
    EmptyIntersection { min: f64, max: f64 },
    /// The step is zero, negative, fractional for an integer or wider than the range.
    InvalidStep { step: f64 },
    /// The default is unparsable or outside the intersected bounds.
    InvalidDefault,
    /// Label, group or help contains control/format characters or is empty/too long.
    UnsafeText { field: &'static str },
    /// Another descriptor already targets this key.
    DuplicateTarget { key: String },
    /// The scene declares more than [`MAX_SCENE_CONTROLS`] controls.
    TooManyControls,
}

impl fmt::Display for CustomControlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { field, reason } => {
                write!(formatter, "scene control field `{field}` {reason}")
            }
            Self::ExecutableDefinition { field } => write!(
                formatter,
                "scene controls cannot define widgets, code, commands, links or permissions \
                 (`{field}`)"
            ),
            Self::UnknownField { field } => {
                write!(formatter, "scene control field `{field}` is not supported")
            }
            Self::UnsupportedKind { kind } => write!(
                formatter,
                "scene control kind `{kind}` is not supported; use integer, number, toggle or \
                 choice"
            ),
            Self::UnknownTarget { target } => write!(
                formatter,
                "scene control target `{target}` is not a built-in visual setting or node \
                 parameter"
            ),
            Self::PolicyTarget { key, scope } => write!(
                formatter,
                "scene controls cannot change `{key}`: it is a {} setting, not a portable visual \
                 setting",
                scope_label(*scope)
            ),
            Self::NotAllowlisted { key } => write!(
                formatter,
                "`{key}` is not one of the core visual controls a scene may expose"
            ),
            Self::IncompatibleType { key, kind } => {
                write!(formatter, "`{key}` cannot be edited as a {kind} control")
            }
            Self::BoundsNotAllowed => {
                formatter.write_str("toggle and choice controls take no bounds or step")
            }
            Self::InvertedBounds { min, max } => {
                write!(
                    formatter,
                    "scene control minimum {min} is above maximum {max}"
                )
            }
            Self::EmptyIntersection { min, max } => write!(
                formatter,
                "scene control range {min} to {max} does not overlap the setting's safe range"
            ),
            Self::InvalidStep { step } => write!(
                formatter,
                "scene control step {step} must be positive, whole for integers and within the \
                 range"
            ),
            Self::InvalidDefault => {
                formatter.write_str("scene control default is not a valid value inside its range")
            }
            Self::UnsafeText { field } => write!(
                formatter,
                "scene control {field} must be short plain text without control characters"
            ),
            Self::DuplicateTarget { key } => {
                write!(formatter, "more than one scene control targets `{key}`")
            }
            Self::TooManyControls => write!(
                formatter,
                "a scene may expose at most {MAX_SCENE_CONTROLS} controls"
            ),
        }
    }
}

impl std::error::Error for CustomControlError {}

const fn scope_label(scope: SettingScope) -> &'static str {
    match scope {
        SettingScope::P => "portable visual",
        SettingScope::A => "application policy",
        SettingScope::O => "local display assignment",
        SettingScope::S => "session",
    }
}

fn malformed(field: &str, reason: &'static str) -> CustomControlError {
    CustomControlError::Malformed {
        field: bounded(field),
        reason,
    }
}

/// Bounded, printable copy of an untrusted field name for error messages.
fn bounded(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control() && !is_format_character(*character))
        .take(48)
        .collect()
}

/// Bidirectional overrides/isolates, zero-width characters and the byte-order mark.
const fn is_format_character(character: char) -> bool {
    matches!(
        character,
        '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}'
    )
}

fn plain_text(
    text: &str,
    max_chars: usize,
    field: &'static str,
) -> Result<String, CustomControlError> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max_chars
        || trimmed
            .chars()
            .any(|character| character.is_control() || is_format_character(character))
    {
        return Err(CustomControlError::UnsafeText { field });
    }
    Ok(trimmed.to_owned())
}

/// Validates one descriptor against the registry and built-in node semantics.
pub fn validate_descriptor(
    registry: &Registry,
    descriptor: &SceneControlDescriptor,
) -> Result<ValidatedDescriptor, CustomControlError> {
    let label = plain_text(&descriptor.label, MAX_LABEL_CHARS, "label")?;
    let help = plain_text(&descriptor.help, MAX_HELP_CHARS, "help")?;
    let group = match &descriptor.group {
        Some(group) => plain_text(group, MAX_GROUP_CHARS, "group")?,
        None => "Scene".to_owned(),
    };
    let kind = CustomKind::parse(descriptor.kind.trim())?;
    let (target, node_bounds, node_kind) = resolve_target(registry, descriptor.target.trim())?;
    let key = target.key().clone();
    let setting = registry
        .get(&key)
        .ok_or_else(|| CustomControlError::UnknownTarget {
            target: bounded(&descriptor.target),
        })?;
    let compatible = matches!(
        (kind, setting.value_type()),
        (CustomKind::Integer, SettingType::Integer { .. })
            | (CustomKind::Number, SettingType::Number { .. })
            | (CustomKind::Toggle, SettingType::Boolean)
            | (CustomKind::Choice, SettingType::Enum { .. })
    ) && node_kind.is_none_or(|node| {
        matches!(
            (kind, node),
            (CustomKind::Integer, ParameterKind::U16 | ParameterKind::U32)
                | (CustomKind::Number, ParameterKind::FiniteFloat)
                | (CustomKind::Toggle, ParameterKind::Boolean)
        )
    });
    if !compatible {
        return Err(CustomControlError::IncompatibleType {
            key: key.as_str().to_owned(),
            kind: kind.name(),
        });
    }
    let registry_input = input_for(setting);
    let (input, step) = match registry_input {
        ControlInput::IntegerSlider { min, max } => {
            #[allow(clippy::cast_precision_loss)]
            let (lo, hi) = intersect(descriptor, (min as f64, max as f64), node_bounds)?;
            let (lo, hi) = (lo.ceil(), hi.floor());
            if lo >= hi {
                return Err(CustomControlError::EmptyIntersection { min: lo, max: hi });
            }
            let step = descriptor.step.unwrap_or(1.0);
            if step < 1.0 || step.fract() != 0.0 || step > hi - lo {
                return Err(CustomControlError::InvalidStep { step });
            }
            #[allow(
                clippy::cast_possible_truncation,
                reason = "lo/hi are integral and inside the registry's i64 range"
            )]
            let input = ControlInput::IntegerSlider {
                min: lo as i64,
                max: hi as i64,
            };
            (input, Some(step))
        }
        ControlInput::NumberSlider { min, max } => {
            let (lo, hi) = intersect(descriptor, (min, max), node_bounds)?;
            if lo >= hi {
                return Err(CustomControlError::EmptyIntersection { min: lo, max: hi });
            }
            let step = descriptor.step.unwrap_or((hi - lo) / 100.0);
            if !step.is_finite() || step <= 0.0 || step > hi - lo {
                return Err(CustomControlError::InvalidStep { step });
            }
            (ControlInput::NumberSlider { min: lo, max: hi }, Some(step))
        }
        ControlInput::Toggle | ControlInput::Choice { .. } => {
            if descriptor.min.is_some() || descriptor.max.is_some() || descriptor.step.is_some() {
                return Err(CustomControlError::BoundsNotAllowed);
            }
            (registry_input, None)
        }
        ControlInput::Text { .. } => {
            return Err(CustomControlError::IncompatibleType {
                key: key.as_str().to_owned(),
                kind: kind.name(),
            });
        }
    };
    let default = match &descriptor.default {
        Some(text) => parse_default(&input, text)?,
        None => setting.default().clone(),
    };
    if !within(&input, &default) {
        return Err(CustomControlError::InvalidDefault);
    }
    Ok(ValidatedDescriptor {
        label,
        group,
        help,
        target,
        input,
        step,
        default,
    })
}

/// A target with the node parameter's own bounds and kind (both `None` for settings targets).
type ResolvedTarget = (CustomTarget, Option<(f64, f64)>, Option<ParameterKind>);

/// Resolves `setting:<key>` / `node:<parameter>` to an allowlisted target, plus the node
/// parameter's own bounds and kind when it is a node parameter.
fn resolve_target(registry: &Registry, target: &str) -> Result<ResolvedTarget, CustomControlError> {
    let unknown = || CustomControlError::UnknownTarget {
        target: bounded(target),
    };
    if let Some(name) = target.strip_prefix("node:") {
        let parameter = GENERATOR_DESCRIPTOR
            .parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .ok_or_else(unknown)?;
        let key = NODE_PARAMETER_KEYS
            .iter()
            .find(|(parameter_name, _)| *parameter_name == name)
            .map(|(_, key)| *key)
            .ok_or_else(unknown)?;
        let key = SettingKey::new(key).map_err(|_| unknown())?;
        check_allowlisted(registry, &key, true)?;
        let bounds = parameter.minimum.zip(parameter.maximum);
        return Ok((
            CustomTarget::NodeParameter {
                parameter: parameter.name,
                key,
            },
            bounds,
            Some(parameter.kind),
        ));
    }
    let name = target.strip_prefix("setting:").ok_or_else(unknown)?;
    let key = SettingKey::new(name).map_err(|_| unknown())?;
    check_allowlisted(registry, &key, false)?;
    Ok((CustomTarget::Setting(key), None, None))
}

fn check_allowlisted(
    registry: &Registry,
    key: &SettingKey,
    node: bool,
) -> Result<(), CustomControlError> {
    let descriptor = registry
        .get(key)
        .ok_or_else(|| CustomControlError::UnknownTarget {
            target: key.as_str().to_owned(),
        })?;
    if descriptor.scope() != SettingScope::P {
        return Err(CustomControlError::PolicyTarget {
            key: key.as_str().to_owned(),
            scope: descriptor.scope(),
        });
    }
    let name = key.as_str();
    let core_visual = node || CONTROL_SPECS.iter().any(|spec| spec.key == name);
    let policy_free = descriptor.phase() != SettingPhase::Later
        && planning_state(name).is_none()
        && separate_action(name).is_none()
        && !matches!(
            descriptor.semantic_validator(),
            SemanticValidator::MustBeTrue | SemanticValidator::MustBeFalse
        );
    if core_visual && policy_free {
        Ok(())
    } else {
        Err(CustomControlError::NotAllowlisted {
            key: name.to_owned(),
        })
    }
}

/// Intersects the descriptor's bounds with the registry range and the node range.
fn intersect(
    descriptor: &SceneControlDescriptor,
    registry: (f64, f64),
    node: Option<(f64, f64)>,
) -> Result<(f64, f64), CustomControlError> {
    if let (Some(min), Some(max)) = (descriptor.min, descriptor.max)
        && min > max
    {
        return Err(CustomControlError::InvertedBounds { min, max });
    }
    let mut lo = registry.0;
    let mut hi = registry.1;
    if let Some((node_lo, node_hi)) = node {
        lo = lo.max(node_lo);
        hi = hi.min(node_hi);
    }
    if let Some(min) = descriptor.min {
        lo = lo.max(min);
    }
    if let Some(max) = descriptor.max {
        hi = hi.min(max);
    }
    if lo >= hi {
        return Err(CustomControlError::EmptyIntersection { min: lo, max: hi });
    }
    Ok((lo, hi))
}

fn parse_default(input: &ControlInput, text: &str) -> Result<SettingValue, CustomControlError> {
    let text = text.trim();
    match input {
        ControlInput::IntegerSlider { .. } | ControlInput::NumberSlider { .. } => {
            parse_numeric_entry(input, text).map_err(|_| CustomControlError::InvalidDefault)
        }
        ControlInput::Toggle => match text {
            "true" => Ok(SettingValue::Boolean(true)),
            "false" => Ok(SettingValue::Boolean(false)),
            _ => Err(CustomControlError::InvalidDefault),
        },
        ControlInput::Choice { values } => values
            .iter()
            .find(|value| value.as_str() == text)
            .map(SettingValue::text)
            .ok_or(CustomControlError::InvalidDefault),
        ControlInput::Text { .. } => Err(CustomControlError::InvalidDefault),
    }
}

fn within(input: &ControlInput, value: &SettingValue) -> bool {
    match (input, value) {
        (ControlInput::IntegerSlider { min, max }, SettingValue::Integer(value)) => {
            min <= value && value <= max
        }
        (ControlInput::NumberSlider { min, max }, SettingValue::Number(value)) => {
            value.is_finite() && *min <= *value && *value <= *max
        }
        (ControlInput::Toggle, SettingValue::Boolean(_)) => true,
        (ControlInput::Choice { values }, SettingValue::Text(text)) => {
            values.iter().any(|value| value.as_str() == &**text)
        }
        _ => false,
    }
}

/// Outcome of validating every descriptor a scene declares. Valid descriptors are kept; each
/// rejected one is reported by its index with a structured error.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneControls {
    pub accepted: Vec<ValidatedDescriptor>,
    pub rejected: Vec<(usize, CustomControlError)>,
}

/// Validates a scene's descriptors. More than [`MAX_SCENE_CONTROLS`] rejects the whole set.
#[must_use]
pub fn validate_scene_controls(
    registry: &Registry,
    descriptors: &[SceneControlDescriptor],
) -> SceneControls {
    if descriptors.len() > MAX_SCENE_CONTROLS {
        return SceneControls {
            accepted: Vec::new(),
            rejected: vec![(MAX_SCENE_CONTROLS, CustomControlError::TooManyControls)],
        };
    }
    let mut controls = SceneControls::default();
    let mut targets = BTreeSet::new();
    for (index, descriptor) in descriptors.iter().enumerate() {
        match validate_descriptor(registry, descriptor) {
            Ok(valid) => {
                let key = valid.target.key().as_str().to_owned();
                if targets.insert(key.clone()) {
                    controls.accepted.push(valid);
                } else {
                    controls
                        .rejected
                        .push((index, CustomControlError::DuplicateTarget { key }));
                }
            }
            Err(error) => controls.rejected.push((index, error)),
        }
    }
    controls
}

/// A scene-defined control ready for rendering with the same semantics as an ordinary control.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomControl {
    pub label: String,
    pub group: String,
    pub help: String,
    pub target: CustomTarget,
    pub unit: Unit,
    pub input: ControlInput,
    pub step: Option<f64>,
    pub default: SettingValue,
    pub requested: SettingValue,
    pub effective: SettingValue,
    pub explanation: EffectiveExplanation,
    pub availability: Availability,
}

impl CustomControl {
    /// The settings key this control edits.
    #[must_use]
    pub const fn key(&self) -> &SettingKey {
        self.target.key()
    }

    /// Inclusive numeric bounds (the intersected range) for sliders.
    #[must_use]
    pub fn bounds(&self) -> Option<(f64, f64)> {
        #[allow(clippy::cast_precision_loss)]
        match self.input {
            ControlInput::IntegerSlider { min, max } => Some((min as f64, max as f64)),
            ControlInput::NumberSlider { min, max } => Some((min, max)),
            _ => None,
        }
    }

    /// Default marker: whether the requested value equals the descriptor default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.requested == self.default
    }

    /// The value a reset button writes into the draft.
    #[must_use]
    pub fn reset_value(&self) -> SettingValue {
        self.default.clone()
    }

    /// Whether the requested value (from a lower layer) lies outside this control's range. The
    /// slider then shows the nearest bound, and the explanation says so; nothing is rewritten.
    #[must_use]
    pub fn requested_outside_range(&self) -> bool {
        self.bounds().is_some() && !within(&self.input, &self.requested)
    }

    /// Typed numeric alternative, enforcing the intersected bounds.
    pub fn parse_entry(&self, text: &str) -> Result<SettingValue, EntryError> {
        parse_numeric_entry(&self.input, text)
    }

    /// The value a slider key moves to, using the descriptor step and intersected bounds. A
    /// requested value outside the range moves from the nearest bound.
    #[must_use]
    pub fn keyboard_value(&self, key: SliderKey) -> Option<SettingValue> {
        let current = clamp_to(&self.input, &self.requested);
        keyboard_value(&self.input, &current, self.step?, key)
    }

    /// The plain-language explanation shown beside the control.
    #[must_use]
    pub fn explain(&self) -> String {
        let mut text = self.explanation.to_string();
        if self.requested_outside_range() {
            text.push_str(" The requested value is outside this scene control's range.");
        }
        text
    }

    /// Stages `value` as an ordinary draft edit of the mapped key, after checking it against the
    /// intersected bounds. Returns `None` for an unavailable control or an out-of-range value.
    #[must_use]
    pub fn edit(&self, value: SettingValue) -> Option<EditorAction> {
        (self.availability == Availability::Enabled && within(&self.input, &value)).then(|| {
            EditorAction::Edit {
                key: self.key().as_str().to_owned(),
                value,
            }
        })
    }

    /// Stages the descriptor default as a draft edit.
    #[must_use]
    pub fn reset(&self) -> Option<EditorAction> {
        self.edit(self.reset_value())
    }
}

fn clamp_to(input: &ControlInput, value: &SettingValue) -> SettingValue {
    match (input, value) {
        (ControlInput::IntegerSlider { min, max }, SettingValue::Integer(value)) => {
            SettingValue::Integer((*value).clamp(*min, *max))
        }
        (ControlInput::NumberSlider { min, max }, SettingValue::Number(value)) => {
            SettingValue::Number(value.clamp(*min, *max))
        }
        _ => value.clone(),
    }
}

/// Binds validated descriptors to an effective snapshot. Descriptors whose key is missing from the
/// snapshot (a different registry) are skipped.
#[must_use]
pub fn build_custom_controls(
    registry: &Registry,
    effective: &EffectiveSettings,
    source: SourceKind,
    capabilities: &BTreeSet<String>,
    descriptors: &[ValidatedDescriptor],
) -> Vec<CustomControl> {
    descriptors
        .iter()
        .filter_map(|valid| {
            let key = valid.target.key();
            let setting = registry.get(key)?;
            let resolved = effective.get(key)?;
            let spec = control_spec(key.as_str());
            let applicability = spec.map_or(Applicability::AllSources, |spec| spec.applicability);
            Some(CustomControl {
                label: valid.label.clone(),
                group: valid.group.clone(),
                help: valid.help.clone(),
                target: valid.target.clone(),
                unit: spec.map_or(Unit::None, |spec| spec.unit),
                input: valid.input.clone(),
                step: valid.step,
                default: valid.default.clone(),
                requested: resolved.requested().clone(),
                effective: resolved.effective().clone(),
                explanation: explanation_for(resolved),
                availability: availability_for(
                    setting,
                    resolved,
                    applicability,
                    source,
                    capabilities,
                ),
            })
        })
        .collect()
}
