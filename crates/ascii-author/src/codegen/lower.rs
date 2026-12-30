//! Lowering of one typed HIR program to virtual-register ops.
//!
//! The HIR is structured (blocks, `if`, constant-trip loops, early `return`) and already has
//! author helpers inlined into [`ExprKind::Inline`] expressions. Lowering keeps that structure:
//! the IR has only `if`/`else`/`end`, `loop`/`end`, `break_if` and `continue_if`, so
//!
//! - an early `return` stores the returned value into the frame's result registers, raises the
//!   frame's "returned" flag and leaves the loops it is in with `break_if`; the statements after
//!   a statement that may return run under `if flag / else / ... / end` (or after a `break_if
//!   flag` inside a loop). When one branch of an `if` always returns, the rest of the block
//!   moves into the other branch instead and no flag is needed;
//! - program results are *deferred*: every return path writes the same result registers and
//!   the role's stores (`st.out`, `st.pos`, `st.state`, `recycle`) are emitted once at the end,
//!   so the verifier's "output on every path" rule holds by construction;
//! - loop-invariant loads (constants, parameters, custom properties, cell, time, pointer and
//!   state inputs) are cached per scope and hoisted in front of the outermost enclosing loop;
//! - expressions whose operands are all compile-time constants are folded with the VM's own
//!   arithmetic ([`ascii_program::vm::fold_op`]), so folding can never change a result.
//!
//! Every op carries the source span of the HIR node it came from, for the source map and for
//! budget diagnostics.

use std::collections::{HashMap, HashSet};

use ascii_program::ir::{CustomName, Ident};
use ascii_program::limits::{MAX_CONSTANTS, Q16_ONE};
use ascii_program::opcodes::{
    CellField, Intrinsic, Opcode, OperandKind, OutField, PointerField, RegType, Role, TimeField,
};
use ascii_program::vm::{Reg, fold_intrinsic, fold_op};

use crate::diagnostics::{Code, Diagnostic, Span};
use crate::link::{CssBinding, Linker};
use crate::sdk_surface::{Builtin, Input};
use crate::ts::hir::{
    BinaryOp, Block, CallTarget, Const, Conversion, Expr, ExprKind, HirProgram, LocalId, Place,
    Stmt, StmtKind, UnaryOp,
};
use crate::ts::types::{RecordTy, Ty};

/// A virtual register.
pub type VReg = u32;

/// One operand before register allocation.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum VOperand {
    Reg(VReg),
    Const(u16),
    Trip(u16),
    Octaves(u16),
    Param(Ident),
    Var(CustomName),
    State(Ident),
    Cell(CellField),
    Time(TimeField),
    Pointer(PointerField),
    Out(OutField),
    Intrinsic(Intrinsic),
}

/// One op before register allocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VOp {
    pub opcode: Opcode,
    pub operands: Vec<VOperand>,
    /// Source span the op was generated from.
    pub span: Span,
}

impl VOp {
    /// `(position, register)` of every register operand, with whether it is written.
    pub fn regs(&self) -> impl Iterator<Item = (usize, VReg, bool)> + '_ {
        let kinds = self.opcode.spec().operands;
        self.operands
            .iter()
            .enumerate()
            .filter_map(move |(position, operand)| match operand {
                VOperand::Reg(reg) => {
                    let write = kinds.get(position) == Some(&OperandKind::Dst);
                    Some((position, *reg, write))
                }
                _ => None,
            })
    }

    /// The register the op writes, if any (`loop` writes its counter).
    #[must_use]
    pub fn dst(&self) -> Option<VReg> {
        self.regs().find_map(|(_, reg, write)| write.then_some(reg))
    }
}

/// A program in virtual registers.
#[derive(Clone, Debug, Default)]
pub struct VProgram {
    /// Type of every virtual register.
    pub regs: Vec<RegType>,
    /// Registers whose value is read before any write on some path, so they rely on the VM's
    /// zero initialisation and must keep a physical register of their own from op 0.
    pub zero_init: Vec<bool>,
    pub consts: Vec<i32>,
    pub ops: Vec<VOp>,
}

/// A lowered value: one register, an aggregate (record or tuple, in field order) or the
/// `null` of a particle update.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Val {
    Reg(VReg),
    Agg(Vec<Val>),
    Null,
}

impl Val {
    fn leaves(&self, out: &mut Vec<VReg>) {
        match self {
            Self::Reg(reg) => out.push(*reg),
            Self::Agg(values) => values.iter().for_each(|value| value.leaves(out)),
            Self::Null => {}
        }
    }

    fn leaf_list(&self) -> Vec<VReg> {
        let mut out = Vec::new();
        self.leaves(&mut out);
        out
    }
}

/// A compile-time value: a register image of the given type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CVal {
    ty: RegType,
    reg: Reg,
}

/// Loop-invariant loads, cached per scope.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Inv {
    Const(RegType, Reg),
    Param(Ident),
    Var(CustomName),
    Cell(CellField),
    Time(TimeField),
    Pointer(PointerField),
    State(u16),
    Slot,
}

/// One block under construction: a scope (the program body or an `if` branch) or a loop body.
struct Frame {
    ops: Vec<VOp>,
    cache: HashMap<Inv, VReg>,
    is_loop: bool,
}

/// Where a function frame's returns go.
enum Sink {
    /// An inlined helper: its result registers.
    Inline(Option<Val>),
    /// The program itself: deferred role outputs.
    Program,
}

struct FnFrame {
    sink: Sink,
    /// Raised by a return; read to skip the rest of the frame.
    flag: VReg,
    /// Loops open when the frame was entered.
    loop_base: usize,
}

/// Output keys of field and draw programs, in store order.
const OUTPUTS: [OutKey; 6] = [
    OutKey::Pos,
    OutKey::Out(OutField::Glyph),
    OutKey::Out(OutField::Intensity),
    OutKey::Out(OutField::Fg),
    OutKey::Out(OutField::Bg),
    OutKey::Out(OutField::Alpha),
];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum OutKey {
    Pos,
    Out(OutField),
}

impl OutKey {
    fn parse(name: &str) -> Option<Self> {
        if name == "pos" {
            return Some(Self::Pos);
        }
        OutField::parse(name).map(Self::Out)
    }

    const fn reg_type(self) -> RegType {
        match self {
            Self::Pos => RegType::Vec2,
            Self::Out(field) => ascii_program::out_type(field),
        }
    }

    fn rank(self) -> usize {
        OUTPUTS.iter().position(|key| *key == self).unwrap_or(0)
    }
}

/// Program-level result registers.
struct ProgramResult {
    /// Field and draw programs: one register per output any return path sets.
    outs: Vec<(OutKey, VReg)>,
    /// Distinct output sets of the return paths, in first-seen order; more than one needs a
    /// shape register to pick the stores at the end.
    shapes: Vec<Vec<OutKey>>,
    shape: Option<VReg>,
    /// Spawn and update programs: the state record, in state field order.
    state: Vec<VReg>,
    /// Update programs: raised by `return null`.
    recycle: Option<VReg>,
    has_record_return: bool,
}

/// Everything lowering needs besides the program.
pub struct LowerContext<'a> {
    pub linker: &'a Linker<'a>,
    /// State fields of the particle system running the program (empty for fields).
    pub state: &'a [Ident],
    /// State record type of the particle system (field names in state order).
    pub state_ty: Option<&'a RecordTy>,
}

pub struct Lowerer<'a, 'h> {
    ctx: &'a LowerContext<'a>,
    program: &'h HirProgram,
    regs: Vec<RegType>,
    zero_init: Vec<bool>,
    consts: Vec<i32>,
    const_index: HashMap<i32, u16>,
    frames: Vec<Frame>,
    fns: Vec<FnFrame>,
    loops: usize,
    locals: HashMap<LocalId, Val>,
    /// Compile-time values of immutable locals.
    local_consts: HashMap<LocalId, CVal>,
    /// Registers that hold a mutable local's storage.
    mutable_storage: HashSet<VReg>,
    /// Fresh temporaries nobody else refers to.
    owned: HashSet<VReg>,
    result: ProgramResult,
    errors: Vec<Diagnostic>,
}

type Lowered<T> = Result<T, Box<Diagnostic>>;

/// An error result (diagnostics are boxed to keep `Lowered` small).
fn fail<T>(diagnostic: impl Into<Box<Diagnostic>>) -> Lowered<T> {
    Err(diagnostic.into())
}

fn internal(span: Span, what: &str) -> Box<Diagnostic> {
    Box::new(Diagnostic::error(
        Code::Ir001,
        span,
        format!("internal code generation error: {what}"),
    )
    .with_note(
        "the front end accepted a construct code generation cannot lower; this is a compiler bug",
    ))
}

