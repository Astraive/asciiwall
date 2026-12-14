//! Optional reactions: requested versus effective, with the exact missing capability (QA-124
//! EC-117).
//!
//! Pointer, click and window reactions are portable requests (`interaction.*.mode`). Whether one
//! runs live depends on a host capability (`pointer-position`, `pointer-buttons`,
//! `window-rectangles`). [`reaction_constraints`] turns missing capabilities into resolver
//! constraints whose effective fallback is `none`, so the request is kept and the shared resolver
//! reports the rule and capability. [`ReactionStatus`] is what the editor shows for each reaction:
//! the request and where it came from, what actually runs, and why they differ. Previews still
//! use synthetic input and Apply still saves the visual values, so an unsupported reaction never
//! blocks the wallpaper.

use ascii_config::{
    ConstraintReason, ConstraintRule, Constraints, EffectiveConstraint, EffectiveSettings,
    SettingKey, SettingValue,
};

use crate::accessibility::model::{AccessNode, ControlClass};
use crate::capability::{CapabilityFact, CapabilityState, HostCapabilities};
use crate::editor::SideEffect;
use crate::settings::ValueSource;

/// The optional live reactions.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Reaction {
    Pointer,
    Click,
    Window,
}

impl Reaction {
    pub const ALL: [Self; 3] = [Self::Pointer, Self::Click, Self::Window];

    /// The portable mode setting.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Pointer => "interaction.pointer.mode",
            Self::Click => "interaction.click.mode",
            Self::Window => "interaction.window.mode",
        }
    }

    /// The host capability live reaction needs.
    #[must_use]
    pub const fn feature(self) -> &'static str {
        match self {
            Self::Pointer => "pointer-position",
            Self::Click => "pointer-buttons",
            Self::Window => "window-rectangles",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pointer => "Pointer reaction",
            Self::Click => "Click reaction",
            Self::Window => "Window reaction",
        }
    }

    /// The resolver rule identifier used when the capability is missing.
    #[must_use]
    pub const fn rule(self) -> &'static str {
        match self {
            Self::Pointer => "uix.reaction.pointer-position",
            Self::Click => "uix.reaction.pointer-buttons",
            Self::Window => "uix.reaction.window-rectangles",
        }
    }
}

/// Adds a `none` fallback for every reaction whose capability is not available. Requests are
/// kept; the resolver marks the effective value with the rule and missing capability.
pub fn add_reaction_constraints(constraints: &mut Constraints, capabilities: &HostCapabilities) {
    for reaction in Reaction::ALL {
        if capabilities.fact(reaction.feature()).is_available() {
            continue;
        }
        let rule = ConstraintRule::new(reaction.rule(), Some(reaction.feature()))
            .expect("static rule identifiers are valid");
        constraints.set_with_rule(
            SettingKey::new(reaction.key()).expect("static key"),
            EffectiveConstraint::Unavailable {
                fallback: SettingValue::text("none"),
                reason: ConstraintReason::CapabilityUnavailable,
            },
            rule,
        );
    }
}

/// Constraints for missing reaction capabilities alone.
#[must_use]
pub fn reaction_constraints(capabilities: &HostCapabilities) -> Constraints {
    let mut constraints = Constraints::default();
    add_reaction_constraints(&mut constraints, capabilities);
    constraints
}

/// Whether a reaction runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Liveness {
    /// No reaction was requested.
    Off,
    /// Requested and running live.
    Live,
    /// Requested but held at its safe fallback because the capability is missing.
    Unavailable(CapabilityFact),
}

/// One reaction as the editor shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReactionStatus {
    pub reaction: Reaction,
    pub requested: String,
    pub effective: String,
    pub source: ValueSource,
    pub liveness: Liveness,
    /// Rule that changed the effective value, when one did.
    pub rule: Option<String>,
}

