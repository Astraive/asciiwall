//! The `overlay-layout` node (SDK-005): a bounded box tree of `box`, `text` and `clock` widgets
//! laid out with a cell-grid flex/grid subset and drawn through the safe text path.
//!
//! # Layout
//!
//! Every size is a whole number of cells. Lengths come from the style engine as Q16.16
//! physical pixels and snap to cells along their axis with [`ViewportMetrics::snap_size`]
//! (floor, at least one cell when positive, zero otherwise; negative margins are zero).
//! Free space is shared with [`distribute`]: each weight gets the floor of its exact share and
//! the cells left over go one each to the weighted items from left to right (top to bottom).
//!
//! * `display: flex` implements `flex-direction` (including the reverse directions),
//!   `flex-wrap` (`wrap-reverse` too), `justify-content`, `align-items`, `row-gap` /
//!   `column-gap` / `gap`, `flex-grow`, `flex-shrink` (weighted by the base size, as CSS does,
//!   with text and clock leaves in a row floored at their longest unbreakable run, the CSS
//!   automatic minimum) and `flex-basis`. There is no baseline alignment (`baseline` aligns to the start) and no
//!   `align-content`: the lines of a wrapping container share extra cross space equally, which
//!   is the CSS default (`normal` behaves as `stretch`).
//! * `display: grid` implements fixed, percentage, `fr` and `auto` tracks, `repeat()` (expanded
//!   by the compiler), gaps and placement by line numbers. Items without a placement fill the
//!   free cells of the explicit grid in row-major order; there are no implicit tracks, so an
//!   item that finds no free cell is not shown, and lines outside the grid clamp to it.
//! * Any other box (`display: normal`) stacks its children top to bottom at full width.
//! * `padding` and `margin` are whole cells; `auto` margins are zero.
//! * `font-size` is the text scale: `round(font-size / cell height)`, from 1 to 4. A glyph is a
//!   block `scale` cells wide and `ceil(scale * cell width / cell height)` rows high (the
//!   clock-typography rule that keeps it physically square). `letter-spacing` adds whole cells
//!   between glyphs; `text-align` places each line; `white-space: normal` collapses spaces and
//!   wraps at spaces, `nowrap` collapses without wrapping and `pre` keeps every space.
//!
//! Text runs in logical order, left to right: there is no bidirectional reordering (text
//! cannot carry bidi controls), so right-to-left scripts show in memory order. Combining marks
//! cannot occupy a cell of their own and are dropped; any other scalar the glyph table cannot
//! draw becomes its fallback glyph, exactly as on the clock-typography path.
//!
//! `@container` queries and percentages on widgets see the boxes of the previous layout pass:
//! a layout that changes a box re-evaluates styles and lays out once more (one bounded
//! iteration), never more.
//!
//! # Drawing
//!
//! Widgets draw in tree order: background colour over the border box, then text in the
//! content box, then children. Everything a widget draws is clipped to its own border box and
//! to every ancestor's, and nothing is drawn outside the overlay layer's box. A widget with a
//! transform renders its subtree off-screen and is painted through [`crate::style::paint`]
//! (inverse cell sampling, no stretch); the overlay layer's own transform, opacity and
//! `mix-blend-mode` apply the same way.
//!
//! Layout runs only when styles change (re-layout, parameters, a running animation or
//! transition) or a clock's displayed text changes; the per-step work is a clock-unit check.

use ascii_convert::GlyphTable;
use ascii_core::{Error, MalformedReason};
use ascii_package::CompositeMode;
use ascii_program::fixed::ONE;
use ascii_program::{OverlayLayoutParams, WidgetKind};

use crate::clock_typography::{
    CLOCK_TYPOGRAPHY_MAX_SCALE, CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS,
    CLOCK_TYPOGRAPHY_UTC_OFFSET_MINUTES, ClockFormat, ClockLocale, clock_unit_ms, format_clock,
    glyph_rows_exact, table_has,
};
use crate::descriptor::{
    GeneratorDescriptor, GeneratorLimits, MotionPolicy, ResourceEstimatePolicy,
};
use crate::determinism::MAX_NODE_ID_BYTES;
use crate::effects::composite::composite_cell;
use crate::generator::SceneGenerator;
use crate::nodes::{CharCell, CharFrame};
use crate::params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_RUNTIME_RESOURCE_BYTES,
    MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::ApprovedSnapshots;
use crate::style::{
    CellBox, Computed, ComputedStyle, Paint, SceneTime, StyleEngine, StyleEnv, paint,
};
use crate::viewport::{Axis, MediaPreferences, ViewportMetrics};

const MS_PER_MINUTE: i64 = 60_000;

/// Generator-local metadata only; the portable node is `overlay-layout` in scene 1.4.
pub const OVERLAY_LAYOUT_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.overlay-layout",
    version: 1,
    parameter_schema_version: 1,
    parameters: &[],
    limits: GeneratorLimits {
        max_columns: MAX_GRID_DIMENSION,
        max_rows: MAX_GRID_DIMENSION,
        max_cells: MAX_GRID_CELLS,
        max_node_id_bytes: MAX_NODE_ID_BYTES,
        max_particles: 0,
        default_catch_up_steps: 4,
        max_catch_up_steps: MAX_CATCH_UP_STEPS,
        max_runtime_resource_bytes: OVERLAY_RUNTIME_LIMITS.max_bytes,
        max_work_units_per_advance: MAX_SIMULATION_WORK_UNITS,
        max_velocity_q16: 0,
        max_acceleration_q16: 0,
        max_lifetime_ticks: 0,
    },
    supported_signals: &[],
    reduced_motion: MotionPolicy::FreezeWhenBackgroundMotionDisabled,
    deterministic_export: true,
    presets: &[],
    resource_estimate: ResourceEstimatePolicy {
        character_bytes_per_cell: core::mem::size_of::<CharCell>() as u64,
        particle_record_bytes: 0,
        excludes_allocator_overhead: true,
    },
};

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

/// Shares `total` cells by `weights`: the floor of each exact share, then the remaining cells
/// one each to the positively weighted entries from first to last. All zero (or a non-positive
/// `total`) shares nothing.
#[must_use]
pub fn distribute(total: i64, weights: &[i128]) -> Vec<i64> {
    let sum: i128 = weights.iter().map(|w| (*w).max(0)).sum();
    if total <= 0 || sum == 0 {
        return vec![0; weights.len()];
    }
    let mut shares: Vec<i64> = weights
        .iter()
        .map(|w| i64::try_from(i128::from(total) * (*w).max(0) / sum).unwrap_or(0))
        .collect();
    let mut left = total - shares.iter().sum::<i64>();
    for (share, weight) in shares.iter_mut().zip(weights) {
        if left == 0 {
            break;
        }
        if *weight > 0 {
            *share += 1;
            left -= 1;
        }
    }
    shares
}

/// The host clock of an overlay's clock widgets: a chosen start timestamp (never the
/// operating-system clock) and a fixed UTC offset, as on the clock-typography path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayClock {
    start_timestamp_unix_ms: i64,
    utc_offset_minutes: i16,
    locale: ClockLocale,
}

impl OverlayClock {
    /// # Errors
    ///
    /// A timestamp or offset outside the clock-typography ranges.
    pub fn new(
        start_timestamp_unix_ms: i64,
        utc_offset_minutes: i16,
        locale: ClockLocale,
    ) -> Result<Self, Error> {
        if !(0..=CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS).contains(&start_timestamp_unix_ms)
            || !CLOCK_TYPOGRAPHY_UTC_OFFSET_MINUTES.contains(&utc_offset_minutes)
        {
            return Err(invalid());
        }
        Ok(Self {
            start_timestamp_unix_ms,
            utc_offset_minutes,
            locale,
        })
    }