/// Register type of a scalar HIR type.
fn reg_type(ty: &Ty) -> Option<RegType> {
    Some(match ty {
        Ty::Number => RegType::Fx,
        Ty::Int | Ty::Glyph | Ty::Choice(_) => RegType::I32,
        Ty::Bool => RegType::Bool,
        Ty::Vec2 => RegType::Vec2,
        Ty::Vec3 => RegType::Vec3,
        Ty::Color => RegType::Color,
        Ty::Record(_) | Ty::Tuple(_) | Ty::Null | Ty::Nullable(_) => return None,
    })
}

/// Whether evaluating the expression consumes a random stream (so it may not be evaluated
/// speculatively or twice, and may not be removed).
fn consumes_stream(expr: &Expr) -> bool {
    let mut found = false;
    visit_expr(expr, &mut |expr| {
        if let ExprKind::Call { target, .. } = &expr.kind
            && matches!(
                target,
                CallTarget::Intrinsic(Intrinsic::RandRange)
                    | CallTarget::Builtin(Builtin::RngRange | Builtin::RngUnit)
            )
        {
            found = true;
        }
    });
    found
}

fn visit_expr(expr: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(expr);
    match &expr.kind {
        ExprKind::Unary(_, a) | ExprKind::Convert(_, a) | ExprKind::Field(a, _) => {
            visit_expr(a, f);
        }
        ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => {
            visit_expr(a, f);
            visit_expr(b, f);
        }
        ExprKind::Cond(a, b, c) => {
            visit_expr(a, f);
            visit_expr(b, f);
            visit_expr(c, f);
        }
        ExprKind::Call { args, .. } | ExprKind::Record(args) | ExprKind::Tuple(args) => {
            args.iter().for_each(|arg| visit_expr(arg, f));
        }
        ExprKind::Inline(inline) => {
            inline.args.iter().for_each(|(_, arg)| visit_expr(arg, f));
            visit_block(&inline.body, f);
        }
        _ => {}
    }
}

fn visit_block(block: &Block, f: &mut dyn FnMut(&Expr)) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let { init: e, .. } | StmtKind::Assign { value: e, .. } => visit_expr(e, f),
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                visit_expr(cond, f);
                visit_block(then_block, f);
                visit_block(else_block, f);
            }
            StmtKind::Loop { limit, body, .. } => {
                if let Some(limit) = limit {
                    visit_expr(&limit.bound, f);
                }
                visit_block(body, f);
            }
            StmtKind::Return(Some(e)) => visit_expr(e, f),
            StmtKind::Break | StmtKind::Continue | StmtKind::Return(None) => {}
        }
    }
}

/// A rough work estimate, used only to choose between `select` and a branch.
fn estimate(expr: &Expr) -> u32 {
    let mut total = 0u32;
    visit_expr(expr, &mut |expr| {
        total = total.saturating_add(match &expr.kind {
            ExprKind::Call {
                target: CallTarget::Intrinsic(f),
                ..
            } => u32::from(f.spec().cost),
            ExprKind::Inline(_) => 16,
            ExprKind::Const(_) | ExprKind::Local(_) => 0,
            _ => 1,
        });
    });
    total
}

/// Whether the statement contains a `return` of the current function frame.
fn may_return(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Return(_) => true,
        StmtKind::If {
            then_block,
            else_block,
            ..
        } => block_may_return(then_block) || block_may_return(else_block),
        StmtKind::Loop { body, .. } => block_may_return(body),
        _ => false,
    }
}

fn block_may_return(block: &Block) -> bool {
    block.stmts.iter().any(may_return)
}

/// Whether every path through the statement returns.
fn always_returns(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Return(_) => true,
        StmtKind::If {
            then_block,
            else_block,
            ..
        } => block_always_returns(then_block) && block_always_returns(else_block),
        _ => false,
    }
}

fn block_always_returns(block: &Block) -> bool {
    for stmt in &block.stmts {
        if matches!(stmt.kind, StmtKind::Break | StmtKind::Continue) {
            return false;
        }
        if always_returns(stmt) {
            return true;
        }
    }
    false
}

/// Output keys of a returned record type, in store order.
fn out_keys(ty: &Ty) -> Option<Vec<OutKey>> {
    let Ty::Record(record) = ty else {
        return None;
    };
    let mut keys: Vec<OutKey> = record
        .fields
        .iter()
        .map(|(name, _)| OutKey::parse(name))
        .collect::<Option<_>>()?;
    keys.sort_by_key(|key| key.rank());
    Some(keys)
}

/// Program-level returns, without descending into inlined helpers.
fn collect_returns<'h>(block: &'h Block, out: &mut Vec<&'h Stmt>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Return(_) => out.push(stmt),
            StmtKind::If {
                then_block,
                else_block,
                ..
            } => {
                collect_returns(then_block, out);
                collect_returns(else_block, out);
            }
            StmtKind::Loop { body, .. } => collect_returns(body, out),
            _ => {}
        }
    }
}

impl<'a, 'h> Lowerer<'a, 'h> {
    #[must_use]
    pub fn new(ctx: &'a LowerContext<'a>, program: &'h HirProgram) -> Self {
        Self {
            ctx,
            program,
            regs: Vec::new(),
            zero_init: Vec::new(),
            consts: Vec::new(),
            const_index: HashMap::new(),
            frames: Vec::new(),
            fns: Vec::new(),
            loops: 0,
            locals: HashMap::new(),
            local_consts: HashMap::new(),
            mutable_storage: HashSet::new(),
            owned: HashSet::new(),
            result: ProgramResult {
                outs: Vec::new(),
                shapes: Vec::new(),
                shape: None,
                state: Vec::new(),
                recycle: None,
                has_record_return: false,
            },
            errors: Vec::new(),
        }
    }

    /// Lowers the program.
    ///
    /// # Errors
    /// Linking diagnostics (`SDK-LK*`), unsupported nullable returns (`SDK-TY003`),
    /// constant-pool overflow (`SDK-CG002`) or an internal error (`SDK-IR001`).
    pub fn lower(mut self) -> Result<VProgram, Vec<Diagnostic>> {
        let program = self.program;
        self.frames.push(Frame {
            ops: Vec::new(),
            cache: HashMap::new(),
            is_loop: false,
        });
        let outcome = self.prepare_result().and_then(|()| {
            let flag = self.reg_zeroed(RegType::Bool);
            self.fns.push(FnFrame {
                sink: Sink::Program,
                flag,
                loop_base: 0,
            });
            self.lower_chain(&[&program.body.stmts])?;
            self.fns.pop();
            self.epilogue()
        });
        if let Err(diagnostic) = outcome {
            self.errors.push(*diagnostic);
        }
        if !self.errors.is_empty() {
            self.errors.sort_by_key(|d| (d.primary.span.start, d.code));
            self.errors.dedup();
            return Err(self.errors);
        }
        let Some(frame) = self.frames.pop() else {
            return Err(vec![*internal(program.span, "unbalanced blocks")]);
        };
        Ok(VProgram {
            regs: self.regs,
            zero_init: self.zero_init,
            consts: self.consts,
            ops: frame.ops,
        })
    }

    // -----------------------------------------------------------------------------------------
    // Registers, constants and emission.

    fn reg(&mut self, ty: RegType) -> VReg {
        let id = self.regs.len() as VReg;
        self.regs.push(ty);
        self.zero_init.push(false);
        id
    }

    fn reg_zeroed(&mut self, ty: RegType) -> VReg {
        let id = self.reg(ty);
        self.zero_init[id as usize] = true;
        id
    }

    fn temp(&mut self, ty: RegType) -> VReg {
        let reg = self.reg(ty);
        self.owned.insert(reg);
        reg
    }

    fn reg_ty(&self, reg: VReg) -> RegType {
        self.regs[reg as usize]
    }

    fn emit(&mut self, opcode: Opcode, operands: Vec<VOperand>, span: Span) {
        if let Some(frame) = self.frames.last_mut() {
            frame.ops.push(VOp {
                opcode,
                operands,
                span,
            });
        }
    }

    fn const_slot(&mut self, raw: i32, span: Span) -> Lowered<u16> {
        if let Some(slot) = self.const_index.get(&raw) {
            return Ok(*slot);
        }
        if self.consts.len() >= MAX_CONSTANTS {
            return fail(
                Diagnostic::error(
                    Code::Cg002,
                    span,
                    format!("the program needs more than {MAX_CONSTANTS} distinct constants"),
                )
                .with_help("fold repeated literals into named constants or split the layer"),
            );
        }
        let slot = self.consts.len() as u16;
        self.consts.push(raw);
        self.const_index.insert(raw, slot);
        Ok(slot)
    }

