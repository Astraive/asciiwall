//! Live accessibility policy for the controls (ACC-002): reduced motion, high contrast,
//! preview motion and a UI scale that is independent of the wallpaper grid.
//!
//! Everything here is a pure model. The caller supplies the validated
//! [`ascii_config::EffectiveSettings`] and the operating-system signals it was able to observe;
//! nothing here probes the OS, draws widgets or reads package data. The `accessibility.*`
//! settings are application scope, so a package can never request them (the resolver rejects
//! the key), and a restrictive effective value never overwrites the original request: every
//! resolution keeps `requested` beside `effective` with a reason.
//!
//! Unknown or unavailable system signals are reported as such
//! ([`PolicyReason::SystemUnavailable`]); they are never presented as "off" support. Nothing
//! here claims medical or photosensitivity safety, and no assistive-technology behavior is
//! verified by this model alone.

use ascii_config::{
    ConstraintReason, Constraints, EffectiveSettings, SettingValue, SystemPreference,
    effects_policy_constraints,
};

use crate::shell::ShellCommand;

/// Upper bound on critical actions a layout plan accepts.
pub const MAX_CRITICAL_ACTIONS: usize = 16;

/// Generic description used for every pointer/window preview sample. Real window titles,
/// paths and process names are never announced or drawn.
pub const GENERIC_SAMPLE_RECTANGLE: &str = "Sample rectangle";

/// What the host reported for one operating-system preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SystemSignal {
    Active,
    Inactive,
    /// The host has no such preference or could not read it.
    Unavailable,
}

/// Operating-system observations supplied by the desktop application.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SystemSignals {
    pub reduced_motion: SystemSignal,
    pub high_contrast: SystemSignal,
    /// Whether the system theme is dark; `None` when unknown.
    pub dark_theme: Option<bool>,
}

impl SystemSignals {
    /// No signal is available.
    pub const UNAVAILABLE: Self = Self {
        reduced_motion: SystemSignal::Unavailable,
        high_contrast: SystemSignal::Unavailable,
        dark_theme: None,
    };
}

/// Why a preference resolved the way it did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyReason {
    /// The user explicitly turned it on.
    UserOn,
    /// The user explicitly turned it off.
    UserOff,
    /// Following the system, which reported a value.
    SystemSignal,
    /// Following the system, but the host reports no value; treated as off.
    SystemUnavailable,
    /// Safe startup forces the restrictive value for this session.
    SafeStartup,
    /// Preview motion is held off by reduced motion.
    ReducedMotion,
}

impl PolicyReason {
    /// Plain-language reason for the Settings page.
    #[must_use]
    pub const fn explain(self) -> &'static str {
        match self {
            Self::UserOn => "you turned this on",
            Self::UserOff => "you turned this off",
            Self::SystemSignal => "following your system setting",
            Self::SystemUnavailable => {
                "your system does not report this setting, so it is treated as off"
            }
            Self::SafeStartup => "safe startup is active for this session",
            Self::ReducedMotion => "reduced motion is on",
        }
    }
}

/// A requested/effective pair for one preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreferenceResolution {
    requested: SystemPreference,
    effective: bool,
    reason: PolicyReason,
}

impl PreferenceResolution {
    #[must_use]
    pub const fn requested(&self) -> SystemPreference {
        self.requested
    }

    #[must_use]
    pub const fn effective(&self) -> bool {
        self.effective
    }

    #[must_use]
    pub const fn reason(&self) -> PolicyReason {
        self.reason
    }

    fn resolve(requested: SystemPreference, signal: SystemSignal) -> Self {
        let (effective, reason) = match (requested, signal) {
            (SystemPreference::On, _) => (true, PolicyReason::UserOn),
            (SystemPreference::Off, _) => (false, PolicyReason::UserOff),
            (SystemPreference::System, SystemSignal::Active) => (true, PolicyReason::SystemSignal),
            (SystemPreference::System, SystemSignal::Inactive) => {
                (false, PolicyReason::SystemSignal)
            }
            (SystemPreference::System, SystemSignal::Unavailable) => {
                (false, PolicyReason::SystemUnavailable)
            }
        };
        Self {
            requested,
            effective,
            reason,
        }
    }
}

