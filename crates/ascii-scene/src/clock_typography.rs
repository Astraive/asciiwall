//! First-party safe text and clock typography with deterministic export timestamps.
//!
//! The generator never reads an operating-system clock or locale. The host supplies one chosen
//! start timestamp (Unix milliseconds) and one fixed UTC offset; the displayed time at fixed step
//! `n` is `start + n / simulation_hz`. Live playback and exact offline export therefore produce the
//! same cells for the same configuration. This family is an internal engine capability: it is not a
//! draft-v1 node kind and has no portable package parameters.
use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, MalformedReason, validate_grid_budget,
};

use crate::descriptor::{
    GeneratorDescriptor, GeneratorLimits, MotionPolicy, ParameterDefault, ParameterDescriptor,
    ParameterKind, PresetMotion, ResourceEstimatePolicy,
};
use crate::determinism::MAX_NODE_ID_BYTES;
use crate::generator::SceneGenerator;
use crate::params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_RUNTIME_RESOURCE_BYTES,
    MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::ApprovedSnapshots;

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::CONTAIN_CENTER;

/// Maximum number of Unicode scalar values in the supplied text.
pub const CLOCK_TYPOGRAPHY_MAX_TEXT_SCALARS: usize = 4_096;
/// Largest accepted glyph scale; each glyph covers `scale` columns by `(scale + 1) / 2` rows.
pub const CLOCK_TYPOGRAPHY_MAX_SCALE: u8 = 4;
/// Latest accepted start timestamp: 9999-12-31T23:59:59.999Z minus the largest UTC offset.
pub const CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS: i64 = 253_402_300_799_999 - 14 * 3_600_000;
/// Accepted fixed UTC offset range in minutes (UTC-12:00 to UTC+14:00).
pub const CLOCK_TYPOGRAPHY_UTC_OFFSET_MINUTES: core::ops::RangeInclusive<i16> = -720..=840;
/// Longest rendered clock string ("dd.MM.yyyy" and "hh:mm AM" are the widest).
const CLOCK_DISPLAY_CAPACITY: usize = 16;
const MS_PER_MINUTE: i64 = 60_000;
const MS_PER_DAY: i64 = 86_400_000;

const SCHEMA_VERSION: u32 = 1;
const PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "format",
        group: "Content",
        kind: ParameterKind::U16,
        minimum: Some(0.0),
        maximum: Some(5.0),
        default: ParameterDefault::U16(1),
        description: "0 static text, 1 HH:mm, 2 HH:mm:ss, 3 hh:mm a, 4 yyyy-MM-dd, 5 dd.MM.yyyy. Reset restores HH:mm.",
    },
    ParameterDescriptor {
        name: "alignment",
        group: "Layout",
        kind: ParameterKind::U16,
        minimum: Some(0.0),
        maximum: Some(2.0),
        default: ParameterDefault::U16(1),
        description: "0 left, 1 center, 2 right; overflow is clipped deterministically.",
    },
    ParameterDescriptor {
        name: "locale",
        group: "Content",
        kind: ParameterKind::U16,
        minimum: Some(0.0),
        maximum: Some(2.0),
        default: ParameterDefault::U16(0),
        description: "0 en-US, 1 en-GB, 2 de-DE; selects the 12-hour day-period marker only.",
    },
    ParameterDescriptor {
        name: "scale",
        group: "Layout",
        kind: ParameterKind::U16,
        minimum: Some(1.0),
        maximum: Some(CLOCK_TYPOGRAPHY_MAX_SCALE as f64),
        default: ParameterDefault::U16(1),
        description: "Glyph width in cells; height is half that, rounded up, for terminal aspect.",
    },
    ParameterDescriptor {
        name: "color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0xe0e0_e0ff),
        description: "Portable #RRGGBBAA foreground; the background is transparent.",
    },
];

