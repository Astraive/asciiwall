//! Responsive scene layout: viewports, CSS-like units, fit/anchor, media queries (MON-004).
//!
//! Scenes are written once and adapt to every screen, the way a web page does. The host
//! attaches a [`SceneViewport`] to [`crate::SceneDimensions`]: the physical pixel size the grid
//! fills, the DPI scale and the safe (work) area. A scene builds a [`Layout`] from its dimensions
//! and then works in **physical pixel space** instead of raw cells:
//!
//! - [`Length`] units resolve to physical pixels: `px`, `dp` (DPI-independent pixels), `vw`, `vh`,
//!   `vmin`, `vmax`, `rem` (one cell height), `cells` and `%` (of the safe area's shorter side).
//!   Pixels are square, so a circle of radius `30vmin` is round on every screen.
//! - [`Fluid`] is CSS `clamp(min, preferred, max)` for sizes and densities.
//! - [`ObjectFit`] and [`Anchor`] place a subject box inside the safe area like CSS
//!   `object-fit` / `object-position` ([`Layout::place`]).
//! - [`MediaQuery`] and [`Breakpoint`] pick declarative parameter overrides by aspect,
//!   orientation, width/height and DPI, like CSS media queries ([`Breakpoints::resolve`]).
//! - [`WorldFrame`] turns a placed box into an isotropic, centred world (`[-1, 1]` across the
//!   box's shorter side) and maps cells and pointer points into it.
//!
//! Without a host viewport, a grid is assumed to be shown at its glyph table's native cell
//! size (exactly how still exports rasterize it), so the same scene code is physically correct
//! for live wallpapers, previews and exports. Re-layout is just a new viewport: no scene keeps
//! per-resolution code.

use crate::{NormalizedPoint, SceneDimensions};

/// Largest accepted viewport edge in physical pixels (matches the presenter's target limit).
pub const MAX_VIEWPORT_EXTENT: u32 = 16_384;
/// Narrowest accepted physical cell aspect (width / height).
pub const MIN_CELL_ASPECT: f64 = 0.125;
/// Widest accepted physical cell aspect (width / height).
pub const MAX_CELL_ASPECT: f64 = 8.0;
/// Smallest accepted DPI scale in percent.
pub const MIN_SCALE_PERCENT: u16 = 50;
/// Largest accepted DPI scale in percent.
pub const MAX_SCALE_PERCENT: u16 = 500;

const Q16: f64 = 65_536.0;

/// Physical safe-area insets in pixels (taskbar, notches, reserved edges).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Insets {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// The physical output one character grid fills exactly: size, DPI scale and safe area.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SceneViewport {
    width_px: u32,
    height_px: u32,
    scale_percent: u16,
    safe: Insets,
}

impl SceneViewport {
    /// Accepts nonzero extents up to [`MAX_VIEWPORT_EXTENT`], at 100% scale with no insets.
    #[must_use]
    pub const fn new(width_px: u32, height_px: u32) -> Option<Self> {
        if width_px == 0
            || height_px == 0
            || width_px > MAX_VIEWPORT_EXTENT
            || height_px > MAX_VIEWPORT_EXTENT
        {
            return None;
        }
        Some(Self {
            width_px,
            height_px,
            scale_percent: 100,
            safe: Insets {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
        })
    }

    /// Sets the DPI scale (100 = 96 DPI). `None` outside `50..=500`.
    #[must_use]
    pub const fn with_scale_percent(mut self, percent: u16) -> Option<Self> {
        if percent < MIN_SCALE_PERCENT || percent > MAX_SCALE_PERCENT {
            return None;
        }
        self.scale_percent = percent;
        Some(self)
    }

    /// Sets the safe-area insets. `None` when they leave no visible area.
    #[must_use]
    pub const fn with_safe_insets(mut self, insets: Insets) -> Option<Self> {
        let horizontal = insets.left as u64 + insets.right as u64;
        let vertical = insets.top as u64 + insets.bottom as u64;
        if horizontal >= self.width_px as u64 || vertical >= self.height_px as u64 {
            return None;
        }
        self.safe = insets;
        Some(self)
    }

    #[must_use]
    pub const fn width_px(self) -> u32 {
        self.width_px
    }

    #[must_use]
    pub const fn height_px(self) -> u32 {
        self.height_px
    }

    /// DPI scale in percent (100 = 96 DPI).
    #[must_use]
    pub const fn scale_percent(self) -> u16 {
        self.scale_percent
    }

    #[must_use]
    pub const fn safe_insets(self) -> Insets {
        self.safe
    }

    /// Physical viewport aspect (width / height).
    #[must_use]
    pub fn aspect(self) -> f64 {
        f64::from(self.width_px) / f64::from(self.height_px)
    }

    #[must_use]
    pub fn orientation(self) -> Orientation {
        Orientation::of(self.width_px, self.height_px)
    }

    /// Exact physical cell aspect when `columns x rows` cells fill this viewport.
    #[must_use]
    pub fn cell_aspect(self, columns: u32, rows: u32) -> f64 {
        (f64::from(self.width_px) * f64::from(rows.max(1)))
            / (f64::from(self.height_px) * f64::from(columns.max(1)))
    }
}

/// Viewport orientation, like the CSS `orientation` media feature (square counts as both).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Orientation {
    Landscape,
    Portrait,
    Square,
}

