//! Accessibility and editor-only UI preference settings (CFG-012).
//!
//! All thirteen descriptors are application (`A`) scope: a package can never
//! request or export them, and the controller persists them only as local
//! overrides. This module supplies source-owned descriptors plus small pure
//! helpers that turn effective values into decisions (system-preference
//! overrides, visible locale fallback, close-behavior recovery text, multi-output
//! Apply confirmation). It adds no UI toolkit, OS preference probe or tray.

use crate::model::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};
use crate::resolve::EffectiveSettings;

/// Source-owned `accessibility.*` and `ui.*` descriptors for CFG-012, ordered
/// as in the settings reference.
#[must_use]
pub fn ui_descriptors() -> [SettingDescriptor; 13] {
    use InvalidationClass::{Runtime, Scheduler, Ui};
    [
        enum_descriptor(
            "accessibility.reduced-motion",
            "system",
            &["system", "on", "off"],
            Runtime,
        ),
        boolean("accessibility.disable-flashes", true, Runtime),
        descriptor(
            "accessibility.ui-scale",
            SettingValue::Number(1.0),
            SettingType::Number {
                min: 0.75,
                max: 2.5,
            },
            Ui,
            SemanticValidator::None,
        ),
        enum_descriptor(
            "accessibility.high-contrast",
            "system",
            &["system", "on", "off"],
            Ui,
        ),
        boolean("accessibility.preview-motion", false, Ui),
        enum_descriptor("ui.theme", "system", &["system", "dark", "light"], Ui),
        descriptor(
            "ui.language",
            SettingValue::text("system"),
            SettingType::String { max_chars: 40 },
            Ui,
            SemanticValidator::LocaleTag,
        ),
        boolean("ui.advanced-settings", false, Ui),
        enum_descriptor(
            "ui.close-behavior",
            "background",
            &["background", "quit"],
            Ui,
        ),
        descriptor(
            "ui.preview-fps",
            SettingValue::Integer(20),
            SettingType::Integer { min: 1, max: 60 },
            Scheduler,
            SemanticValidator::None,
        ),
        boolean("ui.preview-auto-update", true, Ui),
        descriptor(
            "ui.preview-debounce-ms",
            SettingValue::Integer(120),
            SettingType::Integer { min: 0, max: 1000 },
            Ui,
            SemanticValidator::None,
        ),
        boolean("ui.confirm-multi-output-apply", true, Ui),
    ]
}

/// `system`, `on` or `off` tri-state used by reduced motion and high contrast.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SystemPreference {
    /// Follow the operating-system preference supplied by the caller.
    System,
    /// Explicit user override: active regardless of the system.
    On,
    /// Explicit user override: inactive regardless of the system.
    Off,
}

/// Whether an accessibility preference (`accessibility.reduced-motion` or
/// `accessibility.high-contrast`) is active. `system_active` is the caller's
/// observed OS preference; it is consulted only when the effective value is
/// `system`, so an explicit user `on`/`off` always wins. Returns `None` if the
/// key is not one of those two settings or is absent or malformed.
#[must_use]
pub fn accessibility_preference_active(
    effective: &EffectiveSettings,
    key: &str,
    system_active: bool,
) -> Option<bool> {
    if !matches!(
        key,
        "accessibility.reduced-motion" | "accessibility.high-contrast"
    ) {
        return None;
    }
    let preference = match effective.get_str(key)?.effective() {
        SettingValue::Text(text) => match text.as_ref() {
            "system" => SystemPreference::System,
            "on" => SystemPreference::On,
            "off" => SystemPreference::Off,
            _ => return None,
        },
        _ => return None,
    };
    Some(match preference {
        SystemPreference::System => system_active,
        SystemPreference::On => true,
        SystemPreference::Off => false,
    })
}

/// Why a requested UI language is not the one in use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LanguageFallback {
    /// `system` was requested but the system locale is not supported.
    SystemLocaleUnsupported,
    /// An explicit locale was requested but is not supported.
    RequestedUnsupported,
}

/// Requested versus effective UI language; a fallback is always reported.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LanguageResolution {
    requested: String,
    effective: String,
    fallback: Option<LanguageFallback>,
}

impl LanguageResolution {
    /// The stored request (`system` or a locale tag); never altered.
    #[must_use]
    pub fn requested(&self) -> &str {
        &self.requested
    }

    /// The supported locale actually in use.
    #[must_use]
    pub fn effective(&self) -> &str {
        &self.effective
    }

    /// `Some` when the effective locale differs from what was asked for.
    #[must_use]
    pub fn fallback(&self) -> Option<&LanguageFallback> {
        self.fallback.as_ref()
    }
}

