//! Editor control catalog: basic/advanced grouping, typed numeric entry, units, bounds, reset
//! markers, effective-value explanations and source-kind applicability.
//!
//! The catalog never invents a second settings model. Bounds, defaults and types come from the
//! `ascii-config` descriptors, and requested/effective values come from the shared resolver
//! ([`ascii_config::resolve_settings`]), so a control always shows what the engine will use.

use std::collections::BTreeSet;
use std::fmt;

use ascii_config::{
    ConstraintReason, EffectiveSettings, Registry, ResolvedValue, SettingDescriptor, SettingSource,
    SettingType, SettingValue,
};

/// Which panel a control belongs to.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ControlTier {
    /// Source, preset, colors, character density, speed and Apply.
    Basic,
    /// Sampling, calibrated density, matcher weights, dithering, temporal stability, alpha,
    /// font metrics, reaction forces/radii, transitions and supported node properties.
    Advanced,
}

/// Functional grouping used to lay out controls and their help.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ControlGroup {
    Source,
    Preset,
    Colors,
    Density,
    Speed,
    Sampling,
    CalibratedDensity,
    MatcherWeights,
    Dithering,
    TemporalStability,
    Alpha,
    FontMetrics,
    Reaction,
    Transitions,
    NodeProperties,
}

/// Display unit for a control value.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Unit {
    /// Unitless scalar or enumeration.
    None,
    /// Number of character cells.
    Cells,
    /// Device-independent font pixels.
    Pixels,
    Milliseconds,
    /// Multiplier relative to normal (`1.0` = unchanged).
    Multiplier,
    /// Fraction in `0..=1` or relative weight.
    Ratio,
    /// A count of items.
    Count,
    Hertz,
}

impl Unit {
    /// Short label rendered beside a numeric entry.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Cells => "cells",
            Self::Pixels => "px",
            Self::Milliseconds => "ms",
            Self::Multiplier => "x",
            Self::Ratio => "ratio",
            Self::Count => "count",
            Self::Hertz => "Hz",
        }
    }
}

/// Which source representations a control can affect.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Applicability {
    /// Shared styling, timing or presentation; valid for every source kind.
    AllSources,
    /// Raster-to-character conversion stage only.
    ConversionOnly,
}

/// The representation of the current source.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SourceKind {
    /// Image or decoded video converted to characters by the conversion engine.
    Raster,
    /// Pre-baked character video: glyph choices are fixed in the package.
    BakedVideo,
    /// A direct procedural character generator: no raster conversion runs.
    Procedural,
}

impl SourceKind {
    /// Whether the raster-to-character conversion stage runs for this source.
    #[must_use]
    pub const fn runs_conversion(self) -> bool {
        matches!(self, Self::Raster)
    }
}

/// Static catalog entry for one settings-backed control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ControlSpec {
    pub key: &'static str,
    pub tier: ControlTier,
    pub group: ControlGroup,
    pub unit: Unit,
    pub applicability: Applicability,
    pub help: &'static str,
}

const fn spec(
    key: &'static str,
    tier: ControlTier,
    group: ControlGroup,
    unit: Unit,
    applicability: Applicability,
    help: &'static str,
) -> ControlSpec {
    ControlSpec {
        key,
        tier,
        group,
        unit,
        applicability,
        help,
    }
}

use Applicability::{AllSources, ConversionOnly};
use ControlGroup as G;
use ControlTier::{Advanced, Basic};

