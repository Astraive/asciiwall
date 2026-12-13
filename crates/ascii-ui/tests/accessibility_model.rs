//! ACC-003: localized messages, stable identifiers, safe names, locale fallback and layout.

use std::sync::Arc;

use ascii_config::{
    Constraints, EffectiveSettings, Registry, ResolveError, SettingKey, SettingLayers,
    SettingSource, SettingValue, resolve_settings, ui_descriptors,
};
use ascii_ui::accessibility::{
    announce_file_not_found, announce_ui_scale, effective_columns, visual_index, wrap_label,
};
use ascii_ui::locale::{
    Arg, Date, Locale, MAX_NAME_CHARS, MessageKey, NameError, Plural, SUPPORTED_LOCALES,
    explain_artwork_glyph, format_message, pseudo_localize, resolve_ui_locale, validate_name,
};

fn loc(tag: &str) -> Locale {
    Locale::new(tag).unwrap()
}

fn resolve(value: &str) -> Result<EffectiveSettings, ResolveError> {
    let registry = Arc::new(Registry::new(ui_descriptors()).unwrap());
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        SettingKey::new("ui.language").unwrap(),
        SettingValue::text(value),
    );
    resolve_settings(&registry, &layers, &Constraints::default())
}

fn effective_language(value: &str) -> EffectiveSettings {
    resolve(value).unwrap()
}

#[test]
fn identifiers_are_stable_english_dotted_and_unique() {
    let ids: Vec<&str> = MessageKey::ALL.iter().map(|k| k.id()).collect();
    assert_eq!(ids[0], "nav.library");
    assert_eq!(ids[4], "progress.items");
    assert_eq!(ids[5], "status.applied-to-displays");
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len());
    for id in ids {
        assert!(
            id.is_ascii() && id.contains('.') && !id.contains(' '),
            "{id}"
        );
    }
    // Identifiers do not change with locale; only the human text does.
    assert_eq!(MessageKey::NavLibrary.id(), "nav.library");
    assert_eq!(
        format_message(loc("de"), MessageKey::NavLibrary, &[]),
        "Bibliothek"
    );
}

#[test]
fn plurals_numbers_and_dates_localize() {
    let items = |tag: &str, n: u64| {
        format_message(
            loc(tag),
            MessageKey::ProgressItems,
            &[("count", Arg::Count(n))],
        )
    };
    assert_eq!(items("en", 1), "1 item processed");
    assert_eq!(items("en", 1234), "1,234 items processed");
    assert_eq!(items("de", 1), "1 Element verarbeitet");
    assert_eq!(items("de", 1234), "1.234 Elemente verarbeitet");
    // Arabic has six plural categories and Arabic-Indic digits.
    let ar = loc("ar");
    assert_eq!(ar.plural(0), Plural::Zero);
    assert_eq!(ar.plural(2), Plural::Two);
    assert_eq!(ar.plural(7), Plural::Few);
    assert_eq!(ar.plural(11), Plural::Many);
    assert_eq!(ar.plural(100), Plural::Other);
    assert_eq!(items("ar", 7), "تمت معالجة ٧ عناصر");
    assert_eq!(items("ar", 12), "تمت معالجة ١٢ عنصرًا");
    assert_eq!(items("ar", 2), "تمت معالجة عنصرين");

    assert_eq!(loc("en").format_decimal(1234.5, 2), "1,234.50");
    assert_eq!(loc("de").format_decimal(1234.5, 2), "1.234,50");
    assert_eq!(loc("ar").format_decimal(1.5, 1), "١\u{066B}٥");
    assert_eq!(loc("de").format_decimal(-0.25, 2), "-0,25");

    let date = Date::new(2026, 12, 14).unwrap();
    assert_eq!(loc("en").format_date(date), "2026-12-14");
    assert_eq!(loc("de").format_date(date), "14.12.2026");
    assert_eq!(loc("ar").format_date(date), "١٤/١٢/٢٠٢٦");
    assert!(Date::new(2026, 2, 29).is_none());
    assert!(Date::new(2028, 2, 29).is_some());
    assert!(Date::new(2026, 13, 1).is_none());

    let applied = format_message(
        loc("de"),
        MessageKey::AppliedToDisplays,
        &[("count", Arg::Count(2)), ("date", Arg::Date(date))],
    );
    assert_eq!(applied, "Auf 2 Bildschirme angewendet am 14.12.2026");
}

#[test]
fn unsupported_locale_falls_back_visibly_without_rewriting_the_request() {
    let fr = resolve_ui_locale(&effective_language("fr-CA"), "en-US").unwrap();
    assert_eq!(fr.requested(), "fr-CA");
    assert_eq!(fr.locale().tag(), "en");
    assert!(SUPPORTED_LOCALES.contains(&fr.locale().tag()));
    let notice = fr.fallback_notice().expect("visible fallback");
    assert!(
        notice.contains("fr-CA") && notice.contains("not supported"),
        "{notice}"
    );

    // Registry default stays exactly `system`; an unsupported system locale is also visible.
    let system = resolve_ui_locale(&effective_language("system"), "ja-JP").unwrap();
    assert_eq!(system.requested(), "system");
    assert_eq!(system.locale().tag(), "en");
    assert!(system.fallback_notice().unwrap().contains("ja-JP"));

    // Supported cases: exact, primary-subtag and system resolution carry no notice.
    let de = resolve_ui_locale(&effective_language("de-AT"), "en-US").unwrap();
    assert_eq!(de.locale().tag(), "de");
    assert!(de.fallback_notice().is_none());
    let sys = resolve_ui_locale(&effective_language("system"), "ar-EG").unwrap();
    assert_eq!(sys.locale().tag(), "ar");
    assert!(sys.locale().is_rtl());

    // Malformed tags are rejected at resolution of settings, never persisted as effective state.
    assert!(resolve("not a locale").is_err());
    // A hostile system locale is never echoed into the notice.
    let hostile =
        resolve_ui_locale(&effective_language("system"), "C:\\Users\\me\\secret").unwrap();
    assert!(!hostile.fallback_notice().unwrap().contains("secret"));
}