/// Resolves `ui.language` against the caller's supported locales. `system` uses
/// `system_locale`. A locale matches exactly (ASCII case-insensitive) or by its
/// primary language subtag. Anything else falls back to `default_locale` and
/// reports why; the request itself is never rewritten. Returns `None` if
/// `ui.language` is absent from `effective` or not text.
#[must_use]
pub fn resolve_language(
    effective: &EffectiveSettings,
    supported: &[&str],
    system_locale: &str,
    default_locale: &str,
) -> Option<LanguageResolution> {
    let SettingValue::Text(requested) = effective.get_str("ui.language")?.effective() else {
        return None;
    };
    let is_system = requested.as_ref() == "system";
    let wanted = if is_system { system_locale } else { requested };
    let matched = supported
        .iter()
        .find(|locale| locale.eq_ignore_ascii_case(wanted))
        .or_else(|| {
            let primary = wanted.split('-').next().unwrap_or(wanted);
            supported
                .iter()
                .find(|locale| locale.split('-').next() == Some(primary) && primary.len() >= 2)
        });
    Some(match matched {
        Some(locale) => LanguageResolution {
            requested: requested.to_string(),
            effective: (*locale).to_string(),
            fallback: None,
        },
        None => LanguageResolution {
            requested: requested.to_string(),
            effective: default_locale.to_string(),
            fallback: Some(if is_system {
                LanguageFallback::SystemLocaleUnsupported
            } else {
                LanguageFallback::RequestedUnsupported
            }),
        },
    })
}

/// Effective `ui.close-behavior` with the user-visible recovery explanation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseBehavior {
    /// Closing the window keeps the app running in the background.
    Background,
    /// Closing the window quits the app.
    Quit,
}

impl CloseBehavior {
    /// Explains the behavior, including how to get the window back when the
    /// platform has no tray or notification icon.
    #[must_use]
    pub fn explanation(self, has_tray: bool) -> &'static str {
        match (self, has_tray) {
            (Self::Quit, _) => "Closing the window quits AsciiWall and stops the wallpaper.",
            (Self::Background, true) => {
                "Closing the window keeps AsciiWall running; reopen it from the tray icon."
            }
            (Self::Background, false) => {
                "Closing the window keeps AsciiWall running with no tray icon on this desktop; \
                 launch AsciiWall again to bring the window back, or choose Quit on close."
            }
        }
    }
}

/// Reads the effective `ui.close-behavior`; `None` if absent or malformed.
#[must_use]
pub fn close_behavior(effective: &EffectiveSettings) -> Option<CloseBehavior> {
    match effective.get_str("ui.close-behavior")?.effective() {
        SettingValue::Text(text) => match text.as_ref() {
            "background" => Some(CloseBehavior::Background),
            "quit" => Some(CloseBehavior::Quit),
            _ => None,
        },
        _ => None,
    }
}

/// Whether an explicit Apply must ask first. Only an Apply the user already
/// chose that targets more than one output can need confirmation; switching the
/// selected output is never an Apply, and this preference cannot make it one.
/// Returns `None` if `ui.confirm-multi-output-apply` is absent or not boolean.
#[must_use]
pub fn multi_output_apply_needs_confirmation(
    effective: &EffectiveSettings,
    explicit_apply_requested: bool,
    target_outputs: usize,
) -> Option<bool> {
    let SettingValue::Boolean(confirm) = effective
        .get_str("ui.confirm-multi-output-apply")?
        .effective()
    else {
        return None;
    };
    Some(explicit_apply_requested && target_outputs > 1 && *confirm)
}

/// `system` or a bounded BCP 47-shaped tag: a 2-3 letter language subtag
/// followed by `-` separated alphanumeric subtags of 1-8 ASCII characters.
#[must_use]
pub fn valid_locale_tag(tag: &str) -> bool {
    if tag == "system" {
        return true;
    }
    let mut subtags = tag.split('-');
    let language = subtags.next().unwrap_or("");
    if !(2..=3).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    subtags.all(|subtag| {
        (1..=8).contains(&subtag.len()) && subtag.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn boolean(name: &str, default: bool, invalidation: InvalidationClass) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::Boolean(default),
        SettingType::Boolean,
        invalidation,
        SemanticValidator::None,
    )
}

fn enum_descriptor(
    name: &str,
    default: &str,
    values: &[&str],
    invalidation: InvalidationClass,
) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::text(default),
        SettingType::Enum {
            values: values.iter().map(|value| (*value).into()).collect(),
        },
        invalidation,
        SemanticValidator::None,
    )
}

fn descriptor(
    name: &str,
    default: SettingValue,
    value_type: SettingType,
    invalidation: InvalidationClass,
    semantic_validator: SemanticValidator,
) -> SettingDescriptor {
    SettingDescriptor::new(
        SettingKey::new(name).expect("CFG-012 declares valid static setting keys"),
        default,
        value_type,
        SettingScope::A,
        SettingPhase::V1,
        None,
        invalidation,
        semantic_validator,
    )
    .expect("CFG-012 descriptor metadata is valid")
}
