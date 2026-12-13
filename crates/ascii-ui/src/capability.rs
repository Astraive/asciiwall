//! Host capability facts as the controls see them.
//!
//! The desktop application translates each platform capability record
//! (`ascii_platform::CapabilityRecord` plus its consent status) into one
//! [`CapabilityFact`]. Features are named with the same identifiers that
//! setting descriptors declare (`pointer-position`, `battery-state`, ...), so a
//! control can name the exact missing feature, its confidence and its scope.
//! A feature with no fact is [`CapabilityState::Unknown`], never available.

use std::collections::BTreeMap;

use ascii_core::MonitorId;

/// Maximum capability facts accepted from a host snapshot.
pub const MAX_CAPABILITY_FACTS: usize = 32;
/// Maximum length in bytes of a feature identifier.
pub const MAX_FEATURE_BYTES: usize = 64;

/// Availability of one host feature. Not a boolean: unknown, denied and
/// unsupported stay distinct because they lead to different user actions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilityState {
    /// The host has not established this feature's state.
    Unknown,
    /// Usable within the fact's scope.
    Available,
    /// Supported, but an explicit permission grant is needed first.
    PermissionRequired,
    /// The user or OS denied or revoked permission.
    Denied,
    /// This host or session does not implement the feature; asking cannot help.
    Unsupported,
    /// Temporarily or otherwise unavailable for a non-permission reason.
    Unavailable,
}

impl CapabilityState {
    /// Short user-facing label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "not yet known",
            Self::Available => "available",
            Self::PermissionRequired => "needs your permission",
            Self::Denied => "permission denied",
            Self::Unsupported => "not supported on this system",
            Self::Unavailable => "currently unavailable",
        }
    }

    /// Whether an explicit grant flow can make the feature available. Denied,
    /// unsupported and unknown features are never re-prompted from the app.
    #[must_use]
    pub const fn grant_supported(self) -> bool {
        matches!(self, Self::PermissionRequired)
    }
}

/// Evidence quality for a fact.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum CapabilityConfidence {
    Unknown,
    Low,
    Medium,
    High,
}

impl CapabilityConfidence {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown confidence",
            Self::Low => "low confidence",
            Self::Medium => "medium confidence",
            Self::High => "high confidence",
        }
    }
}

/// Where a fact applies. Output scope uses the local runtime monitor identity
/// and is never written into portable data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilityScope {
    Host,
    Session,
    Desktop,
    AllOutputs,
    Output(MonitorId),
}

impl CapabilityScope {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Host => "this application",
            Self::Session => "this user session",
            Self::Desktop => "the whole desktop",
            Self::AllOutputs => "all displays",
            Self::Output(_) => "one display",
        }
    }
}

/// One host capability fact for a named feature.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapabilityFact {
    feature: String,
    state: CapabilityState,
    confidence: CapabilityConfidence,
    scope: CapabilityScope,
}

impl CapabilityFact {
    /// Builds a fact; `None` when the feature identifier is empty, longer than
    /// [`MAX_FEATURE_BYTES`] or contains characters outside `[a-z0-9.-]`.
    #[must_use]
    pub fn new(
        feature: &str,
        state: CapabilityState,
        confidence: CapabilityConfidence,
        scope: CapabilityScope,
    ) -> Option<Self> {
        valid_feature(feature).then(|| Self {
            feature: feature.to_owned(),
            state,
            confidence,
            scope,
        })
    }

    /// The fact reported for a feature the host never described.
    #[must_use]
    pub fn unknown(feature: &str) -> Self {
        Self {
            feature: feature.to_owned(),
            state: CapabilityState::Unknown,
            confidence: CapabilityConfidence::Unknown,
            scope: CapabilityScope::Host,
        }
    }

    #[must_use]
    pub fn feature(&self) -> &str {
        &self.feature
    }

    #[must_use]
    pub const fn state(&self) -> CapabilityState {
        self.state
    }

    #[must_use]
    pub const fn confidence(&self) -> CapabilityConfidence {
        self.confidence
    }

    #[must_use]
    pub const fn scope(&self) -> CapabilityScope {
        self.scope
    }

    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self.state, CapabilityState::Available)
    }

    /// One-line explanation naming the exact feature, state, confidence and scope.
    #[must_use]
    pub fn explain(&self) -> String {
        format!(
            "`{}` is {} for {} ({})",
            self.feature,
            self.state.label(),
            self.scope.label(),
            self.confidence.label()
        )
    }
}

/// The host's capability facts, bounded and keyed by feature.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostCapabilities {
    facts: BTreeMap<String, CapabilityFact>,
}

/// More than [`MAX_CAPABILITY_FACTS`] distinct features were offered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TooManyFacts;

impl HostCapabilities {
    /// Records or replaces the fact for its feature.
    pub fn insert(&mut self, fact: CapabilityFact) -> Result<(), TooManyFacts> {
        if !self.facts.contains_key(&fact.feature) && self.facts.len() >= MAX_CAPABILITY_FACTS {
            return Err(TooManyFacts);
        }
        self.facts.insert(fact.feature.clone(), fact);
        Ok(())
    }

    /// The fact for `feature`, or an explicit unknown fact.
    #[must_use]
    pub fn fact(&self, feature: &str) -> CapabilityFact {
        self.facts
            .get(feature)
            .cloned()
            .unwrap_or_else(|| CapabilityFact::unknown(feature))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.facts.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }
}

fn valid_feature(feature: &str) -> bool {
    !feature.is_empty()
        && feature.len() <= MAX_FEATURE_BYTES
        && feature
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte))
}
