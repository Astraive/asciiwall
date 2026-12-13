//! Registry-driven typed settings control model (CFG-004, CFG-006, CFG-009).
//!
//! The model is toolkit-free: it turns descriptors, layered requests and the
//! resolved effective snapshot into plain data that any editor (the future
//! `ascii-ui` egui panels, a CLI inspector, an accessibility tree) can render.
//! Every control reports its kind and exact bounds, the source-owned default,
//! a reset affordance with the layer it would expose, requested versus
//! effective values with their provenance, persistence/export eligibility from
//! the descriptor scope, and an explicit reason when it is irrelevant or
//! unavailable. Building a control never alters a request.

use std::sync::Arc;

use crate::{
    model::{
        InvalidationClass, SettingDescriptor, SettingKey, SettingPhase, SettingScope, SettingType,
        SettingValue,
    },
    registry::Registry,
    resolve::{
        ConstraintReason, EffectiveSettings, ResolvedValue, SettingLayers, SettingSource,
        sources_for_scope,
    },
};

/// The editor widget family a descriptor maps to, with its exact bounds.
#[derive(Clone, Debug, PartialEq)]
pub enum ControlKind {
    Toggle,
    Integer { min: i64, max: i64 },
    Number { min: f64, max: f64 },
    Choice { options: Vec<Arc<str>> },
    Text { max_chars: usize },
}

/// What kind of source is being edited. Conversion, font and charset controls
/// shape raster-to-character output only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceRepresentation {
    /// A raster image (or frame sequence) converted to characters by the engine.
    RasterToCharacter,
    /// Video that was baked to characters ahead of time; glyphs are fixed.
    BakedVideo,
    /// A procedural scene that draws characters directly.
    ProceduralDirect,
}

/// Context the editor supplies when building controls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ControlContext {
    pub representation: SourceRepresentation,
}

/// Why a control cannot be edited right now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlAvailability {
    /// The control can be edited and its change is applied normally.
    Editable,
    /// The setting does not apply to the current source representation; its
    /// request is retained untouched.
    Irrelevant(IrrelevantReason),
    /// Policy or a missing capability overrides the request; the request is
    /// retained and the effective value differs.
    Constrained {
        reason: ConstraintReason,
        rule: Option<String>,
        missing_capability: Option<String>,
    },
    /// The setting is declared for a later phase and has no v1 behavior.
    NotInV1,
}

/// The explanation for an irrelevant control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IrrelevantReason {
    /// Baked video glyphs cannot be edited after baking.
    BakedVideoIsFixed,
    /// Procedural scenes draw characters directly with no conversion step.
    ProceduralSourceIsDirect,
}

impl IrrelevantReason {
    /// User-facing explanation.
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::BakedVideoIsFixed => {
                "This video was baked to characters ahead of time, so grid, font and glyph \
                 choices cannot change it. Your request is kept for raster sources."
            }
            Self::ProceduralSourceIsDirect => {
                "This procedural scene draws characters directly, so conversion, grid, font and \
                 glyph choices do not apply. Your request is kept for raster sources."
            }
        }
    }
}

/// Where the reset affordance would send the value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetTarget {
    /// No user override is stored: nothing to reset.
    NothingToReset,
    /// Removing the override exposes the next lower layer's request.
    Layer(SettingSource),
    /// Removing the override exposes the source-owned default.
    Default,
}

/// Domain facts a control must state so the user is never misled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlNote {
    /// Zero is a sentinel with the given meaning (derive, natural end, freeze).
    ZeroMeans(&'static str),
    /// Stretch distorts the image; it is an explicit choice.
    DistortsImage,
    /// The repertoire is Unicode, not ASCII, and is labelled as such.
    UnicodeRepertoire,
    /// Reserved: no behavior exists in v1, so the control is not operative.
    ReservedNonFunctional,
    /// Full diagnostics need a fresh export confirmation each time.
    FreshExportConfirmationRequired,
    /// Granting this needs explicit user consent and a platform capability.
    ConsentRequired { capability: Option<String> },
    /// The request is a ceiling that global policy may lower further.
    PolicyMayLower,
    /// Only meaningful with the named companion setting (cross-field bound).
    CompanionBound(&'static str),
    /// A requested rate or value is a ceiling, not a guarantee.
    CeilingNotGuarantee,
}

/// One fully described, typed settings control.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingControl {
    pub key: SettingKey,
    pub kind: ControlKind,
    /// Unit of the value (`px`, `ms`, `columns`, ...), when it has one.
    pub unit: Option<&'static str>,
    pub default: SettingValue,
    pub requested: SettingValue,
    pub effective: SettingValue,
    /// `None` means the source-owned default supplies the request.
    pub requested_source: Option<SettingSource>,
    /// Whether the effective value differs from the request.
    pub overridden: bool,
    pub availability: ControlAvailability,
    pub reset: ResetTarget,
    pub scope: SettingScope,
    /// True only for portable (`P`) settings: the only ones a package or
    /// export may carry.
    pub package_exportable: bool,
    /// True unless the setting is session-only (`S`).
    pub persisted_locally: bool,
    pub invalidation: InvalidationClass,
    pub capability: Option<String>,
    pub notes: Vec<ControlNote>,
}

