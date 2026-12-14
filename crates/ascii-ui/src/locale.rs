//! Localized human messages (ACC-003).
//!
//! Human-facing text is looked up by a stable [`MessageKey`] and filled from typed [`Arg`]s.
//! Machine identifiers (`ui.language`, CLI/JSON keys, [`MessageKey::id`]) are never translated.
//! Only two kinds of text can enter a template: a [`ValidName`] (user-created Unicode name,
//! validated and inert) and a locale tag. There is deliberately no raw-string or path argument, so
//! a localized error or announcement cannot leak a hidden path or window title.
//!
//! UI translation and RTL are independent of the v1 single-cell wallpaper charset: nothing here
//! restricts UI text to ASCII; [`explain_artwork_glyph`] only explains artwork limits.
//! Catalogs are in-source fixtures (`en`, `de`, `ar` and the `en-XA` pseudo-locale); they are not
//! a complete translation.

use ascii_config::{EffectiveSettings, LanguageFallback, resolve_language, valid_locale_tag};

/// Locales this build can display, in preference order for fallback (`en` is the default).
pub const SUPPORTED_LOCALES: [&str; 4] = ["en", "de", "ar", "en-XA"];
/// Locale used when the requested one is unsupported.
pub const DEFAULT_LOCALE: &str = "en";
/// Maximum characters in a user-created name.
pub const MAX_NAME_CHARS: usize = 64;

const FSI: char = '\u{2068}';
const PDI: char = '\u{2069}';

/// Stable message identifiers; [`MessageKey::id`] is the dotted machine form.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MessageKey {
    NavLibrary,
    NavEditor,
    NavDisplays,
    NavSettings,
    ProgressItems,
    AppliedToDisplays,
    ScaleValue,
    LanguageFallbackSystem,
    LanguageFallbackRequested,
    ErrorFileNotFound,
    ErrorInvalidName,
}

impl MessageKey {
    /// Every key.
    pub const ALL: [Self; 11] = [
        Self::NavLibrary,
        Self::NavEditor,
        Self::NavDisplays,
        Self::NavSettings,
        Self::ProgressItems,
        Self::AppliedToDisplays,
        Self::ScaleValue,
        Self::LanguageFallbackSystem,
        Self::LanguageFallbackRequested,
        Self::ErrorFileNotFound,
        Self::ErrorInvalidName,
    ];

    /// Stable English-like dotted identifier; never localized.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::NavLibrary => "nav.library",
            Self::NavEditor => "nav.editor",
            Self::NavDisplays => "nav.displays",
            Self::NavSettings => "nav.settings",
            Self::ProgressItems => "progress.items",
            Self::AppliedToDisplays => "status.applied-to-displays",
            Self::ScaleValue => "settings.ui-scale.value",
            Self::LanguageFallbackSystem => "language.fallback.system",
            Self::LanguageFallbackRequested => "language.fallback.requested",
            Self::ErrorFileNotFound => "error.file-not-found",
            Self::ErrorInvalidName => "error.invalid-name",
        }
    }
}

/// CLDR plural category (the subset the catalogs use).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Plural {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

/// A calendar date for localized formatting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Date {
    year: i32,
    month: u8,
    day: u8,
}

impl Date {
    /// `None` unless the date exists in the proleptic Gregorian calendar.
    #[must_use]
    pub fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        (1..=days)
            .contains(&day)
            .then_some(Self { year, month, day })
    }
}

/// A user-created name: Unicode, bounded, free of control and bidi-format characters. It is inert
/// text: it is only ever inserted into a template as a value, never interpreted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidName(String);

impl ValidName {
    /// The validated text, unchanged from the input.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a name was rejected. The input is never modified or stored.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameError {
    Empty,
    TooLong { max_chars: usize },
    ControlCharacter,
}

/// Validates a user-created name. Unicode (including RTL scripts) is accepted; control characters
/// and bidi override/isolate/mark characters are rejected, as is a name over [`MAX_NAME_CHARS`].
pub fn validate_name(name: &str) -> Result<ValidName, NameError> {
    if name.chars().any(|c| c.is_control() || is_bidi_format(c)) {
        return Err(NameError::ControlCharacter);
    }
    if name.trim().is_empty() {
        return Err(NameError::Empty);
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(NameError::TooLong {
            max_chars: MAX_NAME_CHARS,
        });
    }
    Ok(ValidName(name.to_owned()))
}