impl Orientation {
    #[must_use]
    pub const fn of(width: u32, height: u32) -> Self {
        if width > height {
            Self::Landscape
        } else if height > width {
            Self::Portrait
        } else {
            Self::Square
        }
    }

    /// Whether this orientation satisfies a query for `wanted` (a square viewport matches both).
    #[must_use]
    pub fn matches(self, wanted: Self) -> bool {
        self == wanted || self == Self::Square
    }
}

/// A CSS-like length. Every unit resolves to physical pixels through a [`Layout`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    /// Physical pixels.
    Px(f64),
    /// DPI-independent pixels (`px * scale`), like CSS `px` on a high-DPI screen.
    Dp(f64),
    /// Percent of the viewport width.
    Vw(f64),
    /// Percent of the viewport height.
    Vh(f64),
    /// Percent of the shorter viewport side.
    Vmin(f64),
    /// Percent of the longer viewport side.
    Vmax(f64),
    /// Multiples of the font cell height (the grid's line height).
    Rem(f64),
    /// Multiples of the cell height (isotropic contexts) or of the cell pitch on the axis
    /// (axis contexts, see [`Layout::resolve_x`]).
    Cells(f64),
    /// Percent of the safe area's shorter side (isotropic) or of the safe area on the axis.
    Percent(f64),
}

impl Length {
    /// Parses `"<number><unit>"`, for example `30vmin`, `2.5rem`, `12px`, `40%`, `8cells`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let split = text
            .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
            .unwrap_or(text.len());
        let (number, unit) = text.split_at(split);
        let value: f64 = number.parse().ok()?;
        if !value.is_finite() {
            return None;
        }
        Some(match unit {
            "px" => Self::Px(value),
            "dp" => Self::Dp(value),
            "vw" => Self::Vw(value),
            "vh" => Self::Vh(value),
            "vmin" => Self::Vmin(value),
            "vmax" => Self::Vmax(value),
            "rem" => Self::Rem(value),
            "cells" | "cell" => Self::Cells(value),
            "%" => Self::Percent(value),
            _ => return None,
        })
    }
}

/// CSS `clamp(min, preferred, max)` over lengths.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fluid {
    pub min: Length,
    pub preferred: Length,
    pub max: Length,
}

impl Fluid {
    #[must_use]
    pub const fn clamp(min: Length, preferred: Length, max: Length) -> Self {
        Self {
            min,
            preferred,
            max,
        }
    }
}

/// How a subject box is sized inside the safe area, like CSS `object-fit`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ObjectFit {
    /// Largest box with the subject's aspect that fits (uniform scale).
    #[default]
    Contain,
    /// Smallest box with the subject's aspect that covers the safe area (uniform scale).
    Cover,
    /// The safe area itself. The only non-uniform fit: never use it for round subjects.
    Fill,
    /// The subject's intrinsic size, unscaled.
    None,
    /// `None` or `Contain`, whichever is smaller.
    ScaleDown,
}

impl ObjectFit {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "contain" => Self::Contain,
            "cover" => Self::Cover,
            "fill" => Self::Fill,
            "none" => Self::None,
            "scale-down" => Self::ScaleDown,
            _ => return None,
        })
    }

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Contain => "contain",
            Self::Cover => "cover",
            Self::Fill => "fill",
            Self::None => "none",
            Self::ScaleDown => "scale-down",
        }
    }
}

/// Position of a subject along one axis of the free space, like one `object-position` value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorPosition {
    Start,
    Center,
    End,
    /// `0` is the start edge, `100` the end edge.
    Percent(f64),
}

impl AnchorPosition {
    const fn fraction(self) -> f64 {
        match self {
            Self::Start => 0.0,
            Self::Center => 0.5,
            Self::End => 1.0,
            Self::Percent(percent) => percent / 100.0,
        }
    }
}

/// Subject anchoring inside the safe area, like CSS `object-position`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub x: AnchorPosition,
    pub y: AnchorPosition,
}

impl Anchor {
    pub const CENTER: Self = Self {
        x: AnchorPosition::Center,
        y: AnchorPosition::Center,
    };
    pub const BOTTOM: Self = Self {
        x: AnchorPosition::Center,
        y: AnchorPosition::End,
    };
}

impl Default for Anchor {
    fn default() -> Self {
        Self::CENTER
    }
}

/// A scene's declared subject placement: its `object-fit` and `object-position`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneLayoutPolicy {
    pub fit: ObjectFit,
    pub anchor: Anchor,
}

impl SceneLayoutPolicy {
    /// Contain a square subject, centred: round subjects sized from the shorter side.
    pub const CONTAIN_CENTER: Self = Self {
        fit: ObjectFit::Contain,
        anchor: Anchor::CENTER,
    };
    /// Cover the safe area from the centre: field scenes with the same density on any aspect.
    pub const COVER_CENTER: Self = Self {
        fit: ObjectFit::Cover,
        anchor: Anchor::CENTER,
    };
    /// Cover the safe area anchored to the bottom edge (fire, horizons).
    pub const COVER_BOTTOM: Self = Self {
        fit: ObjectFit::Cover,
        anchor: Anchor::BOTTOM,
    };