/// Generator-local metadata only; it is not a package or application schema.
pub const CLOCK_TYPOGRAPHY_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.clock-typography",
    version: 1,
    parameter_schema_version: SCHEMA_VERSION,
    parameters: PARAMETERS,
    limits: GeneratorLimits {
        max_columns: MAX_GRID_DIMENSION,
        max_rows: MAX_GRID_DIMENSION,
        max_cells: MAX_GRID_CELLS,
        max_node_id_bytes: MAX_NODE_ID_BYTES,
        max_particles: 0,
        default_catch_up_steps: 4,
        max_catch_up_steps: MAX_CATCH_UP_STEPS,
        max_runtime_resource_bytes: MAX_RUNTIME_RESOURCE_BYTES,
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
        character_bytes_per_cell: core::mem::size_of::<char>() as u64,
        particle_record_bytes: 0,
        excludes_allocator_overhead: true,
    },
};

pub const CLOCK_TYPOGRAPHY_NODE_ID: &str = "builtin.clock-typography.default";

/// Reviewed clock-format allowlist. Anything else is rejected, never interpreted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockFormat {
    /// No clock: the supplied text is shown unchanged and no timer exists.
    StaticText,
    /// `HH:mm`
    Hours24Minutes,
    /// `HH:mm:ss`
    Hours24MinutesSeconds,
    /// `hh:mm a`
    Hours12Minutes,
    /// `yyyy-MM-dd`
    IsoDate,
    /// `dd.MM.yyyy`
    DayMonthYear,
}

impl ClockFormat {
    /// Parses one allowlisted pattern; `"text"` selects static text.
    pub fn parse(pattern: &str) -> Result<Self, Error> {
        Ok(match pattern {
            "text" => Self::StaticText,
            "HH:mm" => Self::Hours24Minutes,
            "HH:mm:ss" => Self::Hours24MinutesSeconds,
            "hh:mm a" => Self::Hours12Minutes,
            "yyyy-MM-dd" => Self::IsoDate,
            "dd.MM.yyyy" => Self::DayMonthYear,
            _ => return Err(invalid()),
        })
    }

    /// Milliseconds per displayed unit; `None` for static text.
    const fn unit_ms(self) -> Option<i64> {
        match self {
            Self::StaticText => None,
            Self::Hours24Minutes | Self::Hours12Minutes => Some(MS_PER_MINUTE),
            Self::Hours24MinutesSeconds => Some(1_000),
            Self::IsoDate | Self::DayMonthYear => Some(MS_PER_DAY),
        }
    }
}

/// Installed locale set. A locale only affects text (the day-period marker), never arithmetic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockLocale {
    EnUs,
    EnGb,
    DeDe,
}

impl ClockLocale {
    pub fn parse(tag: &str) -> Result<Self, Error> {
        match tag {
            "en-US" => Ok(Self::EnUs),
            "en-GB" => Ok(Self::EnGb),
            "de-DE" => Ok(Self::DeDe),
            _ => Err(invalid()),
        }
    }