#[test]
fn names_stay_unicode_and_inert_but_unsafe_names_are_rejected_unchanged() {
    for ok in ["Sunset", "日本の夕焼け", "שקיעה", "غروب الشمس", "Ünïcode ✓"]
    {
        assert_eq!(validate_name(ok).unwrap().as_str(), ok);
    }
    assert_eq!(validate_name("a\nb"), Err(NameError::ControlCharacter));
    assert_eq!(validate_name("a\u{0}b"), Err(NameError::ControlCharacter));
    assert_eq!(
        validate_name("x\u{202E}gpj"),
        Err(NameError::ControlCharacter)
    );
    assert_eq!(validate_name("   "), Err(NameError::Empty));
    let long = "é".repeat(MAX_NAME_CHARS + 1);
    assert_eq!(
        validate_name(&long),
        Err(NameError::TooLong {
            max_chars: MAX_NAME_CHARS
        })
    );
    assert!(validate_name(&"é".repeat(MAX_NAME_CHARS)).is_ok());

    // A name that looks like a template, key, path or markup is only ever a value.
    let sneaky = validate_name("{count} nav.library ..\\..\\x <b>hi</b> {name}").unwrap();
    let text = format_message(
        loc("en"),
        MessageKey::ErrorFileNotFound,
        &[("name", Arg::Name(sneaky.clone()))],
    );
    assert!(
        text.contains("{count} nav.library ..\\..\\x <b>hi</b> {name}"),
        "{text}"
    );
    assert_eq!(text.matches("The file").count(), 1);
}

#[test]
fn announcements_carry_names_only_never_paths_or_titles() {
    let name = validate_name("Beach").unwrap();
    for tag in SUPPORTED_LOCALES {
        let text = announce_file_not_found(loc(tag), &name);
        assert!(text.contains("Beach"), "{tag}: {text}");
        assert!(
            !text.contains('\\') && !text.contains(":/"),
            "{tag}: {text}"
        );
    }
    let scale = announce_ui_scale(loc("de"), 2.0);
    assert_eq!(scale.text(), "Einstellungen: Skalierung 2,00");
    let invalid = format_message(loc("en"), MessageKey::ErrorInvalidName, &[]);
    assert_eq!(invalid, "That name is not valid; nothing was changed.");
}

#[test]
fn long_pseudo_and_rtl_labels_wrap_at_narrow_and_200_percent_without_loss() {
    let pseudo = format_message(
        loc("en-XA"),
        MessageKey::AppliedToDisplays,
        &[
            ("count", Arg::Count(3)),
            ("date", Arg::Date(Date::new(2026, 1, 2).unwrap())),
        ],
    );
    assert!(pseudo.starts_with('[') && pseudo.ends_with(']'));
    assert!(pseudo.len() > "Applied to 3 displays on 2026-01-02".len() * 13 / 10);
    assert_eq!(pseudo_localize("{x} ok"), "[{x} ók~]");

    assert_eq!(effective_columns(80, 2.0), 40);
    assert_eq!(effective_columns(30, 2.5), 12);
    assert_eq!(effective_columns(0, f64::NAN), 1);

    let ar = format_message(
        loc("ar"),
        MessageKey::LanguageFallbackRequested,
        &[
            ("requested", Arg::tag("fr").unwrap()),
            ("effective", Arg::tag("ar").unwrap()),
        ],
    );
    for (text, width) in [
        (pseudo.as_str(), 12usize),
        (ar.as_str(), 10),
        (ar.as_str(), 1),
    ] {
        let lines = wrap_label(text, width);
        assert!(
            lines.iter().all(|l| l.chars().count() <= width),
            "{lines:?}"
        );
        let rejoined: String = lines.concat().split_whitespace().collect();
        let original: String = text.split_whitespace().collect();
        assert_eq!(rejoined, original, "no characters dropped at width {width}");
    }
    let long_name = validate_name(&"שלום".repeat(16)).unwrap();
    let lines = wrap_label(long_name.as_str(), 8);
    assert_eq!(lines.concat(), long_name.as_str());
}

#[test]
fn focus_order_is_logical_and_rtl_only_mirrors_position() {
    let count = 4;
    let order: Vec<usize> = (0..count).collect();
    assert_eq!(
        order
            .iter()
            .map(|&i| visual_index(i, count, false))
            .collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(
        order
            .iter()
            .map(|&i| visual_index(i, count, true))
            .collect::<Vec<_>>(),
        [3, 2, 1, 0]
    );
    assert_eq!(visual_index(9, count, true), 9);
}

#[test]
fn artwork_limits_do_not_restrict_translated_ui_text() {
    assert!(explain_artwork_glyph('e').is_none());
    assert!(
        explain_artwork_glyph('\u{0301}')
            .unwrap()
            .contains("Combining")
    );
    assert!(explain_artwork_glyph('\u{202E}').unwrap().contains("Bidi"));
    assert!(explain_artwork_glyph('日').unwrap().contains("two cells"));
    // The same glyphs are fine in translated UI strings and names.
    assert!(!format_message(loc("ar"), MessageKey::NavLibrary, &[]).is_empty());
    assert!(validate_name("日本").is_ok());
}
