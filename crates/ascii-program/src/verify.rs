//! The scene 1.4 program verifier (SDK-002).
//!
//! The engine never trusts compiler output: a hand-written `scene.json` is as likely as a
//! compiled one. [`verify`] re-checks a decoded [`Program`] from scratch (it does not assume the
//! decoder ran) and is the only constructor of [`VerifiedProgram`], the typestate the VM accepts.
//! It establishes, in one pass over the ops:
//!
//! 1. structure: IR version, op/register/constant limits, operand counts and kinds, register
//!    and constant indices in range;
//! 2. types: every op's operand and result register types, vector arity, explicit conversions;
//! 3. control: balanced `if`/`else`/`end` and `loop`/`end`, constant trip counts, loop nesting
//!    and trip-product limits, `break_if`/`continue_if` only inside loops;
//! 4. bindings: parameters, custom properties and particle state fields resolve, with matching
//!    types, and every op is allowed in the program's role;
//! 5. capabilities: `ld.pointer` needs the declared pointer capability (rejected, never silently
//!    zeroed, so a package cannot hide a pointer dependency);
//! 6. outputs: a `field` program stores a cell output, a `particle-spawn` program stores a state
//!    field (the record starts zeroed) and a `particle-draw` program stores a position, on every
//!    path;
//! 7. cost: the exact worst-case work units per invocation (both branches of an `if` at their
//!    maximum, loop bodies times their trip count), at most [`MAX_STATIC_COST`].
//!
//! The result is pre-decoded into a flat instruction array with resolved jump targets, uniform
//! slots and state indices, so the interpreter does no lookups and no allocation.

use std::fmt;

use crate::ir::{Ident, Operand, ParamDecl, ParamKind, Program};
use crate::limits::{
    MAX_BLOCK_NESTING, MAX_CONSTANTS, MAX_FBM_OCTAVES, MAX_LOOP_NESTING, MAX_OPS_PER_PROGRAM,
    MAX_REGISTERS, MAX_STATE_FIELDS, MAX_STATIC_COST, MAX_TRIP_PRODUCT,
};
use crate::opcodes::{
    ArgKind, CellField, IR_VERSION, Intrinsic, MAX_OPERANDS, Opcode, OperandKind, OutField,
    PointerField, RegType, Role, TimeField,
};
use crate::style::{PropertyDecl, Syntax};

/// What a program may bind to: the scene's declarations and the running node's facts.
#[derive(Clone, Copy, Debug)]
pub struct VerifyContext<'a> {
    /// The scene's author parameters, in declaration order (uniform slots follow it).
    pub params: &'a [ParamDecl],
    /// The scene's custom property declarations, in declaration order (uniform slots follow it).
    pub properties: &'a [PropertyDecl],
    /// State fields of the particle system that runs the program (empty for `field`).
    pub state: &'a [Ident],
    /// Whether the node's package declares the pointer capability.
    pub pointer: bool,
}

/// Stable classification of a verifier rejection.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum VerifyCode {
    /// The program's `ir_version` is not supported.
    UnsupportedIrVersion,
    /// The program has no ops.
    EmptyProgram,
    /// More ops, registers or constants than IR version 1 allows.
    LimitExceeded,
    /// An op has the wrong number of operands.
    OperandCount,
    /// An operand has the wrong kind for its position.
    OperandKind,
    /// A register index is out of range.
    RegisterIndex,
    /// A constant-pool index is out of range.
    ConstantIndex,
    /// A register has the wrong type for its operand position.
    TypeMismatch,
    /// The op is not allowed in the program's role.
    RoleViolation,
    /// Structured blocks do not balance, or `break_if`/`continue_if` sit outside a loop.
    UnbalancedControl,
    /// A loop's trip count is not a constant in `1..=256`.
    NonConstantLoop,
    /// Loops are nested more than 3 deep.
    LoopNesting,
    /// The product of nested trip counts exceeds 256.
    TripProduct,
    /// Blocks are nested more than 64 deep.
    BlockNesting,
    /// A parameter, custom property or state field is not declared.
    UnknownBinding,
    /// A binding's declared type does not match the register it is loaded into.
    BindingType,
    /// `ld.pointer` without the declared pointer capability.
    PointerCapability,
    /// A role-required output is not stored on every path.
    MissingOutput,
    /// The static worst-case cost exceeds 8,192 work units.
    CostExceeded,
}

impl VerifyCode {
    /// Stable kebab-case code for diagnostics (rendered as `SDK-IR` by the authoring tools).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedIrVersion => "unsupported-ir-version",
            Self::EmptyProgram => "empty-program",
            Self::LimitExceeded => "limit-exceeded",
            Self::OperandCount => "operand-count",
            Self::OperandKind => "operand-kind",
            Self::RegisterIndex => "register-index",
            Self::ConstantIndex => "constant-index",
            Self::TypeMismatch => "type-mismatch",
            Self::RoleViolation => "role-violation",
            Self::UnbalancedControl => "unbalanced-control",
            Self::NonConstantLoop => "non-constant-loop",
            Self::LoopNesting => "loop-nesting",
            Self::TripProduct => "trip-product",
            Self::BlockNesting => "block-nesting",
            Self::UnknownBinding => "unknown-binding",
            Self::BindingType => "binding-type",
            Self::PointerCapability => "pointer-capability",
            Self::MissingOutput => "missing-output",
            Self::CostExceeded => "cost-exceeded",
        }
    }
}