impl ReactionStatus {
    /// Builds the status from resolved settings and the host facts. `None` when the reaction
    /// key is not resolved.
    #[must_use]
    pub fn of(
        reaction: Reaction,
        effective: &EffectiveSettings,
        capabilities: &HostCapabilities,
    ) -> Option<Self> {
        let resolved = effective.get_str(reaction.key())?;
        let text = |value: &SettingValue| match value {
            SettingValue::Text(text) => text.to_string(),
            other => format!("{other:?}"),
        };
        let requested = text(resolved.requested());
        let effective_value = text(resolved.effective());
        let fact = capabilities.fact(reaction.feature());
        let liveness = if requested == "none" {
            Liveness::Off
        } else if fact.is_available() && effective_value == requested {
            Liveness::Live
        } else {
            Liveness::Unavailable(fact)
        };
        Some(Self {
            reaction,
            requested,
            effective: effective_value,
            source: ValueSource::from_layer(resolved.source()),
            liveness,
            rule: resolved
                .constraint_rule()
                .map(|rule| rule.rule().to_owned()),
        })
    }

    /// Whether requested and effective differ.
    #[must_use]
    pub fn differs(&self) -> bool {
        self.requested != self.effective
    }

    /// Short effective label, e.g. `Live`, `Off` or `Not running (needs pointer-position)`.
    #[must_use]
    pub fn effective_label(&self) -> String {
        match &self.liveness {
            Liveness::Off => "Off".to_owned(),
            Liveness::Live => format!("Live: {}", self.effective),
            Liveness::Unavailable(fact) => {
                format!("Not running (needs {})", fact.feature())
            }
        }
    }

    /// Full explanation with the request, source, effect and remedy.
    #[must_use]
    pub fn explanation(&self) -> String {
        match &self.liveness {
            Liveness::Off => format!("{}: off.", self.reaction.label()),
            Liveness::Live => format!(
                "{}: requested {} from {}; running live.",
                self.reaction.label(),
                self.requested,
                self.source.label()
            ),
            Liveness::Unavailable(fact) => {
                let remedy = match fact.state() {
                    CapabilityState::PermissionRequired => {
                        " You can allow it separately; nothing is observed until you do."
                    }
                    CapabilityState::Denied => {
                        " It stays off unless you change the permission in Settings."
                    }
                    _ => "",
                };
                format!(
                    "{}: requested {} from {}; effective {} because {}. Your request is kept, \
                     previews use synthetic input and Apply still saves the look.{remedy}",
                    self.reaction.label(),
                    self.requested,
                    self.source.label(),
                    self.effective,
                    fact.explain()
                )
            }
        }
    }

    /// The separate grant this reaction may offer, only when the host supports a grant.
    #[must_use]
    pub fn grant_offer(&self) -> Option<SideEffect> {
        match &self.liveness {
            Liveness::Unavailable(fact) if fact.state().grant_supported() => {
                Some(SideEffect::ObserverGrant {
                    feature: fact.feature().to_owned(),
                })
            }
            _ => None,
        }
    }

    /// Status node: requested and effective are both announced, never by colour alone.
    #[must_use]
    pub fn access_node(&self) -> AccessNode {
        let mut node = AccessNode::new(
            &format!("reaction.{:?}", self.reaction).to_lowercase(),
            ControlClass::Status,
            self.reaction.label(),
            0,
        )
        .with_value(&format!(
            "requested {}, {}",
            self.requested,
            self.effective_label()
        ));
        node.description = Some(self.explanation());
        node.color_coded = true;
        node.state_text = Some(self.effective_label());
        node
    }
}

/// Status of every reaction.
#[must_use]
pub fn reaction_statuses(
    effective: &EffectiveSettings,
    capabilities: &HostCapabilities,
) -> Vec<ReactionStatus> {
    Reaction::ALL
        .into_iter()
        .filter_map(|reaction| ReactionStatus::of(reaction, effective, capabilities))
        .collect()
}
