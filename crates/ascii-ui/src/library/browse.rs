//! Offline local library list, filters, details and the separately enabled catalog view
//! (UIX-004).
//!
//! The default Library page is built only from the local library index the controller loads
//! ([`LibraryCommand::LoadLocalIndex`]). Entering it never refreshes a catalog or reaches the
//! network. Favorites and last-use days are local metadata; there is no popularity ranking and
//! no telemetry.

use super::command::{ContentPin, LibraryCommand};
use super::{MAX_DETAIL_CHARS, MediaKind, bounded_text};

/// Signature state of a package's origin, as reported by the package service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OriginTrust {
    /// Signed by a key the local trust store accepts.
    Signed { signer: String },
    /// No acceptable signature. The bytes may still be intact: this is not an integrity error.
    Unverified,
}

/// Whether the stored bytes still match their recorded hash.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Integrity {
    Verified,
    /// The bytes no longer match the recorded hash. Never shown as "unverified origin".
    HashMismatch,
}

/// Whether the required live features of the content are available on this machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Compatibility {
    Supported,
    /// Required live features are unavailable. The content stays stored; Apply is blocked.
    RequiredFeaturesUnavailable {
        missing: Vec<String>,
        /// The service allows a static preview.
        static_preview: bool,
    },
}

/// Compatibility filter class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompatibilityClass {
    Supported,
    Blocked,
}

/// Motion level, ordered from calm to full motion.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum MotionLevel {
    Static,
    Subtle,
    Full,
}

impl MotionLevel {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Subtle => "subtle motion",
            Self::Full => "full motion",
        }
    }
}

/// How the content's bytes are held.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceMode {
    /// A package with editable portable sources.
    PortableSource,
    /// A package with baked output.
    Baked,
    /// A personal source that points at the user's original file. The library never owns or
    /// deletes that file.
    Reference,
    /// A personal source copied into managed storage.
    LocalCopy,
}

impl SourceMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PortableSource => "portable source",
            Self::Baked => "baked",
            Self::Reference => "reference to your original file",
            Self::LocalCopy => "managed local copy",
        }
    }

    /// Who owns the bytes behind the entry.
    #[must_use]
    pub const fn ownership(self) -> Ownership {
        match self {
            Self::Reference => Ownership::ReferencedOriginal,
            Self::PortableSource | Self::Baked | Self::LocalCopy => Ownership::ManagedCopy,
        }
    }
}

/// Who owns the bytes behind an entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ownership {
    /// App-managed immutable copy; only "Delete managed copy" removes it.
    ManagedCopy,
    /// The user's original file; nothing in the library deletes it.
    ReferencedOriginal,
}

/// Installation state of an entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallStatus {
    Installed,
    /// The managed tree or referenced original is absent. Never refetched automatically.
    SourceMissing,
}

/// An optional capability (for example pointer or window effects) and whether this machine
/// offers it. An unavailable optional capability never rejects the content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OptionalCapability {
    pub name: String,
    pub available: bool,
}

/// A manifest property and whether a local variant may change it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PropertyFact {
    pub key: String,
    pub customizable: bool,
}

/// Local-only use metadata. Never uploaded or ranked against other users.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LocalUse {
    pub favorite: bool,
    /// Coarse last-use day (days since the Unix epoch).
    pub last_used_day: Option<u32>,
}

/// One installed package or personal source, as reported by the library index and package
/// service. The model does not compute any of these facts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryItem {
    pub pin: ContentPin,
    pub name: String,
    pub authors: Vec<String>,
    pub claimed_license: String,
    pub attribution: Option<String>,
    pub kind: MediaKind,
    pub source_mode: SourceMode,
    pub tags: Vec<String>,
    pub required_features: Vec<String>,
    pub optional_capabilities: Vec<OptionalCapability>,
    pub size_bytes: u64,
    pub motion: MotionLevel,
    pub low_power_suitable: bool,
    pub trust: OriginTrust,
    pub integrity: Integrity,
    pub compatibility: Compatibility,
    pub install: InstallStatus,
    pub properties: Vec<PropertyFact>,
    pub local: LocalUse,
}