/// An accessibility setting was missing or malformed in the effective snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessibilityError {
    MissingSetting(&'static str),
    MalformedSetting(&'static str),
}

/// One row of requested/effective/reason text for the Settings page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyRow {
    pub key: String,
    pub requested: String,
    pub effective: String,
    pub reason: Option<String>,
}

/// Resolved accessibility policy for one settings snapshot and one set of system signals.
#[derive(Clone, Debug, PartialEq)]
pub struct AccessibilityPolicy {
    reduced_motion: PreferenceResolution,
    high_contrast: PreferenceResolution,
    disable_flashes: bool,
    preview_motion_requested: bool,
    preview_motion_effective: bool,
    preview_motion_reason: Option<PolicyReason>,
    ui_scale: f64,
    safe_startup: bool,
}

fn text_setting(
    effective: &EffectiveSettings,
    key: &'static str,
) -> Result<SystemPreference, AccessibilityError> {
    let value = effective
        .get_str(key)
        .ok_or(AccessibilityError::MissingSetting(key))?;
    match value.requested() {
        SettingValue::Text(text) => match text.as_ref() {
            "system" => Ok(SystemPreference::System),
            "on" => Ok(SystemPreference::On),
            "off" => Ok(SystemPreference::Off),
            _ => Err(AccessibilityError::MalformedSetting(key)),
        },
        _ => Err(AccessibilityError::MalformedSetting(key)),
    }
}

fn bool_setting(
    effective: &EffectiveSettings,
    key: &'static str,
) -> Result<bool, AccessibilityError> {
    match effective
        .get_str(key)
        .ok_or(AccessibilityError::MissingSetting(key))?
        .requested()
    {
        SettingValue::Boolean(value) => Ok(*value),
        _ => Err(AccessibilityError::MalformedSetting(key)),
    }
}

impl AccessibilityPolicy {
    /// Resolves the policy. Explicit `on`/`off` always beats the system signal; a package has
    /// no input here. `safe_startup` forces reduced motion and disables preview motion for
    /// the session without changing the stored requests.
    pub fn resolve(
        effective: &EffectiveSettings,
        signals: SystemSignals,
        safe_startup: bool,
    ) -> Result<Self, AccessibilityError> {
        let mut reduced_motion = PreferenceResolution::resolve(
            text_setting(effective, "accessibility.reduced-motion")?,
            signals.reduced_motion,
        );
        if safe_startup && !reduced_motion.effective {
            reduced_motion.effective = true;
            reduced_motion.reason = PolicyReason::SafeStartup;
        }
        let high_contrast = PreferenceResolution::resolve(
            text_setting(effective, "accessibility.high-contrast")?,
            signals.high_contrast,
        );
        let preview_motion_requested = bool_setting(effective, "accessibility.preview-motion")?;
        let (preview_motion_effective, preview_motion_reason) = if !preview_motion_requested {
            (false, None)
        } else if safe_startup {
            (false, Some(PolicyReason::SafeStartup))
        } else if reduced_motion.effective {
            (false, Some(PolicyReason::ReducedMotion))
        } else {
            (true, None)
        };
        let ui_scale = match effective
            .get_str("accessibility.ui-scale")
            .ok_or(AccessibilityError::MissingSetting("accessibility.ui-scale"))?
            .effective()
        {
            SettingValue::Number(scale) if scale.is_finite() && *scale > 0.0 => *scale,
            _ => {
                return Err(AccessibilityError::MalformedSetting(
                    "accessibility.ui-scale",
                ));
            }
        };
        Ok(Self {
            reduced_motion,
            high_contrast,
            disable_flashes: bool_setting(effective, "accessibility.disable-flashes")?,
            preview_motion_requested,
            preview_motion_effective,
            preview_motion_reason,
            ui_scale,
            safe_startup,
        })
    }

    #[must_use]
    pub const fn reduced_motion(&self) -> PreferenceResolution {
        self.reduced_motion
    }

    #[must_use]
    pub const fn high_contrast(&self) -> PreferenceResolution {
        self.high_contrast
    }

    #[must_use]
    pub const fn disable_flashes(&self) -> bool {
        self.disable_flashes
    }

    /// Preview motion is opt-in (default off) and held off by reduced motion or safe startup.
    #[must_use]
    pub const fn preview_motion_effective(&self) -> bool {
        self.preview_motion_effective
    }

