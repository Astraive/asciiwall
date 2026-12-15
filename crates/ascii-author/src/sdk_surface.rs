//! The `@asciiwall/sdk` surface registry.
//!
//! One table lists everything an author can name from the SDK: declaration builders
//! (`defineScene`, `param.*`, layer constructors), program functions and constants (`math`,
//! `noise`, `rand`, `color`, `glyph`, `css`, `vec2`, ...), members and methods of the
//! read-only context objects (`c.pos`, `t.cycle`, `ctx.pointer.x`, `rng.range`) and the type
//! names. For each it records the signature, the work-unit cost class (taken from the
//! `ascii-program` opcode and intrinsic tables, so the checker, the verifier and the docs agree)
//! and the capability it needs. The subset checker resolves every SDK name through this table,
//! and SDK-008 generates the `.d.ts` from it, so the two can never drift.

use ascii_program::opcodes::{Intrinsic, Opcode};

/// The only module authors may import from.
pub const SDK_MODULE: &str = "@asciiwall/sdk";

/// Value types of the subset as the SDK spells them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SdkType {
    /// Q16.16 fixed point.
    Number,
    /// Exact `i32`.
    Int,
    Bool,
    Vec2,
    Vec3,
    /// sRGBA8.
    Color,
    /// A glyph index into the layer's ramp.
    Glyph,
    /// The function's generic parameter `T` (see [`Generic`]).
    T,
    /// A string literal known at compile time (custom property names, colour literals).
    StringLiteral,
    /// A compile-time `int` constant (loop bounds, `noise.fbm2` octaves).
    ConstInt,
    /// The iterable of `range(n)`; only valid as the right side of `for...of`.
    Range,
}

impl SdkType {
    /// TypeScript spelling for signatures and the generated declarations.
    #[must_use]
    pub const fn ts_name(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Int => "int",
            Self::Bool => "boolean",
            Self::Vec2 => "vec2",
            Self::Vec3 => "vec3",
            Self::Color => "Color",
            Self::Glyph => "Glyph",
            Self::T => "T",
            Self::StringLiteral => "string",
            Self::ConstInt => "int",
            Self::Range => "Iterable<int>",
        }
    }
}

/// Instantiation set of a generic SDK function. The lowering picks the opcode at the index of
/// the instantiated type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Generic {
    /// `number` or `int`.
    Numeric,
    /// `number`, `vec2` or `vec3`.
    Mixable,
    /// `vec2` or `vec3`.
    Vector,
}

impl Generic {
    #[must_use]
    pub const fn members(self) -> &'static [SdkType] {
        match self {
            Self::Numeric => &[SdkType::Number, SdkType::Int],
            Self::Mixable => &[SdkType::Number, SdkType::Vec2, SdkType::Vec3],
            Self::Vector => &[SdkType::Vec2, SdkType::Vec3],
        }
    }

    #[must_use]
    pub const fn ts_constraint(self) -> &'static str {
        match self {
            Self::Numeric => "number | int",
            Self::Mixable => "number | vec2 | vec3",
            Self::Vector => "vec2 | vec3",
        }
    }
}

/// Compile-time-only or structural lowerings that are not a single opcode or intrinsic.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Builtin {
    Vec2,
    Vec3,
    /// `int(x)`: round-half-even, saturating.
    ToInt,
    /// `num(x)`: exact widening to Q16.16 (saturating).
    ToNum,
    /// `range(n)` in `for...of`.
    Range,
    /// `color.hex("#rrggbb[aa]")`, folded at compile time.
    ColorHex,
    /// `t.cycle(period)`.
    Cycle,
    /// `css.number("--x")` and friends: a uniform load of a computed custom property.
    CssRead(CssKind),
    /// `rng.unit()`: the next value of the slot's seeded stream in `[0, 1)`.
    RngUnit,
    /// `rng.range(lo, hi)`.
    RngRange,
}

/// Value kind of a custom property read from TypeScript.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CssKind {
    Number,
    Int,
    /// A length in world units of the layer.
    Length,
    /// An angle in radians.
    Angle,
    Color,
}

impl CssKind {
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Int => "int",
            Self::Length => "length",
            Self::Angle => "angle",
            Self::Color => "color",
        }
    }
}

/// How a call lowers, and therefore what it costs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lowering {
    /// One opcode per member of the function's [`Generic`] (or exactly one when not generic).
    Op(&'static [Opcode]),
    Intrinsic(Intrinsic),
    Builtin(Builtin),
}

/// Capability a program must declare (and the user must consent to) to use an item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Capability {
    /// Consent-gated pointer input (INT-002).
    Pointer,
}

impl Capability {
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Pointer => "pointer",
        }
    }
}

/// Work units of one use, from the shared opcode and intrinsic tables.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CostClass {
    /// Folded by the compiler; no runtime work.
    CompileTime,
    /// Fixed work units per evaluation.
    Fixed(u16),
    /// Work units per octave (`noise.fbm2`).
    PerOctave(u16),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SdkParam {
    pub name: &'static str,
    pub ty: SdkType,
}

const fn p(name: &'static str, ty: SdkType) -> SdkParam {
    SdkParam { name, ty }
}

/// A function callable inside programs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SdkFunction {
    /// Dotted path from the import, for example `math.sin` or `vec2`.
    pub path: &'static str,
    pub params: &'static [SdkParam],
    pub generic: Option<Generic>,
    pub ret: SdkType,
    pub lowering: Lowering,
    pub capability: Option<Capability>,
    /// Documentation: units, domain, saturation and out-of-domain behaviour.
    pub doc: &'static str,
}