/// A distinct, separately announced state of an item. These are never folded together.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ItemState {
    /// Unsigned or unknown signer: origin is unverified, the bytes may be intact.
    UnverifiedOrigin,
    /// The bytes do not match their recorded hash.
    IntegrityError,
    /// Required live features are unavailable; Apply is blocked.
    RequiredFeatureBlocked { missing: Vec<String> },
    /// Optional effects are unavailable; the content still works without them.
    OptionalEffectUnavailable { effects: Vec<String> },
    /// The managed tree or referenced original is absent.
    SourceMissing,
}

impl ItemState {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::UnverifiedOrigin => {
                "Unverified origin: the package is not signed by a trusted key".to_owned()
            }
            Self::IntegrityError => {
                "Integrity error: the stored bytes do not match the recorded hash".to_owned()
            }
            Self::RequiredFeatureBlocked { missing } => format!(
                "Cannot run live here: requires {}",
                bounded_text(&missing.join(", "), MAX_DETAIL_CHARS)
            ),
            Self::OptionalEffectUnavailable { effects } => format!(
                "Optional effects unavailable: {}",
                bounded_text(&effects.join(", "), MAX_DETAIL_CHARS)
            ),
            Self::SourceMissing => "Source missing: locate or re-import it".to_owned(),
        }
    }
}

/// Whether Apply may start for an item. Apply is always a separate explicit step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApplyReadiness {
    Ready,
    Blocked { reason: String },
}

/// One labelled row of the details panel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DetailRow {
    pub label: &'static str,
    pub value: String,
}

fn list_or_none(values: &[String]) -> String {
    if values.is_empty() {
        "none".to_owned()
    } else {
        bounded_text(&values.join(", "), MAX_DETAIL_CHARS)
    }
}

impl LibraryItem {
    /// Who owns the bytes behind this entry.
    #[must_use]
    pub const fn ownership(&self) -> Ownership {
        self.source_mode.ownership()
    }

    /// Every separately announced state, in a stable order.
    #[must_use]
    pub fn states(&self) -> Vec<ItemState> {
        let mut states = Vec::new();
        if self.trust == OriginTrust::Unverified {
            states.push(ItemState::UnverifiedOrigin);
        }
        if self.integrity == Integrity::HashMismatch {
            states.push(ItemState::IntegrityError);
        }
        if let Compatibility::RequiredFeaturesUnavailable { missing, .. } = &self.compatibility {
            states.push(ItemState::RequiredFeatureBlocked {
                missing: missing.clone(),
            });
        }
        let unavailable: Vec<String> = self
            .optional_capabilities
            .iter()
            .filter(|capability| !capability.available)
            .map(|capability| capability.name.clone())
            .collect();
        if !unavailable.is_empty() {
            states.push(ItemState::OptionalEffectUnavailable {
                effects: unavailable,
            });
        }
        if self.install == InstallStatus::SourceMissing {
            states.push(ItemState::SourceMissing);
        }
        states
    }

    /// Why Apply is blocked, if it is. Optional effects never block Apply.
    #[must_use]
    pub fn apply_readiness(&self) -> ApplyReadiness {
        if self.integrity == Integrity::HashMismatch {
            return ApplyReadiness::Blocked {
                reason: ItemState::IntegrityError.message(),
            };
        }
        if self.install == InstallStatus::SourceMissing {
            return ApplyReadiness::Blocked {
                reason: ItemState::SourceMissing.message(),
            };
        }
        if let Compatibility::RequiredFeaturesUnavailable { missing, .. } = &self.compatibility {
            return ApplyReadiness::Blocked {
                reason: ItemState::RequiredFeatureBlocked {
                    missing: missing.clone(),
                }
                .message(),
            };
        }
        ApplyReadiness::Ready
    }