/// A rejected program, located by op index and operand position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifyError {
    /// Index into `ops`, when the rejection belongs to one op.
    pub op: Option<usize>,
    /// Operand position within the op (0 is the first operand after the mnemonic).
    pub operand: Option<usize>,
    pub code: VerifyCode,
    pub detail: &'static str,
}

impl VerifyError {
    const fn program(code: VerifyCode, detail: &'static str) -> Self {
        Self {
            op: None,
            operand: None,
            code,
            detail,
        }
    }

    const fn at(op: usize, code: VerifyCode, detail: &'static str) -> Self {
        Self {
            op: Some(op),
            operand: None,
            code,
            detail,
        }
    }

    const fn operand(op: usize, operand: usize, code: VerifyCode, detail: &'static str) -> Self {
        Self {
            op: Some(op),
            operand: Some(operand),
            code,
            detail,
        }
    }

    /// RFC 6901 pointer into the scene document, given the program's index in `/programs`.
    #[must_use]
    pub fn pointer(&self, program: usize) -> String {
        match (self.op, self.operand) {
            (Some(op), Some(operand)) => format!("/programs/{program}/ops/{op}/{}", operand + 1),
            (Some(op), None) => format!("/programs/{program}/ops/{op}"),
            _ => format!("/programs/{program}"),
        }
    }
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.op, self.operand) {
            (Some(op), Some(operand)) => write!(f, "op {op} operand {operand}: ")?,
            (Some(op), None) => write!(f, "op {op}: ")?,
            _ => {}
        }
        write!(f, "{} ({})", self.detail, self.code.as_str())
    }
}

impl std::error::Error for VerifyError {}

/// One pre-decoded instruction. Register operands are `u8` (IR version 1 has at most 256
/// registers), so the interpreter's register file can never be indexed out of range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Inst {
    Const {
        d: u8,
        value: [i32; 3],
    },
    Param {
        d: u8,
        slot: u16,
    },
    Var {
        d: u8,
        slot: u16,
    },
    Cell {
        d: u8,
        field: CellField,
    },
    Time {
        d: u8,
        field: TimeField,
    },
    Cycle {
        d: u8,
        s: u8,
    },
    Pointer {
        d: u8,
        field: PointerField,
    },
    State {
        d: u8,
        field: u8,
    },
    Slot {
        d: u8,
    },
    Mov {
        d: u8,
        s: u8,
    },
    Un {
        op: Opcode,
        d: u8,
        a: u8,
    },
    Bin {
        op: Opcode,
        d: u8,
        a: u8,
        b: u8,
    },
    Tern {
        op: Opcode,
        d: u8,
        a: u8,
        b: u8,
        c: u8,
    },
    Call {
        f: Intrinsic,
        d: u8,
        args: [u8; 4],
        octaves: u16,
    },
    Out {
        field: OutField,
        s: u8,
    },
    Store {
        field: u8,
        s: u8,
    },
    Pos {
        s: u8,
    },
    Recycle,
    /// Jumps to `target` when the condition is false (the else body or the closing `end`).
    If {
        c: u8,
        target: u32,
    },
    /// Reached at the end of a then branch: jumps to the closing `end`.
    Else {
        end: u32,
    },
    EndIf,
    Loop {
        trip: u16,
        counter: u8,
        end: u32,
    },
    EndLoop {
        start: u32,
    },
    Break {
        c: u8,
        end: u32,
    },
    Continue {
        c: u8,
        end: u32,
    },
}

/// A program that passed verification for one node context. Its only constructor is
/// [`verify`]; the VM accepts nothing else.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedProgram {
    id: Ident,
    role: Role,
    reg_types: Box<[RegType]>,
    insts: Box<[Inst]>,
    costs: Box<[u16]>,
    static_cost: u32,
    fuel: u32,
    reads_pointer: bool,
    state_fields: u8,
}

impl VerifiedProgram {
    #[must_use]
    pub fn id(&self) -> &Ident {
        &self.id
    }

    #[must_use]
    pub const fn role(&self) -> Role {
        self.role
    }

    /// Exact worst-case work units of one invocation.
    #[must_use]
    pub const fn static_cost(&self) -> u32 {
        self.static_cost
    }

    /// Work units one invocation may use before the VM stops it: the static cost, unless
    /// lowered with [`Self::with_fuel_limit`].
    #[must_use]
    pub const fn fuel(&self) -> u32 {
        self.fuel
    }

    /// Lowers the per-invocation fuel below the static cost (never raises it). A host can use
    /// it as a tighter deadline; an invocation that runs out is dropped like a verifier bug and
    /// the generators keep their last complete frame.
    #[must_use]
    pub const fn with_fuel_limit(mut self, fuel: u32) -> Self {
        if fuel < self.static_cost {
            self.fuel = fuel;
        }
        self
    }

    /// Declared registers, all zeroed at the start of every invocation.
    #[must_use]
    pub fn register_count(&self) -> usize {
        self.reg_types.len()
    }

    #[must_use]
    pub fn register_types(&self) -> &[RegType] {
        &self.reg_types
    }