impl SdkFunction {
    /// Opcode for one instantiation of the generic parameter (or the only opcode).
    #[must_use]
    pub fn opcode_for(&self, ty: Option<SdkType>) -> Option<Opcode> {
        let Lowering::Op(ops) = self.lowering else {
            return None;
        };
        match (self.generic, ty) {
            (Some(generic), Some(ty)) => generic
                .members()
                .iter()
                .position(|member| *member == ty)
                .and_then(|index| ops.get(index).copied()),
            (None, _) => ops.first().copied(),
            (Some(_), None) => None,
        }
    }

    /// Cost class of one call (the most expensive instantiation for generic functions).
    #[must_use]
    pub fn cost(&self) -> CostClass {
        lowering_cost(self.lowering)
    }

    /// TypeScript signature, for example `sin(x: number): number`.
    #[must_use]
    pub fn signature(&self) -> String {
        let name = self.path.rsplit('.').next().unwrap_or(self.path);
        let generic = self
            .generic
            .map(|generic| format!("<T extends {}>", generic.ts_constraint()))
            .unwrap_or_default();
        let params: Vec<String> = self
            .params
            .iter()
            .map(|param| format!("{}: {}", param.name, param.ty.ts_name()))
            .collect();
        format!(
            "{name}{generic}({}): {}",
            params.join(", "),
            self.ret.ts_name()
        )
    }
}

fn lowering_cost(lowering: Lowering) -> CostClass {
    match lowering {
        Lowering::Op(ops) => CostClass::Fixed(
            ops.iter()
                .map(|op| op.spec().cost)
                .max()
                .unwrap_or_default(),
        ),
        Lowering::Intrinsic(intrinsic) => {
            let spec = intrinsic.spec();
            if spec.cost_per_octave {
                CostClass::PerOctave(spec.cost)
            } else {
                CostClass::Fixed(spec.cost)
            }
        }
        Lowering::Builtin(builtin) => match builtin {
            Builtin::Vec2 => CostClass::Fixed(Opcode::Vec2.spec().cost),
            Builtin::Vec3 => CostClass::Fixed(Opcode::Vec3.spec().cost),
            Builtin::ToInt => CostClass::Fixed(Opcode::Fx2I.spec().cost),
            Builtin::ToNum => CostClass::Fixed(Opcode::I2Fx.spec().cost),
            Builtin::Range | Builtin::ColorHex => CostClass::CompileTime,
            Builtin::Cycle => CostClass::Fixed(Opcode::LdCycle.spec().cost),
            Builtin::CssRead(_) => CostClass::Fixed(Opcode::LdVar.spec().cost),
            Builtin::RngUnit => CostClass::Fixed(Intrinsic::RandUnit.spec().cost),
            Builtin::RngRange => CostClass::Fixed(Intrinsic::RandRange.spec().cost),
        },
    }
}

/// A named compile-time constant (`math.PI`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SdkConstant {
    pub path: &'static str,
    /// Q16.16 raw value (round-half-even).
    pub q16: i32,
    pub doc: &'static str,
}

/// The read-only objects programs receive. They are compile-time handles, never runtime data:
/// they cannot be stored, returned or compared.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Context {
    /// `c` of a field program.
    Cell,
    /// `t` of a field program.
    Time,
    /// Optional fourth argument of a field program.
    FieldCtx,
    /// `ctx` of a particle update.
    StepCtx,
    /// `ctx` of a particle draw.
    DrawCtx,
    /// `ctx.pointer`.
    Pointer,
    /// `rng` of a particle spawn: the slot's seeded stream.
    Rng,
    /// `p`: author parameters, typed from their declarations.
    Params,
}

impl Context {
    pub const ALL: [Self; 8] = [
        Self::Cell,
        Self::Time,
        Self::FieldCtx,
        Self::StepCtx,
        Self::DrawCtx,
        Self::Pointer,
        Self::Rng,
        Self::Params,
    ];

    /// The SDK type name of the context.
    #[must_use]
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::Cell => "Cell",
            Self::Time => "Time",
            Self::FieldCtx => "FieldCtx",
            Self::StepCtx => "StepCtx",
            Self::DrawCtx => "DrawCtx",
            Self::Pointer => "Pointer",
            Self::Rng => "Rng",
            Self::Params => "Params",
        }
    }
}

/// Engine input a context member reads.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Input {
    Cell(ascii_program::opcodes::CellField),
    Time(ascii_program::opcodes::TimeField),
    Pointer(ascii_program::opcodes::PointerField),
}

/// What a context member yields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberValue {
    /// A runtime input of the given type.
    Input(Input, SdkType),
    /// A nested context (`ctx.pointer`).
    Context(Context),
}

/// A property of a context object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SdkMember {
    pub owner: Context,
    pub name: &'static str,
    pub value: MemberValue,
    pub capability: Option<Capability>,
    pub doc: &'static str,
}

impl SdkMember {
    #[must_use]
    pub fn cost(&self) -> CostClass {
        match self.value {
            MemberValue::Input(Input::Cell(_), _) => CostClass::Fixed(Opcode::LdCell.spec().cost),
            MemberValue::Input(Input::Time(_), _) => CostClass::Fixed(Opcode::LdTime.spec().cost),
            MemberValue::Input(Input::Pointer(_), _) => {
                CostClass::Fixed(Opcode::LdPointer.spec().cost)
            }
            MemberValue::Context(_) => CostClass::CompileTime,
        }
    }
}

/// A method of a context object (`t.cycle(period)`, `rng.range(lo, hi)`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SdkMethod {
    pub owner: Context,
    pub name: &'static str,
    pub params: &'static [SdkParam],
    pub ret: SdkType,
    pub lowering: Lowering,
    pub doc: &'static str,
}

impl SdkMethod {
    #[must_use]
    pub fn cost(&self) -> CostClass {
        lowering_cost(self.lowering)
    }
}

