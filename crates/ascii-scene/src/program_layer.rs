//! Shared runtime of scene 1.4 program layers (SDK-002): the MON-004 layout map in integers,
//! the per-step uniform block, cell output resolution and the fault model.
//!
//! The layout map is built with `f64` basic arithmetic once per prepare (re-layout), from the
//! same [`Layout`] and [`WorldFrame`] every MON-004 scene uses. Per cell, per particle and per
//! step everything is integer, so frames are byte-identical across builds and machines.

use ascii_convert::GlyphTable;
use ascii_core::{BudgetKind, CancellationToken, Error, MalformedReason};
use ascii_program::fixed::ONE;
use ascii_program::limits::{MAX_FRAME_WORK_UNITS, MAX_PROGRAM_MEMORY_BYTES};
use ascii_program::{CellInput, CellOutput, ExecError, Uniforms, Vm, intrinsics};

use crate::descriptor::{
    GeneratorDescriptor, GeneratorLimits, MotionPolicy, ResourceEstimatePolicy,
};
use crate::determinism::{MAX_NODE_ID_BYTES, derive_node_seed};
use crate::generator::sealed::RuntimeLimits;
use crate::params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_PARTICLES,
    MAX_RUNTIME_RESOURCE_BYTES, MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::snapshots::{ApprovedSnapshots, NormalizedPoint, SignalKind};
use crate::viewport::{Layout, SceneLayoutPolicy};

/// Default placement of a program layer's world: `object-fit: contain`, centred, so `[-1, 1]`
/// spans the shorter side of the safe area (SDK-003 maps `object-fit`/`object-position`).
pub const PROGRAM_LAYER_LAYOUT: SceneLayoutPolicy = SceneLayoutPolicy::CONTAIN_CENTER;

/// Ceilings of a program layer runtime: the shared ones plus the program budgets that the
/// scene preflight already enforced.
pub(crate) const PROGRAM_RUNTIME_LIMITS: RuntimeLimits = RuntimeLimits {
    max_bytes: MAX_RUNTIME_RESOURCE_BYTES + MAX_PROGRAM_MEMORY_BYTES,
    max_work_units: MAX_SIMULATION_WORK_UNITS + MAX_FRAME_WORK_UNITS,
};

/// Cancellation is polled at least this often while evaluating field cells.
pub(crate) const CELL_POLL_INTERVAL: usize = 256;
/// Cancellation is polled at least this often while running particle programs.
pub(crate) const PARTICLE_POLL_INTERVAL: usize = 128;

/// Default foreground of a program cell: opaque white.
pub const DEFAULT_FOREGROUND: u32 = 0xffff_ffff;
/// Default background of a program cell: transparent.
pub const DEFAULT_BACKGROUND: u32 = 0;

pub(crate) const fn descriptor(id: &'static str) -> GeneratorDescriptor {
    GeneratorDescriptor {
        id,
        version: 1,
        parameter_schema_version: 1,
        parameters: &[],
        limits: GeneratorLimits {
            max_columns: MAX_GRID_DIMENSION,
            max_rows: MAX_GRID_DIMENSION,
            max_cells: MAX_GRID_CELLS,
            max_node_id_bytes: MAX_NODE_ID_BYTES,
            max_particles: MAX_PARTICLES,
            default_catch_up_steps: 4,
            max_catch_up_steps: MAX_CATCH_UP_STEPS,
            max_runtime_resource_bytes: PROGRAM_RUNTIME_LIMITS.max_bytes,
            max_work_units_per_advance: PROGRAM_RUNTIME_LIMITS.max_work_units,
            max_velocity_q16: 0,
            max_acceleration_q16: 0,
            max_lifetime_ticks: 0,
        },
        supported_signals: &[SignalKind::PointerPosition, SignalKind::PointerButtons],
        reduced_motion: MotionPolicy::FreezeWhenBackgroundMotionDisabled,
        deterministic_export: true,
        presets: &[],
        resource_estimate: ResourceEstimatePolicy {
            character_bytes_per_cell: core::mem::size_of::<char>() as u64,
            particle_record_bytes: 4,
            excludes_allocator_overhead: true,
        },
    }
}

/// Why a program layer stopped producing frames. The last complete frame stays on screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgramFault {
    /// The layer's cancellation token was cancelled.
    Cancelled,
    /// A program exceeded its verified fuel (a verifier bug, never an author error).
    Exhausted,
}

impl From<ExecError> for ProgramFault {
    fn from(_: ExecError) -> Self {
        Self::Exhausted
    }
}