    /// The local wall time at fixed step `step` of a `hz` simulation.
    #[must_use]
    pub fn local_ms(&self, step: u64, hz: u16) -> i64 {
        let elapsed = u128::from(step) * 1_000 / u128::from(hz.max(1));
        let elapsed = i64::try_from(elapsed).unwrap_or(i64::MAX);
        self.start_timestamp_unix_ms
            .saturating_add(elapsed)
            .min(CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS)
            + i64::from(self.utc_offset_minutes) * MS_PER_MINUTE
    }
}

impl Default for OverlayClock {
    fn default() -> Self {
        Self {
            start_timestamp_unix_ms: 0,
            utc_offset_minutes: 0,
            locale: ClockLocale::EnUs,
        }
    }
}

/// The overlay's runtime ceilings: the shared work ceiling, and the shared byte ceiling plus
/// the frames of the deepest transformed widget chain at the largest grid.
const OVERLAY_RUNTIME_LIMITS: crate::generator::sealed::RuntimeLimits =
    crate::generator::sealed::RuntimeLimits {
        max_bytes: MAX_RUNTIME_RESOURCE_BYTES
            + (3 + ascii_program::limits::MAX_WIDGET_DEPTH as u64)
                * MAX_GRID_CELLS
                * core::mem::size_of::<CharCell>() as u64,
        max_work_units: MAX_SIMULATION_WORK_UNITS,
    };

/// One widget's laid-out boxes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WidgetBox {
    /// The border box in grid cells.
    pub border: CellBox,
    /// The content box (border box less padding).
    pub content: CellBox,
    /// Whether the widget is laid out and drawn (`display: none` and unplaceable grid items
    /// are not).
    pub shown: bool,
}

/// Whether `ch` is a combining mark (it cannot occupy a cell of its own).
fn is_combining(ch: char) -> bool {
    matches!(u32::from(ch),
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2
        | 0x05C4..=0x05C5 | 0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670
        | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7..=0x06E8 | 0x06EA..=0x06ED
        | 0x0900..=0x0903 | 0x093A..=0x094F | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E
        | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x200B..=0x200D | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F)
}