/// Declaration builders. They run in the compiler only, over literal data; calling one inside
/// a program is an error.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Declaration {
    DefineScene,
    ParamNumber,
    ParamInt,
    ParamBool,
    ParamColor,
    ParamChoice,
    Field,
    Particles,
    Overlay,
    Builtin,
    Group,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SdkDeclaration {
    pub path: &'static str,
    pub declaration: Declaration,
    /// Accepted option keys of the options object (empty when it takes none).
    pub options: &'static [&'static str],
    pub doc: &'static str,
}

/// Kind of an SDK type name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TypeName {
    Value(SdkType),
    Context(Context),
    /// `CellOut`: the optional outputs of a field program.
    CellOut,
    /// `DrawOut`: `pos` plus the cell outputs of a particle draw.
    DrawOut,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SdkTypeDecl {
    pub name: &'static str,
    pub kind: TypeName,
    pub doc: &'static str,
}

/// Output fields of `CellOut` and their types.
pub const CELL_OUT_FIELDS: &[(&str, SdkType)] = &[
    ("glyph", SdkType::Glyph),
    ("intensity", SdkType::Number),
    ("fg", SdkType::Color),
    ("bg", SdkType::Color),
    ("alpha", SdkType::Number),
];

/// Option keys of the `param.*` builders.
const PARAM_NUMERIC_OPTIONS: &[&str] = &[
    "default",
    "min",
    "max",
    "step",
    "label",
    "group",
    "description",
];
const PARAM_SIMPLE_OPTIONS: &[&str] = &["default", "label", "group", "description"];
const PARAM_CHOICE_OPTIONS: &[&str] = &["default", "options", "label", "group", "description"];

/// Declaration builders.
pub const DECLARATIONS: &[SdkDeclaration] = &[
    SdkDeclaration {
        path: "defineScene",
        declaration: Declaration::DefineScene,
        options: &["id", "seed", "params", "presets", "layers"],
        doc: "Declares the scene: id, optional seed, parameters, presets and layers (bottom to top).",
    },
    SdkDeclaration {
        path: "param.number",
        declaration: Declaration::ParamNumber,
        options: PARAM_NUMERIC_OPTIONS,
        doc: "A Q16.16 number parameter with default, min, max and optional step. Exposed to CSS as `--param-<name>`.",
    },
    SdkDeclaration {
        path: "param.int",
        declaration: Declaration::ParamInt,
        options: PARAM_NUMERIC_OPTIONS,
        doc: "An `int` parameter with default, min, max and optional step. Its `max` bounds loops that compare against it.",
    },
    SdkDeclaration {
        path: "param.bool",
        declaration: Declaration::ParamBool,
        options: PARAM_SIMPLE_OPTIONS,
        doc: "A boolean parameter.",
    },
    SdkDeclaration {
        path: "param.color",
        declaration: Declaration::ParamColor,
        options: PARAM_SIMPLE_OPTIONS,
        doc: "An sRGBA8 colour parameter; the default is a `#rrggbb` or `#rrggbbaa` literal.",
    },
    SdkDeclaration {
        path: "param.choice",
        declaration: Declaration::ParamChoice,
        options: PARAM_CHOICE_OPTIONS,
        doc: "One of a fixed list of identifier options; programs compare it with string literals.",
    },
    SdkDeclaration {
        path: "field",
        declaration: Declaration::Field,
        options: &["class"],
        doc: "`field(id, fn, opts?)`: a per-cell program `(c: Cell, t: Time, p: Params, ctx?: FieldCtx) => CellOut`.",
    },
    SdkDeclaration {
        path: "particles",
        declaration: Declaration::Particles,
        options: &[
            "capacity", "active", "emit", "spawn", "update", "draw", "class",
        ],
        doc: "`particles<State>(id, spec)`: a fixed-capacity pool with spawn, update and draw programs.",
    },
    SdkDeclaration {
        path: "overlay",
        declaration: Declaration::Overlay,
        options: &["class"],
        doc: "`overlay(id, (o) => tree)`: box, text and clock widgets laid out by the CSS flex/grid subset.",
    },
    SdkDeclaration {
        path: "builtin",
        declaration: Declaration::Builtin,
        options: &["class"],
        doc: "`builtin(id, kind, params)`: an existing registry node; parameters are validated by that node's schema.",
    },
    SdkDeclaration {
        path: "group",
        declaration: Declaration::Group,
        options: &["class"],
        doc: "`group(id, layers, opts?)`: a composite subtree that gives CSS a box and a cascade scope.",
    },
];

use SdkType::{Bool, Color, ConstInt, Glyph, Int, Number, Range, StringLiteral, T, Vec2, Vec3};

macro_rules! f {
    ($path:literal, [$($param:expr),*], $generic:expr, $ret:expr, $lowering:expr, $doc:literal) => {
        SdkFunction {
            path: $path,
            params: &[$($param),*],
            generic: $generic,
            ret: $ret,
            lowering: $lowering,
            capability: None,
            doc: $doc,
        }
    };
}