    /// The details panel, one row per specified field.
    #[must_use]
    pub fn details(&self) -> Vec<DetailRow> {
        let row = |label, value: String| DetailRow { label, value };
        let trust = match &self.trust {
            OriginTrust::Signed { signer } => {
                format!("signed by {}", bounded_text(signer, MAX_DETAIL_CHARS))
            }
            OriginTrust::Unverified => "unverified origin".to_owned(),
        };
        let integrity = match self.integrity {
            Integrity::Verified => "hash verified",
            Integrity::HashMismatch => "integrity error: hash mismatch",
        };
        let optional: Vec<String> = self
            .optional_capabilities
            .iter()
            .map(|capability| {
                let state = if capability.available {
                    "available"
                } else {
                    "unavailable"
                };
                format!("{} ({state})", capability.name)
            })
            .collect();
        let pick = |customizable: bool| -> Vec<String> {
            self.properties
                .iter()
                .filter(|property| property.customizable == customizable)
                .map(|property| property.key.clone())
                .collect()
        };
        let install = match self.install {
            InstallStatus::Installed => "installed",
            InstallStatus::SourceMissing => "source missing",
        };
        let compatibility = match &self.compatibility {
            Compatibility::Supported => "supported".to_owned(),
            Compatibility::RequiredFeaturesUnavailable {
                missing,
                static_preview,
            } => format!(
                "blocked: requires {}{}",
                list_or_none(missing),
                if *static_preview {
                    "; static preview available"
                } else {
                    ""
                }
            ),
        };
        vec![
            row("Name", bounded_text(&self.name, MAX_DETAIL_CHARS)),
            row("Authors", list_or_none(&self.authors)),
            row(
                "Claimed license",
                bounded_text(&self.claimed_license, MAX_DETAIL_CHARS),
            ),
            row(
                "Attribution",
                self.attribution
                    .as_deref()
                    .map_or_else(|| "none".to_owned(), |a| bounded_text(a, MAX_DETAIL_CHARS)),
            ),
            row("ID", self.pin.id.clone()),
            row("Version", self.pin.version.clone()),
            row("Hash", format!("sha256:{}", self.pin.sha256)),
            row("Origin", trust),
            row("Integrity", integrity.to_owned()),
            row("Kind", self.kind.label().to_owned()),
            row("Source mode", self.source_mode.label().to_owned()),
            row("Required features", list_or_none(&self.required_features)),
            row("Optional capabilities", list_or_none(&optional)),
            row("Compatibility", compatibility),
            row("Size", format!("{} bytes", self.size_bytes)),
            row("Install status", install.to_owned()),
            row("Customizable properties", list_or_none(&pick(true))),
            row("Baked properties", list_or_none(&pick(false))),
            row("Motion", self.motion.label().to_owned()),
            row(
                "Low power",
                if self.low_power_suitable {
                    "suitable"
                } else {
                    "not suitable"
                }
                .to_owned(),
            ),
        ]
    }
}

/// Library list order. There is deliberately no popularity or download-count order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LibrarySort {
    #[default]
    Name,
    /// Most recently used first; never-used items last. Uses local metadata only.
    RecentlyUsed,
}

/// Library filters. Every set field narrows the list.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LibraryFilter {
    /// Case-insensitive substring of name, ID or a tag.
    pub text: Option<String>,
    pub kind: Option<MediaKind>,
    /// All listed tags must be present (case-insensitive).
    pub tags: Vec<String>,
    /// Claimed license, case-insensitive exact match.
    pub license: Option<String>,
    pub compatibility: Option<CompatibilityClass>,
    /// Show items at or below this motion level.
    pub max_motion: Option<MotionLevel>,
    pub low_power_only: bool,
    /// Exact installed version.
    pub version: Option<String>,
    pub favorites_only: bool,
}