/// Every settings-backed editor control, in panel order.
pub const CONTROL_SPECS: &[ControlSpec] = &[
    spec(
        "color.mode",
        Basic,
        G::Colors,
        Unit::None,
        AllSources,
        "How cell colors are chosen: fixed monochrome colors or engine palette modes.",
    ),
    spec(
        "color.foreground",
        Basic,
        G::Colors,
        Unit::None,
        AllSources,
        "Glyph color as #rrggbbaa. Must stay distinguishable from the background.",
    ),
    spec(
        "color.background",
        Basic,
        G::Colors,
        Unit::None,
        AllSources,
        "Cell background color as #rrggbbaa.",
    ),
    spec(
        "grid.columns",
        Basic,
        G::Density,
        Unit::Cells,
        AllSources,
        "Character density: how many columns span the output. Rows follow the source and cell aspect.",
    ),
    spec(
        "playback.speed",
        Basic,
        G::Speed,
        Unit::Multiplier,
        AllSources,
        "Playback and scene speed relative to normal time.",
    ),
    spec(
        "conversion.sample",
        Advanced,
        G::Sampling,
        Unit::None,
        ConversionOnly,
        "How source pixels are integrated under each cell before glyph matching.",
    ),
    spec(
        "grid.fit",
        Advanced,
        G::Sampling,
        Unit::None,
        ConversionOnly,
        "Whether the source is letterboxed (contain), cropped (cover) or stretched to the grid.",
    ),
    spec(
        "charset.mode",
        Advanced,
        G::CalibratedDensity,
        Unit::None,
        ConversionOnly,
        "Glyph repertoire whose measured coverage calibrates the density ramp.",
    ),
    spec(
        "charset.invert",
        Advanced,
        G::CalibratedDensity,
        Unit::None,
        ConversionOnly,
        "Reverse the calibrated density ramp for light-on-dark or dark-on-light output.",
    ),
    spec(
        "conversion.matcher",
        Advanced,
        G::MatcherWeights,
        Unit::None,
        ConversionOnly,
        "Density matches mean coverage; structural reranks candidates by glyph shape.",
    ),
    spec(
        "conversion.tone-weight",
        Advanced,
        G::MatcherWeights,
        Unit::Ratio,
        ConversionOnly,
        "Structural matcher weight for tone agreement. At least one weight must be positive.",
    ),
    spec(
        "conversion.shape-weight",
        Advanced,
        G::MatcherWeights,
        Unit::Ratio,
        ConversionOnly,
        "Structural matcher weight for glyph shape agreement.",
    ),
    spec(
        "conversion.candidate-count",
        Advanced,
        G::MatcherWeights,
        Unit::Count,
        ConversionOnly,
        "How many density candidates the structural matcher reranks per cell.",
    ),
    spec(
        "conversion.edge-strength",
        Advanced,
        G::MatcherWeights,
        Unit::Ratio,
        ConversionOnly,
        "How strongly source edges influence structural matching.",
    ),
    spec(
        "conversion.dither",
        Advanced,
        G::Dithering,
        Unit::None,
        ConversionOnly,
        "Density-coverage quantization. Not combined with structural matching or palette fitting.",
    ),
    spec(
        "conversion.dither-strength",
        Advanced,
        G::Dithering,
        Unit::Ratio,
        ConversionOnly,
        "How far dithering may perturb each cell's target coverage.",
    ),
    spec(
        "conversion.temporal-stability",
        Advanced,
        G::TemporalStability,
        Unit::Ratio,
        ConversionOnly,
        "Hysteresis that keeps a cell's glyph unless the new match is clearly better.",
    ),
    spec(
        "conversion.alpha",
        Advanced,
        G::Alpha,
        Unit::None,
        ConversionOnly,
        "How transparent source pixels are treated before matching.",
    ),
    spec(
        "color.opacity",
        Advanced,
        G::Alpha,
        Unit::Ratio,
        AllSources,
        "Overall wallpaper layer opacity.",
    ),
    spec(
        "font.pixel-size",
        Advanced,
        G::FontMetrics,
        Unit::Pixels,
        AllSources,
        "Rasterized glyph size; with spacing it sets the cell size.",
    ),
    spec(
        "font.line-spacing",
        Advanced,
        G::FontMetrics,
        Unit::Multiplier,
        AllSources,
        "Cell height relative to the font's line height.",
    ),
    spec(
        "font.letter-spacing",
        Advanced,
        G::FontMetrics,
        Unit::Pixels,
        AllSources,
        "Extra horizontal space added to every cell.",
    ),
    spec(
        "grid.cell-aspect",
        Advanced,
        G::FontMetrics,
        Unit::Ratio,
        AllSources,
        "Cell width/height override; 0 uses the measured font metrics.",
    ),
    spec(
        "interaction.pointer.strength",
        Advanced,
        G::Reaction,
        Unit::Multiplier,
        AllSources,
        "Force applied around the pointer. Needs approved pointer position on the desktop.",
    ),
    spec(
        "interaction.pointer.radius-cells",
        Advanced,
        G::Reaction,
        Unit::Cells,
        AllSources,
        "Radius of the pointer reaction.",
    ),
    spec(
        "interaction.click.strength",
        Advanced,
        G::Reaction,
        Unit::Multiplier,
        AllSources,
        "Impulse applied by a click. Needs approved pointer buttons on the desktop.",
    ),
    spec(
        "interaction.click.radius-cells",
        Advanced,
        G::Reaction,
        Unit::Cells,
        AllSources,
        "Radius of the click impulse.",
    ),
    spec(
        "interaction.window.strength",
        Advanced,
        G::Reaction,
        Unit::Multiplier,
        AllSources,
        "Force pushing content away from windows. Needs approved window rectangles on the desktop.",
    ),
    spec(
        "interaction.window.margin-cells",
        Advanced,
        G::Reaction,
        Unit::Cells,
        AllSources,
        "Clearance kept around window rectangles.",
    ),
    spec(
        "transition.in",
        Advanced,
        G::Transitions,
        Unit::None,
        AllSources,
        "Transition used when this wallpaper appears.",
    ),
    spec(
        "transition.out",
        Advanced,
        G::Transitions,
        Unit::None,
        AllSources,
        "Transition used when this wallpaper is replaced.",
    ),
    spec(
        "transition.duration-ms",
        Advanced,
        G::Transitions,
        Unit::Milliseconds,
        AllSources,
        "Length of the in/out transitions.",
    ),
    spec(
        "transition.easing",
        Advanced,
        G::Transitions,
        Unit::None,
        AllSources,
        "Timing curve of the transitions.",
    ),
    spec(
        "scene.seed",
        Advanced,
        G::NodeProperties,
        Unit::None,
        AllSources,
        "Deterministic seed shared by scene nodes, dithering phase and comparisons.",
    ),
    spec(
        "scene.time-scale",
        Advanced,
        G::NodeProperties,
        Unit::Multiplier,
        AllSources,
        "Scene node simulation speed relative to playback time.",
    ),
    spec(
        "scene.max-particles",
        Advanced,
        G::NodeProperties,
        Unit::Count,
        AllSources,
        "Upper bound on particles a scene node may simulate.",
    ),
    spec(
        "scene.simulation-hz",
        Advanced,
        G::NodeProperties,
        Unit::Hertz,
        AllSources,
        "Fixed simulation step rate for scene nodes.",
    ),
];