    /// A loop-invariant load: reused from any enclosing scope, otherwise emitted in front of the
    /// outermost open loop (or here, outside loops).
    fn invariant(&mut self, key: Inv, ty: RegType, span: Span) -> Lowered<VReg> {
        for frame in self.frames.iter().rev() {
            if let Some(reg) = frame.cache.get(&key) {
                return Ok(*reg);
            }
        }
        let target = self
            .frames
            .iter()
            .position(|frame| frame.is_loop)
            .map_or(self.frames.len() - 1, |first_loop| first_loop - 1);
        let reg = self.reg(ty);
        let mut ops = Vec::new();
        match &key {
            Inv::Const(RegType::Vec2 | RegType::Vec3, value) => {
                let lanes = if ty == RegType::Vec2 { 2 } else { 3 };
                let mut parts = Vec::new();
                for lane in value.iter().take(lanes) {
                    parts.push(self.invariant_at(
                        target,
                        Inv::Const(RegType::Fx, [*lane, 0, 0]),
                        RegType::Fx,
                        span,
                    )?);
                }
                let opcode = if lanes == 2 {
                    Opcode::Vec2
                } else {
                    Opcode::Vec3
                };
                let mut operands = vec![VOperand::Reg(reg)];
                operands.extend(parts.into_iter().map(VOperand::Reg));
                ops.push(VOp {
                    opcode,
                    operands,
                    span,
                });
            }
            Inv::Const(_, value) => {
                let slot = self.const_slot(value[0], span)?;
                ops.push(VOp {
                    opcode: Opcode::LdConst,
                    operands: vec![VOperand::Reg(reg), VOperand::Const(slot)],
                    span,
                });
            }
            Inv::Param(id) => ops.push(VOp {
                opcode: Opcode::LdParam,
                operands: vec![VOperand::Reg(reg), VOperand::Param(id.clone())],
                span,
            }),
            Inv::Var(name) => ops.push(VOp {
                opcode: Opcode::LdVar,
                operands: vec![VOperand::Reg(reg), VOperand::Var(name.clone())],
                span,
            }),
            Inv::Cell(field) => ops.push(VOp {
                opcode: Opcode::LdCell,
                operands: vec![VOperand::Reg(reg), VOperand::Cell(*field)],
                span,
            }),
            Inv::Time(field) => ops.push(VOp {
                opcode: Opcode::LdTime,
                operands: vec![VOperand::Reg(reg), VOperand::Time(*field)],
                span,
            }),
            Inv::Pointer(field) => ops.push(VOp {
                opcode: Opcode::LdPointer,
                operands: vec![VOperand::Reg(reg), VOperand::Pointer(*field)],
                span,
            }),
            Inv::State(index) => {
                let Some(name) = self.ctx.state.get(usize::from(*index)) else {
                    return fail(internal(span, "state field out of range"));
                };
                ops.push(VOp {
                    opcode: Opcode::LdState,
                    operands: vec![VOperand::Reg(reg), VOperand::State(name.clone())],
                    span,
                });
            }
            Inv::Slot => ops.push(VOp {
                opcode: Opcode::LdSlot,
                operands: vec![VOperand::Reg(reg)],
                span,
            }),
        }
        let frame = &mut self.frames[target];
        frame.ops.extend(ops);
        frame.cache.insert(key, reg);
        Ok(reg)
    }

    /// [`Self::invariant`] pinned to frame `target` (for the lanes of a vector constant).
    fn invariant_at(&mut self, target: usize, key: Inv, ty: RegType, span: Span) -> Lowered<VReg> {
        for frame in self.frames[..=target].iter().rev() {
            if let Some(reg) = frame.cache.get(&key) {
                return Ok(*reg);
            }
        }
        let Inv::Const(_, value) = &key else {
            return fail(internal(span, "pinned invariant is not a constant"));
        };
        let slot = self.const_slot(value[0], span)?;
        let reg = self.reg(ty);
        let frame = &mut self.frames[target];
        frame.ops.push(VOp {
            opcode: Opcode::LdConst,
            operands: vec![VOperand::Reg(reg), VOperand::Const(slot)],
            span,
        });
        frame.cache.insert(key, reg);
        Ok(reg)
    }

    fn constant(&mut self, value: CVal, span: Span) -> Lowered<VReg> {
        self.invariant(Inv::Const(value.ty, value.reg), value.ty, span)
    }

    fn bool_const(&mut self, value: bool, span: Span) -> Lowered<VReg> {
        self.constant(
            CVal {
                ty: RegType::Bool,
                reg: [i32::from(value), 0, 0],
            },
            span,
        )
    }

    fn i32_const(&mut self, value: i32, span: Span) -> Lowered<VReg> {
        self.constant(
            CVal {
                ty: RegType::I32,
                reg: [value, 0, 0],
            },
            span,
        )
    }

    fn fx_const(&mut self, value: i32, span: Span) -> Lowered<VReg> {
        self.constant(
            CVal {
                ty: RegType::Fx,
                reg: [value, 0, 0],
            },
            span,
        )
    }

    /// `dst = op(srcs)` into a fresh temporary.
    fn op(&mut self, opcode: Opcode, ty: RegType, srcs: &[VReg], span: Span) -> VReg {
        let dst = self.temp(ty);
        let mut operands = vec![VOperand::Reg(dst)];
        operands.extend(srcs.iter().map(|reg| VOperand::Reg(*reg)));
        self.emit(opcode, operands, span);
        dst
    }

    fn mov(&mut self, dst: VReg, src: VReg, span: Span) {
        if dst != src {
            self.emit(
                Opcode::Mov,
                vec![VOperand::Reg(dst), VOperand::Reg(src)],
                span,
            );
        }
    }

    /// Fresh registers shaped like `ty`.
    fn alloc(&mut self, ty: &Ty, span: Span) -> Lowered<Val> {
        Ok(match ty {
            Ty::Record(record) => Val::Agg(
                record
                    .fields
                    .iter()
                    .map(|(_, ty)| self.alloc(ty, span))
                    .collect::<Lowered<_>>()?,
            ),
            Ty::Tuple(elements) => Val::Agg(
                elements
                    .iter()
                    .map(|ty| self.alloc(ty, span))
                    .collect::<Lowered<_>>()?,
            ),
            Ty::Null => Val::Null,
            Ty::Nullable(_) => return fail(internal(span, "nullable value outside a return")),
            scalar => Val::Reg(
                self.temp(reg_type(scalar).ok_or_else(|| internal(span, "untyped value"))?),
            ),
        })
    }