    #[must_use]
    pub const fn safe_startup(&self) -> bool {
        self.safe_startup
    }

    /// The UI control scale. Independent of any wallpaper grid or cell density.
    #[must_use]
    pub const fn ui_scale(&self) -> f64 {
        self.ui_scale
    }

    /// Resolver constraints that enforce this policy on transition and glitch settings, so
    /// the requested package/user values stay visible next to the effective fallbacks.
    #[must_use]
    pub fn constraints(&self, bloom_supported: bool) -> Constraints {
        effects_policy_constraints(
            bloom_supported,
            self.reduced_motion.effective,
            self.disable_flashes,
        )
    }

    /// Requested, effective and reason rows for reduced motion, high contrast, preview motion
    /// and UI scale.
    #[must_use]
    pub fn rows(&self) -> Vec<PolicyRow> {
        let pref = |value: SystemPreference| match value {
            SystemPreference::System => "system",
            SystemPreference::On => "on",
            SystemPreference::Off => "off",
        };
        let on_off = |value: bool| if value { "on" } else { "off" }.to_owned();
        vec![
            PolicyRow {
                key: "accessibility.reduced-motion".to_owned(),
                requested: pref(self.reduced_motion.requested).to_owned(),
                effective: on_off(self.reduced_motion.effective),
                reason: Some(self.reduced_motion.reason.explain().to_owned()),
            },
            PolicyRow {
                key: "accessibility.high-contrast".to_owned(),
                requested: pref(self.high_contrast.requested).to_owned(),
                effective: on_off(self.high_contrast.effective),
                reason: Some(self.high_contrast.reason.explain().to_owned()),
            },
            PolicyRow {
                key: "accessibility.preview-motion".to_owned(),
                requested: on_off(self.preview_motion_requested),
                effective: on_off(self.preview_motion_effective),
                reason: self.preview_motion_reason.map(|r| r.explain().to_owned()),
            },
            PolicyRow {
                key: "accessibility.ui-scale".to_owned(),
                requested: format!("{:.2}", self.ui_scale),
                effective: format!("{:.2}", self.ui_scale),
                reason: None,
            },
        ]
    }
}

/// Requested/effective rows straight from the resolver for the keys a policy constrains
/// (`transition.in`, `effects.glitch.enabled`, ...). The reason is the registry's constraint
/// reason; the request is never replaced.
#[must_use]
pub fn constraint_rows(effective: &EffectiveSettings, keys: &[&str]) -> Vec<PolicyRow> {
    let show = |value: &SettingValue| match value {
        SettingValue::Boolean(v) => v.to_string(),
        SettingValue::Integer(v) => v.to_string(),
        SettingValue::Number(v) => format!("{v}"),
        SettingValue::Text(v) => v.to_string(),
    };
    keys.iter()
        .filter_map(|key| {
            let value = effective.get_str(key)?;
            Some(PolicyRow {
                key: (*key).to_owned(),
                requested: show(value.requested()),
                effective: show(value.effective()),
                reason: value.constraint_reason().map(|reason| {
                    match reason {
                        ConstraintReason::AccessibilityPolicy => "your accessibility settings",
                        ConstraintReason::CapabilityUnavailable => "this device",
                        ConstraintReason::ResourceLimit => "a resource limit",
                        ConstraintReason::PowerPolicy => "power settings",
                        ConstraintReason::SafetyPolicy => "a safety limit",
                    }
                    .to_owned()
                }),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// Transitions
// ---------------------------------------------------------------------------------------

/// Wallpaper transition kinds from `transition.in`/`transition.out`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Transition {
    None,
    Fade,
    Dissolve,
    Scanline,
    Cascade,
    Radial,
    Glitch,
}

impl Transition {
    /// Parses a registry value.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "none" => Self::None,
            "fade" => Self::Fade,
            "dissolve" => Self::Dissolve,
            "scanline" => Self::Scanline,
            "cascade" => Self::Cascade,
            "radial" => Self::Radial,
            "glitch" => Self::Glitch,
            _ => return None,
        })
    }

    /// Spatial transitions move content across the surface.
    #[must_use]
    pub const fn is_spatial(self) -> bool {
        matches!(self, Self::Scanline | Self::Cascade | Self::Radial)
    }
}

/// What the presenter should actually draw.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectiveTransition {
    /// Switch content at once.
    Immediate,
    /// A cross-fade.
    Fade,
    /// The requested transition as asked.
    AsRequested(Transition),
}

