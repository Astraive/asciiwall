//! Strict single-cell repertoire policy and glyph-specific rejection details.

use ascii_core::Error;

/// The curated glyph policy accepts printable ASCII, Unicode Block Elements, and Braille Patterns.
///
/// This is a repertoire policy, not a platform-width assertion or evidence that a font contains a
/// glyph. Font availability and uniform advances are checked separately during table construction.
#[must_use]
pub const fn is_supported_single_cell_glyph(character: char) -> bool {
    let scalar = character as u32;
    (scalar >= 0x20 && scalar <= 0x7e)
        || (scalar >= 0x2580 && scalar <= 0x259f)
        || (scalar >= 0x2800 && scalar <= 0x28ff)
}

/// Why a scalar cannot be included in a strict single-cell glyph table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GlyphRejectionReason {
    /// C0/C1, newline, escape, delete, or another Unicode control character.
    ControlCharacter,
    /// A bidirectional control could reorder or hide text independently of its glyph mask.
    BidirectionalControl,
    /// A combining mark, variation selector, or joiner requires sequence-level shaping.
    CombiningSequence,
    /// The scalar is outside the curated repertoire, including emoji and unverified-width symbols.
    OutsideSupportedRepertoire,
    /// The selected font has no mapped glyph, or maps the scalar to the `.notdef` glyph.
    GlyphUnavailable,
    /// The selected font gives this requested scalar a different advance from its repertoire peers.
    VariableAdvanceWidth,
}

impl core::fmt::Display for GlyphRejectionReason {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::ControlCharacter => "control characters are not permitted",
            Self::BidirectionalControl => "bidirectional controls are not permitted",
            Self::CombiningSequence => "combining sequences and joiners are not supported",
            Self::OutsideSupportedRepertoire => {
                "scalar is outside the curated single-cell repertoire"
            }
            Self::GlyphUnavailable => "font glyph is missing or resolves to .notdef",
            Self::VariableAdvanceWidth => "font advance differs from the fixed repertoire advance",
        })
    }
}

/// A rejected repertoire entry and the policy or font condition that rejected it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GlyphRejection {
    character: char,
    reason: GlyphRejectionReason,
}

impl GlyphRejection {
    pub(crate) const fn new(character: char, reason: GlyphRejectionReason) -> Self {
        Self { character, reason }
    }

    /// The exact rejected repertoire scalar.
    #[must_use]
    pub const fn character(self) -> char {
        self.character
    }

    /// The reason this scalar cannot be used as a strict single-cell glyph.
    #[must_use]
    pub const fn reason(self) -> GlyphRejectionReason {
        self.reason
    }
}

impl core::fmt::Display for GlyphRejection {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            formatter,
            "glyph U+{:04X} ({:?}) rejected: {}",
            self.character as u32, self.character, self.reason
        )
    }
}

/// A glyph-table failure, preserving core failures and the rejected glyph when applicable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GlyphTableError {
    /// A bounded operation, resource, cancellation, or malformed-font failure.
    Core(Error),
    /// A specific scalar was rejected by strict repertoire or font-metric policy.
    RejectedGlyph(GlyphRejection),
}

impl GlyphTableError {
    /// Returns the underlying core error when the failure is not a repertoire rejection.
    #[must_use]
    pub const fn core_error(self) -> Option<Error> {
        match self {
            Self::Core(error) => Some(error),
            Self::RejectedGlyph(_) => None,
        }
    }

    /// Returns the offending scalar and reason when the failure is glyph-specific.
    #[must_use]
    pub const fn rejected_glyph(self) -> Option<GlyphRejection> {
        match self {
            Self::Core(_) => None,
            Self::RejectedGlyph(rejection) => Some(rejection),
        }
    }
}

impl From<Error> for GlyphTableError {
    fn from(error: Error) -> Self {
        Self::Core(error)
    }
}

impl PartialEq<Error> for GlyphTableError {
    fn eq(&self, other: &Error) -> bool {
        matches!(self, Self::Core(error) if error == other)
    }
}