impl LibraryFilter {
    #[must_use]
    pub fn matches(&self, item: &LibraryItem) -> bool {
        let lower = |s: &str| s.to_lowercase();
        if let Some(text) = &self.text {
            let needle = lower(text);
            let hit = lower(&item.name).contains(&needle)
                || lower(&item.pin.id).contains(&needle)
                || item.tags.iter().any(|tag| lower(tag).contains(&needle));
            if !hit {
                return false;
            }
        }
        if self.kind.is_some_and(|kind| kind != item.kind) {
            return false;
        }
        if !self
            .tags
            .iter()
            .all(|want| item.tags.iter().any(|tag| tag.eq_ignore_ascii_case(want)))
        {
            return false;
        }
        if self
            .license
            .as_ref()
            .is_some_and(|license| !license.eq_ignore_ascii_case(&item.claimed_license))
        {
            return false;
        }
        if let Some(class) = self.compatibility {
            let actual = match item.compatibility {
                Compatibility::Supported => CompatibilityClass::Supported,
                Compatibility::RequiredFeaturesUnavailable { .. } => CompatibilityClass::Blocked,
            };
            if actual != class {
                return false;
            }
        }
        if self.max_motion.is_some_and(|max| item.motion > max) {
            return false;
        }
        if self.low_power_only && !item.low_power_suitable {
            return false;
        }
        if self
            .version
            .as_ref()
            .is_some_and(|version| *version != item.pin.version)
        {
            return false;
        }
        !(self.favorites_only && !item.local.favorite)
    }
}

/// The default, offline Library page.
#[derive(Clone, Debug, Default)]
pub struct LibraryBrowser {
    items: Vec<LibraryItem>,
}

impl LibraryBrowser {
    /// Entering the Library page asks only for the local index. It never refreshes a catalog
    /// and never reaches the network.
    #[must_use]
    pub fn enter() -> (Self, Vec<LibraryCommand>) {
        (Self::default(), vec![LibraryCommand::LoadLocalIndex])
    }

    /// Replaces the list with the controller's latest local index.
    pub fn index_loaded(&mut self, items: Vec<LibraryItem>) {
        self.items = items;
    }

    #[must_use]
    pub fn items(&self) -> &[LibraryItem] {
        &self.items
    }

    /// Filtered, sorted list.
    #[must_use]
    pub fn list(&self, filter: &LibraryFilter, sort: LibrarySort) -> Vec<&LibraryItem> {
        let mut out: Vec<&LibraryItem> = self
            .items
            .iter()
            .filter(|item| filter.matches(item))
            .collect();
        match sort {
            LibrarySort::Name => out.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.pin.cmp(&b.pin))
            }),
            LibrarySort::RecentlyUsed => out.sort_by(|a, b| {
                b.local
                    .last_used_day
                    .cmp(&a.local.last_used_day)
                    .then_with(|| a.pin.cmp(&b.pin))
            }),
        }
        out
    }

    /// Exact item by pin.
    #[must_use]
    pub fn get(&self, pin: &ContentPin) -> Option<&LibraryItem> {
        self.items.iter().find(|item| item.pin == *pin)
    }

    /// Every retained immutable version of one package ID, oldest version string first.
    #[must_use]
    pub fn versions(&self, id: &str) -> Vec<&LibraryItem> {
        let mut out: Vec<&LibraryItem> =
            self.items.iter().filter(|item| item.pin.id == id).collect();
        out.sort_by(|a, b| a.pin.cmp(&b.pin));
        out
    }

    /// Toggles a local favorite. Stored in the local library only.
    pub fn toggle_favorite(&mut self, pin: &ContentPin) -> Option<LibraryCommand> {
        let item = self.items.iter_mut().find(|item| item.pin == *pin)?;
        item.local.favorite = !item.local.favorite;
        Some(LibraryCommand::SetFavorite {
            pin: pin.clone(),
            favorite: item.local.favorite,
        })
    }
}

/// Signature state of a cached static catalog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CatalogTrust {
    Verified {
        key_id: String,
    },
    /// Signature check failed; listings are not shown.
    Rejected {
        reason: String,
    },
}

/// One catalog listing (metadata only; nothing is downloaded by viewing it).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogListing {
    pub id: String,
    pub version: String,
    pub name: String,
    pub claimed_license: String,
}