/// The drawable scalars of `text`: combining marks dropped, anything the table cannot draw
/// replaced by `fallback`.
fn sanitize(text: &str, glyph_table: &GlyphTable, fallback: char, out: &mut Vec<char>) {
    out.clear();
    for ch in text.chars().filter(|ch| !is_combining(*ch)) {
        out.push(if ch == ' ' || table_has(glyph_table, ch) {
            ch
        } else {
            fallback
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Display {
    None,
    Block,
    Flex,
    Grid,
    Leaf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Track {
    Cells(i64),
    Fr(i64),
    Auto,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WhiteSpace {
    Normal,
    NoWrap,
    Pre,
}

/// One widget's style resolved to cells.
#[derive(Clone, Debug)]
struct Spec {
    children: Vec<usize>,
    display: Display,
    row: bool,
    reverse: bool,
    wrap: bool,
    wrap_reverse: bool,
    justify: &'static str,
    align: &'static str,
    row_gap: i64,
    column_gap: i64,
    grow: i64,
    shrink: i64,
    basis_px: Option<i32>,
    width: Option<i64>,
    height: Option<i64>,
    /// top, right, bottom, left
    padding: [i64; 4],
    margin: [i64; 4],
    columns: Vec<Track>,
    rows: Vec<Track>,
    column_place: (Option<i32>, Option<i32>),
    row_place: (Option<i32>, Option<i32>),
    scale: i64,
    glyph_rows: i64,
    spacing: i64,
    text_align: TextAlign,
    white_space: WhiteSpace,
}

fn cells(metrics: ViewportMetrics, px: i32, axis: Axis) -> i64 {
    if px <= 0 {
        0
    } else {
        metrics.snap_size(i64::from(px), axis)
    }
}

fn px_of(computed: Option<&Computed>) -> Option<i32> {
    match computed {
        Some(Computed::Px(px)) => Some(*px),
        Some(Computed::Num(0)) => Some(0),
        _ => None,
    }
}

fn sides(style: &ComputedStyle, property: &str, metrics: ViewportMetrics) -> [i64; 4] {
    let mut out = [0; 4];
    if let Some(Computed::List(items)) = style.value(property) {
        for (side, item) in items.iter().take(4).enumerate() {
            let axis = if side % 2 == 0 { Axis::Y } else { Axis::X };
            out[side] = px_of(Some(item)).map_or(0, |px| cells(metrics, px, axis));
        }
    }
    out
}

fn line_of(computed: &Computed) -> Option<i32> {
    match computed {
        Computed::Int(line) => Some(*line),
        _ => None,
    }
}

fn place_of(style: &ComputedStyle, property: &str) -> (Option<i32>, Option<i32>) {
    match style.value(property) {
        Some(Computed::List(items)) => (
            items.first().and_then(line_of),
            items.get(1).and_then(line_of),
        ),
        Some(single) => (line_of(single), None),
        None => (None, None),
    }
}

fn tracks_of(
    style: &ComputedStyle,
    property: &str,
    metrics: ViewportMetrics,
    axis: Axis,
) -> Vec<Track> {
    match style.value(property) {
        Some(Computed::List(items)) => items
            .iter()
            .map(|item| match item {
                Computed::Fr(weight) => Track::Fr(i64::from(*weight)),
                Computed::Px(px) => Track::Cells(cells(metrics, *px, axis)),
                _ => Track::Auto,
            })
            .collect(),
        _ => Vec::new(),
    }
}

impl Spec {
    fn of(style: &ComputedStyle, kind: WidgetKind, metrics: ViewportMetrics) -> Self {
        let keyword = |property| style.keyword(property).unwrap_or("normal");
        let display = if !style.rendered() {
            Display::None
        } else {
            match (kind, keyword("display")) {
                (_, "none") => Display::None,
                (WidgetKind::Box, "flex") => Display::Flex,
                (WidgetKind::Box, "grid") => Display::Grid,
                (WidgetKind::Box, _) => Display::Block,
                _ => Display::Leaf,
            }
        };
        let direction = keyword("flex-direction");
        let wrap = keyword("flex-wrap");
        let gap = |longhand: &str, index: usize, axis: Axis| {
            let long = px_of(style.value(longhand)).unwrap_or(0);
            let px = if long > 0 {
                long
            } else {
                match style.value("gap") {
                    Some(Computed::List(items)) => px_of(items.get(index)).unwrap_or(0),
                    _ => 0,
                }
            };
            cells(metrics, px, axis)
        };
        let number = |property: &str, default: i32| match style.value(property) {
            Some(Computed::Num(value)) => i64::from((*value).max(0)),
            _ => i64::from(default),
        };
        let cell_h = metrics.cells_to_px_q16(1, Axis::Y).max(1);
        let font = style.font_size_px().max(0);
        let scale = ((i64::from(font) + i64::from(cell_h) / 2) / i64::from(cell_h))
            .clamp(1, i64::from(CLOCK_TYPOGRAPHY_MAX_SCALE));
        let glyph_rows = i64::from(glyph_rows_exact(
            u8::try_from(scale).unwrap_or(1),
            u64::from(metrics.width_px()) * u64::from(metrics.rows()),
            u64::from(metrics.height_px()) * u64::from(metrics.columns()),
        ));
        Self {
            children: Vec::new(),
            display,
            row: matches!(direction, "row" | "row-reverse"),
            reverse: direction.ends_with("-reverse"),
            wrap: wrap != "nowrap" && wrap != "normal",
            wrap_reverse: wrap == "wrap-reverse",
            justify: keyword("justify-content"),
            align: keyword("align-items"),
            row_gap: gap("row-gap", 0, Axis::Y),
            column_gap: gap("column-gap", 1, Axis::X),
            grow: number("flex-grow", 0),
            shrink: number("flex-shrink", ONE),
            basis_px: px_of(style.value("flex-basis")),
            width: px_of(style.value("width")).map(|px| cells(metrics, px, Axis::X)),
            height: px_of(style.value("height")).map(|px| cells(metrics, px, Axis::Y)),
            padding: sides(style, "padding", metrics),
            margin: sides(style, "margin", metrics),
            columns: tracks_of(style, "grid-template-columns", metrics, Axis::X),
            rows: tracks_of(style, "grid-template-rows", metrics, Axis::Y),
            column_place: place_of(style, "grid-column"),
            row_place: place_of(style, "grid-row"),
            scale,
            glyph_rows,
            spacing: px_of(style.value("letter-spacing"))
                .map_or(0, |px| cells(metrics, px, Axis::X)),
            text_align: match keyword("text-align") {
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::Right,
                _ => TextAlign::Left,
            },
            white_space: match keyword("white-space") {
                "pre" => WhiteSpace::Pre,
                "nowrap" => WhiteSpace::NoWrap,
                _ => WhiteSpace::Normal,
            },
        }
    }

    fn line_width(&self, glyphs: usize) -> i64 {
        let n = glyphs as i64;
        if n == 0 {
            0
        } else {
            n * self.scale + (n - 1) * self.spacing
        }
    }
}

fn inset(border: CellBox, padding: [i64; 4]) -> CellBox {
    CellBox {
        x: border.x + padding[3],
        y: border.y + padding[0],
        width: (border.width - padding[1] - padding[3]).max(0),
        height: (border.height - padding[0] - padding[2]).max(0),
    }
}

fn intersect(a: CellBox, b: CellBox) -> CellBox {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    CellBox {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0),
        height: (y1 - y0).max(0),
    }
}

/// Lines of `text` for a content width (`None`: unbounded).
fn text_lines(spec: &Spec, text: &[char], width: Option<i64>) -> Vec<Vec<char>> {
    if text.is_empty() {
        return Vec::new();
    }
    if spec.white_space == WhiteSpace::Pre {
        return vec![text.to_vec()];
    }
    let words: Vec<&[char]> = text
        .split(|ch| *ch == ' ')
        .filter(|word| !word.is_empty())
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<Vec<char>> = Vec::new();
    let mut line: Vec<char> = Vec::new();
    for word in words {
        if line.is_empty() {
            line.extend_from_slice(word);
            continue;
        }
        let fits = match (spec.white_space, width) {
            (WhiteSpace::Normal, Some(width)) => {
                spec.line_width(line.len() + 1 + word.len()) <= width
            }
            _ => true,
        };
        if fits {
            line.push(' ');
            line.extend_from_slice(word);
        } else {
            lines.push(std::mem::take(&mut line));
            line.extend_from_slice(word);
        }
    }
    lines.push(line);
    lines
}

fn text_size(spec: &Spec, lines: &[Vec<char>]) -> (i64, i64) {
    let width = lines
        .iter()
        .map(|l| spec.line_width(l.len()))
        .max()
        .unwrap_or(0);
    (width, lines.len() as i64 * spec.glyph_rows)
}

/// A layout pass over one overlay's widgets.
struct Pass<'a> {
    metrics: ViewportMetrics,
    specs: Vec<Spec>,
    texts: &'a [Vec<char>],
    out: Vec<WidgetBox>,
    lines: Vec<Vec<Vec<char>>>,
    measured: Vec<Option<(i64, i64)>>,
}

impl Pass<'_> {
    fn shown(&self, widget: usize) -> bool {
        self.specs[widget].display != Display::None
    }

    fn padding_x(&self, widget: usize) -> i64 {
        self.specs[widget].padding[1] + self.specs[widget].padding[3]
    }

    fn padding_y(&self, widget: usize) -> i64 {
        self.specs[widget].padding[0] + self.specs[widget].padding[2]
    }

    /// The max-content border-box size.
    /// The automatic minimum main size of a flex item: in a row, a `text` or `clock` leaf
    /// does not shrink below its longest unbreakable run (its whole line when it does not
    /// wrap); boxes and column items may shrink to zero.
    fn min_main(&self, widget: usize, row: bool) -> i64 {
        let spec = &self.specs[widget];
        if !row || spec.display != Display::Leaf {
            return 0;
        }
        let lines = text_lines(spec, &self.texts[widget], Some(0));
        let width = text_size(spec, &lines).0 + self.padding_x(widget);
        spec.width.map_or(width, |explicit| explicit.min(width))
    }

    fn measure(&mut self, widget: usize) -> (i64, i64) {
        if let Some(size) = self.measured[widget] {
            return size;
        }
        let spec = self.specs[widget].clone();
        let (mut width, mut height) = match spec.display {
            Display::None => (0, 0),
            Display::Leaf => {
                let lines = text_lines(&spec, &self.texts[widget], None);
                text_size(&spec, &lines)
            }
            Display::Block | Display::Flex => {
                let row = spec.display == Display::Flex && spec.row;
                let kids: Vec<usize> = spec
                    .children
                    .iter()
                    .copied()
                    .filter(|k| self.shown(*k))
                    .collect();
                let (mut main, mut cross) = (0_i64, 0_i64);
                for (n, kid) in kids.iter().enumerate() {
                    let (w, h) = self.measure(*kid);
                    let m = self.specs[*kid].margin;
                    let (w, h) = (w + m[1] + m[3], h + m[0] + m[2]);
                    let (along, across) = if row { (w, h) } else { (h, w) };
                    let gap = if row { spec.column_gap } else { spec.row_gap };
                    main += along + if n > 0 { gap } else { 0 };
                    cross = cross.max(across);
                }
                if row { (main, cross) } else { (cross, main) }
            }
            Display::Grid => {
                let (columns, rows) = self.grid_tracks(&spec);
                let places = self.grid_places(&spec, columns.len(), rows.len());
                let mut col_size = vec![0_i64; columns.len()];
                let mut row_size = vec![0_i64; rows.len()];
                for (kid, place) in &places {
                    let Some(((c0, c1), (r0, r1))) = place else {
                        continue;
                    };
                    let (w, h) = self.measure(*kid);
                    let m = self.specs[*kid].margin;
                    if c1 - c0 == 1 {
                        col_size[*c0] = col_size[*c0].max(w + m[1] + m[3]);
                    }
                    if r1 - r0 == 1 {
                        row_size[*r0] = row_size[*r0].max(h + m[0] + m[2]);
                    }
                }
                let total = |tracks: &[Track], content: &[i64], gap: i64| -> i64 {
                    let sum: i64 = tracks
                        .iter()
                        .zip(content)
                        .map(|(track, content)| match track {
                            Track::Cells(cells) => *cells,
                            Track::Fr(0) => 0,
                            _ => *content,
                        })
                        .sum();
                    sum + gap * (tracks.len() as i64 - 1).max(0)
                };
                (
                    total(&columns, &col_size, spec.column_gap),
                    total(&rows, &row_size, spec.row_gap),
                )
            }
        };
        width += self.padding_x(widget);
        height += self.padding_y(widget);
        let size = (spec.width.unwrap_or(width), spec.height.unwrap_or(height));
        self.measured[widget] = Some(size);
        size
    }

    /// The border-box height at border-box `width` (text wraps to it).
    fn height_for_width(&mut self, widget: usize, width: i64) -> i64 {
        let spec = &self.specs[widget];
        if let Some(height) = spec.height {
            return height;
        }
        if spec.display == Display::Leaf {
            let content = (width - self.padding_x(widget)).max(0);
            let lines = text_lines(spec, &self.texts[widget], Some(content));
            return text_size(spec, &lines).1 + self.padding_y(widget);
        }
        self.measure(widget).1
    }

    fn grid_tracks(&self, spec: &Spec) -> (Vec<Track>, Vec<Track>) {
        let or_auto = |tracks: &Vec<Track>| {
            if tracks.is_empty() {
                vec![Track::Auto]
            } else {
                tracks.clone()
            }
        };
        (or_auto(&spec.columns), or_auto(&spec.rows))
    }

    /// Grid areas `((column start, end), (row start, end))` of the shown children, in order;
    /// `None` for an item that finds no free cell.
    #[allow(clippy::type_complexity)]
    fn grid_places(
        &self,
        spec: &Spec,
        columns: usize,
        rows: usize,
    ) -> Vec<(usize, Option<((usize, usize), (usize, usize))>)> {
        let resolve = |place: (Option<i32>, Option<i32>), count: usize| -> Option<(usize, usize)> {
            let count = count as i64;
            let line = |n: i32| -> i64 {
                let n = i64::from(n);
                // Line `n` counts from 1; line `-1` is the last line (`count + 1`).
                let zero_based = if n > 0 { n - 1 } else { count + 1 + n };
                zero_based.clamp(0, count)
            };
            let (start, end) = match place {
                (None, _) => return None,
                (Some(start), None) => {
                    let s = line(start).min(count - 1);
                    (s, s + 1)
                }
                (Some(a), Some(b)) => {
                    let (mut s, mut e) = (line(a), line(b));
                    if s > e {
                        std::mem::swap(&mut s, &mut e);
                    }
                    if s == e {
                        e = s + 1;
                    }
                    if e > count {
                        e = count;
                        s = s.min(e - 1);
                    }
                    (s, e)
                }
            };
            Some((usize::try_from(start).ok()?, usize::try_from(end).ok()?))
        };
        let kids: Vec<usize> = spec
            .children
            .iter()
            .copied()
            .filter(|k| self.shown(*k))
            .collect();
        let mut taken = vec![false; columns * rows];
        let mut out: Vec<(usize, Option<((usize, usize), (usize, usize))>)> =
            kids.iter().map(|k| (*k, None)).collect();
        let mark = |taken: &mut Vec<bool>, c: (usize, usize), r: (usize, usize)| {
            for row in r.0..r.1 {
                for column in c.0..c.1 {
                    taken[row * columns + column] = true;
                }
            }
        };
        let free = |taken: &Vec<bool>, c: (usize, usize), r: (usize, usize)| {
            (r.0..r.1).all(|row| (c.0..c.1).all(|column| !taken[row * columns + column]))
        };
        // Fully placed items first, then the rest in order, row-major into free cells.
        for (index, kid) in kids.iter().enumerate() {
            let s = &self.specs[*kid];
            if let (Some(c), Some(r)) =
                (resolve(s.column_place, columns), resolve(s.row_place, rows))
            {
                mark(&mut taken, c, r);
                out[index].1 = Some((c, r));
            }
        }
        for (index, kid) in kids.iter().enumerate() {
            if out[index].1.is_some() {
                continue;
            }
            let s = &self.specs[*kid];
            let fixed_c = resolve(s.column_place, columns);
            let fixed_r = resolve(s.row_place, rows);
            'search: for row in 0..rows {
                for column in 0..columns {
                    let c = fixed_c.unwrap_or((column, column + 1));
                    let r = fixed_r.unwrap_or((row, row + 1));
                    if (fixed_c.is_some() && column != c.0) || (fixed_r.is_some() && row != r.0) {
                        continue;
                    }
                    if free(&taken, c, r) {
                        mark(&mut taken, c, r);
                        out[index].1 = Some((c, r));
                        break 'search;
                    }
                }
            }
        }
        out
    }

    fn place(&mut self, widget: usize, border: CellBox) {
        let spec = self.specs[widget].clone();
        let content = inset(border, spec.padding);
        self.out[widget] = WidgetBox {
            border,
            content,
            shown: true,
        };
        match spec.display {
            Display::None => {}
            Display::Leaf => {
                self.lines[widget] = text_lines(&spec, &self.texts[widget], Some(content.width));
            }
            Display::Block | Display::Flex => self.flex(&spec, content),
            Display::Grid => self.grid(&spec, content),
        }
    }

    fn flex(&mut self, spec: &Spec, content: CellBox) {
        let block = spec.display == Display::Block;
        let row = !block && spec.row;
        let reverse = !block && spec.reverse;
        let wrap = !block && spec.wrap;
        let wrap_reverse = !block && spec.wrap_reverse;
        let justify = if block { "flex-start" } else { spec.justify };
        let align = if block { "stretch" } else { spec.align };
        let (main_size, cross_size) = if row {
            (content.width, content.height)
        } else {
            (content.height, content.width)
        };
        let (main_gap, cross_gap) = if row {
            (spec.column_gap, spec.row_gap)
        } else {
            (spec.row_gap, spec.column_gap)
        };
        let kids: Vec<usize> = spec
            .children
            .iter()
            .copied()
            .filter(|k| self.shown(*k))
            .collect();
        if kids.is_empty() {
            return;
        }
        // (main start, main end, cross start, cross end)
        let margins: Vec<(i64, i64, i64, i64)> = kids
            .iter()
            .map(|k| {
                let m = self.specs[*k].margin;
                if row {
                    (m[3], m[1], m[0], m[2])
                } else {
                    (m[0], m[2], m[3], m[1])
                }
            })
            .collect();
        let stretches = |align: &str| matches!(align, "stretch" | "normal");
        let mut main: Vec<i64> = Vec::with_capacity(kids.len());
        for (j, kid) in kids.iter().enumerate() {
            let s = self.specs[*kid].clone();
            let explicit_main = if row { s.width } else { s.height };
            let axis = if row { Axis::X } else { Axis::Y };
            let basis = match (s.basis_px, explicit_main) {
                (Some(px), _) => cells(self.metrics, px, axis),
                (None, Some(size)) => size,
                (None, None) if row => self.measure(*kid).0,
                (None, None) => {
                    let width = match s.width {
                        Some(width) => width,
                        None if stretches(align) => {
                            (cross_size - margins[j].2 - margins[j].3).max(0)
                        }
                        None => self.measure(*kid).0,
                    };
                    self.height_for_width(*kid, width)
                }
            };
            main.push(basis.max(0));
        }
        let outer = |main: &[i64], j: usize| main[j] + margins[j].0 + margins[j].1;
        // Lines.
        let mut lines: Vec<Vec<usize>> = Vec::new();
        if wrap {
            let mut line: Vec<usize> = Vec::new();
            let mut used = 0_i64;
            for j in 0..kids.len() {
                let size = outer(&main, j);
                if !line.is_empty() && used + main_gap + size > main_size {
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                }
                used += if line.is_empty() { 0 } else { main_gap } + size;
                line.push(j);
            }
            lines.push(line);
        } else {
            lines.push((0..kids.len()).collect());
        }
        // Flexible lengths.
        for line in &lines {
            let used: i64 = line.iter().map(|j| outer(&main, *j)).sum::<i64>()
                + main_gap * (line.len() as i64 - 1);
            let free = main_size - used;
            if free > 0 {
                let weights: Vec<i128> = line
                    .iter()
                    .map(|j| i128::from(self.specs[kids[*j]].grow))
                    .collect();
                for (j, share) in line.iter().zip(distribute(free, &weights)) {
                    main[*j] += share;
                }
            } else if free < 0 {
                // Shrink weighted by base size; an item that would go below its automatic
                // minimum is frozen there and the rest of the overflow is shared again.
                let floors: Vec<i64> = line
                    .iter()
                    .map(|j| self.min_main(kids[*j], row).min(main[*j]))
                    .collect();
                let mut frozen = vec![false; line.len()];
                let mut overflow = -free;
                for _ in 0..=line.len() {
                    let weights: Vec<i128> = line
                        .iter()
                        .zip(&frozen)
                        .map(|(j, frozen)| {
                            if *frozen {
                                0
                            } else {
                                i128::from(self.specs[kids[*j]].shrink) * i128::from(main[*j])
                            }
                        })
                        .collect();
                    if overflow <= 0 || weights.iter().all(|w| *w == 0) {
                        break;
                    }
                    let shares = distribute(overflow, &weights);
                    let violated: Vec<usize> = (0..line.len())
                        .filter(|n| !frozen[*n] && main[line[*n]] - shares[*n] < floors[*n])
                        .collect();
                    if violated.is_empty() {
                        for (j, share) in line.iter().zip(shares) {
                            main[*j] -= share;
                        }
                        break;
                    }
                    for n in violated {
                        overflow -= main[line[n]] - floors[n];
                        main[line[n]] = floors[n];
                        frozen[n] = true;
                    }
                }
            }
        }
        // Cross sizes.
        let mut cross: Vec<i64> = Vec::with_capacity(kids.len());
        for (j, kid) in kids.iter().enumerate() {
            let s = &self.specs[*kid];
            let explicit = if row { s.height } else { s.width };
            let size = match explicit {
                Some(size) => size,
                None if row => self.height_for_width(*kid, main[j]),
                None => self.measure(*kid).0,
            };
            cross.push(size.max(0));
        }
        let mut line_cross: Vec<i64> = lines
            .iter()
            .map(|line| {
                if wrap {
                    line.iter()
                        .map(|j| cross[*j] + margins[*j].2 + margins[*j].3)
                        .max()
                        .unwrap_or(0)
                } else {
                    cross_size
                }
            })
            .collect();
        if wrap {
            let used: i64 = line_cross.iter().sum::<i64>() + cross_gap * (lines.len() as i64 - 1);
            let extra = cross_size - used;
            for (size, share) in line_cross
                .iter_mut()
                .zip(distribute(extra, &vec![1; lines.len()]))
            {
                *size += share;
            }
        }
        for (line, size) in lines.iter().zip(&line_cross) {
            for j in line {
                let explicit = {
                    let s = &self.specs[kids[*j]];
                    if row { s.height } else { s.width }
                };
                if stretches(align) && explicit.is_none() {
                    cross[*j] = (size - margins[*j].2 - margins[*j].3).max(0);
                }
            }
        }
        // Positions.
        let mut main_pos = vec![0_i64; kids.len()];
        let mut cross_pos = vec![0_i64; kids.len()];
        let mut cursor = 0_i64;
        for (line, size) in lines.iter().zip(&line_cross) {
            let n = line.len();
            let used: i64 =
                line.iter().map(|j| outer(&main, *j)).sum::<i64>() + main_gap * (n as i64 - 1);
            let free = main_size - used;
            let mut lead = 0_i64;
            let mut between = vec![0_i64; n.saturating_sub(1)];
            match justify {
                "flex-end" | "end" => lead = free,
                "center" => lead = free.div_euclid(2),
                "space-between" if n > 1 => between = distribute(free, &vec![1; n - 1]),
                "space-around" => {
                    let mut weights = vec![2_i128; n + 1];
                    weights[0] = 1;
                    weights[n] = 1;
                    let slots = distribute(free, &weights);
                    lead = slots[0];
                    between = slots[1..n].to_vec();
                }
                "space-evenly" => {
                    let slots = distribute(free, &vec![1; n + 1]);
                    lead = slots[0];
                    between = slots[1..n].to_vec();
                }
                _ => {}
            }
            let mut at = lead;
            for (k, j) in line.iter().enumerate() {
                main_pos[*j] = at + margins[*j].0;
                at += outer(&main, *j) + main_gap + between.get(k).copied().unwrap_or(0);
                let room = size - margins[*j].2 - margins[*j].3 - cross[*j];
                let offset = match align {
                    "flex-end" | "end" => room,
                    "center" => room.div_euclid(2),
                    _ => 0,
                };
                cross_pos[*j] = cursor + margins[*j].2 + offset;
            }
            cursor += size + cross_gap;
        }
        for (j, kid) in kids.iter().enumerate() {
            let mut m = main_pos[j];
            let mut c = cross_pos[j];
            if reverse {
                m = main_size - m - main[j];
            }
            if wrap_reverse {
                c = cross_size - c - cross[j];
            }
            let rect = if row {
                CellBox {
                    x: content.x + m,
                    y: content.y + c,
                    width: main[j],
                    height: cross[j],
                }
            } else {
                CellBox {
                    x: content.x + c,
                    y: content.y + m,
                    width: cross[j],
                    height: main[j],
                }
            };
            self.place(*kid, rect);
        }
    }

    fn grid(&mut self, spec: &Spec, content: CellBox) {
        let (columns, rows) = self.grid_tracks(spec);
        let places = self.grid_places(spec, columns.len(), rows.len());
        let size_tracks = |tracks: &[Track], content_sizes: &[i64], available: i64| -> Vec<i64> {
            let mut sizes: Vec<i64> = tracks
                .iter()
                .zip(content_sizes)
                .map(|(track, content)| match track {
                    Track::Cells(cells) => *cells,
                    Track::Auto => *content,
                    Track::Fr(_) => 0,
                })
                .collect();
            let free = available - sizes.iter().sum::<i64>();
            // Free space goes to the fr tracks; with none, `auto` tracks stretch equally
            // (CSS `justify-content` / `align-content: normal`).
            let has_fr = tracks.iter().any(|track| matches!(track, Track::Fr(_)));
            let weights: Vec<i128> = tracks
                .iter()
                .map(|track| match track {
                    Track::Fr(weight) => i128::from(*weight),
                    Track::Auto if !has_fr => 1,
                    _ => 0,
                })
                .collect();
            for (size, share) in sizes.iter_mut().zip(distribute(free, &weights)) {
                *size += share;
            }
            sizes
        };
        let gaps = |count: usize, gap: i64| gap * (count as i64 - 1).max(0);
        // Columns from max-content widths of single-column items.
        let mut col_content = vec![0_i64; columns.len()];
        for (kid, place) in &places {
            if let Some(((c0, c1), _)) = place
                && c1 - c0 == 1
            {
                let m = self.specs[*kid].margin;
                col_content[*c0] = col_content[*c0].max(self.measure(*kid).0 + m[1] + m[3]);
            }
        }
        let col_sizes = size_tracks(
            &columns,
            &col_content,
            content.width - gaps(columns.len(), spec.column_gap),
        );
        let span = |sizes: &[i64], (a, b): (usize, usize), gap: i64| -> i64 {
            sizes[a..b].iter().sum::<i64>() + gap * (b - a - 1) as i64
        };
        let mut row_content = vec![0_i64; rows.len()];
        for (kid, place) in &places {
            if let Some((c, (r0, r1))) = place
                && r1 - r0 == 1
            {
                let m = self.specs[*kid].margin;
                let width = self.specs[*kid].width.unwrap_or_else(|| {
                    (span(&col_sizes, *c, spec.column_gap) - m[1] - m[3]).max(0)
                });
                let height = self.height_for_width(*kid, width);
                row_content[*r0] = row_content[*r0].max(height + m[0] + m[2]);
            }
        }
        let row_sizes = size_tracks(
            &rows,
            &row_content,
            content.height - gaps(rows.len(), spec.row_gap),
        );
        let starts = |sizes: &[i64], origin: i64, gap: i64| -> Vec<i64> {
            let mut at = origin;
            sizes
                .iter()
                .map(|size| {
                    let start = at;
                    at += size + gap;
                    start
                })
                .collect()
        };
        let col_x = starts(&col_sizes, content.x, spec.column_gap);
        let row_y = starts(&row_sizes, content.y, spec.row_gap);
        for (kid, place) in places {
            let Some((c, r)) = place else {
                self.out[kid].shown = false;
                continue;
            };
            let m = self.specs[kid].margin;
            let area = CellBox {
                x: col_x[c.0],
                y: row_y[r.0],
                width: span(&col_sizes, c, spec.column_gap),
                height: span(&row_sizes, r, spec.row_gap),
            };
            let width = self.specs[kid]
                .width
                .unwrap_or((area.width - m[1] - m[3]).max(0));
            let room = (area.height - m[0] - m[2]).max(0);
            let (height, offset) = match (self.specs[kid].height, spec.align) {
                (None, "stretch" | "normal") => (room, 0),
                (explicit, align) => {
                    let height = explicit.unwrap_or_else(|| self.height_for_width(kid, width));
                    let free = room - height;
                    (
                        height,
                        match align {
                            "flex-end" | "end" => free,
                            "center" => free.div_euclid(2),
                            _ => 0,
                        },
                    )
                }
            };
            self.place(
                kid,
                CellBox {
                    x: area.x + m[3],
                    y: area.y + m[0] + offset,
                    width,
                    height,
                },
            );
        }
    }
}

/// Lays out the widgets of one overlay inside `overlay_box`.
///
/// `styles[i]` is the computed style of widget `i` and `texts[i]` its drawable text (empty for
/// boxes). Returns each widget's boxes and the wrapped lines of every text and clock widget.
#[must_use]
pub fn lay_out(
    params: &OverlayLayoutParams,
    styles: &[&ComputedStyle],
    texts: &[Vec<char>],
    overlay_box: CellBox,
    metrics: ViewportMetrics,
) -> (Vec<WidgetBox>, Vec<Vec<Vec<char>>>) {
    let count = params.widgets.len();
    if count == 0 || styles.len() != count || texts.len() != count {
        return (vec![WidgetBox::default(); count], vec![Vec::new(); count]);
    }
    let mut specs: Vec<Spec> = params
        .widgets
        .iter()
        .zip(styles)
        .map(|(widget, style)| Spec::of(style, widget.kind, metrics))
        .collect();
    for (index, widget) in params.widgets.iter().enumerate() {
        if let Some(parent) = widget.parent {
            specs[usize::from(parent)].children.push(index);
        }
    }
    // A hidden box hides its subtree.
    for index in 0..count {
        if let Some(parent) = params.widgets[index].parent
            && specs[usize::from(parent)].display == Display::None
        {
            specs[index].display = Display::None;
        }
    }
    let mut pass = Pass {
        metrics,
        specs,
        texts,
        out: vec![WidgetBox::default(); count],
        lines: vec![Vec::new(); count],
        measured: vec![None; count],
    };
    if pass.shown(0) {
        let root = pass.specs[0].clone();
        let m = root.margin;
        let border = CellBox {
            x: overlay_box.x + m[3],
            y: overlay_box.y + m[0],
            width: root
                .width
                .unwrap_or((overlay_box.width - m[1] - m[3]).max(0)),
            height: root
                .height
                .unwrap_or((overlay_box.height - m[0] - m[2]).max(0)),
        };
        pass.place(0, border);
    }
    (pass.out, pass.lines)
}

// --- drawing ------------------------------------------------------------------------------------

struct Drawing<'a> {
    params: &'a OverlayLayoutParams,
    boxes: &'a [WidgetBox],
    lines: &'a [Vec<Vec<char>>],
    styles: &'a [&'a ComputedStyle],
    specs: Vec<Spec>,
    metrics: ViewportMetrics,
    children: Vec<Vec<usize>>,
}