fn is_bidi_format(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// A typed message argument. No variant carries arbitrary text.
#[derive(Clone, Debug)]
pub enum Arg {
    /// Integer; also selects the plural form when it is the first count argument.
    Count(u64),
    /// Decimal with a fixed number of fraction digits.
    Decimal(f64, u8),
    Date(Date),
    Name(ValidName),
    /// A locale tag such as `de-AT`; only valid tags are accepted by [`Arg::tag`].
    Tag(String),
}

impl Arg {
    /// A locale tag argument; `None` if `tag` is not a well-formed tag.
    #[must_use]
    pub fn tag(tag: &str) -> Option<Self> {
        (tag != "system" && valid_locale_tag(tag)).then(|| Self::Tag(tag.to_owned()))
    }
}

/// A supported display locale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Locale(&'static str);

impl Locale {
    /// The exact supported tag, case-insensitively; `None` if unsupported.
    #[must_use]
    pub fn new(tag: &str) -> Option<Self> {
        SUPPORTED_LOCALES
            .iter()
            .find(|supported| supported.eq_ignore_ascii_case(tag))
            .map(|supported| Self(supported))
    }

    #[must_use]
    pub const fn tag(self) -> &'static str {
        self.0
    }

    /// Whether the layout direction is right to left.
    #[must_use]
    pub fn is_rtl(self) -> bool {
        self.0 == "ar"
    }

    fn arabic_digits(self) -> bool {
        self.0 == "ar"
    }

    /// CLDR plural category for an integer count.
    #[must_use]
    pub fn plural(self, n: u64) -> Plural {
        if self.0 != "ar" {
            return if n == 1 { Plural::One } else { Plural::Other };
        }
        match (n, n % 100) {
            (0, _) => Plural::Zero,
            (1, _) => Plural::One,
            (2, _) => Plural::Two,
            (_, 3..=10) => Plural::Few,
            (_, 11..=99) => Plural::Many,
            _ => Plural::Other,
        }
    }

    fn separators(self) -> (&'static str, &'static str) {
        if self.0 == "de" {
            (".", ",")
        } else {
            (",", ".")
        }
    }

    /// Localized integer with grouping.
    #[must_use]
    pub fn format_count(self, n: u64) -> String {
        self.map_digits(&self.format_count_plain(n))
    }

    /// Localized decimal with `places` fraction digits.
    #[must_use]
    pub fn format_decimal(self, value: f64, places: u8) -> String {
        let fixed = format!("{value:.*}", usize::from(places));
        let (sign, rest) = fixed
            .strip_prefix('-')
            .map_or(("", fixed.as_str()), |r| ("-", r));
        let (int, frac) = rest
            .split_once('.')
            .map_or((rest, None), |(i, f)| (i, Some(f)));
        let int_value: u64 = int.parse().unwrap_or(0);
        let (_, decimal) = self.separators();
        let mut out = String::from(sign);
        out.push_str(&self.format_count_plain(int_value));
        if let Some(frac) = frac {
            out.push_str(decimal);
            out.push_str(frac);
        }
        self.map_digits(&out)
    }

    fn format_count_plain(self, n: u64) -> String {
        let (group, _) = self.separators();
        let digits = n.to_string();
        let mut out = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push_str(group);
            }
            out.push(c);
        }
        out
    }

    /// Digits only: separators already chosen for this locale are mapped for Arabic.
    fn map_digits(self, text: &str) -> String {
        if !self.arabic_digits() {
            return text.to_owned();
        }
        text.chars()
            .map(|c| match c {
                '0'..='9' => char::from_u32(0x0660 + u32::from(c) - u32::from('0')).unwrap_or(c),
                ',' => '\u{066C}',
                '.' => '\u{066B}',
                _ => c,
            })
            .collect()
    }

    /// Localized short date: `en` year-first ISO-like `YYYY-MM-DD`, `de` `DD.MM.YYYY`, `ar`
    /// `DD/MM/YYYY` with Arabic-Indic digits.
    #[must_use]
    pub fn format_date(self, date: Date) -> String {
        let Date { year, month, day } = date;
        let text = match self.0 {
            "de" => format!("{day:02}.{month:02}.{year:04}"),
            "ar" => format!("{day:02}/{month:02}/{year:04}"),
            _ => format!("{year:04}-{month:02}-{day:02}"),
        };
        if self.arabic_digits() {
            self.map_digits(&text)
        } else {
            text
        }
    }
}

