//! Typed high-level IR of a checked TypeScript scene.
//!
//! The HIR is what the subset checker hands to code generation (SDK-007): the scene
//! declaration as data (parameters, presets, layers, overlay widgets) and one typed,
//! structured program per layer callback. Author helper functions are already inlined, so the
//! only calls left are SDK intrinsics and builtins; every loop has a constant trip count; every
//! node has a source span. Nothing here refers to the parser, so oxc never leaks out of the
//! front end.

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};

use ascii_program::ir::{CustomName, Ident, ParamDecl, Text, WidgetKind};
use ascii_program::opcodes::{Intrinsic, Opcode, Role};

use super::numeric::format_q16;
use super::types::{RecordTy, Ty};
use crate::diagnostics::Span;
use crate::sdk_surface::{Builtin, Capability, CssKind, Input};

/// Index into [`HirProgram::locals`].
pub type LocalId = u32;
/// Index into [`HirModule::programs`].
pub type ProgramId = u32;

/// A checked module: the scene declaration and its programs.
#[derive(Clone, Debug, PartialEq)]
pub struct HirModule {
    pub scene: HirScene,
    pub programs: Vec<HirProgram>,
}

impl HirModule {
    #[must_use]
    pub fn program(&self, id: ProgramId) -> Option<&HirProgram> {
        self.programs.get(id as usize)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirScene {
    pub id: Ident,
    pub seed: Option<u32>,
    pub params: Vec<HirParam>,
    pub presets: Vec<HirPreset>,
    pub layers: Vec<HirLayer>,
    pub span: Span,
}

impl HirScene {
    #[must_use]
    pub fn param(&self, id: &str) -> Option<&HirParam> {
        self.params
            .iter()
            .find(|param| param.decl.id.as_str() == id)
    }
}

/// An author parameter with engine-ready values (Q16.16 raw numbers).
#[derive(Clone, Debug, PartialEq)]
pub struct HirParam {
    pub decl: ParamDecl,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirPreset {
    pub id: Ident,
    pub values: Vec<(Ident, PresetValue)>,
    pub span: Span,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PresetValue {
    Number(i32),
    Int(i32),
    Bool(bool),
    Color([u8; 4]),
    Choice(Ident),
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirLayer {
    pub id: Ident,
    pub classes: Vec<Ident>,
    pub kind: HirLayerKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HirLayerKind {
    Field {
        program: ProgramId,
    },
    Particles(HirParticles),
    Overlay {
        /// Flat pre-order; entry 0 is the root box.
        widgets: Vec<HirWidget>,
    },
    Builtin {
        kind: Ident,
        /// Literal parameters, validated later by that node's schema.
        params: Vec<(String, serde_json::Value)>,
    },
    Group {
        layers: Vec<HirLayer>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirParticles {
    pub capacity: u32,
    pub state: RecordTy,
    pub emit_per_step_max: u32,
    pub active_param: Option<Ident>,
    pub spawn: ProgramId,
    pub update: ProgramId,
    pub draw: ProgramId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirWidget {
    pub kind: WidgetKind,
    pub parent: Option<u16>,
    pub id: Option<Ident>,
    pub classes: Vec<Ident>,
    pub text: Option<Text>,
    pub format: Option<&'static str>,
    pub span: Span,
}

/// One program: a layer callback with its helpers inlined.
#[derive(Clone, Debug, PartialEq)]
pub struct HirProgram {
    pub layer: Ident,
    pub role: Role,
    pub span: Span,
    pub locals: Vec<HirLocal>,
    pub body: Block,
    /// Type of returned values: the record of outputs for field and draw programs, the state
    /// record for spawn, and `state | null` for update.
    pub result: Ty,
    pub capabilities: Vec<Capability>,
    pub param_reads: BTreeSet<String>,
    pub css_reads: Vec<(CustomName, CssKind)>,
    /// Deepest loop nesting after inlining.
    pub loop_nesting: u32,
    /// Largest product of nested trip counts after inlining.
    pub trip_product: u32,
    /// HIR expression and statement nodes, bounded by the front-end limits.
    pub node_count: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirLocal {
    pub name: String,
    pub ty: Ty,
    pub mutable: bool,
    pub span: Span,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StmtKind {
    Let {
        local: LocalId,
        init: Expr,
    },
    Assign {
        place: Place,
        value: Expr,
    },
    If {
        cond: Expr,
        then_block: Block,
        else_block: Block,
    },
    /// `trip` iterations with `counter = start, start + 1, ...`. With a `limit`, the loop
    /// also leaves as soon as `counter < bound` (or `<=`) is false: the bound is a parameter
    /// whose declared maximum fixed `trip`.
    Loop {
        counter: LocalId,
        start: i32,
        trip: u32,
        limit: Option<LoopLimit>,
        body: Block,
    },
    Break,
    Continue,
    /// Returns from the innermost [`ExprKind::Inline`] body, or from the program.
    Return(Option<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoopLimit {
    pub bound: Expr,
    pub inclusive: bool,
}

/// A local and a static path of record fields or tuple elements.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Place {
    pub local: LocalId,
    pub path: Vec<u16>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Const(Const),
    Local(LocalId),
    /// Cell, time or pointer input.
    Input(Input),
    /// Particle slot index of a spawn program.
    Slot,
    /// The particle state record of an update or draw program.
    State,
    /// An author parameter.
    Param(Ident),
    /// A computed custom property of the layer.
    Css {
        name: CustomName,
        kind: CssKind,
    },
    Unary(UnaryOp, Box<Expr>),
    /// Operand types select the operation (`vec2 * number` scales).
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    /// `cond ? a : b`.
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    /// An SDK function, method or builtin.
    Call {
        path: &'static str,
        target: CallTarget,
        args: Vec<Expr>,
    },
    Convert(Conversion, Box<Expr>),
    /// Values in the field order of the record type.
    Record(Vec<Expr>),
    Tuple(Vec<Expr>),
    /// Record field, tuple element or vector component.
    Field(Box<Expr>, u16),
    /// Tuple element selected by an `int` (a loop counter); the index is clamped into range.
    Index(Box<Expr>, Box<Expr>),
    /// An inlined author function.
    Inline(Box<Inline>),
    /// The recycle result of a particle update.
    Null,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Inline {
    pub function: String,
    pub args: Vec<(LocalId, Expr)>,
    pub body: Block,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Const {
    Number(i32),
    Int(i32),
    Bool(bool),
    Color([u8; 4]),
    /// Index of a choice option.
    Choice(u16),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallTarget {
    Op(Opcode),
    Intrinsic(Intrinsic),
    Builtin(Builtin),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinaryOp {
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::And => "&&",
            Self::Or => "||",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Conversion {
    IntToNumber,
    NumberToInt,
}

// ---------------------------------------------------------------------------------------------
// Deterministic text dump, used by snapshot tests and `asciiwall build --emit-hir` style tools.

impl fmt::Display for HirProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "program {} {} -> {}",
            self.layer,
            self.role.key(),
            self.result
        );
        if !self.capabilities.is_empty() {
            let caps: Vec<&str> = self.capabilities.iter().map(|cap| cap.key()).collect();
            let _ = writeln!(out, "  capabilities {}", caps.join(","));
        }
        let mut printer = Printer {
            program: self,
            out,
            indent: 1,
        };
        printer.block(&self.body);
        f.write_str(&printer.out)
    }
}

struct Printer<'p> {
    program: &'p HirProgram,
    out: String,
    indent: usize,
}

impl Printer<'_> {
    fn line(&mut self, text: &str) {
        for _ in 0..self.indent {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn local(&self, id: LocalId) -> String {
        self.program
            .locals
            .get(id as usize)
            .map_or_else(|| format!("?{id}"), |local| format!("{}#{id}", local.name))
    }

    fn block(&mut self, block: &Block) {
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let { local, init } => {
                let text = format!(
                    "let {}: {} = {}",
                    self.local(*local),
                    self.program.locals[*local as usize].ty,
                    self.expr(init)
                );
                self.line(&text);
            }
            StmtKind::Assign { place, value } => {
                let mut target = self.local(place.local);
                for index in &place.path {
                    let _ = write!(target, ".{index}");
                }
                let text = format!("{target} = {}", self.expr(value));
                self.line(&text);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                let text = format!("if {}", self.expr(cond));
                self.line(&text);
                self.indent += 1;
                self.block(then_block);
                self.indent -= 1;
                if !else_block.stmts.is_empty() {
                    self.line("else");
                    self.indent += 1;
                    self.block(else_block);
                    self.indent -= 1;
                }
                self.line("end");
            }
            StmtKind::Loop {
                counter,
                start,
                trip,
                limit,
                body,
            } => {
                let mut text = format!("loop {} from {start} x{trip}", self.local(*counter));
                if let Some(limit) = limit {
                    let _ = write!(
                        text,
                        " while {} {}",
                        if limit.inclusive { "<=" } else { "<" },
                        self.expr(&limit.bound)
                    );
                }
                self.line(&text);
                self.indent += 1;
                self.block(body);
                self.indent -= 1;
                self.line("end");
            }
            StmtKind::Break => self.line("break"),
            StmtKind::Continue => self.line("continue"),
            StmtKind::Return(value) => {
                let text = match value {
                    Some(value) => format!("return {}", self.expr(value)),
                    None => "return".to_owned(),
                };
                self.line(&text);
            }
        }
    }

    fn expr(&mut self, expr: &Expr) -> String {
        match &expr.kind {
            ExprKind::Const(value) => match value {
                Const::Number(raw) => format!("{}fx", format_q16(*raw)),
                Const::Int(value) => format!("{value}i"),
                Const::Bool(value) => value.to_string(),
                Const::Color([r, g, b, a]) => format!("#{r:02x}{g:02x}{b:02x}{a:02x}"),
                Const::Choice(index) => format!("choice({index})"),
            },
            ExprKind::Local(id) => self.local(*id),
            ExprKind::Input(input) => match input {
                Input::Cell(field) => format!("cell.{}", field.key()),
                Input::Time(field) => format!("time.{}", field.key()),
                Input::Pointer(field) => format!("pointer.{}", field.key()),
            },
            ExprKind::Slot => "slot".to_owned(),
            ExprKind::State => "state".to_owned(),
            ExprKind::Param(id) => format!("param.{id}"),
            ExprKind::Css { name, kind } => format!("css.{}({name})", kind.key()),
            ExprKind::Unary(op, operand) => {
                let symbol = match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "!",
                };
                format!("{symbol}{}", self.expr(operand))
            }
            ExprKind::Binary(op, left, right) => {
                format!("({} {} {})", self.expr(left), op.symbol(), self.expr(right))
            }
            ExprKind::Cond(cond, then_value, else_value) => format!(
                "({} ? {} : {})",
                self.expr(cond),
                self.expr(then_value),
                self.expr(else_value)
            ),
            ExprKind::Call { path, args, .. } => {
                let args: Vec<String> = args.iter().map(|arg| self.expr(arg)).collect();
                format!("{path}({})", args.join(", "))
            }
            ExprKind::Convert(conversion, operand) => match conversion {
                Conversion::IntToNumber => format!("num({})", self.expr(operand)),
                Conversion::NumberToInt => format!("int({})", self.expr(operand)),
            },
            ExprKind::Record(values) => {
                let Ty::Record(record) = &expr.ty else {
                    return "{?}".to_owned();
                };
                let fields: Vec<String> = record
                    .fields
                    .iter()
                    .zip(values)
                    .map(|((name, _), value)| format!("{name}: {}", self.expr(value)))
                    .collect();
                format!("{{ {} }}", fields.join(", "))
            }
            ExprKind::Tuple(values) => {
                let values: Vec<String> = values.iter().map(|value| self.expr(value)).collect();
                format!("[{}]", values.join(", "))
            }
            ExprKind::Field(base, index) => format!("{}.{index}", self.expr(base)),
            ExprKind::Index(base, index) => {
                format!("{}[{}]", self.expr(base), self.expr(index))
            }
            ExprKind::Inline(inline) => {
                let args: Vec<String> = inline
                    .args
                    .iter()
                    .map(|(local, value)| format!("{} = {}", self.local(*local), self.expr(value)))
                    .collect();
                let mut text = format!("inline {}({}) {{\n", inline.function, args.join(", "));
                let saved = std::mem::take(&mut self.out);
                self.indent += 2;
                self.block(&inline.body);
                self.indent -= 2;
                let body = std::mem::replace(&mut self.out, saved);
                text.push_str(&body);
                for _ in 0..=self.indent {
                    text.push_str("  ");
                }
                text.push('}');
                text
            }
            ExprKind::Null => "null".to_owned(),
        }
    }
}