/// Integer map between grid cells, MON-004 world units, uv and physical pixels.
///
/// World `x = a * u + b` per axis, where `u` is the fractional cell coordinate (a cell centre
/// is `c + 0.5`), `a` is world units per cell and `b` the world position of the grid origin.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CellMap {
    cols: i64,
    rows: i64,
    /// World units per cell, Q32.32.
    a_q32: [i64; 2],
    /// World position of the grid origin, Q16.16.
    b_q16: [i64; 2],
    /// Cells per world unit, Q32.32.
    inv_a_q32: [i64; 2],
    /// Physical pixels per cell, Q16.16.
    cell_px_q16: [i64; 2],
}

fn q(value: f64, shift: u32) -> i64 {
    let scaled = (value * f64::from(1_u32 << 16) * f64::from(1_u32 << (shift - 16))).round();
    if scaled.is_finite() {
        scaled.clamp(-(2_f64.powi(62)), 2_f64.powi(62)) as i64
    } else {
        0
    }
}

const fn sat(value: i128) -> i32 {
    if value > i32::MAX as i128 {
        i32::MAX
    } else if value < i32::MIN as i128 {
        i32::MIN
    } else {
        value as i32
    }
}

impl CellMap {
    /// Lays out `dimensions` exactly as MON-004 scenes do (glyph-table cell size without a host
    /// viewport) and places the layer's square subject with `policy`.
    pub(crate) fn new(
        dimensions: SceneDimensions,
        table: &GlyphTable,
        policy: SceneLayoutPolicy,
    ) -> Self {
        let layout = Layout::for_table(dimensions, table);
        let frame = policy.frame(&layout);
        let (cell_w, cell_h) = (layout.cell_width_px(), layout.cell_height_px());
        let unit = frame.unit_px();
        let (origin_x, origin_y) = frame.origin_px();
        Self {
            cols: i64::from(dimensions.columns()),
            rows: i64::from(dimensions.rows()),
            a_q32: [q(cell_w / unit, 32), q(cell_h / unit, 32)],
            b_q16: [q(-origin_x / unit, 16), q(-origin_y / unit, 16)],
            inv_a_q32: [q(unit / cell_w, 32), q(unit / cell_h, 32)],
            cell_px_q16: [q(cell_w, 16), q(cell_h, 16)],
        }
    }

    fn world(&self, axis: usize, u_q16: i64) -> i32 {
        sat(((i128::from(self.a_q32[axis]) * i128::from(u_q16)) >> 32)
            + i128::from(self.b_q16[axis]))
    }

    /// Inputs of cell `(col, row)`.
    pub(crate) fn cell(&self, col: i64, row: i64) -> CellInput {
        let centre = |c: i64| (c << 16) + (1 << 15);
        let uv = |c: i64, n: i64| sat(i128::from((2 * c + 1) << 16) / i128::from(2 * n.max(1)));
        let px = |c: i64, axis: usize| {
            sat((i128::from(self.cell_px_q16[axis]) * i128::from(2 * c + 1)) >> 1)
        };
        CellInput {
            pos: [self.world(0, centre(col)), self.world(1, centre(row))],
            uv: [uv(col, self.cols), uv(row, self.rows)],
            px: [px(col, 0), px(row, 1)],
            col: col as i32,
            row: row as i32,
            cols: self.cols as i32,
            rows: self.rows as i32,
        }
    }

    /// Row-major index of the cell containing world position `pos`, or `None` off the layer.
    pub(crate) fn world_to_cell(&self, pos: [i32; 2]) -> Option<usize> {
        let cell = |axis: usize| {
            let u_q16 = (i128::from(i64::from(pos[axis]) - self.b_q16[axis])
                * i128::from(self.inv_a_q32[axis]))
                >> 32;
            u_q16 >> 16
        };
        let (col, row) = (cell(0), cell(1));
        if col < 0 || row < 0 || col >= i128::from(self.cols) || row >= i128::from(self.rows) {
            return None;
        }
        usize::try_from(row * i128::from(self.cols) + col).ok()
    }

    /// World position of a host-normalized pointer point.
    pub(crate) fn pointer(&self, point: NormalizedPoint) -> [i32; 2] {
        let u = |p: u16, n: i64| ((2 * i64::from(p) + 1) * n) >> 1;
        [
            self.world(0, u(point.x_q16(), self.cols)),
            self.world(1, u(point.y_q16(), self.rows)),
        ]
    }
}

/// The parts every program layer shares: uniforms, one VM, the layout map and pointer state.
pub(crate) struct LayerRuntime {
    pub(crate) uniforms: Box<Uniforms>,
    pub(crate) vm: Box<Vm>,
    pub(crate) map: CellMap,
    pointer_down: bool,
}

impl LayerRuntime {
    pub(crate) fn new(uniforms: Box<Uniforms>) -> Self {
        Self {
            uniforms,
            vm: Box::new(Vm::new()),
            map: CellMap::default(),
            pointer_down: false,
        }
    }