    #[must_use]
    pub fn op_count(&self) -> usize {
        self.insts.len()
    }

    /// Whether the program loads pointer input.
    #[must_use]
    pub const fn reads_pointer(&self) -> bool {
        self.reads_pointer
    }

    /// Whether the program's result can change from one step to the next with the same inputs:
    /// it reads the clock or the pointer, or draws from a per-tick random stream.
    #[must_use]
    pub fn varies_over_time(&self) -> bool {
        self.insts.iter().any(|inst| {
            matches!(
                inst,
                Inst::Time { .. }
                    | Inst::Cycle { .. }
                    | Inst::Pointer { .. }
                    | Inst::Call {
                        f: Intrinsic::RandRange,
                        ..
                    }
            )
        })
    }

    /// State fields of the node the program was verified for.
    #[must_use]
    pub const fn state_fields(&self) -> usize {
        self.state_fields as usize
    }

    pub(crate) fn insts(&self) -> &[Inst] {
        &self.insts
    }

    pub(crate) fn costs(&self) -> &[u16] {
        &self.costs
    }
}

/// Register type of a parameter, as loaded by `ld.param`.
#[must_use]
pub const fn param_type(kind: &ParamKind) -> RegType {
    match kind {
        ParamKind::Number { .. } => RegType::Fx,
        ParamKind::Int { .. } | ParamKind::Choice { .. } => RegType::I32,
        ParamKind::Bool { .. } => RegType::Bool,
        ParamKind::Color { .. } => RegType::Color,
    }
}

/// Register type of a custom property, as loaded by `ld.var`; glyph sequences are not loadable.
#[must_use]
pub const fn var_type(syntax: Syntax) -> Option<RegType> {
    match syntax {
        Syntax::Number
        | Syntax::Length
        | Syntax::Percentage
        | Syntax::LengthPercentage
        | Syntax::Angle
        | Syntax::Time => Some(RegType::Fx),
        Syntax::Integer => Some(RegType::I32),
        Syntax::Color => Some(RegType::Color),
        Syntax::Glyphs => None,
    }
}

const fn cell_type(field: CellField) -> RegType {
    match field {
        CellField::Pos | CellField::Uv | CellField::Px => RegType::Vec2,
        CellField::Col | CellField::Row | CellField::Cols | CellField::Rows => RegType::I32,
    }
}

const fn time_type(field: TimeField) -> RegType {
    match field {
        TimeField::Tick => RegType::I32,
        TimeField::Dt | TimeField::Seconds => RegType::Fx,
    }
}

const fn pointer_type(field: PointerField) -> RegType {
    match field {
        PointerField::Pos => RegType::Vec2,
        PointerField::X | PointerField::Y => RegType::Fx,
        PointerField::Active | PointerField::Down => RegType::Bool,
    }
}

/// Register type an `st.out` field accepts.
#[must_use]
pub const fn out_type(field: OutField) -> RegType {
    match field {
        OutField::Glyph => RegType::I32,
        OutField::Intensity | OutField::Alpha => RegType::Fx,
        OutField::Fg | OutField::Bg => RegType::Color,
    }
}

/// `(result, arguments)` register types of an intrinsic (octave counts are not registers).
#[must_use]
pub const fn intrinsic_signature(f: Intrinsic) -> (RegType, &'static [RegType]) {
    use RegType::{Color, Fx, I32, Vec2, Vec3};
    match f {
        Intrinsic::Sin | Intrinsic::Cos | Intrinsic::Sqrt | Intrinsic::Exp | Intrinsic::Log => {
            (Fx, &[Fx])
        }
        Intrinsic::Atan2 | Intrinsic::Pow => (Fx, &[Fx, Fx]),
        Intrinsic::NoiseValue2 | Intrinsic::NoiseSimplex2 | Intrinsic::NoiseFbm2 => (Fx, &[Vec2]),
        Intrinsic::NoiseSimplex3 => (Fx, &[Vec3]),
        Intrinsic::RandHash => (I32, &[I32]),
        Intrinsic::RandUnit => (Fx, &[I32]),
        Intrinsic::RandRange => (Fx, &[Fx, Fx]),
        Intrinsic::ColorRgb => (Color, &[Fx, Fx, Fx]),
        Intrinsic::ColorRgba => (Color, &[Fx, Fx, Fx, Fx]),
        Intrinsic::ColorMixSrgb | Intrinsic::ColorMixOklab => (Color, &[Color, Color, Fx]),
        Intrinsic::GlyphRamp => (I32, &[Fx]),
    }
}

/// Output facts tracked along every path: state fields, position and any cell output.
const POS_BIT: u32 = 1 << 16;
const OUT_BIT: u32 = 1 << 17;

enum Frame {
    If {
        open: usize,
        else_at: Option<usize>,
        cost_before: u64,
        then_cost: u64,
        mask_before: u32,
        then_mask: u32,
    },
    Loop {
        open: usize,
        trip: u16,
        product: u32,
        cost_before: u64,
        escape_mask: u32,
        exits: Vec<usize>,
    },
}

struct Checker<'a> {
    program: &'a Program,
    context: &'a VerifyContext<'a>,
}