fn put(frame: &mut CharFrame, x: i64, y: i64, cell: CharCell) {
    let columns = i64::from(frame.grid().columns());
    let rows = i64::from(frame.grid().rows());
    if (0..columns).contains(&x) && (0..rows).contains(&y) {
        let slot = &mut frame.cells_mut()[(y * columns + x) as usize];
        *slot = composite_cell(*slot, cell, CompositeMode::Over, 256);
    }
}

fn blank_frame(metrics: ViewportMetrics) -> Result<CharFrame, Error> {
    CharFrame::filled(
        ascii_core::GridSize::new(metrics.columns(), metrics.rows()),
        CharCell::BLANK,
    )
}

/// The cells of `frame` inside `area` as a frame of `area`'s size (blank outside the grid).
fn crop(frame: &CharFrame, area: CellBox) -> Result<CharFrame, Error> {
    let width = u32::try_from(area.width).map_err(|_| invalid())?;
    let height = u32::try_from(area.height).map_err(|_| invalid())?;
    let mut out = CharFrame::filled(ascii_core::GridSize::new(width, height), CharCell::BLANK)?;
    let columns = i64::from(frame.grid().columns());
    let rows = i64::from(frame.grid().rows());
    for y in 0..area.height {
        for x in 0..area.width {
            let (gx, gy) = (area.x + x, area.y + y);
            if (0..columns).contains(&gx) && (0..rows).contains(&gy) {
                out.cells_mut()[(y * area.width + x) as usize] =
                    frame.cells()[(gy * columns + gx) as usize];
            }
        }
    }
    Ok(out)
}

