//! The bounded, deterministic, fixed-point interpreter of verified programs (SDK-002).
//!
//! - It runs only [`VerifiedProgram`]s, over a pre-decoded instruction array.
//! - The register file is a fixed array of 256 three-lane registers, zeroed (for the declared
//!   registers) at the start of every invocation. An invocation allocates nothing, recurses
//!   nowhere and calls no host function.
//! - Every operation is total ([`crate::fixed`], [`crate::intrinsics`], [`crate::noise`]); there
//!   is no floating point in the execution path.
//! - Fuel is metered per op against the verifier's static cost, so a verifier bug becomes an
//!   [`ExecError::Exhausted`] frame drop, never a hang. Cancellation is polled by the
//!   generators between invocations (at least every 256 cells or 128 particles).
//!
//! Uniforms (parameters, computed custom properties, time, pointer, the layer seed and ramp
//! length) are filled once per layer per step into [`Uniforms`]; `ld.param` and `ld.var` read
//! that block by the slot the verifier resolved.

use crate::fixed::{self, div_round, round_shift128, sat128, sqrt_q32};
use crate::intrinsics;
use crate::ir::{ParamDecl, ParamKind, SceneProgram};
use crate::limits::{MAX_CUSTOM_PROPERTIES, MAX_LOOP_NESTING, MAX_PARAMS, MAX_STATE_FIELDS};
use crate::noise;
use crate::opcodes::{CellField, Intrinsic, Opcode, OutField, PointerField, Role, TimeField};
use crate::style::{Leaf, PropertyDecl, Syntax, Term, Unit, Value};
use crate::verify::{Inst, VerifiedProgram};

/// One register: a scalar, bool or colour in lane 0, or a vector in lanes 0..3.
pub type Reg = [i32; 3];

const ZERO: Reg = [0; 3];
/// Seconds wrap at 16,384 s (`2^30` in Q16.16).
const SECONDS_WRAP_Q16: u64 = 1 << 30;
const FIELD_STREAM_DOMAIN: u64 = 0x6669_656c_6400_0001; // "field"
const DRAW_STREAM_DOMAIN: u64 = 0x6472_6177_0000_0001; // "draw"
const NOISE_DOMAIN: u64 = 0x6e6f_6973_6500_0001; // "noise"
const SPAWN_STREAM_DOMAIN: u64 = 0x7370_6177_6e00_0001; // "spawn"

/// Why an invocation produced no result. Both cases indicate a verifier bug; the generators
/// drop the frame and keep the last complete one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecError {
    /// The invocation used more work than its verified static cost, or hit an impossible state.
    Exhausted,
    /// The program's role does not match the entry point.
    WrongRole,
    /// The state record length does not match the node the program was verified for.
    StateShape,
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Exhausted => "program exceeded its verified fuel",
            Self::WrongRole => "program role does not match the entry point",
            Self::StateShape => "particle state does not match the verified layout",
        })
    }
}

impl std::error::Error for ExecError {}

/// The fixed-step scene clock as programs see it. Time is never the wall clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SceneClock {
    tick: u64,
    /// Scaled scene time in units of `1 / (hz * 65536)` seconds, so phases are exact.
    time_units: u64,
    hz: u16,
    dt: i32,
}

impl SceneClock {
    /// A clock at tick 0 for a fixed step rate (`hz` is at least 1).
    #[must_use]
    pub const fn new(hz: u16) -> Self {
        let hz = if hz == 0 { 1 } else { hz };
        Self {
            tick: 0,
            time_units: 0,
            hz,
            dt: 0,
        }
    }

    /// Advances one fixed step at a Q16.16 time scale (1.0 is real time).
    pub fn advance(&mut self, time_scale_q16: u32) {
        self.tick = self.tick.wrapping_add(1);
        self.time_units = self.time_units.wrapping_add(u64::from(time_scale_q16));
        self.dt = div_round(i128::from(time_scale_q16), i128::from(self.hz)) as i32;
    }

    #[must_use]
    pub const fn tick(&self) -> u64 {
        self.tick
    }

    #[must_use]
    pub const fn hz(&self) -> u16 {
        self.hz
    }

    /// Step duration in Q16.16 seconds (0 before the first step).
    #[must_use]
    pub const fn dt(&self) -> i32 {
        self.dt
    }

    /// Scene seconds in Q16.16, wrapping at 16,384 s.
    #[must_use]
    pub const fn seconds(&self) -> i32 {
        ((self.time_units / self.hz as u64) % SECONDS_WRAP_Q16) as i32
    }

    /// Exact phase in `[0, 1)` of a cycle of `period` Q16.16 seconds; 0 for `period <= 0`.
    #[must_use]
    pub const fn cycle(&self, period: i32) -> i32 {
        if period <= 0 {
            return 0;
        }
        let units = period as u64 * self.hz as u64;
        (((self.time_units % units) as u128) << 16).wrapping_div(units as u128) as i32
    }
}

/// Pointer input as programs see it: zero and inactive without consent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PointerUniform {
    /// Position in world units of the layer.
    pub pos: [i32; 2],
    pub active: bool,
    pub down: bool,
}