impl core::fmt::Display for GlyphTableError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Core(error) => core::fmt::Display::fmt(error, formatter),
            Self::RejectedGlyph(rejection) => core::fmt::Display::fmt(rejection, formatter),
        }
    }
}

impl core::error::Error for GlyphTableError {}

/// Explains why a scalar is not in the strict repertoire policy.
#[must_use]
pub fn validate_supported_single_cell_glyph(
    character: char,
) -> Result<(), GlyphRejection> {
    let scalar = character as u32;
    let reason = if character.is_control() {
        Some(GlyphRejectionReason::ControlCharacter)
    } else if is_bidi_control(scalar) {
        Some(GlyphRejectionReason::BidirectionalControl)
    } else if is_combining_or_joiner(scalar) {
        Some(GlyphRejectionReason::CombiningSequence)
    } else if !is_supported_single_cell_glyph(character) {
        Some(GlyphRejectionReason::OutsideSupportedRepertoire)
    } else {
        None
    };

    match reason {
        Some(reason) => Err(GlyphRejection::new(character, reason)),
        None => Ok(()),
    }
}

fn is_bidi_control(scalar: u32) -> bool {
    scalar == 0x061c
        || (0x200e..=0x200f).contains(&scalar)
        || (0x202a..=0x202e).contains(&scalar)
        || (0x2066..=0x206f).contains(&scalar)
}