/// Catalog lookup: the template for `key` in `locale` and plural `category`.
fn template(locale: Locale, key: MessageKey, category: Plural) -> String {
    use MessageKey as K;
    use Plural as P;
    let tag = if locale.0 == "en-XA" { "en" } else { locale.0 };
    let text: &str = match (tag, key, category) {
        ("de", K::NavLibrary, _) => "Bibliothek",
        ("de", K::NavEditor, _) => "Editor",
        ("de", K::NavDisplays, _) => "Bildschirme",
        ("de", K::NavSettings, _) => "Einstellungen",
        ("de", K::ProgressItems, P::One) => "{count} Element verarbeitet",
        ("de", K::ProgressItems, _) => "{count} Elemente verarbeitet",
        ("de", K::AppliedToDisplays, P::One) => "Auf {count} Bildschirm angewendet am {date}",
        ("de", K::AppliedToDisplays, _) => "Auf {count} Bildschirme angewendet am {date}",
        ("de", K::ScaleValue, _) => "Skalierung {value}",
        ("de", K::LanguageFallbackSystem, _) => {
            "Die Systemsprache {requested} wird nicht unterstützt; es wird {effective} angezeigt."
        }
        ("de", K::LanguageFallbackRequested, _) => {
            "Die Sprache {requested} wird nicht unterstützt; es wird {effective} angezeigt."
        }
        ("de", K::ErrorFileNotFound, _) => "Die Datei {name} wurde nicht gefunden.",
        ("de", K::ErrorInvalidName, _) => "Dieser Name ist ungültig; er wurde nicht geändert.",
        ("ar", K::NavLibrary, _) => "المكتبة",
        ("ar", K::NavEditor, _) => "المحرر",
        ("ar", K::NavDisplays, _) => "الشاشات",
        ("ar", K::NavSettings, _) => "الإعدادات",
        ("ar", K::ProgressItems, P::Zero) => "لم تتم معالجة أي عنصر",
        ("ar", K::ProgressItems, P::One) => "تمت معالجة عنصر واحد",
        ("ar", K::ProgressItems, P::Two) => "تمت معالجة عنصرين",
        ("ar", K::ProgressItems, P::Few) => "تمت معالجة {count} عناصر",
        ("ar", K::ProgressItems, _) => "تمت معالجة {count} عنصرًا",
        ("ar", K::AppliedToDisplays, _) => "طُبق على {count} من الشاشات في {date}",
        ("ar", K::ScaleValue, _) => "المقياس {value}",
        ("ar", K::LanguageFallbackSystem | K::LanguageFallbackRequested, _) => {
            "اللغة {requested} غير مدعومة؛ تُعرض {effective}."
        }
        ("ar", K::ErrorFileNotFound, _) => "لم يُعثر على الملف {name}.",
        ("ar", K::ErrorInvalidName, _) => "هذا الاسم غير صالح ولم يتم تغييره.",
        (_, K::NavLibrary, _) => "Library",
        (_, K::NavEditor, _) => "Editor",
        (_, K::NavDisplays, _) => "Displays",
        (_, K::NavSettings, _) => "Settings",
        (_, K::ProgressItems, P::One) => "{count} item processed",
        (_, K::ProgressItems, _) => "{count} items processed",
        (_, K::AppliedToDisplays, P::One) => "Applied to {count} display on {date}",
        (_, K::AppliedToDisplays, _) => "Applied to {count} displays on {date}",
        (_, K::ScaleValue, _) => "Scale {value}",
        (_, K::LanguageFallbackSystem, _) => {
            "System language {requested} is not supported; showing {effective}."
        }
        (_, K::LanguageFallbackRequested, _) => {
            "Language {requested} is not supported; showing {effective}."
        }
        (_, K::ErrorFileNotFound, _) => "The file {name} was not found.",
        (_, K::ErrorInvalidName, _) => "That name is not valid; nothing was changed.",
    };
    if locale.0 == "en-XA" {
        pseudo_localize(text)
    } else {
        text.to_owned()
    }
}

/// Pseudo-localization for layout tests: accents letters outside `{placeholders}`, pads by about
/// 40 percent and brackets the result so truncation is visible.
#[must_use]
pub fn pseudo_localize(text: &str) -> String {
    let mut out = String::from("[");
    let mut in_placeholder = false;
    let mut letters = 0usize;
    for c in text.chars() {
        match c {
            '{' => in_placeholder = true,
            '}' => in_placeholder = false,
            _ => {}
        }
        let mapped = if in_placeholder || c == '}' {
            c
        } else {
            letters += 1;
            match c {
                'a' => 'á',
                'e' => 'é',
                'i' => 'í',
                'o' => 'ó',
                'u' => 'ú',
                'A' => 'Á',
                'E' => 'É',
                other => other,
            }
        };
        out.push(mapped);
    }
    out.push_str(&"~".repeat(letters * 2 / 5));
    out.push(']');
    out
}