/// The per-layer uniform block, filled once per step.
#[derive(Clone, Debug)]
pub struct Uniforms {
    params: [Reg; MAX_PARAMS],
    vars: [Reg; MAX_CUSTOM_PROPERTIES],
    pub clock: SceneClock,
    pub pointer: PointerUniform,
    /// The layer's seed (`derive_effect_seed` of the scene seed and node id).
    pub seed: u64,
    /// Length of the layer's glyph ramp, for `glyph.ramp`.
    pub ramp_len: u16,
}

/// A typed author parameter value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParamValue {
    /// Q16.16.
    Number(i32),
    Int(i32),
    Bool(bool),
    /// sRGBA8.
    Color([u8; 4]),
    /// Index into the choice's options.
    Choice(u16),
}

/// Why a parameter value was refused. Values are validated, never clamped silently.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UniformError {
    UnknownParameter,
    WrongType,
    OutOfRange,
}

impl std::fmt::Display for UniformError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnknownParameter => "parameter is not declared",
            Self::WrongType => "value has the wrong type for the parameter",
            Self::OutOfRange => "value is outside the parameter's declared bounds",
        })
    }
}

impl std::error::Error for UniformError {}

/// A custom property's initial value, as far as the VM can resolve it without style
/// evaluation (SDK-003 supplies computed values).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitialValue {
    Ready(Reg),
    /// A length the host resolves to world units on its layout layer.
    Length {
        value: i32,
        unit: Unit,
    },
    /// Needs the style evaluator (a `var()`, parameter or expression); starts at zero.
    Deferred,
}

/// Resolves a custom property's initial value into a register value.
#[must_use]
pub fn initial_value(property: &PropertyDecl) -> InitialValue {
    let Value::Term(Term::Leaf(leaf)) = &property.initial else {
        return InitialValue::Deferred;
    };
    match (property.syntax, leaf) {
        (Syntax::Number, Leaf::Num(value)) => InitialValue::Ready([*value, 0, 0]),
        (Syntax::Number, Leaf::Int(value)) => InitialValue::Ready([fixed::from_int(*value), 0, 0]),
        (Syntax::Integer, Leaf::Int(value)) => InitialValue::Ready([*value, 0, 0]),
        (Syntax::Color, Leaf::Color(rgba)) => {
            InitialValue::Ready([intrinsics::pack(*rgba) as i32, 0, 0])
        }
        (Syntax::Angle, Leaf::Angle(degrees)) => InitialValue::Ready([
            sat128(div_round(
                i128::from(*degrees) * i128::from(fixed::PI_Q30),
                180_i128 << 30,
            )),
            0,
            0,
        ]),
        (Syntax::Time, Leaf::Ms(ms)) => {
            InitialValue::Ready([sat128(div_round(i128::from(*ms) << 16, 1_000)), 0, 0])
        }
        (Syntax::Percentage | Syntax::LengthPercentage, Leaf::Len { value, unit })
            if *unit == Unit::Percent =>
        {
            InitialValue::Ready([sat128(div_round(i128::from(*value), 100)), 0, 0])
        }
        (Syntax::Length | Syntax::LengthPercentage, Leaf::Len { value, unit }) => {
            InitialValue::Length {
                value: *value,
                unit: *unit,
            }
        }
        _ => InitialValue::Deferred,
    }
}

/// The register value of a computed custom property, for a program's `ld.var` load.
///
/// The conversions are exactly those of [`initial_value`]: numbers and integers as Q16.16 or
/// exact integers, colours packed, angles as Q16.16 radians, times as Q16.16 seconds and
/// percentages as Q16.16 fractions. Lengths are `None`, like their deferred initial values:
/// a program reads lengths in world units, which only the layer's layout can provide.
#[must_use]
pub fn computed_register(syntax: Syntax, value: &crate::style_math::Scalar) -> Option<Reg> {
    use crate::style_math::Scalar;
    let register = match (syntax, *value) {
        (Syntax::Number, Scalar::Num(value)) => [value, 0, 0],
        (Syntax::Number, Scalar::Int(value)) => [fixed::from_int(value), 0, 0],
        (Syntax::Integer, Scalar::Int(value)) => [value, 0, 0],
        (Syntax::Color, Scalar::Color(rgba)) => [intrinsics::pack(rgba) as i32, 0, 0],
        (Syntax::Angle, Scalar::Deg(degrees)) => [
            sat128(div_round(
                i128::from(degrees) * i128::from(fixed::PI_Q30),
                180_i128 << 30,
            )),
            0,
            0,
        ],
        (Syntax::Time, Scalar::Ms(ms)) => [sat128(div_round(i128::from(ms) << 16, 1_000)), 0, 0],
        _ => return None,
    };
    Some(register)
}

impl Uniforms {
    /// A zeroed block for a layer seed and step rate.
    #[must_use]
    pub fn new(seed: u64, hz: u16) -> Box<Self> {
        Box::new(Self {
            params: [ZERO; MAX_PARAMS],
            vars: [ZERO; MAX_CUSTOM_PROPERTIES],
            clock: SceneClock::new(hz),
            pointer: PointerUniform::default(),
            seed,
            ramp_len: 1,
        })
    }