    /// The isotropic world frame of this policy's square subject in `layout`.
    #[must_use]
    pub fn frame(self, layout: &Layout) -> WorldFrame {
        layout.subject_frame(self.fit, self.anchor)
    }
}

/// A rectangle in physical viewport pixels (origin at the top-left of the viewport).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectPx {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl RectPx {
    #[must_use]
    pub fn center(self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    #[must_use]
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x <= self.x + self.width && y <= self.y + self.height
    }

    #[must_use]
    pub fn shorter_side(self) -> f64 {
        self.width.min(self.height)
    }
}

/// A declarative media condition. Every present field must match (logical AND).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MediaQuery {
    /// Minimum viewport aspect (width / height), inclusive.
    pub min_aspect: Option<f64>,
    /// Maximum viewport aspect (width / height), inclusive.
    pub max_aspect: Option<f64>,
    pub orientation: Option<Orientation>,
    /// Minimum viewport width; `vw`/`%` units are meaningless here and never match.
    pub min_width: Option<Length>,
    pub max_width: Option<Length>,
    pub min_height: Option<Length>,
    pub max_height: Option<Length>,
    /// Minimum DPI scale (1.0 = 96 DPI), inclusive.
    pub min_scale: Option<f64>,
    pub max_scale: Option<f64>,
}

/// One named numeric parameter override.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamOverride<'a> {
    pub key: &'a str,
    pub value: f64,
}

/// A media query with the overrides it applies, like one CSS `@media` block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Breakpoint<'a> {
    pub query: MediaQuery,
    pub overrides: &'a [ParamOverride<'a>],
}

/// An ordered breakpoint list. Later matching breakpoints win, like the CSS cascade.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Breakpoints<'a> {
    pub entries: &'a [Breakpoint<'a>],
}

impl<'a> Breakpoints<'a> {
    #[must_use]
    pub const fn new(entries: &'a [Breakpoint<'a>]) -> Self {
        Self { entries }
    }

    /// The value of `key` after every matching breakpoint, or `base` when none overrides it.
    #[must_use]
    pub fn resolve(&self, layout: &Layout, key: &str, base: f64) -> f64 {
        let mut value = base;
        for breakpoint in self.entries {
            if layout.matches(&breakpoint.query) {
                for item in breakpoint.overrides {
                    if item.key == key && item.value.is_finite() {
                        value = item.value;
                    }
                }
            }
        }
        value
    }
}

/// Resolved physical layout of one grid on one output. Cheap to build per frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    columns: f64,
    rows: f64,
    width_px: f64,
    height_px: f64,
    scale: f64,
    safe: RectPx,
    hosted: bool,
}

impl Layout {
    /// Lays out `dimensions`. Without a host viewport the grid is assumed to be shown at
    /// `fallback_cell_px` (normally the glyph table's cell width and height) at 100% scale.
    #[must_use]
    pub fn new(dimensions: SceneDimensions, fallback_cell_px: (f64, f64)) -> Self {
        let columns = f64::from(dimensions.columns());
        let rows = f64::from(dimensions.rows());
        if let Some(viewport) = dimensions.viewport() {
            let insets = viewport.safe_insets();
            let width = f64::from(viewport.width_px());
            let height = f64::from(viewport.height_px());
            return Self {
                columns,
                rows,
                width_px: width,
                height_px: height,
                scale: f64::from(viewport.scale_percent()) / 100.0,
                safe: RectPx {
                    x: f64::from(insets.left),
                    y: f64::from(insets.top),
                    width: width - f64::from(insets.left) - f64::from(insets.right),
                    height: height - f64::from(insets.top) - f64::from(insets.bottom),
                },
                hosted: true,
            };
        }
        let sane = |value: f64| {
            if value.is_finite() && value > 0.0 {
                value
            } else {
                1.0
            }
        };
        let (cell_w, cell_h) = (sane(fallback_cell_px.0), sane(fallback_cell_px.1));
        let width = columns * cell_w;
        let height = rows * cell_h;
        Self {
            columns,
            rows,
            width_px: width,
            height_px: height,
            scale: 1.0,
            safe: RectPx {
                x: 0.0,
                y: 0.0,
                width,
                height,
            },
            hosted: false,
        }
    }

    /// Lays out `dimensions` with the glyph table's native cell size as the fallback.
    #[must_use]
    pub fn for_table(dimensions: SceneDimensions, table: &ascii_convert::GlyphTable) -> Self {
        Self::new(
            dimensions,
            (
                f64::from(table.cell_width().max(1)),
                f64::from(table.cell_height().max(1)),
            ),
        )
    }

    /// Whether the host supplied the viewport (false: native-cell fallback).
    #[must_use]
    pub const fn is_hosted(&self) -> bool {
        self.hosted
    }

    #[must_use]
    pub const fn width_px(&self) -> f64 {
        self.width_px
    }

    #[must_use]
    pub const fn height_px(&self) -> f64 {
        self.height_px
    }

    /// DPI scale factor (1.0 = 96 DPI).
    #[must_use]
    pub const fn scale(&self) -> f64 {
        self.scale
    }