/// Maps a requested transition to the effective one under `policy`.
///
/// Reduced motion replaces every non-`none` transition with an immediate switch (matching the
/// resolver constraints in `ascii-config`); with only flashes disabled, a glitch becomes a
/// fade.
#[must_use]
pub fn effective_transition(
    requested: Transition,
    policy: &AccessibilityPolicy,
) -> EffectiveTransition {
    if requested == Transition::None {
        return EffectiveTransition::Immediate;
    }
    if policy.reduced_motion.effective {
        return EffectiveTransition::Immediate;
    }
    if requested == Transition::Glitch && policy.disable_flashes {
        return EffectiveTransition::Fade;
    }
    EffectiveTransition::AsRequested(requested)
}

/// One drawn frame of a transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionFrame {
    pub shape: EffectiveTransition,
    /// 0.0..=1.0 progress of the incoming content.
    pub progress: f64,
    pub finished: bool,
}

/// A running transition whose effective shape is recomputed from the current policy on every
/// tick, so toggling reduced motion mid-flight never continues a stale spatial or glitch
/// effect. The original request is kept untouched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveTransition {
    requested: Transition,
    duration_ms: u32,
    elapsed_ms: u32,
}

impl ActiveTransition {
    #[must_use]
    pub const fn new(requested: Transition, duration_ms: u32) -> Self {
        Self {
            requested,
            duration_ms,
            elapsed_ms: 0,
        }
    }

    /// The package/user request, unchanged by policy.
    #[must_use]
    pub const fn requested(&self) -> Transition {
        self.requested
    }

    /// Advances by `delta_ms` and returns the frame under the policy in force right now.
    pub fn tick(&mut self, delta_ms: u32, policy: &AccessibilityPolicy) -> TransitionFrame {
        self.elapsed_ms = self.elapsed_ms.saturating_add(delta_ms);
        let shape = effective_transition(self.requested, policy);
        if shape == EffectiveTransition::Immediate || self.duration_ms == 0 {
            return TransitionFrame {
                shape: EffectiveTransition::Immediate,
                progress: 1.0,
                finished: true,
            };
        }
        let progress = (f64::from(self.elapsed_ms) / f64::from(self.duration_ms)).min(1.0);
        TransitionFrame {
            shape,
            progress,
            finished: progress >= 1.0,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Pause all, safe startup, gallery
// ---------------------------------------------------------------------------------------

/// A keyboard-reachable control with a screen-reader name.
#[derive(Clone, Debug, PartialEq)]
pub struct AccessibleControl {
    pub accessible_name: String,
    pub tab_stop: bool,
    pub command: ShellCommand,
}

/// The one "pause all wallpapers" control. The label follows the controller-reported pause.
#[must_use]
pub fn pause_all_control(user_paused: bool) -> AccessibleControl {
    AccessibleControl {
        accessible_name: if user_paused {
            "Resume all wallpapers"
        } else {
            "Pause all wallpapers"
        }
        .to_owned(),
        tab_stop: true,
        command: ShellCommand::SetUserPaused(!user_paused),
    }
}

/// Commands issued at launch in safe startup: wallpapers start paused, and the policy forces
/// reduced motion (see [`AccessibilityPolicy::resolve`]).
#[must_use]
pub fn safe_startup_commands(safe_startup: bool) -> Vec<ShellCommand> {
    if safe_startup {
        vec![ShellCommand::SetUserPaused(true)]
    } else {
        Vec::new()
    }
}

/// Hard bounds for an opted-in preview animation.
pub const PREVIEW_MOTION_MAX_FPS: u32 = 12;
pub const PREVIEW_MOTION_MAX_DURATION_MS: u32 = 5_000;
pub const PREVIEW_MOTION_MAX_CONCURRENT: usize = 1;

/// How a gallery thumbnail or library entry is drawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThumbnailMotion {
    /// A still image (the default).
    Static,
    /// A bounded animated preview the user opted into for this item.
    Bounded {
        max_fps: u32,
        max_duration_ms: u32,
        max_concurrent: usize,
    },
}

/// Thumbnails never autoplay: motion needs the `accessibility.preview-motion` opt-in being
/// effective *and* an explicit per-item request (hover/focus + play). `active_previews` is how
/// many bounded previews already run; the bound on simultaneous ones is enforced here.
#[must_use]
pub fn thumbnail_motion(
    policy: &AccessibilityPolicy,
    item_opted_in: bool,
    active_previews: usize,
) -> ThumbnailMotion {
    if policy.preview_motion_effective
        && item_opted_in
        && active_previews < PREVIEW_MOTION_MAX_CONCURRENT
    {
        ThumbnailMotion::Bounded {
            max_fps: PREVIEW_MOTION_MAX_FPS,
            max_duration_ms: PREVIEW_MOTION_MAX_DURATION_MS,
            max_concurrent: PREVIEW_MOTION_MAX_CONCURRENT,
        }
    } else {
        ThumbnailMotion::Static
    }
}

// ---------------------------------------------------------------------------------------
// Contrast and theme
// ---------------------------------------------------------------------------------------

/// Light or dark chrome base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Base {
    Light,
    Dark,
}

/// Controls-chrome theme. This styles the application UI only; artwork pixels and palettes are
/// never recolored by it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChromeTheme {
    pub base: Base,
    pub high_contrast: bool,
}