impl Checker<'_> {
    fn reg(&self, op: usize, operand: usize) -> Result<(u8, RegType), VerifyError> {
        match self.program.ops[op].operands.get(operand) {
            Some(Operand::Reg(index)) => match self.program.regs.get(usize::from(*index)) {
                Some(ty) => Ok((*index as u8, *ty)),
                None => Err(VerifyError::operand(
                    op,
                    operand,
                    VerifyCode::RegisterIndex,
                    "register index is out of range",
                )),
            },
            _ => Err(VerifyError::operand(
                op,
                operand,
                VerifyCode::OperandKind,
                "operand must be a register",
            )),
        }
    }

    fn typed(&self, op: usize, operand: usize, want: RegType) -> Result<u8, VerifyError> {
        let (index, ty) = self.reg(op, operand)?;
        if ty != want {
            return Err(VerifyError::operand(
                op,
                operand,
                VerifyCode::TypeMismatch,
                "register has the wrong type for this operand",
            ));
        }
        Ok(index)
    }

    fn state_field(&self, op: usize, operand: usize, name: &Ident) -> Result<u8, VerifyError> {
        self.context
            .state
            .iter()
            .position(|field| field == name)
            .map(|index| index as u8)
            .ok_or(VerifyError::operand(
                op,
                operand,
                VerifyCode::UnknownBinding,
                "state field is not declared by the particle system",
            ))
    }
}

/// The operand kinds an op must carry, with `call` extended by its intrinsic's arguments.
fn expected_kinds(op: &crate::ir::Op) -> ([Option<OperandKind>; MAX_OPERANDS], usize) {
    let mut kinds = [None; MAX_OPERANDS];
    let spec = op.opcode.spec();
    let mut len = 0;
    for kind in spec.operands {
        kinds[len] = Some(*kind);
        len += 1;
    }
    if op.opcode == Opcode::Call
        && let Some(Operand::Intrinsic(f)) = op.operands.get(1)
    {
        for arg in f.spec().args {
            if len < MAX_OPERANDS {
                kinds[len] = Some(match arg {
                    ArgKind::Src => OperandKind::Src,
                    ArgKind::Octaves => OperandKind::Octaves,
                });
            }
            len += 1;
        }
    }
    (kinds, len)
}

fn operand_fits(kind: OperandKind, operand: &Operand) -> bool {
    matches!(
        (kind, operand),
        (OperandKind::Dst | OperandKind::Src, Operand::Reg(_))
            | (OperandKind::Const, Operand::Const(_))
            | (OperandKind::Trip, Operand::Trip(_))
            | (OperandKind::Param, Operand::Param(_))
            | (OperandKind::Var, Operand::Var(_))
            | (OperandKind::State, Operand::State(_))
            | (OperandKind::CellField, Operand::Cell(_))
            | (OperandKind::TimeField, Operand::Time(_))
            | (OperandKind::PointerField, Operand::Pointer(_))
            | (OperandKind::OutField, Operand::Out(_))
            | (OperandKind::Intrinsic, Operand::Intrinsic(_))
            | (OperandKind::Octaves, Operand::Octaves(_))
    )
}

fn op_cost(op: &crate::ir::Op) -> u16 {
    let base = op.opcode.spec().cost;
    match (op.opcode, op.operands.get(1)) {
        (Opcode::Call, Some(Operand::Intrinsic(f))) => {
            let spec = f.spec();
            let octaves = op
                .operands
                .iter()
                .find_map(|operand| match operand {
                    Operand::Octaves(count) => Some(*count),
                    _ => None,
                })
                .unwrap_or(1);
            let per_call = if spec.cost_per_octave {
                spec.cost.saturating_mul(octaves)
            } else {
                spec.cost
            };
            base.saturating_add(per_call)
        }
        _ => base,
    }
}