    #[must_use]
    pub fn aspect(&self) -> f64 {
        self.width_px / self.height_px
    }

    #[must_use]
    pub fn orientation(&self) -> Orientation {
        if self.width_px > self.height_px {
            Orientation::Landscape
        } else if self.height_px > self.width_px {
            Orientation::Portrait
        } else {
            Orientation::Square
        }
    }

    /// Physical cell pitch along x.
    #[must_use]
    pub fn cell_width_px(&self) -> f64 {
        self.width_px / self.columns
    }

    /// Physical cell pitch along y (also the `rem`).
    #[must_use]
    pub fn cell_height_px(&self) -> f64 {
        self.height_px / self.rows
    }

    /// Physical cell width / height.
    #[must_use]
    pub fn cell_aspect(&self) -> f64 {
        self.cell_width_px() / self.cell_height_px()
    }

    #[must_use]
    pub const fn safe_area(&self) -> RectPx {
        self.safe
    }

    #[must_use]
    pub fn viewport_rect(&self) -> RectPx {
        RectPx {
            x: 0.0,
            y: 0.0,
            width: self.width_px,
            height: self.height_px,
        }
    }

    /// Resolves an isotropic length (radii, spacing, speeds) to physical pixels.
    #[must_use]
    pub fn resolve(&self, length: Length) -> f64 {
        match length {
            Length::Cells(value) => value * self.cell_height_px(),
            Length::Percent(value) => value / 100.0 * self.safe.shorter_side(),
            other => self.resolve_common(other),
        }
    }

    /// Resolves a horizontal length; `cells` use the column pitch, `%` the safe-area width.
    #[must_use]
    pub fn resolve_x(&self, length: Length) -> f64 {
        match length {
            Length::Cells(value) => value * self.cell_width_px(),
            Length::Percent(value) => value / 100.0 * self.safe.width,
            other => self.resolve_common(other),
        }
    }

    /// Resolves a vertical length; `cells` use the row pitch, `%` the safe-area height.
    #[must_use]
    pub fn resolve_y(&self, length: Length) -> f64 {
        match length {
            Length::Cells(value) => value * self.cell_height_px(),
            Length::Percent(value) => value / 100.0 * self.safe.height,
            other => self.resolve_common(other),
        }
    }

    fn resolve_common(&self, length: Length) -> f64 {
        match length {
            Length::Px(value) => value,
            Length::Dp(value) => value * self.scale,
            Length::Vw(value) => value / 100.0 * self.width_px,
            Length::Vh(value) => value / 100.0 * self.height_px,
            Length::Vmin(value) => value / 100.0 * self.width_px.min(self.height_px),
            Length::Vmax(value) => value / 100.0 * self.width_px.max(self.height_px),
            Length::Rem(value) | Length::Cells(value) => value * self.cell_height_px(),
            Length::Percent(value) => value / 100.0 * self.safe.shorter_side(),
        }
    }

    /// CSS `clamp()` of three lengths, in physical pixels.
    #[must_use]
    pub fn fluid(&self, fluid: Fluid) -> f64 {
        let min = self.resolve(fluid.min);
        let max = self.resolve(fluid.max).max(min);
        self.resolve(fluid.preferred).clamp(min, max)
    }

    /// Whether every condition of `query` holds for this layout.
    #[must_use]
    pub fn matches(&self, query: &MediaQuery) -> bool {
        let absolute = |length: Length| match length {
            Length::Vw(_)
            | Length::Vh(_)
            | Length::Vmin(_)
            | Length::Vmax(_)
            | Length::Percent(_) => None,
            other => Some(self.resolve(other)),
        };
        let aspect = self.aspect();
        let ok_min = |bound: Option<Length>, value: f64| {
            bound.is_none_or(|length| absolute(length).is_some_and(|limit| value >= limit))
        };
        let ok_max = |bound: Option<Length>, value: f64| {
            bound.is_none_or(|length| absolute(length).is_some_and(|limit| value <= limit))
        };
        query.min_aspect.is_none_or(|limit| aspect >= limit)
            && query.max_aspect.is_none_or(|limit| aspect <= limit)
            && query
                .orientation
                .is_none_or(|wanted| self.orientation().matches(wanted))
            && ok_min(query.min_width, self.width_px)
            && ok_max(query.max_width, self.width_px)
            && ok_min(query.min_height, self.height_px)
            && ok_max(query.max_height, self.height_px)
            && query.min_scale.is_none_or(|limit| self.scale >= limit)
            && query.max_scale.is_none_or(|limit| self.scale <= limit)
    }

    /// Places a subject box of intrinsic size `(width, height)` pixels inside the safe area.
    #[must_use]
    pub fn place(&self, intrinsic: (f64, f64), fit: ObjectFit, anchor: Anchor) -> RectPx {
        place_in(self.safe, intrinsic, fit, anchor)
    }

    /// Places a square subject with `fit` and `anchor` and returns its isotropic world frame.
    #[must_use]
    pub fn subject_frame(&self, fit: ObjectFit, anchor: Anchor) -> WorldFrame {
        WorldFrame::of(self, self.place((1.0, 1.0), fit, anchor))
    }