/// Functions callable inside programs.
pub const FUNCTIONS: &[SdkFunction] = &[
    f!(
        "vec2",
        [p("x", Number), p("y", Number)],
        None,
        Vec2,
        Lowering::Builtin(Builtin::Vec2),
        "Builds a 2-vector in world units."
    ),
    f!(
        "vec3",
        [p("x", Number), p("y", Number), p("z", Number)],
        None,
        Vec3,
        Lowering::Builtin(Builtin::Vec3),
        "Builds a 3-vector."
    ),
    f!(
        "int",
        [p("x", Number)],
        None,
        Int,
        Lowering::Builtin(Builtin::ToInt),
        "Converts a number to `int`, rounding half to even and saturating at the i32 range."
    ),
    f!(
        "num",
        [p("x", Int)],
        None,
        Number,
        Lowering::Builtin(Builtin::ToNum),
        "Converts an `int` to a Q16.16 number, saturating at about +/-32768."
    ),
    f!(
        "range",
        [p("n", ConstInt)],
        None,
        Range,
        Lowering::Builtin(Builtin::Range),
        "`for (const i of range(n))` iterates `0..n`; `n` must fold to an integer constant."
    ),
    f!(
        "math.sin",
        [p("x", Number)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::Sin),
        "Sine of `x` radians from the pinned table with integer interpolation."
    ),
    f!(
        "math.cos",
        [p("x", Number)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::Cos),
        "Cosine of `x` radians from the pinned table with integer interpolation."
    ),
    f!(
        "math.atan2",
        [p("y", Number), p("x", Number)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::Atan2),
        "Angle of `(x, y)` in radians in `(-PI, PI]`; `atan2(0, 0)` is 0."
    ),
    f!(
        "math.sqrt",
        [p("x", Number)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::Sqrt),
        "Square root; negative inputs return 0."
    ),
    f!(
        "math.exp",
        [p("x", Number)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::Exp),
        "Natural exponential, saturating at the Q16.16 maximum."
    ),
    f!(
        "math.log",
        [p("x", Number)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::Log),
        "Natural logarithm; inputs <= 0 return the Q16.16 minimum."
    ),
    f!(
        "math.pow",
        [p("x", Number), p("y", Number)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::Pow),
        "`x` to the power `y` through exp/log tables; saturating."
    ),
    f!(
        "math.abs",
        [p("x", T)],
        Some(Generic::Numeric),
        T,
        Lowering::Op(&[Opcode::AbsFx, Opcode::AbsI32]),
        "Absolute value, saturating (`abs(MIN)` is MAX)."
    ),
    f!(
        "math.min",
        [p("a", T), p("b", T)],
        Some(Generic::Numeric),
        T,
        Lowering::Op(&[Opcode::MinFx, Opcode::MinI32]),
        "Smaller of two values."
    ),
    f!(
        "math.max",
        [p("a", T), p("b", T)],
        Some(Generic::Numeric),
        T,
        Lowering::Op(&[Opcode::MaxFx, Opcode::MaxI32]),
        "Larger of two values."
    ),
    f!(
        "math.clamp",
        [p("x", T), p("lo", T), p("hi", T)],
        Some(Generic::Numeric),
        T,
        Lowering::Op(&[Opcode::ClampFx, Opcode::ClampI32]),
        "`x` limited to `[lo, hi]`."
    ),
    f!(
        "math.sign",
        [p("x", T)],
        Some(Generic::Numeric),
        T,
        Lowering::Op(&[Opcode::SignFx, Opcode::SignI32]),
        "-1, 0 or 1."
    ),
    f!(
        "math.floor",
        [p("x", Number)],
        None,
        Number,
        Lowering::Op(&[Opcode::FloorFx]),
        "Largest whole number <= x."
    ),
    f!(
        "math.ceil",
        [p("x", Number)],
        None,
        Number,
        Lowering::Op(&[Opcode::CeilFx]),
        "Smallest whole number >= x, saturating."
    ),
    f!(
        "math.round",
        [p("x", Number)],
        None,
        Number,
        Lowering::Op(&[Opcode::RoundFx]),
        "Nearest whole number, ties to even."
    ),
    f!(
        "math.fract",
        [p("x", Number)],
        None,
        Number,
        Lowering::Op(&[Opcode::FractFx]),
        "Euclidean fractional part in `[0, 1)`."
    ),
    f!(
        "math.mix",
        [p("a", T), p("b", T), p("t", Number)],
        Some(Generic::Mixable),
        T,
        Lowering::Op(&[Opcode::MixFx, Opcode::MixV2, Opcode::MixV3]),
        "Linear interpolation `a + (b - a) * t`, component-wise for vectors."
    ),
    f!(
        "math.step",
        [p("edge", Number), p("x", Number)],
        None,
        Number,
        Lowering::Op(&[Opcode::StepFx]),
        "0 when `x < edge`, else 1."
    ),
    f!(
        "math.smoothstep",
        [p("e0", Number), p("e1", Number), p("x", Number)],
        None,
        Number,
        Lowering::Op(&[Opcode::SmoothstepFx]),
        "Hermite step from 0 at `e0` to 1 at `e1` (either order)."
    ),
    f!(
        "math.dot",
        [p("a", T), p("b", T)],
        Some(Generic::Vector),
        Number,
        Lowering::Op(&[Opcode::DotV2, Opcode::DotV3]),
        "Dot product, saturating."
    ),
    f!(
        "math.length",
        [p("v", T)],
        Some(Generic::Vector),
        Number,
        Lowering::Op(&[Opcode::LengthV2, Opcode::LengthV3]),
        "Euclidean length."
    ),
    f!(
        "math.normalize",
        [p("v", T)],
        Some(Generic::Vector),
        T,
        Lowering::Op(&[Opcode::NormalizeV2, Opcode::NormalizeV3]),
        "Unit vector; the zero vector stays zero."
    ),
    f!(
        "math.rotate2",
        [p("v", Vec2), p("angle", Number)],
        None,
        Vec2,
        Lowering::Op(&[Opcode::Rotate2]),
        "Rotates `v` by `angle` radians (isotropic world units)."
    ),
    f!(
        "noise.value2",
        [p("p", Vec2)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::NoiseValue2),
        "Pinned value noise in `[0, 1]`, seeded from the scene seed and layer id."
    ),
    f!(
        "noise.simplex2",
        [p("p", Vec2)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::NoiseSimplex2),
        "Pinned 2D simplex noise in `[-1, 1]`."
    ),
    f!(
        "noise.simplex3",
        [p("p", Vec3)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::NoiseSimplex3),
        "Pinned 3D simplex noise in `[-1, 1]`."
    ),
    f!(
        "noise.fbm2",
        [p("p", Vec2), p("octaves", ConstInt)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::NoiseFbm2),
        "Fractal value noise; `octaves` is a constant in 1..=6 and the cost is per octave."
    ),
    f!(
        "rand.hash",
        [p("key", Int)],
        None,
        Int,
        Lowering::Intrinsic(Intrinsic::RandHash),
        "SplitMix64 hash of `key` with the layer's derived seed, as a non-negative int."
    ),
    f!(
        "rand.unit",
        [p("key", Int)],
        None,
        Number,
        Lowering::Intrinsic(Intrinsic::RandUnit),
        "Hash of `key` with the layer's derived seed, mapped to `[0, 1)`."
    ),
    f!(
        "color.rgb",
        [p("r", Number), p("g", Number), p("b", Number)],
        None,
        Color,
        Lowering::Intrinsic(Intrinsic::ColorRgb),
        "Opaque sRGB colour from channels in `[0, 1]` (clamped, rounded half to even)."
    ),
    f!(
        "color.rgba",
        [
            p("r", Number),
            p("g", Number),
            p("b", Number),
            p("a", Number)
        ],
        None,
        Color,
        Lowering::Intrinsic(Intrinsic::ColorRgba),
        "sRGBA colour from channels in `[0, 1]`."
    ),
    f!(
        "color.mix",
        [p("a", Color), p("b", Color), p("t", Number)],
        None,
        Color,
        Lowering::Intrinsic(Intrinsic::ColorMixSrgb),
        "Interpolates in gamma-encoded sRGB."
    ),
    f!(
        "color.mixOklab",
        [p("a", Color), p("b", Color), p("t", Number)],
        None,
        Color,
        Lowering::Intrinsic(Intrinsic::ColorMixOklab),
        "Interpolates in Oklab through the pinned tables."
    ),
    f!(
        "color.hex",
        [p("literal", StringLiteral)],
        None,
        Color,
        Lowering::Builtin(Builtin::ColorHex),
        "A `#rrggbb` or `#rrggbbaa` literal, folded at compile time."
    ),
    f!(
        "glyph.ramp",
        [p("intensity", Number)],
        None,
        Glyph,
        Lowering::Intrinsic(Intrinsic::GlyphRamp),
        "Glyph of the layer's `--glyph-ramp` for an intensity in `[0, 1]` (clamped)."
    ),
    f!(
        "css.number",
        [p("name", StringLiteral)],
        None,
        Number,
        Lowering::Builtin(Builtin::CssRead(CssKind::Number)),
        "Computed `<number>` custom property of the layer."
    ),
    f!(
        "css.int",
        [p("name", StringLiteral)],
        None,
        Int,
        Lowering::Builtin(Builtin::CssRead(CssKind::Int)),
        "Computed `<integer>` custom property of the layer."
    ),
    f!(
        "css.length",
        [p("name", StringLiteral)],
        None,
        Number,
        Lowering::Builtin(Builtin::CssRead(CssKind::Length)),
        "Computed `<length>` custom property of the layer, in world units."
    ),
    f!(
        "css.angle",
        [p("name", StringLiteral)],
        None,
        Number,
        Lowering::Builtin(Builtin::CssRead(CssKind::Angle)),
        "Computed `<angle>` custom property of the layer, in radians."
    ),
    f!(
        "css.color",
        [p("name", StringLiteral)],
        None,
        Color,
        Lowering::Builtin(Builtin::CssRead(CssKind::Color)),
        "Computed `<color>` custom property of the layer."
    ),
];