/// Formats `key` for `locale`. A `{name}` is replaced in a single pass, so argument values are
/// never re-expanded as templates. The first [`Arg::Count`] selects the plural form.
#[must_use]
pub fn format_message(locale: Locale, key: MessageKey, args: &[(&str, Arg)]) -> String {
    let category = args
        .iter()
        .find_map(|(_, arg)| match arg {
            Arg::Count(n) => Some(locale.plural(*n)),
            _ => None,
        })
        .unwrap_or(Plural::Other);
    let template = template(locale, key, category);
    let mut out = String::new();
    let mut rest = template.as_str();
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let placeholder = &after[..end];
        match args.iter().find(|(name, _)| *name == placeholder) {
            Some((_, arg)) => push_arg(&mut out, locale, arg),
            None => {
                out.push('{');
                out.push_str(placeholder);
                out.push('}');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn push_arg(out: &mut String, locale: Locale, arg: &Arg) {
    match arg {
        Arg::Count(n) => out.push_str(&locale.format_count(*n)),
        Arg::Decimal(value, places) => out.push_str(&locale.format_decimal(*value, *places)),
        Arg::Date(date) => out.push_str(&locale.format_date(*date)),
        Arg::Name(name) => {
            out.push(FSI);
            out.push_str(name.as_str());
            out.push(PDI);
        }
        Arg::Tag(tag) => {
            out.push(FSI);
            out.push_str(tag);
            out.push(PDI);
        }
    }
}

/// The locale in use for `ui.language`, with a visible explanation when it is not the one asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiLocale {
    requested: String,
    locale: Locale,
    fallback_notice: Option<String>,
}

impl UiLocale {
    /// The stored request (`system` or a tag); never rewritten by fallback.
    #[must_use]
    pub fn requested(&self) -> &str {
        &self.requested
    }

    /// The supported locale actually in use; always one of [`SUPPORTED_LOCALES`].
    #[must_use]
    pub fn locale(&self) -> Locale {
        self.locale
    }

    /// The visible fallback explanation, in the effective locale; `None` when no fallback happened.
    #[must_use]
    pub fn fallback_notice(&self) -> Option<&str> {
        self.fallback_notice.as_deref()
    }
}

/// Resolves effective `ui.language` against [`SUPPORTED_LOCALES`]. `None` if `ui.language` is
/// missing or not text. An unsupported locale yields [`DEFAULT_LOCALE`] plus a visible notice;
/// the effective locale is always supported and the request is never altered.
#[must_use]
pub fn resolve_ui_locale(effective: &EffectiveSettings, system_locale: &str) -> Option<UiLocale> {
    let resolution =
        resolve_language(effective, &SUPPORTED_LOCALES, system_locale, DEFAULT_LOCALE)?;
    let locale = Locale::new(resolution.effective())?;
    let fallback_notice = resolution.fallback().map(|fallback| {
        let (key, shown) = match fallback {
            LanguageFallback::SystemLocaleUnsupported => {
                (MessageKey::LanguageFallbackSystem, system_locale)
            }
            LanguageFallback::RequestedUnsupported => (
                MessageKey::LanguageFallbackRequested,
                resolution.requested(),
            ),
        };
        // An unparsable system locale is shown as the default tag rather than as raw text.
        let requested = Arg::tag(shown).unwrap_or_else(|| Arg::Tag(DEFAULT_LOCALE.to_owned()));
        format_message(
            locale,
            key,
            &[
                ("requested", requested),
                ("effective", Arg::Tag(locale.tag().to_owned())),
            ],
        )
    });
    Some(UiLocale {
        requested: resolution.requested().to_owned(),
        locale,
        fallback_notice,
    })
}

/// Explains why a glyph cannot be used in v1 wallpaper artwork. This restricts artwork only, not
/// translated UI text.
#[must_use]
pub fn explain_artwork_glyph(c: char) -> Option<&'static str> {
    if is_bidi_format(c) || c.is_control() {
        Some(
            "Bidi and control characters cannot appear in wallpaper artwork (single-cell glyphs only).",
        )
    } else if matches!(c, '\u{0300}'..='\u{036F}' | '\u{200D}' | '\u{FE0F}') {
        Some("Combining marks and joiners are not single-cell glyphs, so artwork cannot use them.")
    } else if matches!(c, '\u{1100}'..='\u{115F}' | '\u{2E80}'..='\u{A4CF}' | '\u{AC00}'..='\u{D7A3}' | '\u{FF01}'..='\u{FF60}' | '\u{1F300}'..='\u{1FAFF}')
    {
        Some("Wide glyphs occupy two cells, so v1 wallpaper artwork cannot use them.")
    } else {
        None
    }
}