    /// Pixel position of a fractional cell coordinate (cell `(c, r)` centre is `c + 0.5`).
    #[must_use]
    pub fn cell_to_px(&self, column: f64, row: f64) -> (f64, f64) {
        (column * self.cell_width_px(), row * self.cell_height_px())
    }

    /// Pixel centre of cell `(column, row)`.
    #[must_use]
    pub fn cell_center_px(&self, column: u32, row: u32) -> (f64, f64) {
        self.cell_to_px(f64::from(column) + 0.5, f64::from(row) + 0.5)
    }

    /// Fractional cell coordinate of a pixel position.
    #[must_use]
    pub fn px_to_cell(&self, x: f64, y: f64) -> (f64, f64) {
        (x / self.cell_width_px(), y / self.cell_height_px())
    }

    /// Pixel position of a host-normalized pointer point on this output.
    #[must_use]
    pub fn point_px(&self, point: NormalizedPoint) -> (f64, f64) {
        (
            (f64::from(point.x_q16()) + 0.5) / Q16 * self.width_px,
            (f64::from(point.y_q16()) + 0.5) / Q16 * self.height_px,
        )
    }
}

/// Places a subject box of intrinsic size `(width, height)` pixels inside `container`, like
/// CSS `object-fit` and `object-position`. [`Layout::place`] uses the safe area; style layers
/// (SDK-003) use their own layer box.
#[must_use]
pub fn place_in(
    container: RectPx,
    intrinsic: (f64, f64),
    fit: ObjectFit,
    anchor: Anchor,
) -> RectPx {
    let (iw, ih) = (
        intrinsic.0.max(f64::MIN_POSITIVE),
        intrinsic.1.max(f64::MIN_POSITIVE),
    );
    let contain = (container.width / iw).min(container.height / ih);
    let (width, height) = match fit {
        ObjectFit::Contain => (iw * contain, ih * contain),
        ObjectFit::Cover => {
            let cover = (container.width / iw).max(container.height / ih);
            (iw * cover, ih * cover)
        }
        ObjectFit::Fill => (container.width, container.height),
        ObjectFit::None => (iw, ih),
        ObjectFit::ScaleDown => {
            let scale = contain.min(1.0);
            (iw * scale, ih * scale)
        }
    };
    RectPx {
        x: container.x + (container.width - width) * anchor.x.fraction(),
        y: container.y + (container.height - height) * anchor.y.fraction(),
        width,
        height,
    }
}

/// A style layer's fit policy: CSS `object-fit` with `overflow` (SDK-003).
///
/// `object-fit: contain` with `overflow: visible` is the subject-centred fill: the world frame
/// is the contained subject's frame but the layer draws over its whole box. `fill` does not
/// exist: the engine never stretches a world.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum FitPolicy {
    /// Contained subject, clipped to the subject box (`contain` + `overflow: hidden`).
    Contain,
    /// Covering subject (`cover`).
    Cover,
    /// Intrinsic size, unscaled (`none`).
    None,
    /// `none` or `contain`, whichever is smaller (`scale-down`).
    ScaleDown,
    /// Contained subject frame drawn over the whole layer box (`contain` + `overflow: visible`).
    #[default]
    FillSubjectCentred,
}

impl FitPolicy {
    /// The MON-004 placement used for the subject frame.
    #[must_use]
    pub const fn object_fit(self) -> ObjectFit {
        match self {
            Self::Contain | Self::FillSubjectCentred => ObjectFit::Contain,
            Self::Cover => ObjectFit::Cover,
            Self::None => ObjectFit::None,
            Self::ScaleDown => ObjectFit::ScaleDown,
        }
    }

    /// Whether drawing clips to the placed subject box.
    #[must_use]
    pub const fn clips_to_subject(self) -> bool {
        !matches!(self, Self::FillSubjectCentred | Self::Cover)
    }
}

/// An axis of the grid.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Axis {
    X,
    Y,
}

/// A viewport-relative length unit resolved by [`ViewportMetrics::resolve_q16`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ViewportUnit {
    /// Physical pixels.
    Px,
    /// DPI-independent pixels (`px * scale`).
    Dp,
    Vw,
    Vh,
    Vmin,
    Vmax,
    /// One cell width (`ch`).
    CellWidth,
    /// One cell height (`rem`, `lh`).
    CellHeight,
}

/// A media range comparison.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RangeCmp {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}

impl RangeCmp {
    /// Whether `ordering` (actual compared with the bound) satisfies the comparison.
    #[must_use]
    pub fn holds(self, ordering: std::cmp::Ordering) -> bool {
        use std::cmp::Ordering::{Equal, Greater, Less};
        match self {
            Self::Lt => ordering == Less,
            Self::Le => ordering != Greater,
            Self::Eq => ordering == Equal,
            Self::Ge => ordering != Less,
            Self::Gt => ordering == Greater,
        }
    }
}

/// The user's contrast preference (`prefers-contrast`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ContrastPreference {
    #[default]
    NoPreference,
    More,
    Less,
}

/// User preferences visible to media queries. A change is a re-layout, like a resize.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct MediaPreferences {
    /// `prefers-reduced-motion: reduce` (motion policy or `scene.background-motion`).
    pub reduced_motion: bool,
    pub contrast: ContrastPreference,
}