/// Verifies `program` for one node context and pre-decodes it for the VM.
///
/// # Errors
/// The first violated rule, with the op and operand it belongs to.
pub fn verify(
    program: &Program,
    context: &VerifyContext<'_>,
) -> Result<VerifiedProgram, VerifyError> {
    use VerifyCode as C;
    if program.ir_version != IR_VERSION {
        return Err(VerifyError::program(
            C::UnsupportedIrVersion,
            "only IR version 1 is supported",
        ));
    }
    if program.ops.is_empty() {
        return Err(VerifyError::program(
            C::EmptyProgram,
            "a program needs at least one op",
        ));
    }
    if program.ops.len() > MAX_OPS_PER_PROGRAM {
        return Err(VerifyError::program(
            C::LimitExceeded,
            "ops per program exceed 4096",
        ));
    }
    if program.regs.len() > MAX_REGISTERS {
        return Err(VerifyError::program(
            C::LimitExceeded,
            "registers exceed 256",
        ));
    }
    if program.consts.len() > MAX_CONSTANTS {
        return Err(VerifyError::program(
            C::LimitExceeded,
            "constants exceed 1024",
        ));
    }
    if context.state.len() > MAX_STATE_FIELDS {
        return Err(VerifyError::program(
            C::LimitExceeded,
            "state fields exceed 16",
        ));
    }

    let checker = Checker { program, context };
    let role = program.role;
    let mut insts = Vec::with_capacity(program.ops.len());
    let mut costs = Vec::with_capacity(program.ops.len());
    let mut stack: Vec<Frame> = Vec::new();
    let mut loops = 0usize;
    let mut cost = 0_u64;
    let mut mask = 0_u32;
    let mut reads_pointer = false;

    for (index, op) in program.ops.iter().enumerate() {
        // 1. Structure: operand count and kinds.
        let (kinds, len) = expected_kinds(op);
        if op.operands.len() != len {
            return Err(VerifyError::at(
                index,
                C::OperandCount,
                "op has the wrong number of operands",
            ));
        }
        for (position, (kind, operand)) in kinds.iter().zip(&op.operands).enumerate() {
            let Some(kind) = kind else { break };
            if !operand_fits(*kind, operand) {
                let (code, detail) = if *kind == OperandKind::Trip {
                    (C::NonConstantLoop, "loop trip count must be a constant")
                } else {
                    (
                        C::OperandKind,
                        "operand has the wrong kind for this position",
                    )
                };
                return Err(VerifyError::operand(index, position, code, detail));
            }
        }
        // 4a. Role.
        if !op.opcode.spec().roles.contains(role) {
            return Err(VerifyError::at(
                index,
                C::RoleViolation,
                "op is not allowed in this program role",
            ));
        }
        let op_cost = op_cost(op);
        costs.push(op_cost);
        let fx = RegType::Fx;
        let i32t = RegType::I32;
        let b = RegType::Bool;
        let v2 = RegType::Vec2;
        let v3 = RegType::Vec3;
        // 2./4./5. Types, bindings, capabilities; build the instruction.
        let inst = match op.opcode {
            Opcode::LdConst => {
                let (d, ty) = checker.reg(index, 0)?;
                let Some(Operand::Const(slot)) = op.operands.get(1) else {
                    return Err(kind_error(index));
                };
                let Some(raw) = program.consts.get(usize::from(*slot)) else {
                    return Err(VerifyError::operand(
                        index,
                        1,
                        C::ConstantIndex,
                        "constant index is out of range",
                    ));
                };
                let value = match ty {
                    RegType::Fx | RegType::I32 | RegType::Color => [*raw, 0, 0],
                    RegType::Bool => [i32::from(*raw != 0), 0, 0],
                    RegType::Vec2 | RegType::Vec3 => {
                        return Err(VerifyError::operand(
                            index,
                            0,
                            C::TypeMismatch,
                            "constants load into scalar, bool or color registers",
                        ));
                    }
                };
                Inst::Const { d, value }
            }
            Opcode::LdParam => {
                let (d, ty) = checker.reg(index, 0)?;
                let Some(Operand::Param(id)) = op.operands.get(1) else {
                    return Err(kind_error(index));
                };
                let Some(slot) = context.params.iter().position(|param| &param.id == id) else {
                    return Err(VerifyError::operand(
                        index,
                        1,
                        C::UnknownBinding,
                        "parameter is not declared in params",
                    ));
                };
                if param_type(&context.params[slot].kind) != ty {
                    return Err(VerifyError::operand(
                        index,
                        0,
                        C::BindingType,
                        "parameter type does not match the register",
                    ));
                }
                Inst::Param {
                    d,
                    slot: slot as u16,
                }
            }
            Opcode::LdVar => {
                let (d, ty) = checker.reg(index, 0)?;
                let Some(Operand::Var(name)) = op.operands.get(1) else {
                    return Err(kind_error(index));
                };
                let Some(slot) = context
                    .properties
                    .iter()
                    .position(|property| &property.name == name)
                else {
                    return Err(VerifyError::operand(
                        index,
                        1,
                        C::UnknownBinding,
                        "custom property is not declared in style.properties",
                    ));
                };
                if var_type(context.properties[slot].syntax) != Some(ty) {
                    return Err(VerifyError::operand(
                        index,
                        0,
                        C::BindingType,
                        "custom property type does not match the register",
                    ));
                }
                Inst::Var {
                    d,
                    slot: slot as u16,
                }
            }
            Opcode::LdCell => {
                let Some(Operand::Cell(field)) = op.operands.get(1) else {
                    return Err(kind_error(index));
                };
                Inst::Cell {
                    d: checker.typed(index, 0, cell_type(*field))?,
                    field: *field,
                }
            }
            Opcode::LdTime => {
                let Some(Operand::Time(field)) = op.operands.get(1) else {
                    return Err(kind_error(index));
                };
                Inst::Time {
                    d: checker.typed(index, 0, time_type(*field))?,
                    field: *field,
                }
            }
            Opcode::LdCycle => Inst::Cycle {
                d: checker.typed(index, 0, fx)?,
                s: checker.typed(index, 1, fx)?,
            },
            Opcode::LdPointer => {
                if !context.pointer {
                    return Err(VerifyError::at(
                        index,
                        C::PointerCapability,
                        "ld.pointer requires the declared pointer capability",
                    ));
                }
                reads_pointer = true;
                let Some(Operand::Pointer(field)) = op.operands.get(1) else {
                    return Err(kind_error(index));
                };
                Inst::Pointer {
                    d: checker.typed(index, 0, pointer_type(*field))?,
                    field: *field,
                }
            }
            Opcode::LdState => {
                let d = checker.typed(index, 0, fx)?;
                let Some(Operand::State(name)) = op.operands.get(1) else {
                    return Err(kind_error(index));
                };
                Inst::State {
                    d,
                    field: checker.state_field(index, 1, name)?,
                }
            }
            Opcode::LdSlot => Inst::Slot {
                d: checker.typed(index, 0, i32t)?,
            },
            Opcode::Mov => {
                let (d, ty) = checker.reg(index, 0)?;
                Inst::Mov {
                    d,
                    s: checker.typed(index, 1, ty)?,
                }
            }
            Opcode::AddFx
            | Opcode::SubFx
            | Opcode::MulFx
            | Opcode::DivFx
            | Opcode::ModFx
            | Opcode::MinFx
            | Opcode::MaxFx
            | Opcode::StepFx => bin(&checker, index, op.opcode, fx, fx, fx)?,
            Opcode::AddI32
            | Opcode::SubI32
            | Opcode::MulI32
            | Opcode::DivI32
            | Opcode::ModI32
            | Opcode::MinI32
            | Opcode::MaxI32 => bin(&checker, index, op.opcode, i32t, i32t, i32t)?,
            Opcode::AddV2 | Opcode::SubV2 | Opcode::MulV2 => {
                bin(&checker, index, op.opcode, v2, v2, v2)?
            }
            Opcode::AddV3 | Opcode::SubV3 | Opcode::MulV3 => {
                bin(&checker, index, op.opcode, v3, v3, v3)?
            }
            Opcode::ScaleV2 => bin(&checker, index, op.opcode, v2, v2, fx)?,
            Opcode::ScaleV3 => bin(&checker, index, op.opcode, v3, v3, fx)?,
            Opcode::EqFx
            | Opcode::NeFx
            | Opcode::LtFx
            | Opcode::LeFx
            | Opcode::GtFx
            | Opcode::GeFx => bin(&checker, index, op.opcode, b, fx, fx)?,
            Opcode::EqI32
            | Opcode::NeI32
            | Opcode::LtI32
            | Opcode::LeI32
            | Opcode::GtI32
            | Opcode::GeI32 => bin(&checker, index, op.opcode, b, i32t, i32t)?,
            Opcode::And | Opcode::Or => bin(&checker, index, op.opcode, b, b, b)?,
            Opcode::Vec2 => bin(&checker, index, op.opcode, v2, fx, fx)?,
            Opcode::DotV2 => bin(&checker, index, op.opcode, fx, v2, v2)?,
            Opcode::DotV3 => bin(&checker, index, op.opcode, fx, v3, v3)?,
            Opcode::Rotate2 => bin(&checker, index, op.opcode, v2, v2, fx)?,
            Opcode::NegFx
            | Opcode::AbsFx
            | Opcode::FloorFx
            | Opcode::CeilFx
            | Opcode::RoundFx
            | Opcode::FractFx
            | Opcode::SignFx => un(&checker, index, op.opcode, fx, fx)?,
            Opcode::NegI32 | Opcode::AbsI32 | Opcode::SignI32 => {
                un(&checker, index, op.opcode, i32t, i32t)?
            }
            Opcode::Not => un(&checker, index, op.opcode, b, b)?,
            Opcode::I2Fx => un(&checker, index, op.opcode, fx, i32t)?,
            Opcode::Fx2I => un(&checker, index, op.opcode, i32t, fx)?,
            Opcode::Z | Opcode::LengthV3 => un(&checker, index, op.opcode, fx, v3)?,
            Opcode::LengthV2 => un(&checker, index, op.opcode, fx, v2)?,
            Opcode::NormalizeV2 => un(&checker, index, op.opcode, v2, v2)?,
            Opcode::NormalizeV3 => un(&checker, index, op.opcode, v3, v3)?,
            Opcode::X | Opcode::Y => {
                let d = checker.typed(index, 0, fx)?;
                let (a, ty) = checker.reg(index, 1)?;
                if ty != v2 && ty != v3 {
                    return Err(VerifyError::operand(
                        index,
                        1,
                        C::TypeMismatch,
                        "component access needs a vector register",
                    ));
                }
                Inst::Un {
                    op: op.opcode,
                    d,
                    a,
                }
            }
            Opcode::ClampFx | Opcode::MixFx | Opcode::SmoothstepFx => {
                tern(&checker, index, op.opcode, [fx, fx, fx, fx])?
            }
            Opcode::ClampI32 => tern(&checker, index, op.opcode, [i32t, i32t, i32t, i32t])?,
            Opcode::MixV2 => tern(&checker, index, op.opcode, [v2, v2, v2, fx])?,
            Opcode::MixV3 => tern(&checker, index, op.opcode, [v3, v3, v3, fx])?,
            Opcode::Vec3 => tern(&checker, index, op.opcode, [v3, fx, fx, fx])?,
            Opcode::Select => {
                let (d, ty) = checker.reg(index, 0)?;
                Inst::Tern {
                    op: op.opcode,
                    d,
                    a: checker.typed(index, 1, b)?,
                    b: checker.typed(index, 2, ty)?,
                    c: checker.typed(index, 3, ty)?,
                }
            }
            Opcode::Call => {
                let Some(Operand::Intrinsic(f)) = op.operands.get(1) else {
                    return Err(kind_error(index));
                };
                let (result, args) = intrinsic_signature(*f);
                let d = checker.typed(index, 0, result)?;
                let mut regs = [0_u8; 4];
                for (position, ty) in args.iter().enumerate() {
                    regs[position] = checker.typed(index, 2 + position, *ty)?;
                }
                let octaves = match op.operands.last() {
                    Some(Operand::Octaves(count)) if *f == Intrinsic::NoiseFbm2 => {
                        if !(1..=MAX_FBM_OCTAVES).contains(count) {
                            return Err(VerifyError::operand(
                                index,
                                op.operands.len() - 1,
                                C::OperandKind,
                                "octave count must be 1 to 6",
                            ));
                        }
                        *count
                    }
                    _ => 0,
                };
                Inst::Call {
                    f: *f,
                    d,
                    args: regs,
                    octaves,
                }
            }
            Opcode::StOut => {
                let Some(Operand::Out(field)) = op.operands.first() else {
                    return Err(kind_error(index));
                };
                mask |= OUT_BIT;
                Inst::Out {
                    field: *field,
                    s: checker.typed(index, 1, out_type(*field))?,
                }
            }
            Opcode::StState => {
                let Some(Operand::State(name)) = op.operands.first() else {
                    return Err(kind_error(index));
                };
                let field = checker.state_field(index, 0, name)?;
                mask |= 1 << field;
                Inst::Store {
                    field,
                    s: checker.typed(index, 1, fx)?,
                }
            }
            Opcode::StPos => {
                mask |= POS_BIT;
                Inst::Pos {
                    s: checker.typed(index, 0, v2)?,
                }
            }
            Opcode::Recycle => Inst::Recycle,
            // 3. Control flow, cost and output facts.
            Opcode::If => {
                let c = checker.typed(index, 0, b)?;
                if stack.len() == MAX_BLOCK_NESTING {
                    return Err(VerifyError::at(
                        index,
                        C::BlockNesting,
                        "block nesting exceeds 64",
                    ));
                }
                stack.push(Frame::If {
                    open: index,
                    else_at: None,
                    cost_before: cost.saturating_add(u64::from(op_cost)),
                    then_cost: 0,
                    mask_before: mask,
                    then_mask: 0,
                });
                cost = 0;
                insts.push(Inst::If { c, target: 0 });
                continue;
            }
            Opcode::Else => {
                match stack.last_mut() {
                    Some(Frame::If {
                        else_at,
                        then_cost,
                        mask_before,
                        then_mask,
                        open,
                        ..
                    }) if else_at.is_none() => {
                        *else_at = Some(index);
                        *then_cost = cost;
                        *then_mask = mask;
                        mask = *mask_before;
                        cost = 0;
                        if let Some(Inst::If { target, .. }) = insts.get_mut(*open) {
                            *target = (index + 1) as u32;
                        }
                    }
                    _ => {
                        return Err(VerifyError::at(
                            index,
                            C::UnbalancedControl,
                            "else without an open if",
                        ));
                    }
                }
                insts.push(Inst::Else { end: 0 });
                continue;
            }
            Opcode::End => {
                match stack.pop() {
                    Some(Frame::If {
                        open,
                        else_at,
                        cost_before,
                        then_cost,
                        mask_before,
                        then_mask,
                    }) => {
                        let (then_cost, else_cost) = match else_at {
                            Some(_) => (then_cost, cost),
                            None => (cost, 0),
                        };
                        cost = cost_before.saturating_add(then_cost.max(else_cost));
                        mask = match else_at {
                            Some(_) => then_mask & mask,
                            None => mask_before,
                        };
                        match else_at {
                            Some(at) => {
                                if let Some(Inst::Else { end }) = insts.get_mut(at) {
                                    *end = index as u32;
                                }
                            }
                            None => {
                                if let Some(Inst::If { target, .. }) = insts.get_mut(open) {
                                    *target = index as u32;
                                }
                            }
                        }
                        insts.push(Inst::EndIf);
                    }
                    Some(Frame::Loop {
                        open,
                        trip,
                        cost_before,
                        escape_mask,
                        exits,
                        ..
                    }) => {
                        loops -= 1;
                        cost = cost_before.saturating_add(u64::from(trip).saturating_mul(cost));
                        mask &= escape_mask;
                        if let Some(Inst::Loop { end, .. }) = insts.get_mut(open) {
                            *end = index as u32;
                        }
                        for exit in exits {
                            if let Some(Inst::Break { end, .. } | Inst::Continue { end, .. }) =
                                insts.get_mut(exit)
                            {
                                *end = index as u32;
                            }
                        }
                        insts.push(Inst::EndLoop { start: open as u32 });
                    }
                    None => {
                        return Err(VerifyError::at(
                            index,
                            C::UnbalancedControl,
                            "end without an open block",
                        ));
                    }
                }
                continue;
            }
            Opcode::Loop => {
                let Some(Operand::Trip(trip)) = op.operands.first() else {
                    return Err(kind_error(index));
                };
                let trip = *trip;
                if trip == 0 || u32::from(trip) > MAX_TRIP_PRODUCT {
                    return Err(VerifyError::operand(
                        index,
                        0,
                        C::NonConstantLoop,
                        "loop trip count must be a constant in 1..=256",
                    ));
                }
                let counter = checker.typed(index, 1, i32t)?;
                if stack.len() == MAX_BLOCK_NESTING {
                    return Err(VerifyError::at(
                        index,
                        C::BlockNesting,
                        "block nesting exceeds 64",
                    ));
                }
                if loops == MAX_LOOP_NESTING {
                    return Err(VerifyError::at(
                        index,
                        C::LoopNesting,
                        "loop nesting exceeds 3",
                    ));
                }
                let outer = stack
                    .iter()
                    .rev()
                    .find_map(|frame| match frame {
                        Frame::Loop { product, .. } => Some(*product),
                        Frame::If { .. } => None,
                    })
                    .unwrap_or(1);
                let product = outer.saturating_mul(u32::from(trip));
                if product > MAX_TRIP_PRODUCT {
                    return Err(VerifyError::operand(
                        index,
                        0,
                        C::TripProduct,
                        "product of nested loop trip counts exceeds 256",
                    ));
                }
                loops += 1;
                stack.push(Frame::Loop {
                    open: index,
                    trip,
                    product,
                    cost_before: cost.saturating_add(u64::from(op_cost)),
                    escape_mask: u32::MAX,
                    exits: Vec::new(),
                });
                cost = 0;
                insts.push(Inst::Loop {
                    trip,
                    counter,
                    end: 0,
                });
                continue;
            }
            Opcode::BreakIf | Opcode::ContinueIf => {
                let c = checker.typed(index, 0, b)?;
                let Some(Frame::Loop {
                    escape_mask, exits, ..
                }) = stack
                    .iter_mut()
                    .rev()
                    .find(|frame| matches!(frame, Frame::Loop { .. }))
                else {
                    return Err(VerifyError::at(
                        index,
                        C::UnbalancedControl,
                        "break_if and continue_if are only allowed inside a loop",
                    ));
                };
                *escape_mask &= mask;
                exits.push(index);
                cost = cost.saturating_add(u64::from(op_cost));
                insts.push(if op.opcode == Opcode::BreakIf {
                    Inst::Break { c, end: 0 }
                } else {
                    Inst::Continue { c, end: 0 }
                });
                continue;
            }
        };
        cost = cost.saturating_add(u64::from(op_cost));
        insts.push(inst);
    }

    if let Some(frame) = stack.last() {
        let open = match frame {
            Frame::If { open, .. } | Frame::Loop { open, .. } => *open,
        };
        return Err(VerifyError::at(
            open,
            C::UnbalancedControl,
            "block is never closed with end",
        ));
    }

    // 6. Role-required outputs on every path.
    // Spawn starts from a zeroed record, so it must initialise at least one field on every
    // path; the others stay zero.
    let state_mask = if context.state.is_empty() {
        0
    } else {
        (1_u32 << context.state.len()) - 1
    };
    let missing = match role {
        Role::Field => (mask & OUT_BIT == 0)
            .then_some("a field program must store a cell output on every path"),
        Role::ParticleSpawn => (mask & state_mask == 0)
            .then_some("a spawn program must store a state field on every path"),
        Role::ParticleDraw => {
            (mask & POS_BIT == 0).then_some("a draw program must store a position on every path")
        }
        Role::ParticleUpdate => None,
    };
    if let Some(detail) = missing {
        return Err(VerifyError::program(C::MissingOutput, detail));
    }

    // 7. Static cost.
    if cost > u64::from(MAX_STATIC_COST) {
        return Err(VerifyError::program(
            C::CostExceeded,
            "static cost per invocation exceeds 8192 work units",
        ));
    }

    Ok(VerifiedProgram {
        id: program.id.clone(),
        role,
        reg_types: program.regs.clone().into_boxed_slice(),
        insts: insts.into_boxed_slice(),
        costs: costs.into_boxed_slice(),
        static_cost: cost as u32,
        fuel: cost as u32,
        reads_pointer,
        state_fields: context.state.len() as u8,
    })
}