/// Compile-time constants.
pub const CONSTANTS: &[SdkConstant] = &[
    SdkConstant {
        path: "math.PI",
        q16: 205_887,
        doc: "pi rounded half to even in Q16.16.",
    },
    SdkConstant {
        path: "math.TAU",
        q16: 411_775,
        doc: "2 pi rounded half to even in Q16.16.",
    },
];

/// Namespaces whose members are listed in [`FUNCTIONS`], [`CONSTANTS`] or [`DECLARATIONS`].
pub const NAMESPACES: &[&str] = &["math", "noise", "rand", "color", "glyph", "css", "param"];

use ascii_program::opcodes::{CellField, PointerField, TimeField};

macro_rules! m {
    ($owner:ident, $name:literal, $value:expr, $doc:literal) => {
        SdkMember {
            owner: Context::$owner,
            name: $name,
            value: $value,
            capability: None,
            doc: $doc,
        }
    };
    ($owner:ident, $name:literal, $value:expr, $cap:expr, $doc:literal) => {
        SdkMember {
            owner: Context::$owner,
            name: $name,
            value: $value,
            capability: Some($cap),
            doc: $doc,
        }
    };
}

const fn cell(field: CellField, ty: SdkType) -> MemberValue {
    MemberValue::Input(Input::Cell(field), ty)
}
const fn time(field: TimeField, ty: SdkType) -> MemberValue {
    MemberValue::Input(Input::Time(field), ty)
}
const fn pointer(field: PointerField, ty: SdkType) -> MemberValue {
    MemberValue::Input(Input::Pointer(field), ty)
}

