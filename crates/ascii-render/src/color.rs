//! Declared coverage, alpha and color-encoding policy shared by the presenter and its references.
//!
//! The policy is identified by [`COLOR_POLICY`]:
//!
//! 1. Cell colors cross the boundary as straight (non-premultiplied) sRGBA8. The RGB channels are
//!    decoded with the sRGB transfer function exactly once; alpha is linear.
//! 2. Glyph mask coverage is linear and multiplies foreground alpha exactly once. Coverage never
//!    passes through a transfer function and is never applied to background colors.
//! 3. Composition happens on linear premultiplied values with the `source over` operator, which is
//!    the compositor's premultiplied-alpha convention. Layer opacity multiplies all four
//!    premultiplied channels, so transparent black and zero coverage contribute nothing.
//! 4. The sRGB render target encodes premultiplied linear RGB exactly once when storing it.
//!
//! This module is a portable CPU reference for that policy; the WGSL presenter implements the same
//! arithmetic on the GPU. It performs no I/O and allocates nothing.

/// Stable identifier for the implemented color policy.
pub const COLOR_POLICY: &str = "ascii-color-1: straight-srgba8-in, linear-coverage-once, \
                                linear-premultiplied-over, srgb-encode-once";

/// Pinned maximum absolute 8-bit channel difference between [`reference_cell_pixel`] and an
/// exact double-precision composition of the same cell. It covers only the presenter's
/// intermediate quantization of the background pass into the 8-bit target.
pub const REFERENCE_MAX_CHANNEL_DELTA: u8 = 1;

/// Pinned maximum absolute 8-bit channel difference between presenter output and
/// [`reference_cell_pixel`] on a recorded GPU run.
pub const GPU_MAX_CHANNEL_DELTA: u8 = 4;

/// Pinned maximum mean absolute 8-bit channel difference between presenter output and
/// [`reference_cell_pixel`] on a recorded GPU run.
pub const GPU_MEAN_CHANNEL_DELTA: f64 = 1.0;

/// Linear glyph mask coverage in `[0, 1]`, stored as the R8 atlas value.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Coverage(u8);

impl Coverage {
    /// No coverage: the foreground contributes nothing.
    pub const NONE: Self = Self(0);
    /// Full coverage.
    pub const FULL: Self = Self(u8::MAX);

    /// Wraps one R8 glyph-mask value.
    #[must_use]
    pub const fn from_mask(value: u8) -> Self {
        Self(value)
    }

    /// Returns the R8 glyph-mask value.
    #[must_use]
    pub const fn mask(self) -> u8 {
        self.0
    }

    /// Returns linear coverage in `[0, 1]`.
    #[must_use]
    pub fn fraction(self) -> f32 {
        f32::from(self.0) / 255.0
    }
}

/// Validated layer opacity in `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opacity(f32);

impl Opacity {
    /// Fully opaque.
    pub const OPAQUE: Self = Self(1.0);

    /// Returns `None` for non-finite values or values outside `[0, 1]`.
    #[must_use]
    pub fn new(value: f32) -> Option<Self> {
        (value.is_finite() && (0.0..=1.0).contains(&value)).then_some(Self(value))
    }

    /// Returns the opacity value.
    #[must_use]
    pub const fn get(self) -> f32 {
        self.0
    }
}

/// Decodes one sRGB-encoded channel in `[0, 1]` to linear light.
#[must_use]
pub fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Encodes one linear-light channel in `[0, 1]` with the sRGB transfer function.
#[must_use]
pub fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn unorm8(value: f32) -> u8 {
    // The clamp bounds the value to [0, 255] before the float-to-int conversion.
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A linear-light color with premultiplied alpha, the presenter's composition space.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PremultipliedLinear {
    /// Premultiplied linear red.
    pub red: f32,
    /// Premultiplied linear green.
    pub green: f32,
    /// Premultiplied linear blue.
    pub blue: f32,
    /// Linear alpha.
    pub alpha: f32,
}