/// Looks up the static catalog entry for a key.
#[must_use]
pub fn control_spec(key: &str) -> Option<&'static ControlSpec> {
    CONTROL_SPECS.iter().find(|spec| spec.key == key)
}

/// One item of the basic panel, in display order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BasicItem {
    /// Source picker (not a setting value).
    SourcePicker,
    /// Preset picker (not a setting value).
    PresetPicker,
    /// A settings-backed control from [`CONTROL_SPECS`].
    Control(&'static str),
    /// Validate, prepare and commit the draft to the selected output.
    Apply,
}

/// The basic panel: source, preset, colors, density, speed and Apply.
#[must_use]
pub fn basic_panel() -> Vec<BasicItem> {
    let mut items = vec![BasicItem::SourcePicker, BasicItem::PresetPicker];
    items.extend(
        CONTROL_SPECS
            .iter()
            .filter(|spec| spec.tier == Basic)
            .map(|spec| BasicItem::Control(spec.key)),
    );
    items.push(BasicItem::Apply);
    items
}

/// The editor's registry: every descriptor family the catalog draws from, plus preview policy.
pub fn editor_registry() -> Result<Registry, CatalogError> {
    let mut descriptors: Vec<SettingDescriptor> = Vec::new();
    descriptors.extend(ascii_config::conversion_descriptors().map_err(|_| CatalogError::Registry)?);
    descriptors.extend(ascii_config::grid_font_descriptors().map_err(|_| CatalogError::Registry)?);
    descriptors.extend(ascii_config::interaction_descriptors());
    descriptors.extend(ascii_config::playback_scene::descriptors());
    descriptors.extend(ascii_config::effects_descriptors().map_err(|_| CatalogError::Registry)?);
    descriptors.extend(ascii_config::ui_descriptors());
    Registry::new(descriptors).map_err(|_| CatalogError::Registry)
}