/// Context members.
pub const MEMBERS: &[SdkMember] = &[
    m!(
        Cell,
        "pos",
        cell(CellField::Pos, Vec2),
        "World position: isotropic, origin at the layer centre, y down; under `contain`, [-1, 1] spans the shorter side."
    ),
    m!(
        Cell,
        "uv",
        cell(CellField::Uv, Vec2),
        "Position in [0, 1) across the layer box."
    ),
    m!(Cell, "col", cell(CellField::Col, Int), "Cell column."),
    m!(Cell, "row", cell(CellField::Row, Int), "Cell row."),
    m!(
        Cell,
        "cols",
        cell(CellField::Cols, Int),
        "Grid width in cells."
    ),
    m!(
        Cell,
        "rows",
        cell(CellField::Rows, Int),
        "Grid height in cells."
    ),
    m!(
        Cell,
        "px",
        cell(CellField::Px, Vec2),
        "Cell centre in physical pixels of the viewport."
    ),
    m!(
        Time,
        "tick",
        time(TimeField::Tick, Int),
        "Fixed-step tick counter."
    ),
    m!(
        Time,
        "dt",
        time(TimeField::Dt, Number),
        "Fixed step in seconds."
    ),
    m!(
        Time,
        "seconds",
        time(TimeField::Seconds, Number),
        "Scene time in seconds; wraps at 16,384 s."
    ),
    m!(
        FieldCtx,
        "tick",
        time(TimeField::Tick, Int),
        "Fixed-step tick counter."
    ),
    m!(
        FieldCtx,
        "dt",
        time(TimeField::Dt, Number),
        "Fixed step in seconds."
    ),
    m!(
        FieldCtx,
        "seconds",
        time(TimeField::Seconds, Number),
        "Scene time in seconds; wraps at 16,384 s."
    ),
    m!(
        FieldCtx,
        "pointer",
        MemberValue::Context(Context::Pointer),
        "Consent-gated pointer input."
    ),
    m!(
        StepCtx,
        "tick",
        time(TimeField::Tick, Int),
        "Fixed-step tick counter."
    ),
    m!(
        StepCtx,
        "dt",
        time(TimeField::Dt, Number),
        "Fixed step in seconds."
    ),
    m!(
        StepCtx,
        "seconds",
        time(TimeField::Seconds, Number),
        "Scene time in seconds; wraps at 16,384 s."
    ),
    m!(
        StepCtx,
        "pointer",
        MemberValue::Context(Context::Pointer),
        "Consent-gated pointer input."
    ),
    m!(
        DrawCtx,
        "tick",
        time(TimeField::Tick, Int),
        "Fixed-step tick counter."
    ),
    m!(
        DrawCtx,
        "dt",
        time(TimeField::Dt, Number),
        "Fixed step in seconds."
    ),
    m!(
        DrawCtx,
        "seconds",
        time(TimeField::Seconds, Number),
        "Scene time in seconds; wraps at 16,384 s."
    ),
    m!(
        DrawCtx,
        "pointer",
        MemberValue::Context(Context::Pointer),
        "Consent-gated pointer input."
    ),
    m!(
        Pointer,
        "x",
        pointer(PointerField::X, Number),
        Capability::Pointer,
        "Pointer x in world units; 0 without consent."
    ),
    m!(
        Pointer,
        "y",
        pointer(PointerField::Y, Number),
        Capability::Pointer,
        "Pointer y in world units; 0 without consent."
    ),
    m!(
        Pointer,
        "pos",
        pointer(PointerField::Pos, Vec2),
        Capability::Pointer,
        "Pointer position in world units; zero without consent."
    ),
    m!(
        Pointer,
        "active",
        pointer(PointerField::Active, Bool),
        Capability::Pointer,
        "Whether the pointer is over the layer; false without consent."
    ),
    m!(
        Pointer,
        "down",
        pointer(PointerField::Down, Bool),
        Capability::Pointer,
        "Whether the primary button is down; false without consent."
    ),
];

/// Context methods.
pub const METHODS: &[SdkMethod] = &[
    SdkMethod {
        owner: Context::Time,
        name: "cycle",
        params: &[p("period", Number)],
        ret: Number,
        lowering: Lowering::Builtin(Builtin::Cycle),
        doc: "Exact phase in [0, 1) of a cycle of `period` seconds; the recommended way to animate.",
    },
    SdkMethod {
        owner: Context::FieldCtx,
        name: "cycle",
        params: &[p("period", Number)],
        ret: Number,
        lowering: Lowering::Builtin(Builtin::Cycle),
        doc: "Exact phase in [0, 1) of a cycle of `period` seconds.",
    },
    SdkMethod {
        owner: Context::StepCtx,
        name: "cycle",
        params: &[p("period", Number)],
        ret: Number,
        lowering: Lowering::Builtin(Builtin::Cycle),
        doc: "Exact phase in [0, 1) of a cycle of `period` seconds.",
    },
    SdkMethod {
        owner: Context::DrawCtx,
        name: "cycle",
        params: &[p("period", Number)],
        ret: Number,
        lowering: Lowering::Builtin(Builtin::Cycle),
        doc: "Exact phase in [0, 1) of a cycle of `period` seconds.",
    },
    SdkMethod {
        owner: Context::Rng,
        name: "unit",
        params: &[],
        ret: Number,
        lowering: Lowering::Builtin(Builtin::RngUnit),
        doc: "Next value in [0, 1) of the slot's stream (scene seed, layer id and slot).",
    },
    SdkMethod {
        owner: Context::Rng,
        name: "range",
        params: &[p("lo", Number), p("hi", Number)],
        ret: Number,
        lowering: Lowering::Builtin(Builtin::RngRange),
        doc: "Next value in [lo, hi) of the slot's stream.",
    },
];