fn is_combining_or_joiner(scalar: u32) -> bool {
    if matches!(scalar, 0x200c..=0x200d | 0xfe00..=0xfe0f | 0xe0100..=0xe01ef)
        || (0xe0020..=0xe007f).contains(&scalar)
    {
        return true;
    }

    COMBINING_MARK_RANGES
        .binary_search_by(|&(start, end)| {
            if scalar < start {
                core::cmp::Ordering::Greater
            } else if scalar > end {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

// Unicode combining-mark blocks commonly used in canonical combining sequences and scripts.
// Scalars outside this conservative table are still rejected unless explicitly in the repertoire.
const COMBINING_MARK_RANGES: &[(u32, u32)] = &[
    (0x0300, 0x036f),
    (0x0483, 0x0489),
    (0x0591, 0x05bd),
    (0x05bf, 0x05bf),
    (0x05c1, 0x05c2),
    (0x05c4, 0x05c5),
    (0x05c7, 0x05c7),
    (0x0610, 0x061a),
    (0x064b, 0x065f),
    (0x0670, 0x0670),
    (0x06d6, 0x06ed),
    (0x0711, 0x0711),
    (0x0730, 0x074a),
    (0x07a6, 0x07b0),
    (0x07eb, 0x07f3),
    (0x0816, 0x082d),
    (0x0859, 0x085b),
    (0x08d3, 0x0903),
    (0x093a, 0x093c),
    (0x093e, 0x094f),
    (0x0951, 0x0957),
    (0x0962, 0x0963),
    (0x0981, 0x0983),
    (0x09bc, 0x09bc),
    (0x09be, 0x09c4),
    (0x09c7, 0x09c8),
    (0x09cb, 0x09cd),
    (0x09d7, 0x09d7),
    (0x09e2, 0x09e3),
    (0x0a01, 0x0a03),
    (0x0a3c, 0x0a3c),
    (0x0a3e, 0x0a42),
    (0x0a47, 0x0a48),
    (0x0a4b, 0x0a4d),
    (0x0a51, 0x0a51),
    (0x0a70, 0x0a71),
    (0x0a75, 0x0a75),
    (0x0a81, 0x0a83),
    (0x0abc, 0x0abc),
    (0x0abe, 0x0ac5),
    (0x0ac7, 0x0ac9),
    (0x0acb, 0x0acd),
    (0x0ae2, 0x0ae3),
    (0x0b01, 0x0b03),
    (0x0b3c, 0x0b3c),
    (0x0b3e, 0x0b44),
    (0x0b47, 0x0b48),
    (0x0b4b, 0x0b4d),
    (0x0b56, 0x0b57),
    (0x0b62, 0x0b63),
    (0x0b82, 0x0b82),
    (0x0bbe, 0x0bc2),
    (0x0bc6, 0x0bc8),
    (0x0bca, 0x0bcd),
    (0x0bd7, 0x0bd7),
    (0x0c00, 0x0c04),
    (0x0c3c, 0x0c3c),
    (0x0c3e, 0x0c44),
    (0x0c46, 0x0c48),
    (0x0c4a, 0x0c4d),
    (0x0c55, 0x0c56),
    (0x0c62, 0x0c63),
    (0x0c81, 0x0c83),
    (0x0cbc, 0x0cbc),
    (0x0cbe, 0x0cc4),
    (0x0cc6, 0x0cc8),
    (0x0cca, 0x0ccd),
    (0x0cd5, 0x0cd6),
    (0x0ce2, 0x0ce3),
    (0x0d00, 0x0d03),
    (0x0d3b, 0x0d3c),
    (0x0d3e, 0x0d44),
    (0x0d46, 0x0d48),
    (0x0d4a, 0x0d4d),
    (0x0d57, 0x0d57),
    (0x0d62, 0x0d63),
    (0x0d81, 0x0d83),
    (0x0dca, 0x0dca),
    (0x0dcf, 0x0dd4),
    (0x0dd6, 0x0dd6),
    (0x0dd8, 0x0ddf),
    (0x0df2, 0x0df3),
    (0x0e31, 0x0e31),
    (0x0e34, 0x0e3a),
    (0x0e47, 0x0e4e),
    (0x0eb1, 0x0eb1),
    (0x0eb4, 0x0ebc),
    (0x0ec8, 0x0ecd),
    (0x0f18, 0x0f19),
    (0x0f35, 0x0f39),
    (0x0f3e, 0x0f3f),
    (0x0f71, 0x0f84),
    (0x0f86, 0x0f87),
    (0x0f8d, 0x0fbc),
    (0x102b, 0x103e),
    (0x1056, 0x1059),
    (0x105e, 0x1060),
    (0x1062, 0x1064),
    (0x1067, 0x106d),
    (0x1071, 0x1074),
    (0x1082, 0x108d),
    (0x109a, 0x109d),
    (0x135d, 0x135f),
    (0x1712, 0x1715),
    (0x1732, 0x1734),
    (0x1752, 0x1753),
    (0x1772, 0x1773),
    (0x17b4, 0x17d3),
    (0x180b, 0x180d),
    (0x1885, 0x1886),
    (0x18a9, 0x18a9),
    (0x1920, 0x192b),
    (0x1930, 0x193b),
    (0x1a17, 0x1a1b),
    (0x1a55, 0x1a7f),
    (0x1ab0, 0x1aff),
    (0x1b00, 0x1b04),
    (0x1b34, 0x1b44),
    (0x1b6b, 0x1b73),
    (0x1b80, 0x1b82),
    (0x1ba1, 0x1bad),
    (0x1be6, 0x1bf3),
    (0x1c24, 0x1c37),
    (0x1cd0, 0x1cd2),
    (0x1cd4, 0x1ce8),
    (0x1ced, 0x1ced),
    (0x1cf2, 0x1cf4),
    (0x1cf7, 0x1cf9),
    (0x1dc0, 0x1dff),
    (0x20d0, 0x20f0),
    (0x2cef, 0x2cf1),
    (0x2d7f, 0x2d7f),
    (0x2de0, 0x2dff),
    (0x302a, 0x302f),
    (0x3099, 0x309a),
    (0xa66f, 0xa672),
    (0xa674, 0xa67d),
    (0xa69e, 0xa69f),
    (0xa6f0, 0xa6f1),
    (0xa802, 0xa802),
    (0xa806, 0xa806),
    (0xa80b, 0xa80b),
    (0xa823, 0xa827),
    (0xa880, 0xa881),
    (0xa8b4, 0xa8c5),
    (0xa8e0, 0xa8f1),
    (0xa926, 0xa92d),
    (0xa947, 0xa953),
    (0xa980, 0xa983),
    (0xa9b3, 0xa9c0),
    (0xaa29, 0xaa36),
    (0xaa43, 0xaa43),
    (0xaa4c, 0xaa4d),
    (0xaa7b, 0xaa7d),
    (0xaab0, 0xaab0),
    (0xaab2, 0xaab4),
    (0xaab7, 0xaab8),
    (0xaabe, 0xaabf),
    (0xaac1, 0xaac1),
    (0xaaeb, 0xaaef),
    (0xaaf5, 0xaaf6),
    (0xabe3, 0xabea),
    (0xabec, 0xabed),
    (0xfb1e, 0xfb1e),
    (0xfe20, 0xfe2f),
    (0x101fd, 0x101fd),
    (0x102e0, 0x102e0),
    (0x10376, 0x1037a),
    (0x10a01, 0x10a0f),
    (0x10a38, 0x10a3f),
    (0x10ae5, 0x10ae6),
    (0x10d24, 0x10d27),
    (0x10eab, 0x10eac),
    (0x10f46, 0x10f50),
    (0x11000, 0x11002),
    (0x11038, 0x11046),
    (0x1107f, 0x11082),
    (0x110b0, 0x110ba),
    (0x11100, 0x11102),
    (0x11127, 0x11134),
    (0x11145, 0x11146),
    (0x11173, 0x11173),
    (0x11180, 0x11182),
    (0x111b3, 0x111c0),
    (0x111c9, 0x111cc),
    (0x1122c, 0x11237),
    (0x1123e, 0x1123e),
    (0x112df, 0x112ea),
    (0x11300, 0x11303),
    (0x1133b, 0x1133c),
    (0x1133e, 0x11344),
    (0x11347, 0x11348),
    (0x1134b, 0x1134d),
    (0x11357, 0x11357),
    (0x11362, 0x11363),
    (0x11366, 0x11374),
    (0x11435, 0x11446),
    (0x1145e, 0x1145e),
    (0x114b0, 0x114c3),
    (0x115af, 0x115b5),
    (0x115b8, 0x115c0),
    (0x115dc, 0x115dd),
    (0x11630, 0x11640),
    (0x116ab, 0x116b7),
    (0x1171d, 0x1172b),
    (0x1182c, 0x1183a),
    (0x11930, 0x11935),
    (0x11937, 0x11938),
    (0x1193b, 0x1193e),
    (0x11940, 0x11940),
    (0x11942, 0x11943),
    (0x119d1, 0x119d7),
    (0x119da, 0x119e0),
    (0x119e4, 0x119e4),
    (0x11a01, 0x11a0a),
    (0x11a33, 0x11a39),
    (0x11a3b, 0x11a3e),
    (0x11a47, 0x11a47),
    (0x11a51, 0x11a5b),
    (0x11a8a, 0x11a99),
    (0x11c2f, 0x11c36),
    (0x11c38, 0x11c3f),
    (0x11c92, 0x11ca7),
    (0x11ca9, 0x11cb6),
    (0x11d31, 0x11d36),
    (0x11d3a, 0x11d3a),
    (0x11d3c, 0x11d3d),
    (0x11d3f, 0x11d45),
    (0x11d47, 0x11d47),
    (0x11d8a, 0x11d8e),
    (0x11d90, 0x11d91),
    (0x11d93, 0x11d97),
    (0x11ef3, 0x11ef6),
    (0x16af0, 0x16af4),
    (0x16b30, 0x16b36),
    (0x16f4f, 0x16f87),
    (0x16f8f, 0x16f92),
    (0x1bc9d, 0x1bc9e),
    (0x1d165, 0x1d169),
    (0x1d16d, 0x1d172),
    (0x1d17b, 0x1d182),
    (0x1d185, 0x1d18b),
    (0x1d1aa, 0x1d1ad),
    (0x1d242, 0x1d244),
    (0x1e000, 0x1e02a),
    (0x1e130, 0x1e136),
    (0x1e2ae, 0x1e2ae),
    (0x1e2ec, 0x1e2ef),
    (0x1e4ec, 0x1e4ef),
    (0x1e8d0, 0x1e8d6),
    (0x1e944, 0x1e94a),
];