    /// Resets the clock, seeds the layer stream and lays out the grid.
    pub(crate) fn prepare(
        &mut self,
        node_id: &str,
        parameters: &SceneParameters,
        dimensions: SceneDimensions,
        table: &GlyphTable,
        policy: SceneLayoutPolicy,
    ) -> Result<(), Error> {
        let glyphs = table.glyphs().len();
        if glyphs == 0 {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.uniforms.seed = derive_node_seed(parameters.seed(), node_id)?;
        self.uniforms.clock = ascii_program::SceneClock::new(parameters.simulation_hz());
        self.uniforms.ramp_len = u16::try_from(glyphs).unwrap_or(u16::MAX);
        self.uniforms.pointer = ascii_program::PointerUniform::default();
        self.pointer_down = false;
        self.map = CellMap::new(dimensions, table, policy);
        Ok(())
    }

    /// Advances the scene clock one fixed step and refreshes the pointer from the approved
    /// snapshots (zero and inactive without consent).
    pub(crate) fn step(&mut self, parameters: &SceneParameters, snapshots: &ApprovedSnapshots<'_>) {
        self.uniforms.clock.advance(parameters.time_scale_q16());
        match snapshots.pointer_buttons() {
            Some(events) => {
                for event in events.iter().filter(|event| event.button() == 0) {
                    self.pointer_down = event.pressed();
                }
            }
            None => self.pointer_down = false,
        }
        let pointer = &mut self.uniforms.pointer;
        if let Some(point) = snapshots.pointer_position() {
            pointer.pos = self.map.pointer(point);
            pointer.active = true;
            pointer.down = self.pointer_down;
        } else {
            *pointer = ascii_program::PointerUniform::default();
        }
    }
}

/// Resolves program outputs to a glyph-table index and sRGBA8 colours. Without a glyph, the
/// intensity (default `default_intensity`) selects from the ramp; `alpha` scales both colours'
/// alpha channels.
pub(crate) fn resolve_cell(
    out: &CellOutput,
    ramp_len: u16,
    default_intensity: i32,
) -> (u16, u32, u32) {
    let last = i32::from(ramp_len.max(1)) - 1;
    let glyph = out.glyph.map_or_else(
        || intrinsics::glyph_ramp(out.intensity.unwrap_or(default_intensity), ramp_len),
        |glyph| glyph.clamp(0, last),
    ) as u16;
    let mut fg = out.fg.unwrap_or(DEFAULT_FOREGROUND);
    let mut bg = out.bg.unwrap_or(DEFAULT_BACKGROUND);
    if let Some(alpha) = out.alpha {
        let alpha = i64::from(alpha.clamp(0, ONE));
        let scale = |color: u32| {
            let channel = i64::from(color & 0xff);
            (color & 0xffff_ff00) | (((channel * alpha + (1 << 15)) >> 16) as u32 & 0xff)
        };
        fg = scale(fg);
        bg = scale(bg);
    }
    (glyph, fg, bg)
}

/// Fails with [`Error::Cancelled`] when `token` is cancelled.
pub(crate) fn poll(token: Option<&CancellationToken>) -> Result<(), ProgramFault> {
    if token.is_some_and(CancellationToken::is_cancelled) {
        Err(ProgramFault::Cancelled)
    } else {
        Ok(())
    }
}

/// Publishes a completed back buffer unless cancellation has taken effect.
pub(crate) fn commit<T>(
    token: Option<&CancellationToken>,
    front: &mut Vec<T>,
    back: &mut Vec<T>,
) -> Result<(), ProgramFault> {
    match token {
        Some(token) => token
            .commit_if_not_cancelled(|| std::mem::swap(front, back))
            .map_err(|_| ProgramFault::Cancelled),
        None => {
            std::mem::swap(front, back);
            Ok(())
        }
    }
}

/// Maps a preparation fault to the activation error.
pub(crate) const fn prepare_error(fault: ProgramFault) -> Error {
    match fault {
        ProgramFault::Cancelled => Error::Cancelled,
        ProgramFault::Exhausted => Error::BudgetExceeded(BudgetKind::WorkUnits),
    }
}

/// Checks a preflight cost against the runtime ceiling and converts it to a runtime error.
pub(crate) fn checked_cost(
    cost: Result<ascii_program::ProgramCost, ascii_program::PreflightError>,
) -> Result<ascii_program::ProgramCost, Error> {
    let cost = cost.map_err(preflight_error)?;
    ascii_program::check_cost(cost).map_err(preflight_error)?;
    Ok(cost)
}

/// The runtime error of a rejected preflight.
pub(crate) const fn preflight_error(error: ascii_program::PreflightError) -> Error {
    match error.kind {
        ascii_program::PreflightErrorKind::Memory => Error::BudgetExceeded(BudgetKind::FrameBytes),
        ascii_program::PreflightErrorKind::FrameWork
        | ascii_program::PreflightErrorKind::ActivationWork => {
            Error::BudgetExceeded(BudgetKind::WorkUnits)
        }
        ascii_program::PreflightErrorKind::Shape => {
            Error::Malformed(MalformedReason::InvalidConfiguration)
        }
        ascii_program::PreflightErrorKind::Overflow => Error::SizeOverflow,
    }
}

/// Reserves exactly `len` default entries without reallocation later.
pub(crate) fn alloc<T: Clone>(storage: &mut Vec<T>, len: usize, value: T) -> Result<(), Error> {
    storage.clear();
    storage
        .try_reserve_exact(len)
        .map_err(|_| Error::AllocationFailed)?;
    storage.resize(len, value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::SceneViewport;

    #[allow(dead_code)]
    mod synthetic_font {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ascii-convert/tests/support/synthetic_font.rs"
        ));
    }