    /// Loads every parameter default and every directly resolvable custom property initial
    /// value of `scene`. Lengths and deferred values are left at zero for the host.
    pub fn load_defaults(&mut self, scene: &SceneProgram) {
        for (slot, param) in scene.params().iter().enumerate().take(MAX_PARAMS) {
            self.params[slot] = default_register(&param.kind);
        }
        if let Some(style) = &scene.style {
            for (slot, property) in style
                .properties
                .iter()
                .enumerate()
                .take(MAX_CUSTOM_PROPERTIES)
            {
                if let InitialValue::Ready(value) = initial_value(property) {
                    self.vars[slot] = value;
                }
            }
        }
    }

    /// Sets parameter `id` after checking its declared type and bounds.
    ///
    /// # Errors
    /// An undeclared parameter, a value of the wrong type or a value out of bounds.
    pub fn set_param_value(
        &mut self,
        params: &[ParamDecl],
        id: &str,
        value: ParamValue,
    ) -> Result<(), UniformError> {
        let slot = params
            .iter()
            .position(|param| param.id.as_str() == id)
            .filter(|slot| *slot < MAX_PARAMS)
            .ok_or(UniformError::UnknownParameter)?;
        let register = match (&params[slot].kind, value) {
            (ParamKind::Number { min, max, .. }, ParamValue::Number(v))
            | (ParamKind::Int { min, max, .. }, ParamValue::Int(v)) => {
                if v < *min || v > *max {
                    return Err(UniformError::OutOfRange);
                }
                [v, 0, 0]
            }
            (ParamKind::Bool { .. }, ParamValue::Bool(v)) => [i32::from(v), 0, 0],
            (ParamKind::Color { .. }, ParamValue::Color(rgba)) => {
                [intrinsics::pack(rgba) as i32, 0, 0]
            }
            (ParamKind::Choice { options, .. }, ParamValue::Choice(index)) => {
                if usize::from(index) >= options.len() {
                    return Err(UniformError::OutOfRange);
                }
                [i32::from(index), 0, 0]
            }
            _ => return Err(UniformError::WrongType),
        };
        self.params[slot] = register;
        Ok(())
    }

    /// The current value of parameter slot `slot` (zero when out of range).
    #[must_use]
    pub fn param(&self, slot: usize) -> Reg {
        self.params.get(slot).copied().unwrap_or(ZERO)
    }

    /// Sets custom property slot `slot` (its computed value); ignored when out of range.
    pub fn set_var(&mut self, slot: usize, value: Reg) {
        if let Some(entry) = self.vars.get_mut(slot) {
            *entry = value;
        }
    }

    #[must_use]
    pub fn var(&self, slot: usize) -> Reg {
        self.vars.get(slot).copied().unwrap_or(ZERO)
    }
}

/// The register a parameter default loads as.
#[must_use]
pub fn default_register(kind: &ParamKind) -> Reg {
    match kind {
        ParamKind::Number { default, .. } | ParamKind::Int { default, .. } => [*default, 0, 0],
        ParamKind::Bool { default } => [i32::from(*default), 0, 0],
        ParamKind::Color { default } => [intrinsics::pack(*default) as i32, 0, 0],
        ParamKind::Choice { default, options } => [
            options
                .iter()
                .position(|option| option == default)
                .unwrap_or(0) as i32,
            0,
            0,
        ],
    }
}

/// Per-cell inputs of a `field` program, all in fixed point (MON-004 layout space).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CellInput {
    /// World position of the cell centre: isotropic, origin at the layer centre, y down.
    pub pos: [i32; 2],
    /// Layer uv of the cell centre in `[0, 1)`.
    pub uv: [i32; 2],
    /// Cell centre in physical pixels of the viewport.
    pub px: [i32; 2],
    pub col: i32,
    pub row: i32,
    pub cols: i32,
    pub rows: i32,
}

/// Cell outputs; unset fields keep the layer's defaults.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CellOutput {
    /// Index into the layer's glyph ramp.
    pub glyph: Option<i32>,
    /// `0..1`, mapped through the glyph ramp when `glyph` is unset.
    pub intensity: Option<i32>,
    /// sRGBA8 packed `0xRRGGBBAA`.
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub alpha: Option<i32>,
}

/// Outputs of a `particle-draw` program.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DrawOutput {
    /// World position of the particle.
    pub pos: Option<[i32; 2]>,
    pub cell: CellOutput,
}

/// Result of one `particle-update` invocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UpdateResult {
    pub work: u32,
    /// The slot was recycled and respawns later.
    pub recycle: bool,
}

/// Initial SplitMix64 stream of a particle slot: scene seed, layer and slot, never another
/// layer's stream (SCN-001 seed isolation).
#[must_use]
pub const fn spawn_stream(seed: u64, slot: u32) -> u64 {
    noise::stream(seed ^ SPAWN_STREAM_DOMAIN, slot as u64, 0)
}