/// Resolves `ui.theme` (`system`/`dark`/`light`) with high contrast independent of base.
/// An unknown system theme falls back to light and says so via the `bool`.
#[must_use]
pub fn chrome_theme(
    ui_theme: &str,
    system_dark: Option<bool>,
    policy: &AccessibilityPolicy,
) -> (ChromeTheme, bool) {
    let (base, fell_back) = match ui_theme {
        "dark" => (Base::Dark, false),
        "light" => (Base::Light, false),
        _ => match system_dark {
            Some(true) => (Base::Dark, false),
            Some(false) => (Base::Light, false),
            None => (Base::Light, true),
        },
    };
    (
        ChromeTheme {
            base,
            high_contrast: policy.high_contrast.effective,
        },
        fell_back,
    )
}

/// States a control can be in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlState {
    Normal,
    Focused,
    Selected,
    Disabled,
    Error,
    Warning,
    Success,
}

/// Non-color cue shapes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Marker {
    None,
    FocusRing,
    CheckMark,
    Slash,
    Cross,
    Triangle,
    Tick,
}

/// Perceivable cues for a state that never depend on hue alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StateCues {
    /// Text announced and drawn with the state (empty for `Normal`).
    pub text: &'static str,
    pub marker: Marker,
    /// Outline width in logical pixels; high contrast thickens it.
    pub outline_px: u8,
    /// Disabled controls keep their explanation visible in every theme.
    pub help_visible: bool,
}

/// Cues for `state`. Every non-normal state has a text label and a shape marker; high contrast
/// only strengthens outlines.
#[must_use]
pub const fn state_cues(state: ControlState, high_contrast: bool) -> StateCues {
    let base = if high_contrast { 2 } else { 1 };
    match state {
        ControlState::Normal => StateCues {
            text: "",
            marker: Marker::None,
            outline_px: base,
            help_visible: false,
        },
        ControlState::Focused => StateCues {
            text: "Focused",
            marker: Marker::FocusRing,
            outline_px: if high_contrast { 3 } else { 2 },
            help_visible: false,
        },
        ControlState::Selected => StateCues {
            text: "Selected",
            marker: Marker::CheckMark,
            outline_px: base,
            help_visible: false,
        },
        ControlState::Disabled => StateCues {
            text: "Unavailable",
            marker: Marker::Slash,
            outline_px: base,
            help_visible: true,
        },
        ControlState::Error => StateCues {
            text: "Error",
            marker: Marker::Cross,
            outline_px: base,
            help_visible: true,
        },
        ControlState::Warning => StateCues {
            text: "Warning",
            marker: Marker::Triangle,
            outline_px: base,
            help_visible: true,
        },
        ControlState::Success => StateCues {
            text: "Done",
            marker: Marker::Tick,
            outline_px: base,
            help_visible: false,
        },
    }
}

// ---------------------------------------------------------------------------------------
// UI scale and layout
// ---------------------------------------------------------------------------------------

/// Effective control scale on one monitor: the user's `accessibility.ui-scale` times the
/// monitor's DPI factor. This value never feeds the wallpaper grid or cell size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlScale {
    ui_scale: f64,
    monitor_factor: f64,
}