/// The catalog could not be assembled from the registry and effective snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CatalogError {
    /// Descriptor families failed validation or collided.
    Registry,
    /// A catalog key has no registry descriptor.
    UnknownKey(&'static str),
    /// The effective snapshot does not contain a catalog key.
    Unresolved(&'static str),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Registry => formatter.write_str("editor setting descriptors are invalid"),
            Self::UnknownKey(key) => write!(formatter, "control {key} has no descriptor"),
            Self::Unresolved(key) => write!(formatter, "control {key} was not resolved"),
        }
    }
}

impl std::error::Error for CatalogError {}

/// How a control is edited.
#[derive(Clone, Debug, PartialEq)]
pub enum ControlInput {
    /// Integer slider with a typed numeric entry alternative.
    IntegerSlider {
        min: i64,
        max: i64,
    },
    /// Real-valued slider with a typed numeric entry alternative.
    NumberSlider {
        min: f64,
        max: f64,
    },
    Toggle,
    Choice {
        values: Vec<String>,
    },
    Text {
        max_chars: usize,
    },
}

impl ControlInput {
    /// Whether the control is a slider (and therefore must offer typed numeric entry).
    #[must_use]
    pub const fn is_slider(&self) -> bool {
        matches!(self, Self::IntegerSlider { .. } | Self::NumberSlider { .. })
    }
}

/// Why a control cannot currently be edited, or why it has no effect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Availability {
    Enabled,
    /// A capability or policy blocks editing; help text is still shown.
    Disabled {
        reason: String,
    },
    /// The control is conversion-only and the source does not run conversion.
    NotApplicable {
        reason: String,
    },
}

/// Why the effective value is what it is.
#[derive(Clone, Debug, PartialEq)]
pub enum EffectiveExplanation {
    /// No layer requested a value; the descriptor default applies.
    Default,
    /// A layer requested the value and it is used unchanged.
    Requested { source: SettingSource },
    /// Policy or capability changed the request.
    Constrained {
        source: Option<SettingSource>,
        reason: ConstraintReason,
        rule: Option<String>,
    },
}

impl fmt::Display for EffectiveExplanation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => formatter.write_str("Using the default."),
            Self::Requested { source } => write!(formatter, "Set by {source:?} settings."),
            Self::Constrained { reason, rule, .. } => {
                let reason = match reason {
                    ConstraintReason::CapabilityUnavailable => "a capability is unavailable",
                    ConstraintReason::ResourceLimit => "a resource limit applies",
                    ConstraintReason::AccessibilityPolicy => "an accessibility preference applies",
                    ConstraintReason::PowerPolicy => "a power policy applies",
                    ConstraintReason::SafetyPolicy => "a safety policy applies",
                };
                write!(formatter, "Effective value differs because {reason}")?;
                if let Some(rule) = rule {
                    write!(formatter, " (rule {rule})")?;
                }
                formatter.write_str(".")
            }
        }
    }
}

/// A fully described control ready for rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorControl {
    pub spec: ControlSpec,
    pub input: ControlInput,
    pub default: SettingValue,
    pub requested: SettingValue,
    pub effective: SettingValue,
    pub explanation: EffectiveExplanation,
    pub availability: Availability,
}

impl EditorControl {
    /// Help text; always present, including for disabled and inapplicable controls.
    #[must_use]
    pub const fn help(&self) -> &'static str {
        self.spec.help
    }

    #[must_use]
    pub const fn unit(&self) -> Unit {
        self.spec.unit
    }

    /// Inclusive numeric bounds for sliders.
    #[must_use]
    pub fn bounds(&self) -> Option<(f64, f64)> {
        #[allow(clippy::cast_precision_loss)]
        match self.input {
            ControlInput::IntegerSlider { min, max } => Some((min as f64, max as f64)),
            ControlInput::NumberSlider { min, max } => Some((min, max)),
            _ => None,
        }
    }

    /// Whether the requested value equals the descriptor default (the default marker).
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.requested == self.default
    }

    /// The value a reset button writes into the draft.
    #[must_use]
    pub fn reset_value(&self) -> SettingValue {
        self.default.clone()
    }

    /// Parses the typed numeric alternative of a slider, enforcing its bounds.
    pub fn parse_entry(&self, text: &str) -> Result<SettingValue, EntryError> {
        parse_numeric_entry(&self.input, text)
    }

    /// Default keyboard step: one unit for integer sliders, one hundredth of the range for real
    /// sliders. Non-slider controls have no step.
    #[must_use]
    pub fn step(&self) -> Option<f64> {
        default_step(&self.input)
    }

    /// The value a slider key moves the requested value to, clamped to the bounds. `None` for
    /// non-slider controls or a requested value of the wrong type.
    #[must_use]
    pub fn keyboard_value(&self, key: SliderKey) -> Option<SettingValue> {
        keyboard_value(&self.input, &self.requested, self.step()?, key)
    }
}