impl Drawing<'_> {
    fn draw(&self, widget: usize, frame: &mut CharFrame, clip: CellBox) -> Result<(), Error> {
        let b = self.boxes[widget];
        if !b.shown || self.specs[widget].display == Display::None {
            return Ok(());
        }
        let style = self.styles[widget];
        let transform = style.transform();
        if transform.iter().all(|f| f.is_identity()) {
            return self.draw_direct(widget, frame, clip);
        }
        if b.border.width <= 0 || b.border.height <= 0 {
            return Ok(());
        }
        // Off-screen: the subtree in its own box, then painted through the transform. The
        // full-grid layer is released before painting, so a chain of transformed ancestors
        // holds one layer each plus one crop (see `scratch_bytes_for_dimensions`).
        let source = {
            let mut layer = blank_frame(self.metrics)?;
            self.draw_direct(widget, &mut layer, b.border)?;
            crop(&layer, b.border)?
        };
        paint(
            frame,
            self.metrics,
            &Paint {
                box_cells: b.border,
                transform: transform.to_vec(),
                origin: style.transform_origin(),
                opacity: ONE,
                mode: CompositeMode::Over,
            },
            &source,
            Some(clip),
        )
    }

    fn draw_direct(
        &self,
        widget: usize,
        frame: &mut CharFrame,
        clip: CellBox,
    ) -> Result<(), Error> {
        let b = self.boxes[widget];
        let style = self.styles[widget];
        let spec = &self.specs[widget];
        let area = intersect(b.border, clip);
        let background = style.background_color();
        if background[3] > 0 {
            for y in area.y..area.y + area.height {
                for x in area.x..area.x + area.width {
                    put(
                        frame,
                        x,
                        y,
                        CharCell {
                            ch: ' ',
                            fg: [0; 4],
                            bg: background,
                        },
                    );
                }
            }
        }
        if self.params.widgets[widget].kind != WidgetKind::Box {
            let text_clip = intersect(b.content, area);
            let color = style.color();
            for (index, line) in self.lines[widget].iter().enumerate() {
                let width = spec.line_width(line.len());
                let left = b.content.x
                    + match spec.text_align {
                        TextAlign::Left => 0,
                        TextAlign::Center => (b.content.width - width).div_euclid(2),
                        TextAlign::Right => b.content.width - width,
                    };
                let top = b.content.y + index as i64 * spec.glyph_rows;
                for (position, ch) in line.iter().enumerate() {
                    if *ch == ' ' {
                        continue;
                    }
                    let x0 = left + position as i64 * (spec.scale + spec.spacing);
                    for y in top..top + spec.glyph_rows {
                        for x in x0..x0 + spec.scale {
                            if (text_clip.x..text_clip.x + text_clip.width).contains(&x)
                                && (text_clip.y..text_clip.y + text_clip.height).contains(&y)
                            {
                                put(
                                    frame,
                                    x,
                                    y,
                                    CharCell {
                                        ch: *ch,
                                        fg: color,
                                        bg: [0; 4],
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
        for child in &self.children[widget] {
            self.draw(*child, frame, area)?;
        }
        Ok(())
    }
}

/// Draws laid-out widgets into a frame of the whole grid, clipped to `overlay_box`, then applies
/// the overlay layer's paint (transform, opacity, blend mode).
///
/// # Errors
///
/// Frame allocation failures and grid mismatches.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    params: &OverlayLayoutParams,
    boxes: &[WidgetBox],
    lines: &[Vec<Vec<char>>],
    styles: &[&ComputedStyle],
    overlay: &ComputedStyle,
    metrics: ViewportMetrics,
) -> Result<CharFrame, Error> {
    let mut content = blank_frame(metrics)?;
    let count = params.widgets.len();
    if count == 0 || boxes.len() != count || styles.len() != count || !overlay.rendered() {
        return Ok(content);
    }
    let mut children = vec![Vec::new(); count];
    for (index, widget) in params.widgets.iter().enumerate() {
        if let Some(parent) = widget.parent {
            children[usize::from(parent)].push(index);
        }
    }
    let drawing = Drawing {
        params,
        boxes,
        lines,
        styles,
        specs: params
            .widgets
            .iter()
            .zip(styles)
            .map(|(widget, style)| Spec::of(style, widget.kind, metrics))
            .collect(),
        metrics,
        children,
    };
    let overlay_box = overlay.box_cells();
    drawing.draw(0, &mut content, overlay_box)?;
    let layer = Paint::of(overlay);
    if layer.is_identity() && layer.opacity >= ONE && layer.mode == CompositeMode::Over {
        return Ok(content);
    }
    if overlay_box.width <= 0 || overlay_box.height <= 0 {
        return blank_frame(metrics);
    }
    let source = crop(&content, overlay_box)?;
    let mut out = blank_frame(metrics)?;
    paint(&mut out, metrics, &layer, &source, None)?;
    Ok(out)
}

// --- generator ----------------------------------------------------------------------------------

/// Runs one `overlay-layout` node: style evaluation on the scene timeline, layout, clocks and
/// drawing. Layout and drawing happen once per advance, after its fixed steps, and only when a
/// style or a clock's text changed.
pub struct OverlayLayoutGenerator<'a> {
    glyph_table: &'a GlyphTable,
    node_id: &'a str,
    params: OverlayLayoutParams,
    engine: StyleEngine,
    overlay: usize,
    /// Style element of each widget.
    elements: Vec<usize>,
    clock: OverlayClock,
    preferences: MediaPreferences,
    formats: Vec<Option<ClockFormat>>,
    hz: u16,
    step: u64,
    env: Option<StyleEnv>,
    fallback: char,
    texts: Vec<Vec<char>>,
    clock_keys: Vec<i64>,
    boxes: Vec<WidgetBox>,
    lines: Vec<Vec<Vec<char>>>,
    frame: Option<CharFrame>,
    pending: bool,
    dirty: bool,
    layouts: u64,
}

impl<'a> OverlayLayoutGenerator<'a> {
    /// Binds the widgets of `params` to the style elements of `engine` under the overlay layer
    /// `overlay` (an element index of the engine's tree).
    ///
    /// # Errors
    ///
    /// A widget missing from the tree, a non-overlay `overlay`, or a node id outside the
    /// generator limits.
    pub fn new(
        glyph_table: &'a GlyphTable,
        node_id: &'a str,
        params: OverlayLayoutParams,
        engine: StyleEngine,
        overlay: usize,
        clock: OverlayClock,
    ) -> Result<Self, Error> {
        if node_id.is_empty() || node_id.len() > MAX_NODE_ID_BYTES {
            return Err(invalid());
        }
        let tree = engine.tree();
        if tree.elements().get(overlay).is_none_or(|e| e.widget) || params.widgets.is_empty() {
            return Err(invalid());
        }
        let elements = params
            .widgets
            .iter()
            .map(|widget| tree.find_widget(overlay, &widget.id).ok_or_else(invalid))
            .collect::<Result<Vec<_>, _>>()?;
        let formats = params
            .widgets
            .iter()
            .map(|widget| match widget.kind {
                WidgetKind::Clock => widget.format.map(ClockFormat::parse).transpose(),
                _ => Ok(None),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let count = params.widgets.len();
        Ok(Self {
            glyph_table,
            node_id,
            params,
            engine,
            overlay,
            elements,
            clock,
            preferences: MediaPreferences::default(),
            formats,
            hz: 60,
            step: 0,
            env: None,
            fallback: ' ',
            texts: vec![Vec::new(); count],
            clock_keys: vec![i64::MIN; count],
            boxes: vec![WidgetBox::default(); count],
            lines: vec![Vec::new(); count],
            frame: None,
            pending: false,
            dirty: false,
            layouts: 0,
        })
    }

    /// Media preferences (reduced motion, contrast) for style evaluation.
    #[must_use]
    pub const fn with_preferences(mut self, preferences: MediaPreferences) -> Self {
        self.preferences = preferences;
        self
    }

    /// The style engine (for parameters and inspection).
    #[must_use]
    pub const fn engine(&self) -> &StyleEngine {
        &self.engine
    }

    /// The laid-out boxes of every widget.
    #[must_use]
    pub fn boxes(&self) -> &[WidgetBox] {
        &self.boxes
    }

    /// The last drawn frame (colours included).
    #[must_use]
    pub const fn frame(&self) -> Option<&CharFrame> {
        self.frame.as_ref()
    }

    /// Layout passes run so far.
    #[must_use]
    pub const fn layouts(&self) -> u64 {
        self.layouts
    }

    /// Sets an author parameter; the next advance re-evaluates styles and lays out again.
    ///
    /// # Errors
    ///
    /// The style engine's parameter errors.
    pub fn set_param(
        &mut self,
        id: &ascii_program::Ident,
        value: crate::style::ParamValue,
    ) -> Result<(), crate::style::StyleError> {
        self.engine.set_param(id, value)?;
        self.pending = true;
        Ok(())
    }

    fn has_clock(&self) -> bool {
        self.formats
            .iter()
            .any(|format| format.is_some_and(|f| clock_unit_ms(f).is_some()))
    }

    /// Rebuilds clock texts whose displayed unit changed; returns whether any did.
    fn refresh_clocks(&mut self) -> bool {
        let local_ms = self.clock.local_ms(self.step, self.hz);
        let mut changed = false;
        let mut text = String::new();
        for index in 0..self.formats.len() {
            let Some(format) = self.formats[index] else {
                continue;
            };
            let Some(unit) = clock_unit_ms(format) else {
                continue;
            };
            let key = local_ms.div_euclid(unit);
            if key == self.clock_keys[index] {
                continue;
            }
            self.clock_keys[index] = key;
            text.clear();
            format_clock(format, self.clock.locale, local_ms, &mut text);
            let mut chars = Vec::new();
            sanitize(&text, self.glyph_table, self.fallback, &mut chars);
            if chars != self.texts[index] {
                self.texts[index] = chars;
                changed = true;
            }
        }
        changed
    }

    fn styles(&self) -> Option<(Vec<&ComputedStyle>, &ComputedStyle)> {
        let styles = self
            .elements
            .iter()
            .map(|element| self.engine.computed(*element))
            .collect::<Option<Vec<_>>>()?;
        Some((styles, self.engine.computed(self.overlay)?))
    }

    /// One layout pass; returns whether any widget box changed.
    fn layout_once(&mut self, metrics: ViewportMetrics) -> bool {
        let Some((styles, overlay)) = self.styles() else {
            return false;
        };
        let (boxes, lines) = lay_out(
            &self.params,
            &styles,
            &self.texts,
            overlay.box_cells(),
            metrics,
        );
        self.layouts += 1;
        let changed = boxes != self.boxes;
        self.boxes = boxes;
        self.lines = lines;
        changed
    }

    /// Layout (with the one bounded container-query re-layout) and drawing.
    fn rebuild(&mut self, env: StyleEnv) -> Result<(), Error> {
        let metrics = env.metrics;
        if self.layout_once(metrics) {
            let widget_boxes: Vec<(usize, CellBox)> = self
                .elements
                .iter()
                .zip(&self.boxes)
                .filter(|(_, b)| b.shown)
                .map(|(element, b)| (*element, b.border))
                .collect();
            self.engine.set_widget_boxes(&widget_boxes);
            if self.engine.relayout(env) {
                self.layout_once(metrics);
            }
        }
        let Some((styles, overlay)) = self.styles() else {
            return Err(invalid());
        };
        let frame = draw(
            &self.params,
            &self.boxes,
            &self.lines,
            &styles,
            overlay,
            metrics,
        )?;
        if self.frame.as_ref() != Some(&frame) {
            self.frame = Some(frame);
            self.dirty = true;
        }
        Ok(())
    }

    /// The nesting depth of the widget tree (1 for a lone root; at most
    /// [`ascii_program::limits::MAX_WIDGET_DEPTH`]).
    fn tree_depth(&self) -> u64 {
        let mut depths: Vec<u64> = Vec::with_capacity(self.params.widgets.len());
        for widget in &self.params.widgets {
            let depth = widget
                .parent
                .and_then(|parent| depths.get(usize::from(parent)))
                .map_or(1, |parent| parent + 1);
            depths.push(depth);
        }
        depths.into_iter().max().unwrap_or(1)
    }

    fn work_per_advance(&self, dimensions: SceneDimensions) -> Result<u64, Error> {
        let cells = dimensions.cell_count() as u64;
        let widgets = self.params.widgets.len() as u64;
        let text = widgets
            * ascii_program::limits::MAX_WIDGET_TEXT_SCALARS as u64
            * u64::from(CLOCK_TYPOGRAPHY_MAX_SCALE).pow(2);
        // Layout (measure and place) is quadratic in the widget count at worst; drawing touches
        // every cell once per transformed subtree plus the final pass.
        cells
            .checked_mul(widgets + 2)
            .and_then(|draw| draw.checked_add(widgets * widgets * 8))
            .and_then(|work| work.checked_add(text))
            .ok_or(Error::SizeOverflow)
    }
}

impl crate::generator::sealed::Sealed for OverlayLayoutGenerator<'_> {
    fn runtime_limits(&self) -> crate::generator::sealed::RuntimeLimits {
        OVERLAY_RUNTIME_LIMITS
    }

    /// Steps only advance the scene clock; the layout, style and drawing work runs once per
    /// rendered frame, so an export of any length pays for one refresh.
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        if simulation_steps == 0 {
            return Ok(Some(0));
        }
        self.work_per_advance(dimensions).map(Some)
    }

    fn refresh_output(&mut self, dimensions: SceneDimensions) {
        let Some(env) = self.env else {
            return;
        };
        if !self.pending || env.metrics.columns() != dimensions.columns() {
            return;
        }
        self.pending = false;
        let time = SceneTime::new(self.step, self.hz);
        let restyled = self.engine.advance(time) | self.engine.relayout(env);
        let retexted = self.refresh_clocks();
        if restyled || retexted || self.frame.is_none() {
            // A failed allocation keeps the previous frame; prepare already proved the budget.
            let _ = self.rebuild(env);
        }
    }
}

impl SceneGenerator for OverlayLayoutGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &OVERLAY_LAYOUT_DESCRIPTOR
    }

    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        Ok(0)
    }

    fn scratch_bytes_for_dimensions(
        &self,
        _parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        // The overlay content and output frames, one off-screen layer per nesting level of
        // transformed widgets and one crop.
        let frames = 3 + self.tree_depth();
        (dimensions.cell_count() as u64)
            .checked_mul(core::mem::size_of::<CharCell>() as u64)
            .and_then(|bytes| bytes.checked_mul(frames))
            .ok_or(Error::SizeOverflow)
    }

    fn additional_work_units_per_advance(
        &self,
        dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        _max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        self.work_per_advance(dimensions)
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        self.fallback = ['\u{fffd}', '?', ' ']
            .into_iter()
            .find(|&candidate| table_has(self.glyph_table, candidate))
            .ok_or_else(invalid)?;
        self.hz = parameters.simulation_hz();
        self.step = 0;
        let env = StyleEnv {
            metrics: ViewportMetrics::new(dimensions, (8, 16)),
            preferences: self.preferences,
        };
        self.env = Some(env);
        for (index, widget) in self.params.widgets.iter().enumerate() {
            match (&widget.text, self.formats[index]) {
                (Some(text), _) => {
                    let mut chars = Vec::new();
                    sanitize(text.as_str(), self.glyph_table, self.fallback, &mut chars);
                    self.texts[index] = chars;
                }
                (None, Some(_)) => self.clock_keys[index] = i64::MIN,
                (None, None) => self.texts[index].clear(),
            }
        }
        self.engine.advance(SceneTime::new(0, self.hz));
        self.engine.relayout(env);
        self.refresh_clocks();
        self.frame = None;
        self.rebuild(env)?;
        self.engine.take_output_dirty();
        self.pending = false;
        self.dirty = false;
        Ok(())
    }

    fn step(
        &mut self,
        context: FixedStepContext,
        _dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        _snapshots: &ApprovedSnapshots<'_>,
    ) {
        self.step = context.step_index();
        if !self.engine.is_static() {
            self.pending = true;
            return;
        }
        if self.has_clock() {
            let local_ms = self.clock.local_ms(self.step, self.hz);
            let stale = self
                .formats
                .iter()
                .zip(&self.clock_keys)
                .any(|(format, key)| {
                    format
                        .and_then(clock_unit_ms)
                        .is_some_and(|unit| local_ms.div_euclid(unit) != *key)
                });
            self.pending |= stale;
        }
    }

    fn take_output_dirty(&mut self) -> bool {
        core::mem::take(&mut self.dirty)
    }

    fn is_static(&self) -> bool {
        if self.has_clock() {
            return false;
        }
        if self.env.is_none() {
            let tables = self.engine.tables();
            return tables.animations.is_empty();
        }
        self.engine.is_static() && !self.pending
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() {
            return;
        }
        match &self.frame {
            Some(frame) if frame.cells().len() == output.len() => {
                for (out, cell) in output.iter_mut().zip(frame.cells()) {
                    *out = cell.ch;
                }
            }
            _ => output.fill(' '),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distribute_floors_then_hands_out_the_remainder_left_to_right() {
        assert_eq!(distribute(10, &[1, 1, 1]), vec![4, 3, 3]);
        assert_eq!(distribute(2, &[1, 0, 1]), vec![1, 0, 1]);
        assert_eq!(distribute(5, &[0, 0]), vec![0, 0]);
        assert_eq!(distribute(-3, &[1, 1]), vec![0, 0]);
        assert_eq!(distribute(7, &[2, 1]), vec![5, 2]);
        assert_eq!(distribute(1, &[1, 1, 1]), vec![1, 0, 0]);
    }

    #[test]
    fn combining_marks_are_recognised() {
        assert!(is_combining('\u{0301}'));
        assert!(is_combining('\u{05B4}'));
        assert!(!is_combining('a'));
        assert!(!is_combining('\u{05D0}'));
    }
}