const EMPTY_CELL: CellInput = CellInput {
    pos: [0; 2],
    uv: [0; 2],
    px: [0; 2],
    col: 0,
    row: 0,
    cols: 0,
    rows: 0,
};

struct Io<'a> {
    uniforms: &'a Uniforms,
    cell: &'a CellInput,
    slot: i32,
    state: &'a mut [i32],
    rng: &'a mut u64,
    out: &'a mut DrawOutput,
    recycle: bool,
}

/// The interpreter: a fixed register file and loop stack, reused for every invocation.
pub struct Vm {
    regs: [Reg; 256],
    loops: [(u16, u16); MAX_LOOP_NESTING],
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

/// Logical bytes of one VM (register file and loop stack).
pub const VM_BYTES: u64 = core::mem::size_of::<Vm>() as u64;
/// Logical bytes of one uniform block.
pub const UNIFORM_BYTES: u64 = core::mem::size_of::<Uniforms>() as u64;

impl Vm {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            regs: [ZERO; 256],
            loops: [(0, 0); MAX_LOOP_NESTING],
        }
    }

    /// Evaluates a `field` program for one cell. Returns the work units used.
    ///
    /// # Errors
    /// [`ExecError::WrongRole`] for a non-field program, [`ExecError::Exhausted`] on a fuel
    /// overrun (a verifier bug).
    pub fn run_field(
        &mut self,
        program: &VerifiedProgram,
        uniforms: &Uniforms,
        cell: &CellInput,
        out: &mut CellOutput,
    ) -> Result<u32, ExecError> {
        if program.role() != Role::Field {
            return Err(ExecError::WrongRole);
        }
        let index = i64::from(cell.row) * i64::from(cell.cols) + i64::from(cell.col);
        let mut rng = noise::stream(
            uniforms.seed ^ FIELD_STREAM_DOMAIN,
            uniforms.clock.tick(),
            index as u64,
        );
        let mut draw = DrawOutput::default();
        let mut io = Io {
            uniforms,
            cell,
            slot: 0,
            state: &mut [],
            rng: &mut rng,
            out: &mut draw,
            recycle: false,
        };
        let work = self.exec(program, &mut io)?;
        *out = draw.cell;
        Ok(work)
    }

    /// Initialises one particle slot. `state` must have one entry per verified state field and
    /// `rng` is the slot's persistent stream.
    ///
    /// # Errors
    /// See [`ExecError`].
    pub fn run_spawn(
        &mut self,
        program: &VerifiedProgram,
        uniforms: &Uniforms,
        slot: u32,
        rng: &mut u64,
        state: &mut [i32],
    ) -> Result<u32, ExecError> {
        if program.role() != Role::ParticleSpawn {
            return Err(ExecError::WrongRole);
        }
        if state.len() != program.state_fields() {
            return Err(ExecError::StateShape);
        }
        state.fill(0);
        let mut draw = DrawOutput::default();
        let mut io = Io {
            uniforms,
            cell: &EMPTY_CELL,
            slot: slot as i32,
            state,
            rng,
            out: &mut draw,
            recycle: false,
        };
        self.exec(program, &mut io)
    }

    /// Advances one particle in place.
    ///
    /// # Errors
    /// See [`ExecError`].
    pub fn run_update(
        &mut self,
        program: &VerifiedProgram,
        uniforms: &Uniforms,
        slot: u32,
        rng: &mut u64,
        state: &mut [i32],
    ) -> Result<UpdateResult, ExecError> {
        if program.role() != Role::ParticleUpdate {
            return Err(ExecError::WrongRole);
        }
        if state.len() != program.state_fields() {
            return Err(ExecError::StateShape);
        }
        let mut draw = DrawOutput::default();
        let mut io = Io {
            uniforms,
            cell: &EMPTY_CELL,
            slot: slot as i32,
            state,
            rng,
            out: &mut draw,
            recycle: false,
        };
        let work = self.exec(program, &mut io)?;
        Ok(UpdateResult {
            work,
            recycle: io.recycle,
        })
    }

    /// Projects one particle. The state is read-only; randomness comes from a stream derived
    /// from the layer seed, the tick and the slot, so drawing is a pure function.
    ///
    /// # Errors
    /// See [`ExecError`].
    pub fn run_draw(
        &mut self,
        program: &VerifiedProgram,
        uniforms: &Uniforms,
        slot: u32,
        state: &[i32],
        out: &mut DrawOutput,
    ) -> Result<u32, ExecError> {
        if program.role() != Role::ParticleDraw {
            return Err(ExecError::WrongRole);
        }
        if state.len() != program.state_fields() || state.len() > MAX_STATE_FIELDS {
            return Err(ExecError::StateShape);
        }
        let mut copy = [0_i32; MAX_STATE_FIELDS];
        copy[..state.len()].copy_from_slice(state);
        let mut rng = noise::stream(
            uniforms.seed ^ DRAW_STREAM_DOMAIN,
            uniforms.clock.tick(),
            u64::from(slot),
        );
        *out = DrawOutput::default();
        let mut io = Io {
            uniforms,
            cell: &EMPTY_CELL,
            slot: slot as i32,
            state: &mut copy[..state.len()],
            rng: &mut rng,
            out,
            recycle: false,
        };
        self.exec(program, &mut io)
    }

    #[allow(clippy::too_many_lines)]
    fn exec(&mut self, program: &VerifiedProgram, io: &mut Io<'_>) -> Result<u32, ExecError> {
        for register in self.regs.iter_mut().take(program.register_count()) {
            *register = ZERO;
        }
        let insts = program.insts();
        let costs = program.costs();
        let limit = program.fuel();
        let mut used = 0_u32;
        let mut depth = 0_usize;
        let mut pc = 0_usize;
        while let Some(inst) = insts.get(pc) {
            used = used.saturating_add(u32::from(costs.get(pc).copied().unwrap_or(u16::MAX)));
            if used > limit {
                return Err(ExecError::Exhausted);
            }
            pc += 1;
            match *inst {
                Inst::Const { d, value } => self.regs[usize::from(d)] = value,
                Inst::Param { d, slot } => {
                    self.regs[usize::from(d)] = io.uniforms.param(usize::from(slot));
                }
                Inst::Var { d, slot } => {
                    self.regs[usize::from(d)] = io.uniforms.var(usize::from(slot));
                }
                Inst::Cell { d, field } => {
                    let cell = io.cell;
                    self.regs[usize::from(d)] = match field {
                        CellField::Pos => [cell.pos[0], cell.pos[1], 0],
                        CellField::Uv => [cell.uv[0], cell.uv[1], 0],
                        CellField::Px => [cell.px[0], cell.px[1], 0],
                        CellField::Col => [cell.col, 0, 0],
                        CellField::Row => [cell.row, 0, 0],
                        CellField::Cols => [cell.cols, 0, 0],
                        CellField::Rows => [cell.rows, 0, 0],
                    };
                }
                Inst::Time { d, field } => {
                    let clock = &io.uniforms.clock;
                    self.regs[usize::from(d)] = match field {
                        TimeField::Tick => [(clock.tick() & 0x7fff_ffff) as i32, 0, 0],
                        TimeField::Dt => [clock.dt(), 0, 0],
                        TimeField::Seconds => [clock.seconds(), 0, 0],
                    };
                }
                Inst::Cycle { d, s } => {
                    let period = self.regs[usize::from(s)][0];
                    self.regs[usize::from(d)] = [io.uniforms.clock.cycle(period), 0, 0];
                }
                Inst::Pointer { d, field } => {
                    let pointer = &io.uniforms.pointer;
                    self.regs[usize::from(d)] = match field {
                        PointerField::Pos => [pointer.pos[0], pointer.pos[1], 0],
                        PointerField::X => [pointer.pos[0], 0, 0],
                        PointerField::Y => [pointer.pos[1], 0, 0],
                        PointerField::Active => [i32::from(pointer.active), 0, 0],
                        PointerField::Down => [i32::from(pointer.down), 0, 0],
                    };
                }
                Inst::State { d, field } => {
                    let value = io
                        .state
                        .get(usize::from(field))
                        .copied()
                        .ok_or(ExecError::Exhausted)?;
                    self.regs[usize::from(d)] = [value, 0, 0];
                }
                Inst::Slot { d } => self.regs[usize::from(d)] = [io.slot, 0, 0],
                Inst::Mov { d, s } => self.regs[usize::from(d)] = self.regs[usize::from(s)],
                Inst::Un { op, d, a } => {
                    self.regs[usize::from(d)] = unary(op, self.regs[usize::from(a)]);
                }
                Inst::Bin { op, d, a, b } => {
                    self.regs[usize::from(d)] =
                        binary(op, self.regs[usize::from(a)], self.regs[usize::from(b)]);
                }
                Inst::Tern { op, d, a, b, c } => {
                    self.regs[usize::from(d)] = ternary(
                        op,
                        self.regs[usize::from(a)],
                        self.regs[usize::from(b)],
                        self.regs[usize::from(c)],
                    );
                }
                Inst::Call {
                    f,
                    d,
                    args,
                    octaves,
                } => {
                    let args = args.map(|index| self.regs[usize::from(index)]);
                    self.regs[usize::from(d)] = call(f, args, octaves, io);
                }
                Inst::Out { field, s } => {
                    let value = self.regs[usize::from(s)][0];
                    let cell = &mut io.out.cell;
                    match field {
                        OutField::Glyph => cell.glyph = Some(value),
                        OutField::Intensity => cell.intensity = Some(value),
                        OutField::Fg => cell.fg = Some(value as u32),
                        OutField::Bg => cell.bg = Some(value as u32),
                        OutField::Alpha => cell.alpha = Some(value),
                    }
                }
                Inst::Store { field, s } => {
                    let value = self.regs[usize::from(s)][0];
                    *io.state
                        .get_mut(usize::from(field))
                        .ok_or(ExecError::Exhausted)? = value;
                }
                Inst::Pos { s } => {
                    let value = self.regs[usize::from(s)];
                    io.out.pos = Some([value[0], value[1]]);
                }
                Inst::Recycle => io.recycle = true,
                Inst::If { c, target } => {
                    if self.regs[usize::from(c)][0] == 0 {
                        pc = target as usize;
                    }
                }
                Inst::Else { end } => pc = end as usize,
                Inst::EndIf => {}
                Inst::Loop { trip, counter, .. } => {
                    let slot = self.loops.get_mut(depth).ok_or(ExecError::Exhausted)?;
                    *slot = (0, trip);
                    depth += 1;
                    self.regs[usize::from(counter)] = ZERO;
                }
                Inst::EndLoop { start } => {
                    let top = depth.checked_sub(1).ok_or(ExecError::Exhausted)?;
                    let (iteration, trip) = self.loops[top];
                    let next = iteration.saturating_add(1);
                    if next < trip {
                        self.loops[top].0 = next;
                        let Some(Inst::Loop { counter, .. }) = insts.get(start as usize) else {
                            return Err(ExecError::Exhausted);
                        };
                        self.regs[usize::from(*counter)] = [i32::from(next), 0, 0];
                        pc = start as usize + 1;
                    } else {
                        depth = top;
                    }
                }
                Inst::Break { c, end } => {
                    if self.regs[usize::from(c)][0] != 0 {
                        depth = depth.checked_sub(1).ok_or(ExecError::Exhausted)?;
                        pc = end as usize + 1;
                    }
                }
                Inst::Continue { c, end } => {
                    if self.regs[usize::from(c)][0] != 0 {
                        pc = end as usize;
                    }
                }
            }
        }
        Ok(used)
    }
}