    /// Copies `src` into `dst` leaf by leaf.
    fn assign(&mut self, dst: &Val, src: &Val, span: Span) -> Lowered<()> {
        let (dst, src) = (dst.leaf_list(), src.leaf_list());
        if dst.len() != src.len() {
            return fail(internal(span, "assignment of a different shape"));
        }
        // Sources overwritten earlier in the same assignment are read from copies (`a = {x: a.y,
        // y: a.x}`).
        let targets: HashSet<VReg> = dst.iter().copied().collect();
        let mut staged = Vec::with_capacity(src.len());
        for (index, reg) in src.iter().enumerate() {
            // A source that is another position's target would be overwritten first.
            if targets.contains(reg) && dst[index] != *reg {
                let copy = self.temp(self.reg_ty(*reg));
                self.mov(copy, *reg, span);
                staged.push(copy);
            } else {
                staged.push(*reg);
            }
        }
        for (d, s) in dst.iter().zip(staged) {
            self.mov(*d, s, span);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Program results.

    fn prepare_result(&mut self) -> Lowered<()> {
        let program = self.program;
        let mut returns = Vec::new();
        collect_returns(&program.body, &mut returns);
        match program.role {
            Role::Field | Role::ParticleDraw => {
                let mut union: Vec<OutKey> = Vec::new();
                for stmt in &returns {
                    let StmtKind::Return(Some(value)) = &stmt.kind else {
                        return fail(internal(stmt.span, "a value-less program return"));
                    };
                    let keys = out_keys(&value.ty)
                        .ok_or_else(|| internal(stmt.span, "an output that is not a record"))?;
                    if program.role == Role::Field && keys.is_empty() {
                        return fail(Diagnostic::error(
                            Code::Cg003,
                            value.span,
                            "this return sets no cell output",
                        )
                        .with_label("no `glyph`, `intensity`, `fg`, `bg` or `alpha`")
                        .with_help("every return of a field program sets at least one cell output, for example `{ intensity: 0 }`"));
                    }
                    for key in &keys {
                        if !union.contains(key) {
                            union.push(*key);
                        }
                    }
                    if !self.result.shapes.contains(&keys) {
                        self.result.shapes.push(keys);
                    }
                }
                let mut keys = union;
                keys.sort_by_key(|key| key.rank());
                for key in keys {
                    let reg = self.reg_zeroed(key.reg_type());
                    self.result.outs.push((key, reg));
                }
                if self.result.shapes.len() > 1 {
                    self.result.shape = Some(self.reg_zeroed(RegType::I32));
                }
            }
            Role::ParticleSpawn | Role::ParticleUpdate => {
                for _ in self.ctx.state {
                    let reg = self.reg_zeroed(RegType::Fx);
                    self.result.state.push(reg);
                }
                for stmt in &returns {
                    let StmtKind::Return(Some(value)) = &stmt.kind else {
                        return fail(internal(stmt.span, "a value-less program return"));
                    };
                    if matches!(value.ty, Ty::Null | Ty::Nullable(_))
                        && self.result.recycle.is_none()
                    {
                        self.result.recycle = Some(self.reg_zeroed(RegType::Bool));
                    }
                    self.result.has_record_return |= value.ty != Ty::Null;
                }
            }
        }
        Ok(())
    }

    /// The role's stores, once, after the body.
    fn epilogue(&mut self) -> Lowered<()> {
        let span = self.program.span;
        match self.program.role {
            Role::Field | Role::ParticleDraw => {
                let pos = self
                    .result
                    .outs
                    .iter()
                    .find(|(key, _)| *key == OutKey::Pos)
                    .map(|(_, reg)| *reg);
                if let Some(pos) = pos {
                    self.emit(Opcode::StPos, vec![VOperand::Reg(pos)], span);
                }
                let shapes = self.result.shapes.clone();
                match shapes.len() {
                    0 => return fail(internal(span, "a program without a return")),
                    1 => self.store_outputs(&shapes[0], span),
                    count => {
                        let shape = self
                            .result
                            .shape
                            .ok_or_else(|| internal(span, "missing shape register"))?;
                        for (index, keys) in shapes.iter().enumerate() {
                            if index + 1 == count {
                                self.store_outputs(keys, span);
                                break;
                            }
                            let k = self.i32_const(index as i32, span)?;
                            let hit = self.op(Opcode::EqI32, RegType::Bool, &[shape, k], span);
                            self.emit(Opcode::If, vec![VOperand::Reg(hit)], span);
                            self.store_outputs(keys, span);
                            self.emit(Opcode::Else, Vec::new(), span);
                        }
                        for _ in 1..count {
                            self.emit(Opcode::End, Vec::new(), span);
                        }
                    }
                }
            }
            Role::ParticleSpawn => self.store_state(span),
            Role::ParticleUpdate => match (self.result.recycle, self.result.has_record_return) {
                (Some(_), false) => self.emit(Opcode::Recycle, Vec::new(), span),
                (None, _) => self.store_state(span),
                (Some(recycle), true) => {
                    self.emit(Opcode::If, vec![VOperand::Reg(recycle)], span);
                    self.emit(Opcode::Recycle, Vec::new(), span);
                    self.emit(Opcode::Else, Vec::new(), span);
                    self.store_state(span);
                    self.emit(Opcode::End, Vec::new(), span);
                }
            },
        }
        Ok(())
    }

    fn store_outputs(&mut self, keys: &[OutKey], span: Span) {
        for key in keys {
            let OutKey::Out(field) = key else { continue };
            if let Some((_, reg)) = self.result.outs.iter().find(|(k, _)| k == key) {
                let reg = *reg;
                self.emit(
                    Opcode::StOut,
                    vec![VOperand::Out(*field), VOperand::Reg(reg)],
                    span,
                );
            }
        }
    }

    fn store_state(&mut self, span: Span) {
        let fields: Vec<(Ident, VReg)> = self
            .ctx
            .state
            .iter()
            .cloned()
            .zip(self.result.state.iter().copied())
            .collect();
        for (name, reg) in fields {
            self.emit(
                Opcode::StState,
                vec![VOperand::State(name), VOperand::Reg(reg)],
                span,
            );
        }
    }

    /// Writes a program-level returned value into the result registers.
    fn program_return(&mut self, value: &'h Expr, span: Span) -> Lowered<()> {
        match self.program.role {
            Role::Field | Role::ParticleDraw => {
                let keys = out_keys(&value.ty).ok_or_else(|| internal(span, "output shape"))?;
                let Ty::Record(record) = &value.ty else {
                    return fail(internal(span, "output shape"));
                };
                let names: Vec<String> = record.fields.iter().map(|(n, _)| n.clone()).collect();
                let lowered = self.expr(value)?;
                let Val::Agg(parts) = lowered else {
                    return fail(internal(span, "output record"));
                };
                for (name, part) in names.iter().zip(parts) {
                    let key = OutKey::parse(name).ok_or_else(|| internal(span, "output name"))?;
                    let reg = self
                        .result
                        .outs
                        .iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, reg)| *reg)
                        .ok_or_else(|| internal(span, "output register"))?;
                    let Val::Reg(src) = part else {
                        return fail(internal(span, "output value"));
                    };
                    self.mov(reg, src, span);
                }
                if let Some(shape) = self.result.shape {
                    let index = self
                        .result
                        .shapes
                        .iter()
                        .position(|shape| *shape == keys)
                        .ok_or_else(|| internal(span, "output shape index"))?;
                    let k = self.i32_const(index as i32, span)?;
                    self.mov(shape, k, span);
                }
            }
            Role::ParticleSpawn | Role::ParticleUpdate => self.particle_return(value, span)?,
        }
        Ok(())
    }