/// Type names. They resolve when imported, and also as ambient SDK types, as the SDK
/// declarations make them global.
pub const TYPES: &[SdkTypeDecl] = &[
    SdkTypeDecl {
        name: "int",
        kind: TypeName::Value(Int),
        doc: "Branded i32 for ticks, indices and counters.",
    },
    SdkTypeDecl {
        name: "vec2",
        kind: TypeName::Value(Vec2),
        doc: "2-vector of Q16.16 numbers.",
    },
    SdkTypeDecl {
        name: "vec3",
        kind: TypeName::Value(Vec3),
        doc: "3-vector of Q16.16 numbers.",
    },
    SdkTypeDecl {
        name: "Color",
        kind: TypeName::Value(Color),
        doc: "sRGBA8 colour.",
    },
    SdkTypeDecl {
        name: "Glyph",
        kind: TypeName::Value(Glyph),
        doc: "Glyph index into the layer's ramp.",
    },
    SdkTypeDecl {
        name: "Cell",
        kind: TypeName::Context(Context::Cell),
        doc: "Per-cell inputs of a field program.",
    },
    SdkTypeDecl {
        name: "Time",
        kind: TypeName::Context(Context::Time),
        doc: "Fixed-step scene time.",
    },
    SdkTypeDecl {
        name: "FieldCtx",
        kind: TypeName::Context(Context::FieldCtx),
        doc: "Time and pointer inputs of a field program.",
    },
    SdkTypeDecl {
        name: "StepCtx",
        kind: TypeName::Context(Context::StepCtx),
        doc: "Inputs of a particle update.",
    },
    SdkTypeDecl {
        name: "DrawCtx",
        kind: TypeName::Context(Context::DrawCtx),
        doc: "Inputs of a particle draw.",
    },
    SdkTypeDecl {
        name: "Pointer",
        kind: TypeName::Context(Context::Pointer),
        doc: "Consent-gated pointer input.",
    },
    SdkTypeDecl {
        name: "Rng",
        kind: TypeName::Context(Context::Rng),
        doc: "The slot's seeded stream.",
    },
    SdkTypeDecl {
        name: "Params",
        kind: TypeName::Context(Context::Params),
        doc: "Author parameters: `Params<typeof params>`.",
    },
    SdkTypeDecl {
        name: "CellOut",
        kind: TypeName::CellOut,
        doc: "Optional outputs of a cell: glyph, intensity, fg, bg, alpha.",
    },
    SdkTypeDecl {
        name: "DrawOut",
        kind: TypeName::DrawOut,
        doc: "`pos` plus the optional cell outputs of a particle draw.",
    },
];

/// Globals that are rejected with SDK-TS002, with the SDK replacement to suggest.
pub const FORBIDDEN_GLOBALS: &[(&str, &str)] = &[
    ("Math", "use `math` from \"@asciiwall/sdk\""),
    (
        "Date",
        "use the fixed-step scene time `t.seconds` or `t.cycle(period)`",
    ),
    ("performance", "use the fixed-step scene time `t.seconds`"),
    ("globalThis", "programs have no global object"),
    ("window", "programs have no global object"),
    ("self", "programs have no global object"),
    ("global", "programs have no global object"),
    ("document", "programs have no DOM"),
    ("navigator", "programs have no host access"),
    ("process", "programs have no process access"),
    (
        "console",
        "programs cannot log; use `asciiwall dev` diagnostics",
    ),
    ("JSON", "strings are not data in programs"),
    ("setTimeout", "use the fixed-step scene time"),
    ("setInterval", "use the fixed-step scene time"),
    ("setImmediate", "use the fixed-step scene time"),
    ("clearTimeout", "use the fixed-step scene time"),
    ("clearInterval", "use the fixed-step scene time"),
    ("requestAnimationFrame", "use the fixed-step scene time"),
    ("queueMicrotask", "programs have no scheduling"),
    ("fetch", "programs have no I/O"),
    ("XMLHttpRequest", "programs have no I/O"),
    ("WebSocket", "programs have no I/O"),
    ("crypto", "use `rand` or `rng` streams"),
    ("Reflect", "programs have no reflection"),
    ("Proxy", "programs have no reflection"),
    ("Symbol", "programs have no reflection"),
    ("Object", "use records of fixed shape"),
    ("Array", "use fixed-length tuples"),
    ("Number", "use `int()` and `num()`"),
    ("String", "strings are not data in programs"),
    ("Boolean", "use comparisons"),
    ("Intl", "strings are not data in programs"),
    ("Atomics", "programs have no shared memory"),
    ("SharedArrayBuffer", "programs have no shared memory"),
    ("WebAssembly", "packages never contain executable code"),
    ("Worker", "programs have no threads"),
    ("parseInt", "use `int()`"),
    ("parseFloat", "strings are not data in programs"),
    ("isNaN", "Q16.16 numbers are never NaN"),
    ("isFinite", "Q16.16 numbers are always finite"),
    ("NaN", "Q16.16 numbers are never NaN"),
    ("Infinity", "Q16.16 numbers saturate at about +/-32768"),
    ("undefined", "use explicit values"),
    ("arguments", "use named parameters"),
    ("structuredClone", "use record spread"),
    ("Promise", "programs have no scheduling"),
];

/// Globals that load or run code (SDK-TS003 or SDK-TS001).
pub const CODE_GLOBALS: &[&str] = &["eval", "Function"];

#[must_use]
pub fn function(path: &str) -> Option<&'static SdkFunction> {
    FUNCTIONS.iter().find(|function| function.path == path)
}

#[must_use]
pub fn constant(path: &str) -> Option<&'static SdkConstant> {
    CONSTANTS.iter().find(|constant| constant.path == path)
}

#[must_use]
pub fn declaration(path: &str) -> Option<&'static SdkDeclaration> {
    DECLARATIONS
        .iter()
        .find(|declaration| declaration.path == path)
}

#[must_use]
pub fn member(owner: Context, name: &str) -> Option<&'static SdkMember> {
    MEMBERS
        .iter()
        .find(|member| member.owner == owner && member.name == name)
}

#[must_use]
pub fn method(owner: Context, name: &str) -> Option<&'static SdkMethod> {
    METHODS
        .iter()
        .find(|method| method.owner == owner && method.name == name)
}