/// Evaluates one pure op on constant operands exactly as the interpreter would, for compile-time
/// constant folding (SDK-007). `args` are the source registers in operand order. Returns `None`
/// for ops that are not pure functions of their source registers (loads, outputs, control flow,
/// `call`) or for the wrong number of arguments.
#[must_use]
pub fn fold_op(op: Opcode, args: &[Reg]) -> Option<Reg> {
    use crate::opcodes::OpClass;
    let class = op.spec().class;
    if !matches!(
        class,
        OpClass::Arithmetic
            | OpClass::Compare
            | OpClass::Logic
            | OpClass::Convert
            | OpClass::Vector
    ) {
        return None;
    }
    match *args {
        [a] => Some(unary(op, a)),
        [a, b] => Some(binary(op, a, b)),
        [a, b, c] => Some(ternary(op, a, b, c)),
        _ => None,
    }
}

/// Evaluates an intrinsic on constant arguments, for the intrinsics whose result depends on
/// nothing but their arguments (trigonometry, `exp`/`log`/`pow`/`sqrt` and the colour
/// constructors and mixes). Seeded noise, random streams and the glyph ramp depend on the
/// running layer and return `None`.
#[must_use]
pub fn fold_intrinsic(f: Intrinsic, args: &[Reg]) -> Option<Reg> {
    let arg = |index: usize| args.get(index).map(|reg| reg[0]);
    let scalar = |value: i32| Some([value, 0, 0]);
    if args.len() != crate::verify::intrinsic_signature(f).1.len() {
        return None;
    }
    match f {
        Intrinsic::Sin => scalar(fixed::sin(arg(0)?)),
        Intrinsic::Cos => scalar(fixed::cos(arg(0)?)),
        Intrinsic::Atan2 => scalar(fixed::atan2(arg(0)?, arg(1)?)),
        Intrinsic::Sqrt => scalar(fixed::sqrt(arg(0)?)),
        Intrinsic::Exp => scalar(fixed::exp(arg(0)?)),
        Intrinsic::Log => scalar(fixed::log(arg(0)?)),
        Intrinsic::Pow => scalar(fixed::pow(arg(0)?, arg(1)?)),
        Intrinsic::ColorRgb => scalar(intrinsics::rgb(arg(0)?, arg(1)?, arg(2)?) as i32),
        Intrinsic::ColorRgba => scalar(intrinsics::rgba(arg(0)?, arg(1)?, arg(2)?, arg(3)?) as i32),
        Intrinsic::ColorMixSrgb => {
            scalar(intrinsics::mix_srgb(arg(0)? as u32, arg(1)? as u32, arg(2)?) as i32)
        }
        Intrinsic::ColorMixOklab => {
            scalar(intrinsics::mix_oklab(arg(0)? as u32, arg(1)? as u32, arg(2)?) as i32)
        }
        Intrinsic::NoiseValue2
        | Intrinsic::NoiseSimplex2
        | Intrinsic::NoiseSimplex3
        | Intrinsic::NoiseFbm2
        | Intrinsic::RandHash
        | Intrinsic::RandUnit
        | Intrinsic::RandRange
        | Intrinsic::GlyphRamp => None,
    }
}