    const fn day_period(self, pm: bool) -> &'static str {
        match (self, pm) {
            (Self::EnUs, false) => "AM",
            (Self::EnUs, true) => "PM",
            (Self::EnGb, false) => "am",
            (Self::EnGb, true) => "pm",
            (Self::DeDe, false) => "vm",
            (Self::DeDe, true) => "nm",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockAlignment {
    Left,
    Center,
    Right,
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

/// Validated, owned configuration. Every field is checked before any allocation by the runtime.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClockTypographyConfig {
    format: ClockFormat,
    text: String,
    alignment: ClockAlignment,
    locale: ClockLocale,
    scale: u8,
    start_timestamp_unix_ms: i64,
    utc_offset_minutes: i16,
    color_rgba: u32,
    frozen: bool,
}

impl ClockTypographyConfig {
    /// Validates text (at most 4096 scalars, no control characters), scale, offset and timestamp.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        format: ClockFormat,
        text: &str,
        alignment: ClockAlignment,
        locale: ClockLocale,
        scale: u8,
        start_timestamp_unix_ms: i64,
        utc_offset_minutes: i16,
        color_rgba: u32,
    ) -> Result<Self, Error> {
        let mut scalars = 0usize;
        for character in text.chars() {
            scalars += 1;
            if scalars > CLOCK_TYPOGRAPHY_MAX_TEXT_SCALARS || character.is_control() {
                return Err(invalid());
            }
        }
        if !(1..=CLOCK_TYPOGRAPHY_MAX_SCALE).contains(&scale)
            || !CLOCK_TYPOGRAPHY_UTC_OFFSET_MINUTES.contains(&utc_offset_minutes)
            || !(0..=CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS).contains(&start_timestamp_unix_ms)
        {
            return Err(invalid());
        }
        Ok(Self {
            format,
            text: text.to_owned(),
            alignment,
            locale,
            scale,
            start_timestamp_unix_ms,
            utc_offset_minutes,
            color_rgba,
            frozen: false,
        })
    }

    /// 24-hour `HH:mm`, centered.
    #[must_use]
    pub fn clock_24_hour() -> Self {
        Self::preset(ClockFormat::Hours24Minutes, "", ClockAlignment::Center)
    }

    /// `yyyy-MM-dd`, left aligned.
    #[must_use]
    pub fn date_left() -> Self {
        Self::preset(ClockFormat::IsoDate, "", ClockAlignment::Left)
    }

    /// Neutral static text, centered. No timer exists.
    #[must_use]
    pub fn static_text() -> Self {
        Self::preset(ClockFormat::StaticText, "ASCIIWALL", ClockAlignment::Center)
    }

    /// `HH:mm` frozen at the supplied timestamp: no continuous evolution of any kind.
    #[must_use]
    pub fn reduced_motion() -> Self {
        let mut config = Self::clock_24_hour();
        config.frozen = true;
        config
    }

    fn preset(format: ClockFormat, text: &str, alignment: ClockAlignment) -> Self {
        Self {
            format,
            text: text.to_owned(),
            alignment,
            locale: ClockLocale::EnUs,
            scale: 1,
            start_timestamp_unix_ms: 0,
            utc_offset_minutes: 0,
            color_rgba: 0xe0e0_e0ff,
            frozen: false,
        }
    }

    /// Replaces the host/export supplied timestamp and fixed UTC offset, revalidating both.
    pub fn with_time(
        mut self,
        start_timestamp_unix_ms: i64,
        utc_offset_minutes: i16,
    ) -> Result<Self, Error> {
        if !CLOCK_TYPOGRAPHY_UTC_OFFSET_MINUTES.contains(&utc_offset_minutes)
            || !(0..=CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS).contains(&start_timestamp_unix_ms)
        {
            return Err(invalid());
        }
        self.start_timestamp_unix_ms = start_timestamp_unix_ms;
        self.utc_offset_minutes = utc_offset_minutes;
        Ok(self)
    }

    #[must_use]
    pub const fn format(&self) -> ClockFormat {
        self.format
    }
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
    #[must_use]
    pub const fn alignment(&self) -> ClockAlignment {
        self.alignment
    }
    #[must_use]
    pub const fn locale(&self) -> ClockLocale {
        self.locale
    }
    #[must_use]
    pub const fn scale(&self) -> u8 {
        self.scale
    }
    #[must_use]
    pub const fn start_timestamp_unix_ms(&self) -> i64 {
        self.start_timestamp_unix_ms
    }
    #[must_use]
    pub const fn utc_offset_minutes(&self) -> i16 {
        self.utc_offset_minutes
    }
    #[must_use]
    pub const fn color_rgba(&self) -> u32 {
        self.color_rgba
    }
    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        self.frozen
    }

    const fn is_static(&self) -> bool {
        self.frozen || matches!(self.format, ClockFormat::StaticText)
    }