/// Reached only if the operand-kind check above were wrong; kept as an error, never a panic.
const fn kind_error(index: usize) -> VerifyError {
    VerifyError::at(
        index,
        VerifyCode::OperandKind,
        "operand has the wrong kind for this position",
    )
}

fn bin(
    checker: &Checker<'_>,
    index: usize,
    op: Opcode,
    d: RegType,
    a: RegType,
    b: RegType,
) -> Result<Inst, VerifyError> {
    Ok(Inst::Bin {
        op,
        d: checker.typed(index, 0, d)?,
        a: checker.typed(index, 1, a)?,
        b: checker.typed(index, 2, b)?,
    })
}

fn un(
    checker: &Checker<'_>,
    index: usize,
    op: Opcode,
    d: RegType,
    a: RegType,
) -> Result<Inst, VerifyError> {
    Ok(Inst::Un {
        op,
        d: checker.typed(index, 0, d)?,
        a: checker.typed(index, 1, a)?,
    })
}

fn tern(
    checker: &Checker<'_>,
    index: usize,
    op: Opcode,
    types: [RegType; 4],
) -> Result<Inst, VerifyError> {
    Ok(Inst::Tern {
        op,
        d: checker.typed(index, 0, types[0])?,
        a: checker.typed(index, 1, types[1])?,
        b: checker.typed(index, 2, types[2])?,
        c: checker.typed(index, 3, types[3])?,
    })
}