const fn boolean(value: bool) -> Reg {
    [value as i32, 0, 0]
}

fn dot(a: Reg, b: Reg, lanes: usize) -> i32 {
    let mut sum = 0_i128;
    for lane in 0..lanes {
        sum += i128::from(a[lane]) * i128::from(b[lane]);
    }
    sat128(round_shift128(sum, 16))
}

fn length(a: Reg, lanes: usize) -> i32 {
    let mut sum = 0_u128;
    for value in a.iter().take(lanes) {
        let v = i128::from(*value);
        sum += (v * v) as u128;
    }
    sqrt_q32(sum)
}

fn normalize(a: Reg, lanes: usize) -> Reg {
    let len = length(a, lanes);
    if len == 0 {
        return ZERO;
    }
    let mut out = ZERO;
    for lane in 0..lanes {
        out[lane] = sat128(div_round(i128::from(a[lane]) << 16, i128::from(len)));
    }
    out
}

fn unary(op: Opcode, a: Reg) -> Reg {
    let x = a[0];
    match op {
        Opcode::NegFx => [fixed::neg(x), 0, 0],
        Opcode::AbsFx => [fixed::abs(x), 0, 0],
        Opcode::FloorFx => [fixed::floor(x), 0, 0],
        Opcode::CeilFx => [fixed::ceil(x), 0, 0],
        Opcode::RoundFx => [fixed::round(x), 0, 0],
        Opcode::FractFx => [fixed::fract(x), 0, 0],
        Opcode::SignFx => [fixed::sign(x), 0, 0],
        Opcode::NegI32 => [fixed::int::neg(x), 0, 0],
        Opcode::AbsI32 => [fixed::int::abs(x), 0, 0],
        Opcode::SignI32 => [fixed::int::sign(x), 0, 0],
        Opcode::Not => boolean(x == 0),
        Opcode::I2Fx => [fixed::from_int(x), 0, 0],
        Opcode::Fx2I => [fixed::to_int(x), 0, 0],
        Opcode::X => [a[0], 0, 0],
        Opcode::Y => [a[1], 0, 0],
        Opcode::Z => [a[2], 0, 0],
        Opcode::LengthV2 => [length(a, 2), 0, 0],
        Opcode::LengthV3 => [length(a, 3), 0, 0],
        Opcode::NormalizeV2 => normalize(a, 2),
        Opcode::NormalizeV3 => normalize(a, 3),
        _ => ZERO,
    }
}