/// Keyboard semantics shared by every slider (ordinary and scene-defined): arrows move one step,
/// Page Up/Down move ten steps, Home/End jump to the bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SliderKey {
    Increase,
    Decrease,
    PageIncrease,
    PageDecrease,
    Home,
    End,
}

impl SliderKey {
    /// Maps a key name (`ArrowUp`, `ArrowRight`, `PageUp`, `Home`, ...) to a slider key.
    #[must_use]
    pub fn from_key(name: &str) -> Option<Self> {
        Some(match name {
            "ArrowUp" | "ArrowRight" => Self::Increase,
            "ArrowDown" | "ArrowLeft" => Self::Decrease,
            "PageUp" => Self::PageIncrease,
            "PageDown" => Self::PageDecrease,
            "Home" => Self::Home,
            "End" => Self::End,
            _ => return None,
        })
    }
}

/// Parses a typed numeric alternative against a slider input's inclusive bounds.
pub(crate) fn parse_numeric_entry(
    input: &ControlInput,
    text: &str,
) -> Result<SettingValue, EntryError> {
    let text = text.trim();
    match *input {
        ControlInput::IntegerSlider { min, max } => {
            let value: i64 = text.parse().map_err(|_| EntryError::NotANumber)?;
            if value < min || value > max {
                #[allow(clippy::cast_precision_loss)]
                return Err(EntryError::OutOfRange {
                    min: min as f64,
                    max: max as f64,
                });
            }
            Ok(SettingValue::Integer(value))
        }
        ControlInput::NumberSlider { min, max } => {
            let value: f64 = text.parse().map_err(|_| EntryError::NotANumber)?;
            if !value.is_finite() {
                return Err(EntryError::NotANumber);
            }
            if value < min || value > max {
                return Err(EntryError::OutOfRange { min, max });
            }
            SettingValue::number(value).map_err(|_| EntryError::NotANumber)
        }
        _ => Err(EntryError::NotNumeric),
    }
}

pub(crate) fn default_step(input: &ControlInput) -> Option<f64> {
    match *input {
        ControlInput::IntegerSlider { .. } => Some(1.0),
        ControlInput::NumberSlider { min, max } => Some((max - min) / 100.0),
        _ => None,
    }
}

/// Applies a slider key to `current`, clamping to the input's bounds.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "integer slider bounds and steps are validated integral values within i64"
)]
pub(crate) fn keyboard_value(
    input: &ControlInput,
    current: &SettingValue,
    step: f64,
    key: SliderKey,
) -> Option<SettingValue> {
    if !step.is_finite() || step <= 0.0 {
        return None;
    }
    let delta = match key {
        SliderKey::Increase => step,
        SliderKey::Decrease => -step,
        SliderKey::PageIncrease => step * 10.0,
        SliderKey::PageDecrease => -step * 10.0,
        SliderKey::Home | SliderKey::End => 0.0,
    };
    match (input, current) {
        (&ControlInput::IntegerSlider { min, max }, &SettingValue::Integer(value)) => {
            let next = match key {
                SliderKey::Home => min,
                SliderKey::End => max,
                _ => value.saturating_add(delta as i64),
            };
            Some(SettingValue::Integer(next.clamp(min, max)))
        }
        (&ControlInput::NumberSlider { min, max }, &SettingValue::Number(value)) => {
            let next = match key {
                SliderKey::Home => min,
                SliderKey::End => max,
                _ => value + delta,
            };
            SettingValue::number(next.clamp(min, max)).ok()
        }
        _ => None,
    }
}

/// A typed numeric entry was rejected.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EntryError {
    NotANumber,
    OutOfRange { min: f64, max: f64 },
    NotNumeric,
}