    fn display_capacity(&self) -> usize {
        match self.format {
            ClockFormat::StaticText => self.text.chars().count(),
            _ => CLOCK_DISPLAY_CAPACITY,
        }
    }
}

/// Documented preset; every preset is a logical estimate until measured (see the docs).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockTypographyPresetDescriptor {
    pub name: &'static str,
    pub description: &'static str,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

pub const CLOCK_TYPOGRAPHY_PRESETS: &[ClockTypographyPresetDescriptor] = &[
    ClockTypographyPresetDescriptor {
        name: "clock-24-hour-center",
        description: "24-hour HH:mm, centered; invalidates once per displayed minute.",
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    ClockTypographyPresetDescriptor {
        name: "date-left",
        description: "yyyy-MM-dd, left aligned; invalidates once per displayed day.",
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    ClockTypographyPresetDescriptor {
        name: "static-text-center",
        description: "Neutral static text, centered; no timer.",
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
    ClockTypographyPresetDescriptor {
        name: "reduced-motion",
        description: "HH:mm frozen at the supplied timestamp; no scrolling, blinking or timer.",
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

impl ClockTypographyConfig {
    /// Builds a documented preset by name.
    #[must_use]
    pub fn from_preset(name: &str) -> Option<Self> {
        Some(match name {
            "clock-24-hour-center" => Self::clock_24_hour(),
            "date-left" => Self::date_left(),
            "static-text-center" => Self::static_text(),
            "reduced-motion" => Self::reduced_motion(),
            _ => return None,
        })
    }
}

/// Clock/text generator borrowing the immutable glyph table.
///
/// Characters absent from the table (including every symbol that is not a single terminal cell,
/// because the table only holds single-cell glyphs) are replaced by the first of U+FFFD, `?` or
/// space that the table contains, and the replacement is reported by
/// [`ClockTypographyGenerator::count_unsupported`]. A table with no space glyph is rejected.
pub struct ClockTypographyGenerator<'a> {
    glyph_table: &'a GlyphTable,
    config: ClockTypographyConfig,
    node_id: &'a str,
    simulation_hz: u16,
    display: Vec<char>,
    unit_key: i64,
    dirty: bool,
}

impl<'a> ClockTypographyGenerator<'a> {
    #[must_use]
    pub fn new(glyph_table: &'a GlyphTable, config: ClockTypographyConfig) -> Self {
        Self {
            glyph_table,
            config,
            node_id: CLOCK_TYPOGRAPHY_NODE_ID,
            simulation_hz: 60,
            display: Vec::new(),
            unit_key: i64::MIN,
            dirty: false,
        }
    }

    #[must_use]
    pub const fn with_node_id(mut self, node_id: &'a str) -> Self {
        self.node_id = node_id;
        self
    }

    /// Number of text scalars the table cannot draw; they would be replaced by the fallback.
    #[must_use]
    pub fn count_unsupported(glyph_table: &GlyphTable, text: &str) -> usize {
        text.chars()
            .filter(|&character| !table_has(glyph_table, character))
            .count()
    }

    fn fallback(&self) -> Result<char, Error> {
        ['\u{fffd}', '?', ' ']
            .into_iter()
            .find(|&candidate| table_has(self.glyph_table, candidate))
            .ok_or_else(invalid)
    }

    fn local_ms(&self, step_index: u64) -> i64 {
        let hz = u128::from(self.simulation_hz.max(1));
        let elapsed = u128::from(step_index) * 1_000 / hz;
        let elapsed = i64::try_from(elapsed).unwrap_or(i64::MAX);
        let utc = self
            .config
            .start_timestamp_unix_ms
            .saturating_add(elapsed)
            .min(CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS);
        utc + i64::from(self.config.utc_offset_minutes) * MS_PER_MINUTE
    }

    /// Rebuilds the display string for the unit containing `local_ms`; returns the unit key.
    fn rebuild(&mut self, local_ms: i64, fallback: char) -> i64 {
        let Some(unit) = self.config.format.unit_ms() else {
            return 0;
        };
        let mut text = String::with_capacity(CLOCK_DISPLAY_CAPACITY);
        format_clock(self.config.format, self.config.locale, local_ms, &mut text);
        self.display.clear();
        for character in text.chars() {
            self.display
                .push(if table_has(self.glyph_table, character) {
                    character
                } else {
                    fallback
                });
        }
        local_ms.div_euclid(unit)
    }

    fn lay_out(&self, dimensions: SceneDimensions, place: impl FnMut(u32, u32, char)) {
        // Hosted grids size each glyph block from the measured cell aspect so it keeps its
        // physical proportions (MON-004); legacy grids keep the half-height terminal rule.
        let layout = crate::viewport::Layout::for_table(dimensions, self.glyph_table);
        let (glyph_rows, area) = if layout.is_hosted() {
            // The declared contain frame centres the block in the safe area, not the raw grid.
            let frame = LAYOUT.frame(&layout);
            let safe = layout.safe_area();
            let (origin_x, origin_y) = frame.origin_px();
            let (cell_w, cell_h) = (layout.cell_width_px(), layout.cell_height_px());
            (
                hosted_glyph_rows(self.config.scale, layout.cell_aspect()),
                Some(BlockArea {
                    left: (safe.x / cell_w).ceil() as i64,
                    right: ((safe.x + safe.width) / cell_w).floor() as i64,
                    center_x: origin_x / cell_w,
                    center_y: origin_y / cell_h,
                }),
            )
        } else {
            (legacy_glyph_rows(self.config.scale), None)
        };
        lay_out_cells(
            &self.display,
            dimensions,
            self.config.alignment,
            (self.config.scale, glyph_rows),
            area,
            place,
        );
    }

    fn layout_work(&self) -> u64 {
        let scale = u64::from(self.config.scale);
        (self.config.display_capacity() as u64) * scale * scale
    }

    pub(crate) fn render_ascii_frame(
        &self,
        dimensions: SceneDimensions,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id() != GlyphTableId::new(*self.glyph_table.fingerprint()) {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        let grid = validate_grid_budget(dimensions.grid_size(), budget, cancellation)?;
        let glyph_count =
            u32::try_from(self.glyph_table.glyphs().len()).map_err(|_| Error::SizeOverflow)?;
        let blank = self
            .glyph_table
            .glyphs()
            .iter()
            .position(|glyph| glyph.character() == ' ')
            .ok_or_else(invalid)?;
        let blank = u32::try_from(blank).map_err(|_| Error::SizeOverflow)?;
        let work = grid
            .work_units()
            .checked_add(self.layout_work())
            .ok_or(Error::SizeOverflow)?;
        if work > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut index: Vec<(char, u32)> = Vec::new();
        index
            .try_reserve_exact(self.glyph_table.glyphs().len())
            .map_err(|_| Error::AllocationFailed)?;
        for (position, glyph) in self.glyph_table.glyphs().iter().enumerate() {
            index.push((
                glyph.character(),
                u32::try_from(position).map_err(|_| Error::SizeOverflow)?,
            ));
        }
        index.sort_unstable();
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        let foreground = self.config.color_rgba.to_be_bytes();
        cells.resize(
            grid.cell_count_usize(),
            AsciiCell::new(blank, foreground, [0; 4]),
        );
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let columns = dimensions.columns() as usize;
        self.lay_out(dimensions, |x, y, character| {
            if let Ok(found) = index.binary_search_by(|(candidate, _)| candidate.cmp(&character)) {
                cells[y as usize * columns + x as usize] =
                    AsciiCell::new(index[found].1, foreground, [0; 4]);
            }
        });
        AsciiFrame::try_new(
            dimensions.grid_size(),
            metadata,
            cells,
            glyph_count,
            budget,
            cancellation,
        )
    }
}

/// Writes the display text of `format` for the local wall time `local_ms` (Unix milliseconds
/// plus the fixed UTC offset) into `text`. Static text writes nothing. Shared by the clock
/// widgets of `overlay-layout` (SDK-005), so both paths format identically.
pub(crate) fn format_clock(
    format: ClockFormat,
    locale: ClockLocale,
    local_ms: i64,
    text: &mut String,
) {
    let days = local_ms.div_euclid(MS_PER_DAY);
    let seconds = local_ms.rem_euclid(MS_PER_DAY) / 1_000;
    let (hour, minute, second) = (seconds / 3_600, seconds / 60 % 60, seconds % 60);
    let (year, month, day) = civil_from_days(days);
    let pad = |text: &mut String, value: i64, width: usize| {
        let digits = value.to_string();
        for _ in digits.len()..width {
            text.push('0');
        }
        text.push_str(&digits);
    };
    match format {
        ClockFormat::StaticText => {}
        ClockFormat::Hours24Minutes | ClockFormat::Hours24MinutesSeconds => {
            pad(text, hour, 2);
            text.push(':');
            pad(text, minute, 2);
            if format == ClockFormat::Hours24MinutesSeconds {
                text.push(':');
                pad(text, second, 2);
            }
        }
        ClockFormat::Hours12Minutes => {
            pad(text, if hour % 12 == 0 { 12 } else { hour % 12 }, 2);
            text.push(':');
            pad(text, minute, 2);
            text.push(' ');
            text.push_str(locale.day_period(hour >= 12));
        }
        ClockFormat::IsoDate => {
            pad(text, year, 4);
            text.push('-');
            pad(text, i64::from(month), 2);
            text.push('-');
            pad(text, i64::from(day), 2);
        }
        ClockFormat::DayMonthYear => {
            pad(text, i64::from(day), 2);
            text.push('.');
            pad(text, i64::from(month), 2);
            text.push('.');
            pad(text, year, 4);
        }
    }
}

/// Milliseconds per displayed unit of `format`; `None` for static text.
pub(crate) const fn clock_unit_ms(format: ClockFormat) -> Option<i64> {
    format.unit_ms()
}

/// Rows of a glyph block `scale` cells wide that keep it physically square on cells of
/// `cell_w : cell_h` (exact integers): `ceil(scale * cell_w / cell_h)`, in `1..=scale`.
pub(crate) fn glyph_rows_exact(scale: u8, cell_w: u64, cell_h: u64) -> u8 {
    let rows = (u64::from(scale) * cell_w).div_ceil(cell_h.max(1));
    u8::try_from(rows.clamp(1, u64::from(scale))).unwrap_or(scale)
}

pub(crate) fn table_has(glyph_table: &GlyphTable, character: char) -> bool {
    glyph_table
        .glyphs()
        .iter()
        .any(|glyph| glyph.character() == character)
}

/// Howard Hinnant's days-from-1970 to proleptic Gregorian civil date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Hosted placement area in cells: safe-area edges and the declared frame's centre.
#[derive(Clone, Copy)]
struct BlockArea {
    left: i64,
    right: i64,
    center_x: f64,
    center_y: f64,
}

/// Legacy block height: half the width, rounded up, for 1:2 terminal cells.
fn legacy_glyph_rows(scale: u8) -> u8 {
    scale.div_ceil(2)
}

/// Block height that keeps a `scale`-column glyph block physically square, as the legacy rule
/// does on 1:2 cells: `ceil(scale * aspect)` rows, never above `scale` (the work bound).
fn hosted_glyph_rows(scale: u8, cell_aspect: f64) -> u8 {
    let rows = (f64::from(scale) * cell_aspect - 1e-9).ceil();
    (rows.max(1.0) as u8).min(scale)
}

/// Aspect-aware deterministic layout: each glyph covers `scale` columns by `(scale + 1) / 2`
/// rows, the block is vertically centered, and overflow is clipped per the alignment.
fn lay_out_cells(
    display: &[char],
    dimensions: SceneDimensions,
    alignment: ClockAlignment,
    (scale, glyph_rows): (u8, u8),
    area: Option<BlockArea>,
    mut place: impl FnMut(u32, u32, char),
) {
    let scale = i64::from(scale);
    let glyph_rows = i64::from(glyph_rows);
    let columns = i64::from(dimensions.columns());
    let rows = i64::from(dimensions.rows());
    let width = display.len() as i64 * scale;
    let (left, top) = match area {
        None => (
            match alignment {
                ClockAlignment::Left => 0,
                ClockAlignment::Center => (columns - width).div_euclid(2),
                ClockAlignment::Right => columns - width,
            },
            (rows - glyph_rows).div_euclid(2),
        ),
        Some(area) => (
            match alignment {
                ClockAlignment::Left => area.left,
                ClockAlignment::Center => (area.center_x - width as f64 / 2.0).round() as i64,
                ClockAlignment::Right => area.right - width,
            },
            (area.center_y - glyph_rows as f64 / 2.0).round() as i64,
        ),
    };
    for (position, &character) in display.iter().enumerate() {
        let x0 = left + position as i64 * scale;
        if x0 >= columns {
            break;
        }
        if character == ' ' || x0 + scale <= 0 {
            continue;
        }
        for y in top.max(0)..(top + glyph_rows).min(rows) {
            for x in x0.max(0)..(x0 + scale).min(columns) {
                place(x as u32, y as u32, character);
            }
        }
    }
}

impl crate::generator::sealed::Sealed for ClockTypographyGenerator<'_> {
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        _simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        u64::try_from(dimensions.cell_count())
            .ok()
            .and_then(|cells| cells.checked_add(self.layout_work()))
            .map(Some)
            .ok_or(Error::SizeOverflow)
    }
}

impl SceneGenerator for ClockTypographyGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &CLOCK_TYPOGRAPHY_DESCRIPTOR
    }

    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        (self.config.display_capacity() as u64)
            .checked_mul(core::mem::size_of::<char>() as u64)
            .ok_or(Error::SizeOverflow)
    }

    fn additional_work_units_per_advance(
        &self,
        _dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        _max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        Ok(self.layout_work())
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        parameters: &SceneParameters,
        _dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        if self.node_id.is_empty() || self.node_id.len() > MAX_NODE_ID_BYTES {
            return Err(invalid());
        }
        let fallback = self.fallback()?;
        self.simulation_hz = parameters.simulation_hz();
        self.display.clear();
        self.display
            .try_reserve_exact(self.config.display_capacity())
            .map_err(|_| Error::AllocationFailed)?;
        if self.config.format == ClockFormat::StaticText {
            for character in self.config.text.chars() {
                self.display
                    .push(if table_has(self.glyph_table, character) {
                        character
                    } else {
                        fallback
                    });
            }
            self.unit_key = 0;
        } else {
            self.unit_key = self.rebuild(self.local_ms(0), fallback);
        }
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
        let Some(unit) = self.config.format.unit_ms() else {
            return;
        };
        let local_ms = self.local_ms(context.step_index());
        if local_ms.div_euclid(unit) == self.unit_key {
            return;
        }
        // Prepare already proved a fallback exists; a missing one cannot occur afterwards.
        let fallback = self.fallback().unwrap_or(' ');
        self.unit_key = self.rebuild(local_ms, fallback);
        self.dirty = true;
    }

    fn take_output_dirty(&mut self) -> bool {
        core::mem::take(&mut self.dirty)
    }

    fn is_static(&self) -> bool {
        self.config.is_static()
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() {
            return;
        }
        output.fill(' ');
        let columns = dimensions.columns() as usize;
        self.lay_out(dimensions, |x, y, character| {
            output[y as usize * columns + x as usize] = character;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::civil_from_days;

    #[test]
    fn civil_dates_match_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(2_932_896), (9999, 12, 31));
    }
}