    fn table() -> GlyphTable {
        use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
        build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &GlyphRepertoire::new("BA ").unwrap(),
            &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
            &ascii_core::Budget::new(1_000_000, 1_000_000, 1_000_000),
            &CancellationToken::new(),
        )
        .unwrap()
    }

    #[test]
    fn cell_centres_round_trip_and_world_is_isotropic() {
        let table = table();
        for (cols, rows, viewport) in [
            (80, 25, None),
            (240, 68, Some((1920, 1080))),
            (120, 120, Some((1080, 1920))),
            (344, 72, Some((3440, 1440))),
        ] {
            let mut dimensions = SceneDimensions::new(cols, rows).unwrap();
            if let Some((w, h)) = viewport {
                dimensions = dimensions
                    .with_viewport(SceneViewport::new(w, h).unwrap())
                    .unwrap();
            }
            let map = CellMap::new(dimensions, &table, PROGRAM_LAYER_LAYOUT);
            for row in [0, rows / 2, rows - 1] {
                for col in [0, cols / 3, cols - 1] {
                    let cell = map.cell(i64::from(col), i64::from(row));
                    assert_eq!(
                        map.world_to_cell(cell.pos),
                        Some((row * cols + col) as usize),
                        "{cols}x{rows} {col},{row}"
                    );
                }
            }
            // One world unit is the same number of physical pixels on both axes.
            let a = map.cell(0, 0);
            let b = map.cell(1, 1);
            let px_per_world_x = f64::from(b.px[0] - a.px[0]) / f64::from(b.pos[0] - a.pos[0]);
            let px_per_world_y = f64::from(b.px[1] - a.px[1]) / f64::from(b.pos[1] - a.pos[1]);
            assert!(
                (px_per_world_x / px_per_world_y - 1.0).abs() < 1e-3,
                "{cols}x{rows}: {px_per_world_x} vs {px_per_world_y}"
            );
            // Contain: the shorter side spans [-1, 1] (to within a cell).
            let corner = map.cell(0, 0);
            let far = map.cell(i64::from(cols) - 1, i64::from(rows) - 1);
            let span_x = f64::from(far.pos[0] - corner.pos[0]) / 65_536.0;
            let span_y = f64::from(far.pos[1] - corner.pos[1]) / 65_536.0;
            let shorter = span_x.min(span_y);
            assert!(
                (1.8..=2.05).contains(&shorter),
                "{cols}x{rows}: {span_x} {span_y}"
            );
            // Off-layer positions map to nothing.
            assert_eq!(map.world_to_cell([i32::MAX, 0]), None);
            assert_eq!(map.world_to_cell([0, i32::MIN]), None);
        }
    }

    #[test]
    fn resolve_cell_applies_ramp_defaults_and_alpha() {
        let out = CellOutput {
            intensity: Some(ONE),
            ..CellOutput::default()
        };
        assert_eq!(resolve_cell(&out, 10, 0), (9, DEFAULT_FOREGROUND, 0));
        assert_eq!(resolve_cell(&CellOutput::default(), 10, ONE).0, 9);
        assert_eq!(resolve_cell(&CellOutput::default(), 10, 0).0, 0);
        let out = CellOutput {
            glyph: Some(400),
            fg: Some(0x1020_30ff),
            bg: Some(0x4050_6080),
            alpha: Some(ONE / 2),
            ..CellOutput::default()
        };
        assert_eq!(resolve_cell(&out, 10, 0), (9, 0x1020_3080, 0x4050_6040));
        let out = CellOutput {
            glyph: Some(-5),
            alpha: Some(-ONE),
            ..CellOutput::default()
        };
        assert_eq!(resolve_cell(&out, 10, 0), (0, 0xffff_ff00, 0));
    }
}