impl ControlScale {
    /// `monitor_factor` must be finite and positive (1.0 is 96 DPI).
    #[must_use]
    pub fn new(ui_scale: f64, monitor_factor: f64) -> Option<Self> {
        (ui_scale.is_finite()
            && ui_scale > 0.0
            && monitor_factor.is_finite()
            && monitor_factor > 0.0)
            .then_some(Self {
                ui_scale,
                monitor_factor,
            })
    }

    /// Multiplier applied to logical control sizes.
    #[must_use]
    pub fn factor(self) -> f64 {
        self.ui_scale * self.monitor_factor
    }

    /// The editor moved to another monitor: only the monitor factor changes.
    #[must_use]
    pub fn moved_to_monitor(self, monitor_factor: f64) -> Option<Self> {
        Self::new(self.ui_scale, monitor_factor)
    }
}

/// A critical action and its minimum logical size.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CriticalAction {
    pub name: &'static str,
    pub min_width: u32,
    pub min_height: u32,
}

/// How the critical actions are arranged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Arrangement {
    Row,
    Stacked,
}

/// Layout decision for the critical action bar.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LayoutPlan {
    pub arrangement: Arrangement,
    /// Actions drawn in the pinned bar, in order.
    pub visible: Vec<&'static str>,
    /// Actions moved to a keyboard-reachable "More actions" menu when they cannot fit.
    pub overflow: Vec<&'static str>,
}

/// Layout cannot be built.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutError {
    TooManyActions,
    NoActions,
    /// The window cannot show the two primary actions (for example Apply and Cancel).
    WindowTooSmall,
}

/// Plans the pinned critical-action bar for a window of `window_width` x `window_height`
/// physical pixels at `scale`. Actions are listed most important first (Apply, Cancel, ...).
/// If the row does not fit the actions stack; if they still do not fit vertically the rest
/// overflow into a menu, but the first two actions are never hidden unless the window cannot
/// show them at all (an error, never silent clipping).
pub fn plan_critical_actions(
    actions: &[CriticalAction],
    scale: ControlScale,
    window_width: u32,
    window_height: u32,
) -> Result<LayoutPlan, LayoutError> {
    const GAP: f64 = 8.0;
    if actions.is_empty() {
        return Err(LayoutError::NoActions);
    }
    if actions.len() > MAX_CRITICAL_ACTIONS {
        return Err(LayoutError::TooManyActions);
    }
    let factor = scale.factor();
    let width = f64::from(window_width);
    let height = f64::from(window_height);
    let widest = actions.iter().map(|a| a.min_width).max().unwrap_or(0);
    if f64::from(widest) * factor > width || f64::from(actions[0].min_height) * factor > height {
        return Err(LayoutError::WindowTooSmall);
    }
    let names = |slice: &[CriticalAction]| slice.iter().map(|a| a.name).collect::<Vec<_>>();
    let row_width: f64 = actions
        .iter()
        .map(|a| f64::from(a.min_width) * factor)
        .sum::<f64>()
        + GAP * factor * (actions.len() - 1) as f64;
    let row_height = f64::from(actions.iter().map(|a| a.min_height).max().unwrap_or(0)) * factor;
    if row_width <= width && row_height <= height {
        return Ok(LayoutPlan {
            arrangement: Arrangement::Row,
            visible: names(actions),
            overflow: Vec::new(),
        });
    }
    // Stack: take actions while the column fits the height.
    let mut used = 0.0;
    let mut fit = 0;
    for action in actions {
        let need = f64::from(action.min_height) * factor + if fit > 0 { GAP * factor } else { 0.0 };
        if used + need > height {
            break;
        }
        used += need;
        fit += 1;
    }
    if fit == actions.len() {
        return Ok(LayoutPlan {
            arrangement: Arrangement::Stacked,
            visible: names(actions),
            overflow: Vec::new(),
        });
    }
    // Reserve the last visible slot for the "More actions" menu button when overflowing.
    let pinned = actions.len().min(2);
    if fit < pinned {
        return Err(LayoutError::WindowTooSmall);
    }
    let keep = fit.saturating_sub(1).max(pinned);
    Ok(LayoutPlan {
        arrangement: Arrangement::Stacked,
        visible: names(&actions[..keep]),
        overflow: names(&actions[keep..]),
    })
}