impl SettingControl {
    /// Whether the editor should accept input for this control.
    #[must_use]
    pub fn is_editable(&self) -> bool {
        self.availability == ControlAvailability::Editable
    }

    /// Whether the reset button should be enabled.
    #[must_use]
    pub fn can_reset(&self) -> bool {
        !matches!(self.reset, ResetTarget::NothingToReset)
            && !matches!(self.availability, ControlAvailability::NotInV1)
    }

    /// Whether the request currently equals the source-owned default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.requested == self.default
    }
}

/// Builds the control for `key`, or `None` if the key is not registered or is
/// missing from `effective`.
#[must_use]
pub fn build_control(
    registry: &Registry,
    layers: &SettingLayers,
    effective: &EffectiveSettings,
    context: ControlContext,
    key: &SettingKey,
) -> Option<SettingControl> {
    let descriptor = registry.get(key)?;
    let resolved = effective.get(key)?;
    Some(control_for(descriptor, layers, resolved, context))
}

/// Builds a control for every registered setting, in key order.
#[must_use]
pub fn build_controls(
    registry: &Registry,
    layers: &SettingLayers,
    effective: &EffectiveSettings,
    context: ControlContext,
) -> Vec<SettingControl> {
    registry
        .descriptors()
        .filter_map(|descriptor| {
            let resolved = effective.get(descriptor.key())?;
            Some(control_for(descriptor, layers, resolved, context))
        })
        .collect()
}

fn control_for(
    descriptor: &SettingDescriptor,
    layers: &SettingLayers,
    resolved: &ResolvedValue,
    context: ControlContext,
) -> SettingControl {
    let key = descriptor.key().clone();
    let overridden = resolved.requested() != resolved.effective();
    let availability = availability(descriptor, resolved, context, overridden);
    let mut notes = notes_for(descriptor, resolved.requested());
    if overridden && !notes.contains(&ControlNote::PolicyMayLower) {
        notes.push(ControlNote::PolicyMayLower);
    }
    SettingControl {
        kind: kind_of(descriptor.value_type()),
        unit: unit_for(key.as_str()),
        default: descriptor.default().clone(),
        requested: resolved.requested().clone(),
        effective: resolved.effective().clone(),
        requested_source: resolved.source(),
        overridden,
        availability,
        reset: reset_target(descriptor, layers),
        scope: descriptor.scope(),
        package_exportable: descriptor.scope() == SettingScope::P,
        persisted_locally: descriptor.scope() != SettingScope::S,
        invalidation: descriptor.invalidation(),
        capability: descriptor.capability().map(str::to_owned),
        notes,
        key,
    }
}

fn kind_of(value_type: &SettingType) -> ControlKind {
    match value_type {
        SettingType::Boolean => ControlKind::Toggle,
        SettingType::Integer { min, max } => ControlKind::Integer {
            min: *min,
            max: *max,
        },
        SettingType::Number { min, max } => ControlKind::Number {
            min: *min,
            max: *max,
        },
        SettingType::String { max_chars } => ControlKind::Text {
            max_chars: *max_chars,
        },
        SettingType::Enum { values } => ControlKind::Choice {
            options: values.clone(),
        },
    }
}

fn availability(
    descriptor: &SettingDescriptor,
    resolved: &ResolvedValue,
    context: ControlContext,
    overridden: bool,
) -> ControlAvailability {
    if descriptor.phase() == SettingPhase::Later {
        return ControlAvailability::NotInV1;
    }
    if let Some(reason) = irrelevance(descriptor.key().as_str(), context.representation) {
        return ControlAvailability::Irrelevant(reason);
    }
    if overridden && let Some(reason) = resolved.constraint_reason() {
        return ControlAvailability::Constrained {
            reason,
            rule: resolved
                .constraint_rule()
                .map(|rule| rule.rule().to_owned()),
            missing_capability: resolved
                .constraint_rule()
                .and_then(|rule| rule.missing_capability())
                .map(str::to_owned),
        };
    }
    ControlAvailability::Editable
}