/// A catalog snapshot verified by the library service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogSnapshot {
    /// Unix seconds of the last successful refresh.
    pub refreshed_at: u64,
    /// Unix seconds after which the snapshot is expired.
    pub expires_at: u64,
    pub trust: CatalogTrust,
    pub listings: Vec<CatalogListing>,
}

/// Freshness of the cached catalog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogFreshness {
    NeverRefreshed,
    /// Within its validity window, but still a cache: not guaranteed current.
    Cached,
    Expired,
}

/// What the catalog view shows above its listings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogStatus {
    pub last_refresh: Option<u64>,
    pub expires_at: Option<u64>,
    pub trust: Option<CatalogTrust>,
    pub freshness: CatalogFreshness,
    pub notice: String,
}

/// Why the catalog view refused an action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogError {
    /// Online catalog browsing is off; it must be enabled separately.
    Disabled,
    /// A refresh is already running.
    RefreshInProgress,
}

/// The separately enabled static-catalog view.
#[derive(Clone, Debug)]
pub struct CatalogView {
    enabled: bool,
    cached: Option<CatalogSnapshot>,
    next_ticket: u64,
    refreshing: Option<u64>,
}

/// Shown with every cached catalog.
pub const CATALOG_CACHE_NOTICE: &str =
    "Cached catalog: it may not be current. Refresh to check for changes.";
/// Shown when the cached catalog has expired.
pub const CATALOG_EXPIRED_NOTICE: &str =
    "This catalog has expired. Its listings may be outdated until you refresh it.";

impl CatalogView {
    #[must_use]
    pub fn new(enabled: bool, cached: Option<CatalogSnapshot>) -> Self {
        Self {
            enabled,
            cached,
            next_ticket: 1,
            refreshing: None,
        }
    }

    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    /// Opens the view on the cached snapshot. Emits nothing: opening never fetches.
    pub fn open(&self, now: u64) -> Result<CatalogStatus, CatalogError> {
        if !self.enabled {
            return Err(CatalogError::Disabled);
        }
        Ok(self.status(now))
    }

    /// Listings, hidden when the snapshot's signature was rejected.
    #[must_use]
    pub fn listings(&self) -> &[CatalogListing] {
        match &self.cached {
            Some(snapshot) if matches!(snapshot.trust, CatalogTrust::Verified { .. }) => {
                &snapshot.listings
            }
            _ => &[],
        }
    }

    /// Status banner: last refresh, trust and expiration.
    #[must_use]
    pub fn status(&self, now: u64) -> CatalogStatus {
        match &self.cached {
            None => CatalogStatus {
                last_refresh: None,
                expires_at: None,
                trust: None,
                freshness: CatalogFreshness::NeverRefreshed,
                notice: "No catalog has been downloaded.".to_owned(),
            },
            Some(snapshot) => {
                let expired = now >= snapshot.expires_at;
                CatalogStatus {
                    last_refresh: Some(snapshot.refreshed_at),
                    expires_at: Some(snapshot.expires_at),
                    trust: Some(snapshot.trust.clone()),
                    freshness: if expired {
                        CatalogFreshness::Expired
                    } else {
                        CatalogFreshness::Cached
                    },
                    notice: if expired {
                        CATALOG_EXPIRED_NOTICE
                    } else {
                        CATALOG_CACHE_NOTICE
                    }
                    .to_owned(),
                }
            }
        }
    }

    /// Explicit user refresh. The only path that asks for network access.
    pub fn refresh(&mut self) -> Result<LibraryCommand, CatalogError> {
        if !self.enabled {
            return Err(CatalogError::Disabled);
        }
        if self.refreshing.is_some() {
            return Err(CatalogError::RefreshInProgress);
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.refreshing = Some(ticket);
        Ok(LibraryCommand::RefreshCatalog { ticket })
    }

    /// The library service finished a refresh. `None` keeps the previous cache.
    pub fn refreshed(&mut self, ticket: u64, snapshot: Option<CatalogSnapshot>) {
        if self.refreshing != Some(ticket) {
            return;
        }
        self.refreshing = None;
        if let Some(snapshot) = snapshot {
            self.cached = Some(snapshot);
        }
    }
}