    /// A nullable update result is control flow, not a register value: each selected arm
    /// writes directly to the deferred recycle/state result of the surrounding return.
    fn particle_return(&mut self, value: &'h Expr, span: Span) -> Lowered<()> {
        if matches!(value.ty, Ty::Null | Ty::Nullable(_)) {
            match &value.kind {
                ExprKind::Cond(cond, then_value, else_value) => {
                    if let Some(test) = self.fold(cond) {
                        let arm = if test.reg[0] != 0 {
                            then_value
                        } else {
                            else_value
                        };
                        return self.particle_return(arm, arm.span);
                    }
                    let test = self.scalar(cond)?;
                    return self.lower_branches(
                        test,
                        |this| this.particle_return(then_value, then_value.span),
                        |this| this.particle_return(else_value, else_value.span),
                        value.span,
                    );
                }
                ExprKind::Null => {
                    let recycle = self
                        .result
                        .recycle
                        .ok_or_else(|| internal(span, "recycle register"))?;
                    let yes = self.bool_const(true, span)?;
                    self.mov(recycle, yes, span);
                    return Ok(());
                }
                _ => {
                    return fail(
                        Diagnostic::error(
                            Code::Ty003,
                            value.span,
                            "a particle update cannot return this nullable expression",
                        )
                        .with_label("nullable values cannot be returned from helpers")
                        .with_help("return `null` or a state record directly, or use `?:`"),
                    );
                }
            }
        }
        let Ty::Record(record) = &value.ty else {
            return fail(internal(span, "state record"));
        };
        let Val::Agg(parts) = self.expr(value)? else {
            return fail(internal(span, "state record"));
        };
        for ((name, _), part) in record.fields.iter().zip(parts) {
            let index = self
                .ctx
                .state
                .iter()
                .position(|field| field.as_str() == name)
                .ok_or_else(|| internal(span, "state field"))?;
            let Val::Reg(src) = part else {
                return fail(internal(span, "state value"));
            };
            let dst = self.result.state[index];
            self.mov(dst, src, span);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Statements.

    fn frame(&self) -> Lowered<&FnFrame> {
        self.fns
            .last()
            .ok_or_else(|| internal(self.program.span, "no function frame"))
    }

    /// Lowers a statement sequence given as consecutive slices (the rest of a block may be
    /// moved into a branch without copying it).
    fn lower_chain(&mut self, chain: &[&'h [Stmt]]) -> Lowered<()> {
        let Some(position) = chain.iter().position(|part| !part.is_empty()) else {
            return Ok(());
        };
        let part = chain[position];
        let first = &part[0];
        let mut rest: Vec<&'h [Stmt]> = Vec::with_capacity(chain.len() - position);
        rest.push(&part[1..]);
        rest.extend_from_slice(&chain[position + 1..]);
        let rest_empty = rest.iter().all(|part| part.is_empty());

        if let StmtKind::If {
            cond,
            then_block,
            else_block,
        } = &first.kind
            && !rest_empty
            && may_return(first)
        {
            let then_returns = block_always_returns(then_block);
            let else_returns = block_always_returns(else_block);
            if then_returns != else_returns {
                // Move the rest into the branch that falls through.
                let mut then_chain: Vec<&'h [Stmt]> = vec![&then_block.stmts];
                let mut else_chain: Vec<&'h [Stmt]> = vec![&else_block.stmts];
                if then_returns {
                    else_chain.extend(rest.iter().copied());
                } else {
                    then_chain.extend(rest.iter().copied());
                }
                return self.lower_if(cond, &then_chain, &else_chain, first.span);
            }
        }

        self.stmt(first)?;
        if rest_empty
            || always_returns(first)
            || matches!(first.kind, StmtKind::Break | StmtKind::Continue)
        {
            return Ok(());
        }
        if may_return(first) {
            let (flag, loop_base) = {
                let frame = self.frame()?;
                (frame.flag, frame.loop_base)
            };
            if self.loops > loop_base {
                self.emit(Opcode::BreakIf, vec![VOperand::Reg(flag)], first.span);
                return self.lower_chain(&rest);
            }
            self.emit(Opcode::If, vec![VOperand::Reg(flag)], first.span);
            self.emit(Opcode::Else, Vec::new(), first.span);
            let ops = self.scoped(|this| this.lower_chain(&rest))?;
            self.extend(ops);
            self.emit(Opcode::End, Vec::new(), first.span);
            return Ok(());
        }
        self.lower_chain(&rest)
    }

    /// Runs `f` in a new scope and returns the ops it produced.
    fn scoped(&mut self, f: impl FnOnce(&mut Self) -> Lowered<()>) -> Lowered<Vec<VOp>> {
        self.frames.push(Frame {
            ops: Vec::new(),
            cache: HashMap::new(),
            is_loop: false,
        });
        let result = f(self);
        let frame = self.frames.pop();
        result?;
        Ok(frame.map(|frame| frame.ops).unwrap_or_default())
    }

    fn extend(&mut self, ops: Vec<VOp>) {
        if let Some(frame) = self.frames.last_mut() {
            frame.ops.extend(ops);
        }
    }

    fn stmt(&mut self, stmt: &'h Stmt) -> Lowered<()> {
        let span = stmt.span;
        match &stmt.kind {
            StmtKind::Let { local, init } => self.let_local(*local, init, span),
            StmtKind::Assign { place, value } => self.assign_place(place, value, span),
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => self.lower_if(cond, &[&then_block.stmts], &[&else_block.stmts], span),
            StmtKind::Loop {
                counter,
                start,
                trip,
                limit,
                body,
            } => self.lower_loop(*counter, *start, *trip, limit.as_ref(), body, span),
            StmtKind::Break => {
                let yes = self.bool_const(true, span)?;
                self.emit(Opcode::BreakIf, vec![VOperand::Reg(yes)], span);
                Ok(())
            }
            StmtKind::Continue => {
                let yes = self.bool_const(true, span)?;
                self.emit(Opcode::ContinueIf, vec![VOperand::Reg(yes)], span);
                Ok(())
            }
            StmtKind::Return(value) => self.lower_return(value.as_ref(), span),
        }
    }

    fn lower_return(&mut self, value: Option<&'h Expr>, span: Span) -> Lowered<()> {
        let is_program = matches!(self.frame()?.sink, Sink::Program);
        if is_program {
            let value = value.ok_or_else(|| internal(span, "a value-less program return"))?;
            self.program_return(value, span)?;
        } else if let Some(value) = value {
            let lowered = self.expr(value)?;
            let existing = match &self.frame()?.sink {
                Sink::Inline(result) => result.clone(),
                Sink::Program => None,
            };
            let result = match existing {
                Some(result) => result,
                None => {
                    let result = self.alloc(&value.ty, span)?;
                    for reg in result.leaf_list() {
                        self.owned.remove(&reg);
                    }
                    if let Some(FnFrame {
                        sink: Sink::Inline(slot),
                        ..
                    }) = self.fns.last_mut()
                    {
                        *slot = Some(result.clone());
                    }
                    result
                }
            };
            self.assign(&result, &lowered, span)?;
        }
        let (flag, loop_base) = {
            let frame = self.frame()?;
            (frame.flag, frame.loop_base)
        };
        let yes = self.bool_const(true, span)?;
        self.mov(flag, yes, span);
        if self.loops > loop_base {
            self.emit(Opcode::BreakIf, vec![VOperand::Reg(yes)], span);
        }
        Ok(())
    }

    fn let_local(&mut self, local: LocalId, init: &'h Expr, span: Span) -> Lowered<()> {
        let mutable = self
            .program
            .locals
            .get(local as usize)
            .ok_or_else(|| internal(span, "unknown local"))?
            .mutable;
        if !mutable && let Some(value) = self.fold(init) {
            self.local_consts.insert(local, value);
        }
        let value = self.expr(init)?;
        let bound = self.bind(&value, mutable, span)?;
        self.locals.insert(local, bound);
        Ok(())
    }

    /// The storage of a new local initialised with `value`: fresh temporaries are adopted,
    /// anything shared is copied when the local is mutable or the source can change.
    fn bind(&mut self, value: &Val, mutable: bool, span: Span) -> Lowered<Val> {
        Ok(match value {
            Val::Reg(reg) => {
                let adopt = if mutable {
                    self.owned.contains(reg)
                } else {
                    !self.mutable_storage.contains(reg)
                };
                let reg = if adopt {
                    *reg
                } else {
                    let copy = self.reg(self.reg_ty(*reg));
                    self.mov(copy, *reg, span);
                    copy
                };
                self.owned.remove(&reg);
                if mutable {
                    self.mutable_storage.insert(reg);
                }
                Val::Reg(reg)
            }
            Val::Agg(parts) => Val::Agg(
                parts
                    .iter()
                    .map(|part| self.bind(part, mutable, span))
                    .collect::<Lowered<_>>()?,
            ),
            Val::Null => Val::Null,
        })
    }

    fn assign_place(&mut self, place: &Place, value: &'h Expr, span: Span) -> Lowered<()> {
        self.local_consts.remove(&place.local);
        let lowered = self.expr(value)?;
        let mut target = self
            .locals
            .get(&place.local)
            .cloned()
            .ok_or_else(|| internal(span, "assignment to an unbound local"))?;
        for (depth, index) in place.path.iter().enumerate() {
            match target {
                Val::Agg(parts) => {
                    target = parts
                        .get(usize::from(*index))
                        .cloned()
                        .ok_or_else(|| internal(span, "place path out of range"))?;
                }
                Val::Reg(vector) if depth + 1 == place.path.len() => {
                    // One component of a vector: rebuild it.
                    let Val::Reg(component) = lowered else {
                        return fail(internal(span, "vector component value"));
                    };
                    return self.set_component(vector, *index, component, span);
                }
                _ => return fail(internal(span, "place path through a scalar")),
            }
        }
        self.assign(&target, &lowered, span)
    }

    fn set_component(&mut self, vector: VReg, index: u16, value: VReg, span: Span) -> Lowered<()> {
        let ty = self.reg_ty(vector);
        let lanes = match ty {
            RegType::Vec2 => 2,
            RegType::Vec3 => 3,
            _ => return fail(internal(span, "component of a scalar")),
        };
        let mut parts = Vec::with_capacity(lanes);
        for lane in 0..lanes {
            if lane == usize::from(index) {
                parts.push(value);
            } else {
                let opcode = [Opcode::X, Opcode::Y, Opcode::Z][lane];
                parts.push(self.op(opcode, RegType::Fx, &[vector], span));
            }
        }
        let opcode = if lanes == 2 {
            Opcode::Vec2
        } else {
            Opcode::Vec3
        };
        let mut operands = vec![VOperand::Reg(vector)];
        operands.extend(parts.into_iter().map(VOperand::Reg));
        self.emit(opcode, operands, span);
        Ok(())
    }

    fn lower_if(
        &mut self,
        cond: &'h Expr,
        then_chain: &[&'h [Stmt]],
        else_chain: &[&'h [Stmt]],
        span: Span,
    ) -> Lowered<()> {
        if let Some(value) = self.fold(cond) {
            let chain = if value.reg[0] != 0 {
                then_chain
            } else {
                else_chain
            };
            return self.lower_chain(chain);
        }
        let empty = |chain: &[&[Stmt]]| chain.iter().all(|part| part.is_empty());
        // `if (c) break;` and `if (c) continue;` are one op.
        if empty(else_chain) {
            let single: Vec<&Stmt> = then_chain.iter().flat_map(|part| part.iter()).collect();
            if let [stmt] = single.as_slice()
                && let StmtKind::Break | StmtKind::Continue = stmt.kind
            {
                let c = self.scalar(cond)?;
                let opcode = if matches!(stmt.kind, StmtKind::Break) {
                    Opcode::BreakIf
                } else {
                    Opcode::ContinueIf
                };
                self.emit(opcode, vec![VOperand::Reg(c)], span);
                return Ok(());
            }
        }
        // `if (!c) A else B` is `if c B else A`.
        let (test, then_chain, else_chain) = match &cond.kind {
            ExprKind::Unary(UnaryOp::Not, inner) => (&**inner, else_chain, then_chain),
            _ => (cond, then_chain, else_chain),
        };
        let c = self.scalar(test)?;
        self.lower_branches(
            c,
            |this| this.lower_chain(then_chain),
            |this| this.lower_chain(else_chain),
            span,
        )
    }

    fn lower_branches(
        &mut self,
        test: VReg,
        then_branch: impl FnOnce(&mut Self) -> Lowered<()>,
        else_branch: impl FnOnce(&mut Self) -> Lowered<()>,
        span: Span,
    ) -> Lowered<()> {
        let then_ops = self.scoped(then_branch)?;
        let else_ops = self.scoped(else_branch)?;
        if then_ops.is_empty() && else_ops.is_empty() {
            return Ok(());
        }
        self.emit(Opcode::If, vec![VOperand::Reg(test)], span);
        self.extend(then_ops);
        if !else_ops.is_empty() {
            self.emit(Opcode::Else, Vec::new(), span);
            self.extend(else_ops);
        }
        self.emit(Opcode::End, Vec::new(), span);
        Ok(())
    }

    fn lower_loop(
        &mut self,
        counter: LocalId,
        start: i32,
        trip: u32,
        limit: Option<&'h crate::ts::hir::LoopLimit>,
        body: &'h Block,
        span: Span,
    ) -> Lowered<()> {
        let Ok(trip16) = u16::try_from(trip) else {
            return fail(internal(span, "trip count out of range"));
        };
        if trip16 == 0 {
            return Ok(());
        }
        let hidden = self.reg(RegType::I32);
        self.frames.push(Frame {
            ops: Vec::new(),
            cache: HashMap::new(),
            is_loop: true,
        });
        self.loops += 1;
        let outcome = (|| -> Lowered<()> {
            let value = if start == 0 {
                hidden
            } else {
                let offset = self.i32_const(start, span)?;
                self.op(Opcode::AddI32, RegType::I32, &[hidden, offset], span)
            };
            self.owned.remove(&value);
            self.locals.insert(counter, Val::Reg(value));
            if let Some(limit) = limit {
                let bound = self.scalar(&limit.bound)?;
                let out = match (self.reg_ty(bound), limit.inclusive) {
                    (RegType::I32, false) => {
                        self.op(Opcode::GeI32, RegType::Bool, &[value, bound], span)
                    }
                    (RegType::I32, true) => {
                        self.op(Opcode::GtI32, RegType::Bool, &[value, bound], span)
                    }
                    (RegType::Fx, inclusive) => {
                        let x = self.op(Opcode::I2Fx, RegType::Fx, &[value], span);
                        let opcode = if inclusive {
                            Opcode::GtFx
                        } else {
                            Opcode::GeFx
                        };
                        self.op(opcode, RegType::Bool, &[x, bound], span)
                    }
                    _ => return fail(internal(span, "loop bound type")),
                };
                self.emit(Opcode::BreakIf, vec![VOperand::Reg(out)], span);
            }
            self.lower_chain(&[&body.stmts])
        })();
        self.loops -= 1;
        let frame = self.frames.pop();
        outcome?;
        let ops = frame.map(|frame| frame.ops).unwrap_or_default();
        self.emit(
            Opcode::Loop,
            vec![VOperand::Trip(trip16), VOperand::Reg(hidden)],
            span,
        );
        self.extend(ops);
        self.emit(Opcode::End, Vec::new(), span);
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Constant folding.

    /// The compile-time value of a scalar expression, if every operand is constant.
    fn fold(&self, expr: &Expr) -> Option<CVal> {
        let ty = reg_type(&expr.ty)?;
        let reg = match &expr.kind {
            ExprKind::Const(value) => match *value {
                Const::Number(raw) | Const::Int(raw) => [raw, 0, 0],
                Const::Bool(value) => [i32::from(value), 0, 0],
                Const::Color(rgba) => [ascii_program::intrinsics::pack(rgba) as i32, 0, 0],
                Const::Choice(index) => [i32::from(index), 0, 0],
            },
            ExprKind::Local(local) => return self.local_consts.get(local).copied(),
            ExprKind::Unary(op, operand) => {
                let a = self.fold(operand)?;
                let opcode = unary_opcode(*op, a.ty)?;
                if matches!(a.ty, RegType::Vec2 | RegType::Vec3) {
                    // Vector negation is a scale by -1.
                    let minus = [-Q16_ONE, 0, 0];
                    fold_op(opcode, &[a.reg, minus])?
                } else {
                    fold_op(opcode, &[a.reg])?
                }
            }
            ExprKind::Binary(op, left, right) => {
                let a = self.fold(left)?;
                let b = self.fold(right)?;
                if a.ty == RegType::Bool && matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
                    let same = (a.reg[0] != 0) == (b.reg[0] != 0);
                    return Some(CVal {
                        ty,
                        reg: [i32::from(same == (*op == BinaryOp::Eq)), 0, 0],
                    });
                }
                let (opcode, swap) = binary_opcode(*op, a.ty, b.ty)?;
                if swap {
                    fold_op(opcode, &[b.reg, a.reg])?
                } else {
                    fold_op(opcode, &[a.reg, b.reg])?
                }
            }
            ExprKind::Cond(cond, a, b) => {
                let c = self.fold(cond)?;
                return if c.reg[0] != 0 {
                    self.fold(a)
                } else {
                    self.fold(b)
                };
            }
            ExprKind::Convert(conversion, operand) => {
                let a = self.fold(operand)?;
                let opcode = match conversion {
                    Conversion::IntToNumber => Opcode::I2Fx,
                    Conversion::NumberToInt => Opcode::Fx2I,
                };
                fold_op(opcode, &[a.reg])?
            }
            ExprKind::Field(base, index) => {
                if let ExprKind::Record(parts) | ExprKind::Tuple(parts) = &base.kind {
                    return self.fold(parts.get(usize::from(*index))?);
                }
                let a = self.fold(base)?;
                let opcode = [Opcode::X, Opcode::Y, Opcode::Z].get(usize::from(*index))?;
                fold_op(*opcode, &[a.reg])?
            }
            ExprKind::Call { target, args, .. } => {
                let values: Vec<Reg> = args
                    .iter()
                    .map(|arg| self.fold(arg).map(|value| value.reg))
                    .collect::<Option<_>>()?;
                match target {
                    CallTarget::Op(opcode) => fold_op(*opcode, &values)?,
                    CallTarget::Intrinsic(f) => fold_intrinsic(*f, &values)?,
                    CallTarget::Builtin(Builtin::Vec2) => fold_op(Opcode::Vec2, &values)?,
                    CallTarget::Builtin(Builtin::Vec3) => fold_op(Opcode::Vec3, &values)?,
                    CallTarget::Builtin(Builtin::ToInt) => fold_op(Opcode::Fx2I, &values)?,
                    CallTarget::Builtin(Builtin::ToNum) => fold_op(Opcode::I2Fx, &values)?,
                    CallTarget::Builtin(_) => return None,
                }
            }
            _ => return None,
        };
        Some(CVal { ty, reg })
    }

    // -----------------------------------------------------------------------------------------
    // Expressions.

    /// Lowers a scalar-typed expression to one register.
    fn scalar(&mut self, expr: &'h Expr) -> Lowered<VReg> {
        match self.expr(expr)? {
            Val::Reg(reg) => Ok(reg),
            _ => fail(internal(expr.span, "expected a scalar value")),
        }
    }

    fn expr(&mut self, expr: &'h Expr) -> Lowered<Val> {
        let span = expr.span;
        if let Some(value) = self.fold(expr) {
            return Ok(Val::Reg(self.constant(value, span)?));
        }
        match &expr.kind {
            ExprKind::Const(_) => fail(internal(span, "unfoldable constant")),
            ExprKind::Local(local) => self
                .locals
                .get(local)
                .cloned()
                .ok_or_else(|| internal(span, "read of an unbound local")),
            ExprKind::Input(input) => {
                let ty = reg_type(&expr.ty).ok_or_else(|| internal(span, "input type"))?;
                let key = match input {
                    Input::Cell(field) => Inv::Cell(*field),
                    Input::Time(field) => Inv::Time(*field),
                    Input::Pointer(field) => Inv::Pointer(*field),
                };
                Ok(Val::Reg(self.invariant(key, ty, span)?))
            }
            ExprKind::Slot => Ok(Val::Reg(self.invariant(Inv::Slot, RegType::I32, span)?)),
            ExprKind::State => {
                let mut parts = Vec::with_capacity(self.ctx.state.len());
                for index in 0..self.ctx.state.len() {
                    parts.push(Val::Reg(self.invariant(
                        Inv::State(index as u16),
                        RegType::Fx,
                        span,
                    )?));
                }
                Ok(Val::Agg(parts))
            }
            ExprKind::Param(id) => {
                let ty = reg_type(&expr.ty).ok_or_else(|| internal(span, "parameter type"))?;
                Ok(Val::Reg(self.invariant(
                    Inv::Param(id.clone()),
                    ty,
                    span,
                )?))
            }
            ExprKind::Css { name, kind } => {
                let ty =
                    reg_type(&expr.ty).ok_or_else(|| internal(span, "custom property type"))?;
                let key = match self.ctx.linker.css_read(name, *kind, span) {
                    Ok(CssBinding::Param(id)) => Inv::Param(id),
                    Ok(CssBinding::Var(name)) => Inv::Var(name),
                    Err(diagnostic) => {
                        // Keep lowering so every unresolved read is reported at once.
                        self.errors.push(*diagnostic);
                        return Ok(Val::Reg(self.temp(ty)));
                    }
                };
                Ok(Val::Reg(self.invariant(key, ty, span)?))
            }
            ExprKind::Unary(op, operand) => {
                let a = self.scalar(operand)?;
                let ty = self.reg_ty(a);
                let opcode =
                    unary_opcode(*op, ty).ok_or_else(|| internal(span, "unary operand type"))?;
                if matches!(ty, RegType::Vec2 | RegType::Vec3) {
                    let minus = self.fx_const(-Q16_ONE, span)?;
                    return Ok(Val::Reg(self.op(opcode, ty, &[a, minus], span)));
                }
                Ok(Val::Reg(self.op(opcode, ty, &[a], span)))
            }
            ExprKind::Binary(op, left, right) => self.binary(*op, left, right, expr),
            ExprKind::Cond(cond, a, b) => self.cond(cond, a, b, expr),
            ExprKind::Call { target, args, .. } => self.call(*target, args, expr),
            ExprKind::Convert(conversion, operand) => {
                let a = self.scalar(operand)?;
                Ok(Val::Reg(match conversion {
                    Conversion::IntToNumber => self.op(Opcode::I2Fx, RegType::Fx, &[a], span),
                    Conversion::NumberToInt => self.op(Opcode::Fx2I, RegType::I32, &[a], span),
                }))
            }
            ExprKind::Record(parts) | ExprKind::Tuple(parts) => Ok(Val::Agg(
                parts
                    .iter()
                    .map(|part| self.expr(part))
                    .collect::<Lowered<_>>()?,
            )),
            ExprKind::Field(base, index) => {
                if let ExprKind::State = base.kind {
                    return Ok(Val::Reg(self.invariant(
                        Inv::State(*index),
                        RegType::Fx,
                        span,
                    )?));
                }
                match self.expr(base)? {
                    Val::Agg(parts) => parts
                        .into_iter()
                        .nth(usize::from(*index))
                        .ok_or_else(|| internal(span, "field index out of range")),
                    Val::Reg(vector) => {
                        let opcode = [Opcode::X, Opcode::Y, Opcode::Z]
                            .get(usize::from(*index))
                            .copied()
                            .ok_or_else(|| internal(span, "vector component"))?;
                        Ok(Val::Reg(self.op(opcode, RegType::Fx, &[vector], span)))
                    }
                    Val::Null => fail(internal(span, "field of null")),
                }
            }
            ExprKind::Index(base, index) => self.index(base, index, expr),
            ExprKind::Inline(inline) => self.inline(inline, expr),
            ExprKind::Null => Ok(Val::Null),
        }
    }

    fn binary(
        &mut self,
        op: BinaryOp,
        left: &'h Expr,
        right: &'h Expr,
        expr: &Expr,
    ) -> Lowered<Val> {
        let span = expr.span;
        if matches!(op, BinaryOp::And | BinaryOp::Or) && consumes_stream(right) {
            // Short-circuit: the right side runs only when it decides the result.
            let a = self.scalar(left)?;
            let result = self.temp(RegType::Bool);
            self.mov(result, a, span);
            self.emit(Opcode::If, vec![VOperand::Reg(a)], span);
            let right_ops = self.scoped(|this| {
                let b = this.scalar(right)?;
                this.mov(result, b, span);
                Ok(())
            })?;
            if op == BinaryOp::And {
                self.extend(right_ops);
            } else {
                self.emit(Opcode::Else, Vec::new(), span);
                self.extend(right_ops);
            }
            self.emit(Opcode::End, Vec::new(), span);
            return Ok(Val::Reg(result));
        }
        let a = self.scalar(left)?;
        let b = self.scalar(right)?;
        let (ta, tb) = (self.reg_ty(a), self.reg_ty(b));
        if ta == RegType::Bool && matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
            // a == b is select(a, b, !b); a != b is select(a, !b, b).
            let not_b = self.op(Opcode::Not, RegType::Bool, &[b], span);
            let (yes, no) = if op == BinaryOp::Eq {
                (b, not_b)
            } else {
                (not_b, b)
            };
            return Ok(Val::Reg(self.op(
                Opcode::Select,
                RegType::Bool,
                &[a, yes, no],
                span,
            )));
        }
        let (opcode, swap) =
            binary_opcode(op, ta, tb).ok_or_else(|| internal(span, "binary operand types"))?;
        let ty = reg_type(&expr.ty).ok_or_else(|| internal(span, "binary result type"))?;
        let srcs = if swap { [b, a] } else { [a, b] };
        Ok(Val::Reg(self.op(opcode, ty, &srcs, span)))
    }

    fn cond(&mut self, cond: &'h Expr, a: &'h Expr, b: &'h Expr, expr: &Expr) -> Lowered<Val> {
        let span = expr.span;
        let speculate = !consumes_stream(a)
            && !consumes_stream(b)
            && !matches!(a.kind, ExprKind::Inline(_))
            && !matches!(b.kind, ExprKind::Inline(_))
            && estimate(a).saturating_add(estimate(b)) <= 8;
        let c = self.scalar(cond)?;
        if speculate {
            let x = self.expr(a)?;
            let y = self.expr(b)?;
            return self.select(c, &x, &y, span);
        }
        let result = self.alloc(&expr.ty, span)?;
        let then_ops = self.scoped(|this| {
            let x = this.expr(a)?;
            this.assign(&result, &x, span)
        })?;
        let else_ops = self.scoped(|this| {
            let y = this.expr(b)?;
            this.assign(&result, &y, span)
        })?;
        self.emit(Opcode::If, vec![VOperand::Reg(c)], span);
        self.extend(then_ops);
        self.emit(Opcode::Else, Vec::new(), span);
        self.extend(else_ops);
        self.emit(Opcode::End, Vec::new(), span);
        Ok(result)
    }

    fn select(&mut self, c: VReg, x: &Val, y: &Val, span: Span) -> Lowered<Val> {
        match (x, y) {
            (Val::Reg(x), Val::Reg(y)) => {
                let ty = self.reg_ty(*x);
                Ok(Val::Reg(self.op(Opcode::Select, ty, &[c, *x, *y], span)))
            }
            (Val::Agg(xs), Val::Agg(ys)) if xs.len() == ys.len() => Ok(Val::Agg(
                xs.iter()
                    .zip(ys)
                    .map(|(x, y)| self.select(c, x, y, span))
                    .collect::<Lowered<_>>()?,
            )),
            _ => fail(internal(span, "select of different shapes")),
        }
    }

    fn index(&mut self, base: &'h Expr, index: &'h Expr, expr: &Expr) -> Lowered<Val> {
        let span = expr.span;
        let Val::Agg(parts) = self.expr(base)? else {
            return fail(internal(span, "index into a non-tuple"));
        };
        if parts.is_empty() {
            return fail(internal(span, "index into an empty tuple"));
        }
        if let Some(value) = self.fold(index) {
            let at = value.reg[0].clamp(0, parts.len() as i32 - 1) as usize;
            return Ok(parts[at].clone());
        }
        let i = self.scalar(index)?;
        let mut result = parts[0].clone();
        for (k, part) in parts.iter().enumerate().skip(1) {
            let key = self.i32_const(k as i32, span)?;
            // Indices past the end select the last element, like the clamp of the HIR.
            let opcode = if k + 1 == parts.len() {
                Opcode::GeI32
            } else {
                Opcode::EqI32
            };
            let hit = self.op(opcode, RegType::Bool, &[i, key], span);
            result = self.select(hit, part, &result, span)?;
        }
        Ok(result)
    }

    fn inline(&mut self, inline: &'h crate::ts::hir::Inline, expr: &Expr) -> Lowered<Val> {
        let span = expr.span;
        for (local, arg) in &inline.args {
            let mutable = self
                .program
                .locals
                .get(*local as usize)
                .is_some_and(|info| info.mutable);
            if !mutable && let Some(value) = self.fold(arg) {
                self.local_consts.insert(*local, value);
            } else {
                self.local_consts.remove(local);
            }
            let value = self.expr(arg)?;
            let bound = self.bind(&value, mutable, span)?;
            self.locals.insert(*local, bound);
        }
        // A helper that is a single `return e` is just `e`.
        if let [stmt] = inline.body.stmts.as_slice()
            && let StmtKind::Return(Some(value)) = &stmt.kind
        {
            return self.expr(value);
        }
        let flag = self.reg_zeroed(RegType::Bool);
        if self.loops > 0 {
            // Registers are not re-zeroed between iterations of an enclosing loop.
            let no = self.bool_const(false, span)?;
            self.mov(flag, no, span);
        }
        self.fns.push(FnFrame {
            sink: Sink::Inline(None),
            flag,
            loop_base: self.loops,
        });
        let outcome = self.lower_chain(&[&inline.body.stmts]);
        let frame = self.fns.pop();
        outcome?;
        match frame.map(|frame| frame.sink) {
            Some(Sink::Inline(Some(result))) => Ok(result),
            _ => fail(internal(span, "a helper whose value is used never returns")),
        }
    }

    fn call(&mut self, target: CallTarget, args: &'h [Expr], expr: &Expr) -> Lowered<Val> {
        let span = expr.span;
        let ty = reg_type(&expr.ty).ok_or_else(|| internal(span, "call result type"))?;
        match target {
            CallTarget::Op(opcode) => {
                let srcs = args
                    .iter()
                    .map(|arg| self.scalar(arg))
                    .collect::<Lowered<Vec<_>>>()?;
                Ok(Val::Reg(self.op(opcode, ty, &srcs, span)))
            }
            CallTarget::Intrinsic(f) => {
                let dst = self.temp(ty);
                let mut operands = vec![VOperand::Reg(dst), VOperand::Intrinsic(f)];
                for (arg, kind) in args.iter().zip(f.spec().args) {
                    match kind {
                        ascii_program::opcodes::ArgKind::Src => {
                            operands.push(VOperand::Reg(self.scalar(arg)?));
                        }
                        ascii_program::opcodes::ArgKind::Octaves => {
                            let octaves = self
                                .fold(arg)
                                .and_then(|value| u16::try_from(value.reg[0]).ok())
                                .ok_or_else(|| internal(arg.span, "octave count"))?;
                            operands.push(VOperand::Octaves(octaves));
                        }
                    }
                }
                self.emit(Opcode::Call, operands, span);
                Ok(Val::Reg(dst))
            }
            CallTarget::Builtin(builtin) => {
                let srcs = |this: &mut Self| -> Lowered<Vec<VReg>> {
                    args.iter().map(|arg| this.scalar(arg)).collect()
                };
                Ok(Val::Reg(match builtin {
                    Builtin::Vec2 => {
                        let srcs = srcs(self)?;
                        self.op(Opcode::Vec2, RegType::Vec2, &srcs, span)
                    }
                    Builtin::Vec3 => {
                        let srcs = srcs(self)?;
                        self.op(Opcode::Vec3, RegType::Vec3, &srcs, span)
                    }
                    Builtin::ToInt => {
                        let srcs = srcs(self)?;
                        self.op(Opcode::Fx2I, RegType::I32, &srcs, span)
                    }
                    Builtin::ToNum => {
                        let srcs = srcs(self)?;
                        self.op(Opcode::I2Fx, RegType::Fx, &srcs, span)
                    }
                    Builtin::Cycle => {
                        let srcs = srcs(self)?;
                        self.op(Opcode::LdCycle, RegType::Fx, &srcs, span)
                    }
                    Builtin::RngRange | Builtin::RngUnit => {
                        let (lo, hi) = if builtin == Builtin::RngUnit {
                            (self.fx_const(0, span)?, self.fx_const(Q16_ONE, span)?)
                        } else {
                            let srcs = srcs(self)?;
                            let [lo, hi] = srcs[..] else {
                                return fail(internal(span, "rng.range arguments"));
                            };
                            (lo, hi)
                        };
                        let dst = self.temp(RegType::Fx);
                        self.emit(
                            Opcode::Call,
                            vec![
                                VOperand::Reg(dst),
                                VOperand::Intrinsic(Intrinsic::RandRange),
                                VOperand::Reg(lo),
                                VOperand::Reg(hi),
                            ],
                            span,
                        );
                        dst
                    }
                    Builtin::Range | Builtin::ColorHex | Builtin::CssRead(_) => {
                        return fail(internal(span, "compile-time builtin at run time"));
                    }
                }))
            }
        }
    }
}

const fn unary_opcode(op: UnaryOp, ty: RegType) -> Option<Opcode> {
    Some(match (op, ty) {
        (UnaryOp::Neg, RegType::Fx) => Opcode::NegFx,
        (UnaryOp::Neg, RegType::I32) => Opcode::NegI32,
        (UnaryOp::Neg, RegType::Vec2) => Opcode::ScaleV2,
        (UnaryOp::Neg, RegType::Vec3) => Opcode::ScaleV3,
        (UnaryOp::Not, RegType::Bool) => Opcode::Not,
        _ => return None,
    })
}

/// The opcode of a typed binary operation, and whether the operands are swapped (`n * v`).
const fn binary_opcode(op: BinaryOp, a: RegType, b: RegType) -> Option<(Opcode, bool)> {
    use RegType::{Bool, Fx, I32, Vec2, Vec3};
    Some(match (op, a, b) {
        (BinaryOp::Add, Fx, Fx) => (Opcode::AddFx, false),
        (BinaryOp::Sub, Fx, Fx) => (Opcode::SubFx, false),
        (BinaryOp::Mul, Fx, Fx) => (Opcode::MulFx, false),
        (BinaryOp::Div, Fx, Fx) => (Opcode::DivFx, false),
        (BinaryOp::Rem, Fx, Fx) => (Opcode::ModFx, false),
        (BinaryOp::Add, I32, I32) => (Opcode::AddI32, false),
        (BinaryOp::Sub, I32, I32) => (Opcode::SubI32, false),
        (BinaryOp::Mul, I32, I32) => (Opcode::MulI32, false),
        (BinaryOp::Div, I32, I32) => (Opcode::DivI32, false),
        (BinaryOp::Rem, I32, I32) => (Opcode::ModI32, false),
        (BinaryOp::Add, Vec2, Vec2) => (Opcode::AddV2, false),
        (BinaryOp::Sub, Vec2, Vec2) => (Opcode::SubV2, false),
        (BinaryOp::Mul, Vec2, Vec2) => (Opcode::MulV2, false),
        (BinaryOp::Mul, Vec2, Fx) => (Opcode::ScaleV2, false),
        (BinaryOp::Mul, Fx, Vec2) => (Opcode::ScaleV2, true),
        (BinaryOp::Add, Vec3, Vec3) => (Opcode::AddV3, false),
        (BinaryOp::Sub, Vec3, Vec3) => (Opcode::SubV3, false),
        (BinaryOp::Mul, Vec3, Vec3) => (Opcode::MulV3, false),
        (BinaryOp::Mul, Vec3, Fx) => (Opcode::ScaleV3, false),
        (BinaryOp::Mul, Fx, Vec3) => (Opcode::ScaleV3, true),
        (BinaryOp::Eq, Fx, Fx) => (Opcode::EqFx, false),
        (BinaryOp::Ne, Fx, Fx) => (Opcode::NeFx, false),
        (BinaryOp::Lt, Fx, Fx) => (Opcode::LtFx, false),
        (BinaryOp::Le, Fx, Fx) => (Opcode::LeFx, false),
        (BinaryOp::Gt, Fx, Fx) => (Opcode::GtFx, false),
        (BinaryOp::Ge, Fx, Fx) => (Opcode::GeFx, false),
        (BinaryOp::Eq, I32, I32) => (Opcode::EqI32, false),
        (BinaryOp::Ne, I32, I32) => (Opcode::NeI32, false),
        (BinaryOp::Lt, I32, I32) => (Opcode::LtI32, false),
        (BinaryOp::Le, I32, I32) => (Opcode::LeI32, false),
        (BinaryOp::Gt, I32, I32) => (Opcode::GtI32, false),
        (BinaryOp::Ge, I32, I32) => (Opcode::GeI32, false),
        (BinaryOp::And, Bool, Bool) => (Opcode::And, false),
        (BinaryOp::Or, Bool, Bool) => (Opcode::Or, false),
        _ => return None,
    })
}