/// Conversion, grid, font and charset controls apply only to raster sources.
fn irrelevance(key: &str, representation: SourceRepresentation) -> Option<IrrelevantReason> {
    let conversion_shaped = ["grid.", "font.", "charset."]
        .iter()
        .any(|prefix| key.starts_with(prefix));
    if !conversion_shaped {
        return None;
    }
    match representation {
        SourceRepresentation::RasterToCharacter => None,
        SourceRepresentation::BakedVideo => Some(IrrelevantReason::BakedVideoIsFixed),
        SourceRepresentation::ProceduralDirect => Some(IrrelevantReason::ProceduralSourceIsDirect),
    }
}

/// Which layer would supply the value if the user's override were removed.
fn reset_target(descriptor: &SettingDescriptor, layers: &SettingLayers) -> ResetTarget {
    let order = sources_for_scope(descriptor.scope());
    let key = descriptor.key();
    let Some(top) = order
        .iter()
        .rposition(|source| layers.values(*source).contains_key(key))
    else {
        return ResetTarget::NothingToReset;
    };
    let user_override = matches!(
        order[top],
        SettingSource::Assignment | SettingSource::Application | SettingSource::Session
    );
    if !user_override {
        return ResetTarget::NothingToReset;
    }
    // Reset removes only the winning override, exposing the next layer down.
    order[..top]
        .iter()
        .rev()
        .find(|source| layers.values(**source).contains_key(key))
        .map_or(ResetTarget::Default, |source| ResetTarget::Layer(*source))
}

fn notes_for(descriptor: &SettingDescriptor, requested: &SettingValue) -> Vec<ControlNote> {
    use ControlNote::{
        CeilingNotGuarantee, CompanionBound, ConsentRequired, DistortsImage,
        FreshExportConfirmationRequired, PolicyMayLower, ReservedNonFunctional, UnicodeRepertoire,
        ZeroMeans,
    };
    let text = |value: &str| matches!(requested, SettingValue::Text(t) if t.as_ref() == value);
    let mut notes = Vec::new();
    match descriptor.key().as_str() {
        "grid.rows" => notes.push(ZeroMeans(
            "derive rows from the source aspect and cell metrics",
        )),
        "grid.cell-aspect" => {
            notes.push(ZeroMeans("use the font's measured advance and line height"))
        }
        "grid.fit" if text("stretch") => notes.push(DistortsImage),
        "charset.mode" if !text("ascii") => notes.push(UnicodeRepertoire),
        "playback.fps" | "ui.preview-fps" => notes.push(CeilingNotGuarantee),
        "playback.loop-end-ms" => {
            notes.push(ZeroMeans("loop to the natural end of the source"));
            notes.push(CompanionBound("playback.loop-start-ms"));
        }
        "playback.loop-start-ms" => notes.push(CompanionBound("playback.loop-end-ms")),
        "scene.time-scale" => notes.push(ZeroMeans(
            "freeze the simulation without changing the package",
        )),
        "scene.max-particles" | "scene.simulation-hz" => notes.push(PolicyMayLower),
        "privacy.crash-upload" => notes.push(ReservedNonFunctional),
        "privacy.diagnostics-detail" if text("explicit-full") => {
            notes.push(FreshExportConfirmationRequired);
        }
        key if key.starts_with("privacy.")
            && matches!(
                descriptor.value_type(),
                SettingType::Boolean | SettingType::Enum { .. }
            )
            && descriptor.capability().is_some() =>
        {
            notes.push(ConsentRequired {
                capability: descriptor.capability().map(str::to_owned),
            });
        }
        _ => {}
    }
    notes
}

/// Display unit for a registered key; `None` for unitless values.
#[must_use]
pub fn unit_for(key: &str) -> Option<&'static str> {
    Some(match key {
        "grid.columns" => "columns",
        "grid.rows" => "rows",
        "grid.padding-cells" => "cells",
        "grid.cell-aspect" => "width / height",
        "grid.anchor-x" | "grid.anchor-y" => "fraction",
        "font.pixel-size" => "px",
        "font.letter-spacing" => "logical px",
        "font.line-spacing" | "playback.speed" | "scene.time-scale" => "x",
        "playback.fps" | "ui.preview-fps" => "fps",
        "playback.loop-start-ms"
        | "playback.loop-end-ms"
        | "playback.loop-transition-ms"
        | "ui.preview-debounce-ms" => "ms",
        "scene.max-particles" => "particles",
        "scene.simulation-hz" => "Hz",
        _ => return None,
    })
}