impl PremultipliedLinear {
    /// Transparent black, the identity of `over`.
    pub const TRANSPARENT: Self = Self {
        red: 0.0,
        green: 0.0,
        blue: 0.0,
        alpha: 0.0,
    };

    /// Boundary conversion of a straight sRGBA8 cell color, applying coverage once to alpha.
    #[must_use]
    pub fn from_straight_srgba8(rgba: [u8; 4], coverage: Coverage) -> Self {
        let alpha = f32::from(rgba[3]) / 255.0 * coverage.fraction();
        let channel = |value: u8| srgb_to_linear(f32::from(value) / 255.0) * alpha;
        Self {
            red: channel(rgba[0]),
            green: channel(rgba[1]),
            blue: channel(rgba[2]),
            alpha,
        }
    }

    /// Decodes a value stored in an 8-bit sRGB premultiplied target.
    #[must_use]
    pub fn from_target_srgba8(rgba: [u8; 4]) -> Self {
        let channel = |value: u8| srgb_to_linear(f32::from(value) / 255.0);
        Self {
            red: channel(rgba[0]),
            green: channel(rgba[1]),
            blue: channel(rgba[2]),
            alpha: f32::from(rgba[3]) / 255.0,
        }
    }

    /// Scales a premultiplied layer by opacity; all four channels are multiplied once.
    #[must_use]
    pub fn with_opacity(self, opacity: Opacity) -> Self {
        let value = opacity.get();
        Self {
            red: self.red * value,
            green: self.green * value,
            blue: self.blue * value,
            alpha: self.alpha * value,
        }
    }

    /// Premultiplied `source over destination`.
    #[must_use]
    pub fn over(self, destination: Self) -> Self {
        let remaining = 1.0 - self.alpha;
        Self {
            red: self.red + destination.red * remaining,
            green: self.green + destination.green * remaining,
            blue: self.blue + destination.blue * remaining,
            alpha: self.alpha + destination.alpha * remaining,
        }
    }

    /// Encodes the value as an 8-bit sRGB premultiplied render target stores it.
    #[must_use]
    pub fn to_target_srgba8(self) -> [u8; 4] {
        [
            unorm8(linear_to_srgb(self.red)),
            unorm8(linear_to_srgb(self.green)),
            unorm8(linear_to_srgb(self.blue)),
            unorm8(self.alpha),
        ]
    }

    /// Converts to straight sRGBA8 for non-premultiplied consumers. Zero alpha yields transparent
    /// black rather than an undefined color.
    #[must_use]
    pub fn to_straight_srgba8(self) -> [u8; 4] {
        if self.alpha <= 0.0 {
            return [0; 4];
        }
        let channel = |value: f32| unorm8(linear_to_srgb((value / self.alpha).clamp(0.0, 1.0)));
        [
            channel(self.red),
            channel(self.green),
            channel(self.blue),
            unorm8(self.alpha),
        ]
    }
}

/// Composites one cell pixel exactly: foreground with coverage over background.
#[must_use]
pub fn composite_cell(
    foreground: [u8; 4],
    background: [u8; 4],
    coverage: Coverage,
) -> PremultipliedLinear {
    PremultipliedLinear::from_straight_srgba8(foreground, coverage).over(
        PremultipliedLinear::from_straight_srgba8(background, Coverage::FULL),
    )
}

/// Reference for one presenter pixel in an 8-bit sRGB target cleared to transparent black.
///
/// The presenter draws backgrounds and glyphs as two passes, so the background is stored (and
/// quantized) in the target before the glyph pass blends over it; the reference models that.
#[must_use]
pub fn reference_cell_pixel(
    foreground: [u8; 4],
    background: [u8; 4],
    coverage: Coverage,
) -> [u8; 4] {
    let stored_background = PremultipliedLinear::from_straight_srgba8(background, Coverage::FULL)
        .over(PremultipliedLinear::TRANSPARENT)
        .to_target_srgba8();
    PremultipliedLinear::from_straight_srgba8(foreground, coverage)
        .over(PremultipliedLinear::from_target_srgba8(stored_background))
        .to_target_srgba8()
}