/// Exact integer facts of one grid on one output: the fixed-point view of [`Layout`] used by
/// style evaluation (SDK-003), so breakpoints and cell snapping are bit-exact on every
/// machine. Lengths resolve to Q16.16 physical pixels with round-half-even; conversions to
/// cells are exact rationals of the grid pitch.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ViewportMetrics {
    columns: u32,
    rows: u32,
    width_px: u32,
    height_px: u32,
    scale_percent: u16,
}

const Q16_I128: i128 = 1 << 16;

fn rhe(numerator: i128, denominator: i128) -> i128 {
    ascii_program::fixed::div_round(numerator, denominator)
}

fn sat_i32(value: i128) -> i32 {
    value.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32
}

impl ViewportMetrics {
    /// The metrics of `dimensions`: its host viewport, or (like [`Layout::new`]) the grid at
    /// `fallback_cell_px` per cell and 100% scale when no viewport is attached.
    #[must_use]
    pub fn new(dimensions: SceneDimensions, fallback_cell_px: (u32, u32)) -> Self {
        let (columns, rows) = (dimensions.columns(), dimensions.rows());
        match dimensions.viewport() {
            Some(viewport) => Self {
                columns,
                rows,
                width_px: viewport.width_px(),
                height_px: viewport.height_px(),
                scale_percent: viewport.scale_percent(),
            },
            None => Self {
                columns,
                rows,
                width_px: columns.saturating_mul(fallback_cell_px.0.max(1)),
                height_px: rows.saturating_mul(fallback_cell_px.1.max(1)),
                scale_percent: 100,
            },
        }
    }

    #[must_use]
    pub const fn columns(self) -> u32 {
        self.columns
    }

    #[must_use]
    pub const fn rows(self) -> u32 {
        self.rows
    }

    #[must_use]
    pub const fn width_px(self) -> u32 {
        self.width_px
    }

    #[must_use]
    pub const fn height_px(self) -> u32 {
        self.height_px
    }

    #[must_use]
    pub const fn scale_percent(self) -> u16 {
        self.scale_percent
    }

    #[must_use]
    pub const fn orientation(self) -> Orientation {
        Orientation::of(self.width_px, self.height_px)
    }

    const fn extent(self, axis: Axis) -> (i128, i128) {
        match axis {
            Axis::X => (self.width_px as i128, self.columns as i128),
            Axis::Y => (self.height_px as i128, self.rows as i128),
        }
    }

    /// Resolves `value` (Q16.16) of `unit` to physical pixels (Q16.16), round half to even,
    /// saturating at the Q16.16 range.
    #[must_use]
    pub fn resolve_q16(self, value: i32, unit: ViewportUnit) -> i32 {
        let value = i128::from(value);
        let (w, h) = (i128::from(self.width_px), i128::from(self.height_px));
        sat_i32(match unit {
            ViewportUnit::Px => value,
            ViewportUnit::Dp => rhe(value * i128::from(self.scale_percent), 100),
            ViewportUnit::Vw => rhe(value * w, 100),
            ViewportUnit::Vh => rhe(value * h, 100),
            ViewportUnit::Vmin => rhe(value * w.min(h), 100),
            ViewportUnit::Vmax => rhe(value * w.max(h), 100),
            ViewportUnit::CellWidth => rhe(value * w, i128::from(self.columns.max(1))),
            ViewportUnit::CellHeight => rhe(value * h, i128::from(self.rows.max(1))),
        })
    }

    /// `percent` (Q16.16) of `cells` along `axis`, in Q16.16 physical pixels (half even).
    #[must_use]
    pub fn percent_of_cells_q16(self, percent: i32, cells: i64, axis: Axis) -> i32 {
        let (px, count) = self.extent(axis);
        sat_i32(rhe(
            i128::from(percent) * i128::from(cells) * px,
            100 * count.max(1),
        ))
    }

    /// `cells` along `axis` in Q16.16 physical pixels (half even).
    #[must_use]
    pub fn cells_to_px_q16(self, cells: i64, axis: Axis) -> i32 {
        let (px, count) = self.extent(axis);
        sat_i32(rhe(i128::from(cells) * px * Q16_I128, count.max(1)))
    }

    /// A position in Q16.16 physical pixels snapped to whole cells, round half to even.
    #[must_use]
    pub fn snap_position(self, px_q16: i64, axis: Axis) -> i64 {
        let (px, count) = self.extent(axis);
        rhe(i128::from(px_q16) * count, px.max(1) * Q16_I128) as i64
    }

    /// A size in Q16.16 physical pixels floored to whole cells, at least one cell when the size
    /// is positive and zero otherwise.
    ///
    /// A Q16.16 length stands for every exact length within half a unit in its last place, so
    /// the floor is taken at the top of that interval: a length that rounded to just below a
    /// whole number of cells (`10lh` when the pitch is 1080/67 px, or `40vw` that is exactly 68
    /// cells of 1366/170 px) keeps that whole number instead of losing a cell.
    #[must_use]
    pub fn snap_size(self, px_q16: i64, axis: Axis) -> i64 {
        if px_q16 <= 0 {
            return 0;
        }
        let (px, count) = self.extent(axis);
        let upper = (2 * i128::from(px_q16) + 1) * count;
        (ascii_program::fixed::div_floor(upper, 2 * px.max(1) * Q16_I128) as i64).max(1)
    }