fn lanes(a: Reg, b: Reg, count: usize, f: fn(i32, i32) -> i32) -> Reg {
    let mut out = ZERO;
    for lane in 0..count {
        out[lane] = f(a[lane], b[lane]);
    }
    out
}

fn binary(op: Opcode, a: Reg, b: Reg) -> Reg {
    let (x, y) = (a[0], b[0]);
    match op {
        Opcode::AddFx => [fixed::add(x, y), 0, 0],
        Opcode::SubFx => [fixed::sub(x, y), 0, 0],
        Opcode::MulFx => [fixed::mul(x, y), 0, 0],
        Opcode::DivFx => [fixed::div(x, y), 0, 0],
        Opcode::ModFx => [fixed::rem(x, y), 0, 0],
        Opcode::MinFx | Opcode::MinI32 => [x.min(y), 0, 0],
        Opcode::MaxFx | Opcode::MaxI32 => [x.max(y), 0, 0],
        Opcode::StepFx => [fixed::step(x, y), 0, 0],
        Opcode::AddI32 => [fixed::int::add(x, y), 0, 0],
        Opcode::SubI32 => [fixed::int::sub(x, y), 0, 0],
        Opcode::MulI32 => [fixed::int::mul(x, y), 0, 0],
        Opcode::DivI32 => [fixed::int::div(x, y), 0, 0],
        Opcode::ModI32 => [fixed::int::rem(x, y), 0, 0],
        Opcode::AddV2 => lanes(a, b, 2, fixed::add),
        Opcode::SubV2 => lanes(a, b, 2, fixed::sub),
        Opcode::MulV2 => lanes(a, b, 2, fixed::mul),
        Opcode::ScaleV2 => [fixed::mul(a[0], y), fixed::mul(a[1], y), 0],
        Opcode::AddV3 => lanes(a, b, 3, fixed::add),
        Opcode::SubV3 => lanes(a, b, 3, fixed::sub),
        Opcode::MulV3 => lanes(a, b, 3, fixed::mul),
        Opcode::ScaleV3 => [
            fixed::mul(a[0], y),
            fixed::mul(a[1], y),
            fixed::mul(a[2], y),
        ],
        Opcode::EqFx | Opcode::EqI32 => boolean(x == y),
        Opcode::NeFx | Opcode::NeI32 => boolean(x != y),
        Opcode::LtFx | Opcode::LtI32 => boolean(x < y),
        Opcode::LeFx | Opcode::LeI32 => boolean(x <= y),
        Opcode::GtFx | Opcode::GtI32 => boolean(x > y),
        Opcode::GeFx | Opcode::GeI32 => boolean(x >= y),
        Opcode::And => boolean(x != 0 && y != 0),
        Opcode::Or => boolean(x != 0 || y != 0),
        Opcode::Vec2 => [x, y, 0],
        Opcode::DotV2 => [dot(a, b, 2), 0, 0],
        Opcode::DotV3 => [dot(a, b, 3), 0, 0],
        Opcode::Rotate2 => {
            let (sin, cos) = fixed::sin_cos_q30(y);
            let (vx, vy) = (i128::from(a[0]), i128::from(a[1]));
            let (sin, cos) = (i128::from(sin), i128::from(cos));
            [
                sat128(round_shift128(vx * cos - vy * sin, 30)),
                sat128(round_shift128(vx * sin + vy * cos, 30)),
                0,
            ]
        }
        _ => ZERO,
    }
}