#[must_use]
pub fn type_decl(name: &str) -> Option<&'static SdkTypeDecl> {
    TYPES.iter().find(|ty| ty.name == name)
}

/// Whether `name` is a top-level export of the SDK module (value or type).
#[must_use]
pub fn is_export(name: &str) -> bool {
    NAMESPACES.contains(&name)
        || FUNCTIONS
            .iter()
            .any(|function| !function.path.contains('.') && function.path == name)
        || DECLARATIONS
            .iter()
            .any(|declaration| !declaration.path.contains('.') && declaration.path == name)
        || type_decl(name).is_some()
}

/// Members of a namespace (for "did you mean" help and the generated declarations).
#[must_use]
pub fn namespace_members(namespace: &str) -> Vec<&'static str> {
    let prefix_len = namespace.len() + 1;
    let matches = |path: &'static str| {
        (path.len() > prefix_len
            && path.starts_with(namespace)
            && path.as_bytes()[namespace.len()] == b'.')
            .then(|| &path[prefix_len..])
    };
    let mut names: Vec<&'static str> = FUNCTIONS
        .iter()
        .filter_map(|function| matches(function.path))
        .chain(
            CONSTANTS
                .iter()
                .filter_map(|constant| matches(constant.path)),
        )
        .chain(
            DECLARATIONS
                .iter()
                .filter_map(|declaration| matches(declaration.path)),
        )
        .collect();
    names.sort_unstable();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn paths_are_unique_and_namespaced_paths_have_a_namespace() {
        let mut seen = BTreeSet::new();
        for path in FUNCTIONS
            .iter()
            .map(|f| f.path)
            .chain(CONSTANTS.iter().map(|c| c.path))
            .chain(DECLARATIONS.iter().map(|d| d.path))
        {
            assert!(seen.insert(path), "duplicate SDK path {path}");
            if let Some((namespace, _)) = path.split_once('.') {
                assert!(NAMESPACES.contains(&namespace), "{path}");
            }
        }
        let mut members = BTreeSet::new();
        for member in MEMBERS {
            assert!(members.insert((member.owner.type_name(), member.name)));
        }
        for method in METHODS {
            assert!(members.insert((method.owner.type_name(), method.name)));
        }
        let mut types = BTreeSet::new();
        for ty in TYPES {
            assert!(types.insert(ty.name));
        }
        for context in Context::ALL {
            assert!(type_decl(context.type_name()).is_some());
        }
    }

    #[test]
    fn generic_opcodes_match_their_instantiations() {
        for function in FUNCTIONS {
            if let (Lowering::Op(ops), Some(generic)) = (function.lowering, function.generic) {
                assert_eq!(ops.len(), generic.members().len(), "{}", function.path);
                assert!(function.params.iter().any(|param| param.ty == T));
            }
            if function.generic.is_none() {
                assert!(
                    function.params.iter().all(|param| param.ty != T) && function.ret != T,
                    "{}",
                    function.path
                );
            }
            if let Lowering::Intrinsic(intrinsic) = function.lowering {
                // Every runtime argument of the intrinsic is a parameter of the SDK function.
                assert_eq!(
                    intrinsic.spec().args.len(),
                    function.params.len(),
                    "{}",
                    function.path
                );
            }
        }
        let min = function("math.min").unwrap();
        assert_eq!(min.opcode_for(Some(Int)), Some(Opcode::MinI32));
        assert_eq!(min.opcode_for(Some(Number)), Some(Opcode::MinFx));
        assert_eq!(min.opcode_for(Some(Vec2)), None);
        assert_eq!(
            function("math.floor").unwrap().opcode_for(None),
            Some(Opcode::FloorFx)
        );
    }

    #[test]
    fn costs_come_from_the_shared_tables() {
        assert_eq!(function("math.sin").unwrap().cost(), CostClass::Fixed(4));
        assert_eq!(
            function("noise.fbm2").unwrap().cost(),
            CostClass::PerOctave(16)
        );
        assert_eq!(
            function("noise.simplex3").unwrap().cost(),
            CostClass::Fixed(64)
        );
        assert_eq!(
            function("color.hex").unwrap().cost(),
            CostClass::CompileTime
        );
        assert_eq!(function("css.number").unwrap().cost(), CostClass::Fixed(1));
        assert_eq!(
            member(Context::Pointer, "x").unwrap().capability,
            Some(Capability::Pointer)
        );
        assert_eq!(
            member(Context::Cell, "pos").unwrap().cost(),
            CostClass::Fixed(1)
        );
        assert_eq!(
            method(Context::Time, "cycle").unwrap().cost(),
            CostClass::Fixed(2)
        );
    }

    #[test]
    fn constants_are_round_half_even_q16() {
        let pi = (std::f64::consts::PI * 65_536.0).round() as i32;
        assert_eq!(constant("math.PI").unwrap().q16, pi);
        let tau = (std::f64::consts::TAU * 65_536.0).round() as i32;
        assert_eq!(constant("math.TAU").unwrap().q16, tau);
    }

    #[test]
    fn exports_and_signatures() {
        for name in [
            "defineScene",
            "param",
            "math",
            "vec2",
            "range",
            "int",
            "Cell",
            "Rng",
        ] {
            assert!(is_export(name), "{name}");
        }
        for name in ["Math", "sin", "require", "fs"] {
            assert!(!is_export(name), "{name}");
        }
        assert_eq!(
            function("math.mix").unwrap().signature(),
            "mix<T extends number | vec2 | vec3>(a: T, b: T, t: number): T"
        );
        assert!(namespace_members("math").contains(&"PI"));
        assert!(namespace_members("param").contains(&"number"));
    }
}