    /// Compares the viewport extent along `axis` with `bound_q16` physical pixels.
    #[must_use]
    pub fn compare_extent(self, axis: Axis, cmp: RangeCmp, bound_q16: i32) -> bool {
        let (px, _) = self.extent(axis);
        cmp.holds((px * Q16_I128).cmp(&i128::from(bound_q16)))
    }

    /// Compares the viewport aspect (width / height) with a Q16.16 ratio, exactly.
    #[must_use]
    pub fn compare_aspect(self, cmp: RangeCmp, ratio_q16: i32) -> bool {
        let (w, h) = (i128::from(self.width_px), i128::from(self.height_px));
        cmp.holds((w * Q16_I128).cmp(&(i128::from(ratio_q16) * h)))
    }

    /// Compares the DPI scale (dots per CSS pixel) with a Q16.16 resolution, exactly.
    #[must_use]
    pub fn compare_resolution(self, cmp: RangeCmp, dppx_q16: i32) -> bool {
        cmp.holds((i128::from(self.scale_percent) * Q16_I128).cmp(&(i128::from(dppx_q16) * 100)))
    }
}

/// An isotropic world centred on a placed box: one unit is half the box's shorter side.
///
/// World `x` grows right, `y` grows down. Both axes use the same physical length per unit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldFrame {
    origin_px: (f64, f64),
    unit_px: f64,
    cell_px: (f64, f64),
    viewport_px: (f64, f64),
}

impl WorldFrame {
    /// The frame of `rect` within `layout`.
    #[must_use]
    pub fn of(layout: &Layout, rect: RectPx) -> Self {
        Self {
            origin_px: rect.center(),
            unit_px: (rect.shorter_side() / 2.0).max(f64::MIN_POSITIVE),
            cell_px: (layout.cell_width_px(), layout.cell_height_px()),
            viewport_px: (layout.width_px(), layout.height_px()),
        }
    }

    /// Physical pixels per world unit.
    #[must_use]
    pub const fn unit_px(&self) -> f64 {
        self.unit_px
    }

    /// Centre of the frame in pixels.
    #[must_use]
    pub const fn origin_px(&self) -> (f64, f64) {
        self.origin_px
    }

    #[must_use]
    pub fn px_to_world(&self, x: f64, y: f64) -> (f64, f64) {
        (
            (x - self.origin_px.0) / self.unit_px,
            (y - self.origin_px.1) / self.unit_px,
        )
    }