fn ternary(op: Opcode, a: Reg, b: Reg, c: Reg) -> Reg {
    match op {
        Opcode::ClampFx => [fixed::clamp(a[0], b[0], c[0]), 0, 0],
        Opcode::ClampI32 => [fixed::int::clamp(a[0], b[0], c[0]), 0, 0],
        Opcode::MixFx => [fixed::mix(a[0], b[0], c[0]), 0, 0],
        Opcode::SmoothstepFx => [fixed::smoothstep(a[0], b[0], c[0]), 0, 0],
        Opcode::MixV2 => [
            fixed::mix(a[0], b[0], c[0]),
            fixed::mix(a[1], b[1], c[0]),
            0,
        ],
        Opcode::MixV3 => [
            fixed::mix(a[0], b[0], c[0]),
            fixed::mix(a[1], b[1], c[0]),
            fixed::mix(a[2], b[2], c[0]),
        ],
        Opcode::Vec3 => [a[0], b[0], c[0]],
        Opcode::Select => {
            if a[0] != 0 {
                b
            } else {
                c
            }
        }
        _ => ZERO,
    }
}

fn call(f: Intrinsic, args: [Reg; 4], octaves: u16, io: &mut Io<'_>) -> Reg {
    let [a, b, c, d] = args;
    let seed = io.uniforms.seed;
    let scalar = |value: i32| [value, 0, 0];
    match f {
        Intrinsic::Sin => scalar(fixed::sin(a[0])),
        Intrinsic::Cos => scalar(fixed::cos(a[0])),
        Intrinsic::Atan2 => scalar(fixed::atan2(a[0], b[0])),
        Intrinsic::Sqrt => scalar(fixed::sqrt(a[0])),
        Intrinsic::Exp => scalar(fixed::exp(a[0])),
        Intrinsic::Log => scalar(fixed::log(a[0])),
        Intrinsic::Pow => scalar(fixed::pow(a[0], b[0])),
        Intrinsic::NoiseValue2 => scalar(noise::value2(seed ^ NOISE_DOMAIN, a[0], a[1])),
        Intrinsic::NoiseSimplex2 => scalar(noise::simplex2(seed ^ NOISE_DOMAIN, a[0], a[1])),
        Intrinsic::NoiseSimplex3 => scalar(noise::simplex3(seed ^ NOISE_DOMAIN, a[0], a[1], a[2])),
        Intrinsic::NoiseFbm2 => scalar(noise::fbm2(seed ^ NOISE_DOMAIN, a[0], a[1], octaves)),
        Intrinsic::RandHash => scalar(intrinsics::hash(seed, a[0])),
        Intrinsic::RandUnit => scalar(intrinsics::unit(seed, a[0])),
        Intrinsic::RandRange => scalar(intrinsics::range(io.rng, a[0], b[0])),
        Intrinsic::ColorRgb => scalar(intrinsics::rgb(a[0], b[0], c[0]) as i32),
        Intrinsic::ColorRgba => scalar(intrinsics::rgba(a[0], b[0], c[0], d[0]) as i32),
        Intrinsic::ColorMixSrgb => {
            scalar(intrinsics::mix_srgb(a[0] as u32, b[0] as u32, c[0]) as i32)
        }
        Intrinsic::ColorMixOklab => {
            scalar(intrinsics::mix_oklab(a[0] as u32, b[0] as u32, c[0]) as i32)
        }
        Intrinsic::GlyphRamp => scalar(intrinsics::glyph_ramp(a[0], io.uniforms.ramp_len)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixed::ONE;

    #[test]
    fn scene_clock_phases_are_exact_and_seconds_wrap() {
        let mut clock = SceneClock::new(60);
        assert_eq!(clock.dt(), 0);
        for _ in 0..60 {
            clock.advance(ONE as u32);
        }
        assert_eq!(clock.tick(), 60);
        assert_eq!(clock.seconds(), ONE);
        assert_eq!(clock.dt(), 1_092); // 1/60 s
        assert_eq!(clock.cycle(2 * ONE), ONE / 2);
        assert_eq!(clock.cycle(ONE), 0);
        assert_eq!(clock.cycle(0), 0);
        assert_eq!(clock.cycle(-ONE), 0);
        let mut slow = SceneClock::new(60);
        for _ in 0..60 {
            slow.advance(ONE as u32 / 2);
        }
        assert_eq!(slow.seconds(), ONE / 2);
        let mut long = SceneClock::new(1);
        long.time_units = 16_384 * 65_536 + 7;
        assert_eq!(long.seconds(), 7);
        assert_eq!(SceneClock::new(0).hz(), 1);
    }
}