impl fmt::Display for EntryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotANumber => formatter.write_str("enter a finite number"),
            Self::OutOfRange { min, max } => write!(formatter, "enter a value from {min} to {max}"),
            Self::NotNumeric => formatter.write_str("this control does not take a number"),
        }
    }
}

impl std::error::Error for EntryError {}

/// Builds every control view for the given effective snapshot, source kind and host-approved
/// capabilities.
pub fn build_controls(
    registry: &Registry,
    effective: &EffectiveSettings,
    source: SourceKind,
    capabilities: &BTreeSet<String>,
) -> Result<Vec<EditorControl>, CatalogError> {
    CONTROL_SPECS
        .iter()
        .map(|spec| build_control(registry, effective, source, capabilities, *spec))
        .collect()
}

fn build_control(
    registry: &Registry,
    effective: &EffectiveSettings,
    source: SourceKind,
    capabilities: &BTreeSet<String>,
    spec: ControlSpec,
) -> Result<EditorControl, CatalogError> {
    let descriptor = registry
        .get_str(spec.key)
        .ok_or(CatalogError::UnknownKey(spec.key))?;
    let resolved = effective
        .get_str(spec.key)
        .ok_or(CatalogError::Unresolved(spec.key))?;
    let input = input_for(descriptor);
    let explanation = explanation_for(resolved);
    let availability = availability_for(
        descriptor,
        resolved,
        spec.applicability,
        source,
        capabilities,
    );
    Ok(EditorControl {
        spec,
        input,
        default: descriptor.default().clone(),
        requested: resolved.requested().clone(),
        effective: resolved.effective().clone(),
        explanation,
        availability,
    })
}

/// The input widget a registry descriptor's type maps to.
pub(crate) fn input_for(descriptor: &SettingDescriptor) -> ControlInput {
    match descriptor.value_type() {
        SettingType::Boolean => ControlInput::Toggle,
        SettingType::Integer { min, max } => ControlInput::IntegerSlider {
            min: *min,
            max: *max,
        },
        SettingType::Number { min, max } => ControlInput::NumberSlider {
            min: *min,
            max: *max,
        },
        SettingType::String { max_chars } => ControlInput::Text {
            max_chars: *max_chars,
        },
        SettingType::Enum { values } => ControlInput::Choice {
            values: values.iter().map(|value| value.to_string()).collect(),
        },
    }
}

/// Why the resolver produced this effective value.
pub(crate) fn explanation_for(resolved: &ResolvedValue) -> EffectiveExplanation {
    match (resolved.constraint_reason(), resolved.source()) {
        (Some(reason), source) => EffectiveExplanation::Constrained {
            source,
            reason,
            rule: resolved
                .constraint_rule()
                .map(|rule| rule.rule().to_owned()),
        },
        (None, Some(source)) => EffectiveExplanation::Requested { source },
        (None, None) => EffectiveExplanation::Default,
    }
}

/// Whether a control can be edited for this source kind and host-approved capability set.
pub(crate) fn availability_for(
    descriptor: &SettingDescriptor,
    resolved: &ResolvedValue,
    applicability: Applicability,
    source: SourceKind,
    capabilities: &BTreeSet<String>,
) -> Availability {
    if applicability == ConversionOnly && !source.runs_conversion() {
        Availability::NotApplicable {
            reason: match source {
                SourceKind::BakedVideo => "Baked video already contains its characters; conversion controls do not apply.".to_owned(),
                SourceKind::Procedural => "This procedural source generates characters directly; no raster conversion runs.".to_owned(),
                SourceKind::Raster => unreachable!("raster sources run conversion"),
            },
        }
    } else if let Some(capability) = descriptor
        .capability()
        .filter(|capability| !capabilities.contains(*capability))
    {
        Availability::Disabled {
            reason: format!("Requires the {capability} capability, which is not approved."),
        }
    } else if resolved.constraint_reason() == Some(ConstraintReason::CapabilityUnavailable) {
        Availability::Disabled {
            reason: resolved
                .constraint_rule()
                .and_then(|rule| rule.missing_capability())
                .map_or_else(
                    || "A required capability is unavailable.".to_owned(),
                    |capability| format!("Requires the {capability} capability."),
                ),
        }
    } else {
        Availability::Enabled
    }
}