    #[must_use]
    pub fn world_to_px(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x * self.unit_px + self.origin_px.0,
            y * self.unit_px + self.origin_px.1,
        )
    }

    /// World position of a fractional cell coordinate.
    #[must_use]
    pub fn cell_to_world(&self, column: f64, row: f64) -> (f64, f64) {
        self.px_to_world(column * self.cell_px.0, row * self.cell_px.1)
    }

    /// World position of the centre of cell `(column, row)`.
    #[must_use]
    pub fn cell_center(&self, column: u32, row: u32) -> (f64, f64) {
        self.cell_to_world(f64::from(column) + 0.5, f64::from(row) + 0.5)
    }

    /// Fractional cell coordinate of a world position.
    #[must_use]
    pub fn world_to_cell(&self, x: f64, y: f64) -> (f64, f64) {
        let (px, py) = self.world_to_px(x, y);
        (px / self.cell_px.0, py / self.cell_px.1)
    }

    /// World units covered by one column / one row.
    #[must_use]
    pub fn world_per_cell(&self) -> (f64, f64) {
        (self.cell_px.0 / self.unit_px, self.cell_px.1 / self.unit_px)
    }

    /// Visible world rectangle `(min_x, min_y, max_x, max_y)` of the whole viewport.
    #[must_use]
    pub fn visible(&self) -> (f64, f64, f64, f64) {
        let (x0, y0) = self.px_to_world(0.0, 0.0);
        let (x1, y1) = self.px_to_world(self.viewport_px.0, self.viewport_px.1);
        (x0, y0, x1, y1)
    }

    /// World position of a host-normalized pointer point.
    #[must_use]
    pub fn point_to_world(&self, point: NormalizedPoint) -> (f64, f64) {
        self.px_to_world(
            (f64::from(point.x_q16()) + 0.5) / Q16 * self.viewport_px.0,
            (f64::from(point.y_q16()) + 0.5) / Q16 * self.viewport_px.1,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dims(columns: u32, rows: u32, width: u32, height: u32) -> SceneDimensions {
        SceneDimensions::new(columns, rows)
            .unwrap()
            .with_viewport(SceneViewport::new(width, height).unwrap())
            .unwrap()
    }

    #[test]
    fn units_resolve_like_css() {
        let viewport = SceneViewport::new(1920, 1080)
            .unwrap()
            .with_scale_percent(150)
            .unwrap();
        let dimensions = SceneDimensions::new(240, 60)
            .unwrap()
            .with_viewport(viewport)
            .unwrap();
        let layout = Layout::new(dimensions, (8.0, 16.0));
        assert_eq!(layout.resolve(Length::Vw(10.0)), 192.0);
        assert_eq!(layout.resolve(Length::Vh(10.0)), 108.0);
        assert_eq!(layout.resolve(Length::Vmin(30.0)), 324.0);
        assert_eq!(layout.resolve(Length::Vmax(50.0)), 960.0);
        assert_eq!(layout.resolve(Length::Rem(2.0)), 36.0);
        assert_eq!(layout.resolve(Length::Dp(10.0)), 15.0);
        assert_eq!(layout.resolve_x(Length::Cells(2.0)), 16.0);
        assert_eq!(
            layout.fluid(Fluid::clamp(
                Length::Px(10.0),
                Length::Vmin(1.0),
                Length::Px(12.0)
            )),
            10.8
        );
        assert_eq!(Length::parse("30vmin"), Some(Length::Vmin(30.0)));
        assert_eq!(Length::parse("2.5rem"), Some(Length::Rem(2.5)));
        assert_eq!(Length::parse("40%"), Some(Length::Percent(40.0)));
        assert_eq!(Length::parse("4furlongs"), None);
    }

    #[test]
    fn object_fit_and_anchor_place_like_css() {
        let layout = Layout::new(dims(240, 60, 1920, 1080), (8.0, 16.0));
        let contain = layout.place((1.0, 1.0), ObjectFit::Contain, Anchor::CENTER);
        assert_eq!((contain.width, contain.height), (1080.0, 1080.0));
        assert_eq!(contain.center(), (960.0, 540.0));
        let cover = layout.place((1.0, 1.0), ObjectFit::Cover, Anchor::CENTER);
        assert_eq!(cover.width, 1920.0);
        let start = layout.place(
            (1.0, 1.0),
            ObjectFit::Contain,
            Anchor {
                x: AnchorPosition::Start,
                y: AnchorPosition::Center,
            },
        );
        assert_eq!(start.x, 0.0);
        let small = layout.place((100.0, 50.0), ObjectFit::ScaleDown, Anchor::BOTTOM);
        assert_eq!((small.width, small.y + small.height), (100.0, 1080.0));
    }

    #[test]
    fn world_frames_are_isotropic_for_any_grid() {
        for (columns, rows, width, height) in [(240, 67, 1920, 1080), (68, 120, 1080, 1920)] {
            let layout = Layout::new(dims(columns, rows, width, height), (8.0, 16.0));
            let frame = layout.subject_frame(ObjectFit::Contain, Anchor::CENTER);
            let (dx, dy) = frame.world_per_cell();
            let pixel_w = f64::from(width) / f64::from(columns);
            let pixel_h = f64::from(height) / f64::from(rows);
            assert!(((pixel_w / dx) / (pixel_h / dy) - 1.0).abs() < 1e-12);
            let (x, y) = frame.cell_to_world(13.25, 7.5);
            let (column, row) = frame.world_to_cell(x, y);
            assert!((column - 13.25).abs() < 1e-9 && (row - 7.5).abs() < 1e-9);
        }
    }

    #[test]
    fn media_queries_and_breakpoints_cascade() {
        let wide = Layout::new(dims(430, 90, 3440, 1440), (8.0, 16.0));
        let tall = Layout::new(dims(68, 120, 1080, 1920), (8.0, 16.0));
        let overrides_wide = [ParamOverride {
            key: "stars",
            value: 900.0,
        }];
        let overrides_portrait = [ParamOverride {
            key: "stars",
            value: 300.0,
        }];
        let entries = [
            Breakpoint {
                query: MediaQuery {
                    min_aspect: Some(2.0),
                    ..MediaQuery::default()
                },
                overrides: &overrides_wide,
            },
            Breakpoint {
                query: MediaQuery {
                    orientation: Some(Orientation::Portrait),
                    max_width: Some(Length::Px(1200.0)),
                    ..MediaQuery::default()
                },
                overrides: &overrides_portrait,
            },
        ];
        let breakpoints = Breakpoints::new(&entries);
        assert_eq!(breakpoints.resolve(&wide, "stars", 500.0), 900.0);
        assert_eq!(breakpoints.resolve(&tall, "stars", 500.0), 300.0);
        assert_eq!(breakpoints.resolve(&tall, "density", 1.0), 1.0);
        let relative = MediaQuery {
            min_width: Some(Length::Vw(10.0)),
            ..MediaQuery::default()
        };
        assert!(
            !wide.matches(&relative),
            "viewport-relative bounds never match"
        );
    }

    #[test]
    fn native_cell_fallback_and_rejections() {
        let layout = Layout::new(SceneDimensions::new(200, 56).unwrap(), (8.0, 16.0));
        assert!(!layout.is_hosted());
        assert_eq!((layout.width_px(), layout.height_px()), (1600.0, 896.0));
        assert!(SceneViewport::new(0, 10).is_none());
        assert!(SceneViewport::new(MAX_VIEWPORT_EXTENT + 1, 10).is_none());
        assert!(
            SceneViewport::new(10, 10)
                .unwrap()
                .with_scale_percent(20)
                .is_none()
        );
        let absurd = SceneDimensions::new(1, 100)
            .unwrap()
            .with_viewport(SceneViewport::new(10_000, 10).unwrap());
        assert!(absurd.is_err());
    }
}
