//! The closed, versioned opcode and intrinsic tables of IR version 1, as data.
//!
//! Each op is encoded in JSON as `[mnemonic, operands...]`. The tables fix, per mnemonic, the
//! operand kinds, the work-unit cost and the program roles that may use it. Semantics (types,
//! arithmetic, saturation) are attached by the SDK-002 verifier and VM; this module only says
//! what is structurally allowed, so package content can select engine operations but never
//! introduce one.

/// IR version of these tables. A new opcode, intrinsic, table entry or semantic change creates
/// IR version 2 behind a new engine feature.
pub const IR_VERSION: u32 = 1;

/// Program role. It fixes the inputs a program may load and the outputs it may store.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Role {
    /// Pure per-cell function of a `program-field` node.
    Field,
    /// Initialises one particle slot of a `particle-system` node.
    ParticleSpawn,
    /// Advances one particle; may recycle the slot.
    ParticleUpdate,
    /// Projects one particle to a position and cell output.
    ParticleDraw,
}

impl Role {
    pub const ALL: [Self; 4] = [
        Self::Field,
        Self::ParticleSpawn,
        Self::ParticleUpdate,
        Self::ParticleDraw,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Field => "field",
            Self::ParticleSpawn => "particle-spawn",
            Self::ParticleUpdate => "particle-update",
            Self::ParticleDraw => "particle-draw",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.key() == text)
    }

    const fn bit(self) -> u8 {
        match self {
            Self::Field => 1,
            Self::ParticleSpawn => 2,
            Self::ParticleUpdate => 4,
            Self::ParticleDraw => 8,
        }
    }
}

/// Set of roles allowed to use an op.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RoleSet(u8);

impl RoleSet {
    pub const ALL: Self = Self(15);
    pub const FIELD: Self = Self(1);
    pub const SPAWN: Self = Self(2);
    pub const UPDATE: Self = Self(4);
    pub const DRAW: Self = Self(8);
    pub const FIELD_DRAW: Self = Self(1 | 8);
    pub const SPAWN_UPDATE: Self = Self(2 | 4);
    pub const UPDATE_DRAW: Self = Self(4 | 8);
    pub const PARTICLES: Self = Self(2 | 4 | 8);

    #[must_use]
    pub const fn contains(self, role: Role) -> bool {
        self.0 & role.bit() != 0
    }
}

/// Declared register type. Registers are zero-initialised per invocation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RegType {
    /// Q16.16 fixed point in an `i32`.
    Fx,
    /// Exact `i32` (ticks, indices, counters, glyph indices).
    I32,
    Bool,
    Vec2,
    Vec3,
    /// sRGBA8.
    Color,
}

impl RegType {
    pub const ALL: [Self; 6] = [
        Self::Fx,
        Self::I32,
        Self::Bool,
        Self::Vec2,
        Self::Vec3,
        Self::Color,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Fx => "fx",
            Self::I32 => "i32",
            Self::Bool => "bool",
            Self::Vec2 => "vec2",
            Self::Vec3 => "vec3",
            Self::Color => "color",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|ty| ty.key() == text)
    }
}

/// Coarse grouping of ops, for documentation and diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpClass {
    Load,
    Arithmetic,
    Compare,
    Logic,
    Convert,
    Vector,
    Intrinsic,
    Output,
    Control,
}

/// Kind of one operand position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperandKind {
    /// Register written by the op (an index into `regs`).
    Dst,
    /// Register read by the op (an index into `regs`).
    Src,
    /// Index into the constant pool.
    Const,
    /// Constant loop trip count, `1..=MAX_TRIP_PRODUCT`.
    Trip,
    /// Declared author parameter id.
    Param,
    /// Declared custom property name (`--name`).
    Var,
    /// Particle state field of every node that runs the program.
    State,
    /// Cell input selector.
    CellField,
    /// Time input selector.
    TimeField,
    /// Pointer input selector (capability-gated by the verifier).
    PointerField,
    /// Cell output selector.
    OutField,
    /// Intrinsic name; the intrinsic's own argument kinds follow.
    Intrinsic,
    /// Constant `noise.fbm2` octave count, `1..=MAX_FBM_OCTAVES`.
    Octaves,
}

macro_rules! selectors {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $key:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            #[must_use]
            pub const fn key(self) -> &'static str {
                match self { $(Self::$variant => $key),+ }
            }

            #[must_use]
            pub fn parse(text: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.key() == text)
            }
        }
    };
}

selectors!(
    /// `ld.cell` inputs: MON-004 world position, layer uv, integer cell coordinates, grid size
    /// and the cell centre in physical pixels.
    CellField {
        Pos = "pos",
        Uv = "uv",
        Col = "col",
        Row = "row",
        Cols = "cols",
        Rows = "rows",
        Px = "px",
    }
);

selectors!(
    /// `ld.time` inputs of the fixed-step scene clock (`ld.cycle` gives exact phases).
    TimeField {
        Tick = "tick",
        Dt = "dt",
        Seconds = "seconds",
    }
);

selectors!(
    /// `ld.pointer` inputs; zero and inactive without the consented pointer capability.
    PointerField {
        Pos = "pos",
        X = "x",
        Y = "y",
        Active = "active",
        Down = "down",
    }
);

selectors!(
    /// `st.out` outputs of a cell.
    OutField {
        Glyph = "glyph",
        Intensity = "intensity",
        Fg = "fg",
        Bg = "bg",
        Alpha = "alpha",
    }
);

/// One row of the opcode table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpcodeSpec {
    pub opcode: Opcode,
    pub mnemonic: &'static str,
    pub class: OpClass,
    /// Fixed operand kinds. For `call` these are followed by the intrinsic's arguments.
    pub operands: &'static [OperandKind],
    /// Work units per execution (for `call`, the intrinsic's cost is added).
    pub cost: u16,
    pub roles: RoleSet,
}

macro_rules! opcodes {
    ($($variant:ident = $mnemonic:literal, $class:ident, [$($operand:ident),*], $cost:literal, $roles:ident;)+) => {
        /// Closed opcode set of IR version 1.
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum Opcode { $($variant),+ }

        /// The opcode table, in [`Opcode`] declaration order.
        pub const OPCODES: &[OpcodeSpec] = &[$(OpcodeSpec {
            opcode: Opcode::$variant,
            mnemonic: $mnemonic,
            class: OpClass::$class,
            operands: &[$(OperandKind::$operand),*],
            cost: $cost,
            roles: RoleSet::$roles,
        }),+];
    };
}

opcodes! {
    // Loads.
    LdConst = "ld.const", Load, [Dst, Const], 1, ALL;
    LdParam = "ld.param", Load, [Dst, Param], 1, ALL;
    LdVar = "ld.var", Load, [Dst, Var], 1, ALL;
    LdCell = "ld.cell", Load, [Dst, CellField], 1, FIELD;
    LdTime = "ld.time", Load, [Dst, TimeField], 1, ALL;
    LdCycle = "ld.cycle", Load, [Dst, Src], 2, ALL;
    LdPointer = "ld.pointer", Load, [Dst, PointerField], 1, ALL;
    LdState = "ld.state", Load, [Dst, State], 1, UPDATE_DRAW;
    LdSlot = "ld.slot", Load, [Dst], 1, PARTICLES;
    Mov = "mov", Load, [Dst, Src], 1, ALL;
    // Fixed-point arithmetic.
    AddFx = "add.fx", Arithmetic, [Dst, Src, Src], 1, ALL;
    SubFx = "sub.fx", Arithmetic, [Dst, Src, Src], 1, ALL;
    MulFx = "mul.fx", Arithmetic, [Dst, Src, Src], 1, ALL;
    DivFx = "div.fx", Arithmetic, [Dst, Src, Src], 2, ALL;
    ModFx = "mod.fx", Arithmetic, [Dst, Src, Src], 2, ALL;
    MinFx = "min.fx", Arithmetic, [Dst, Src, Src], 1, ALL;
    MaxFx = "max.fx", Arithmetic, [Dst, Src, Src], 1, ALL;
    NegFx = "neg.fx", Arithmetic, [Dst, Src], 1, ALL;
    AbsFx = "abs.fx", Arithmetic, [Dst, Src], 1, ALL;
    FloorFx = "floor.fx", Arithmetic, [Dst, Src], 1, ALL;
    CeilFx = "ceil.fx", Arithmetic, [Dst, Src], 1, ALL;
    RoundFx = "round.fx", Arithmetic, [Dst, Src], 1, ALL;
    FractFx = "fract.fx", Arithmetic, [Dst, Src], 1, ALL;
    SignFx = "sign.fx", Arithmetic, [Dst, Src], 1, ALL;
    ClampFx = "clamp.fx", Arithmetic, [Dst, Src, Src, Src], 1, ALL;
    MixFx = "mix.fx", Arithmetic, [Dst, Src, Src, Src], 2, ALL;
    StepFx = "step.fx", Arithmetic, [Dst, Src, Src], 1, ALL;
    SmoothstepFx = "smoothstep.fx", Arithmetic, [Dst, Src, Src, Src], 4, ALL;
    // Integer arithmetic.
    AddI32 = "add.i32", Arithmetic, [Dst, Src, Src], 1, ALL;
    SubI32 = "sub.i32", Arithmetic, [Dst, Src, Src], 1, ALL;
    MulI32 = "mul.i32", Arithmetic, [Dst, Src, Src], 1, ALL;
    DivI32 = "div.i32", Arithmetic, [Dst, Src, Src], 2, ALL;
    ModI32 = "mod.i32", Arithmetic, [Dst, Src, Src], 2, ALL;
    MinI32 = "min.i32", Arithmetic, [Dst, Src, Src], 1, ALL;
    MaxI32 = "max.i32", Arithmetic, [Dst, Src, Src], 1, ALL;
    NegI32 = "neg.i32", Arithmetic, [Dst, Src], 1, ALL;
    AbsI32 = "abs.i32", Arithmetic, [Dst, Src], 1, ALL;
    SignI32 = "sign.i32", Arithmetic, [Dst, Src], 1, ALL;
    ClampI32 = "clamp.i32", Arithmetic, [Dst, Src, Src, Src], 1, ALL;
    // Component-wise vector arithmetic.
    AddV2 = "add.v2", Arithmetic, [Dst, Src, Src], 2, ALL;
    SubV2 = "sub.v2", Arithmetic, [Dst, Src, Src], 2, ALL;
    MulV2 = "mul.v2", Arithmetic, [Dst, Src, Src], 2, ALL;
    ScaleV2 = "scale.v2", Arithmetic, [Dst, Src, Src], 2, ALL;
    MixV2 = "mix.v2", Arithmetic, [Dst, Src, Src, Src], 4, ALL;
    AddV3 = "add.v3", Arithmetic, [Dst, Src, Src], 3, ALL;
    SubV3 = "sub.v3", Arithmetic, [Dst, Src, Src], 3, ALL;
    MulV3 = "mul.v3", Arithmetic, [Dst, Src, Src], 3, ALL;
    ScaleV3 = "scale.v3", Arithmetic, [Dst, Src, Src], 3, ALL;
    MixV3 = "mix.v3", Arithmetic, [Dst, Src, Src, Src], 6, ALL;
    // Comparisons produce `bool`.
    EqFx = "eq.fx", Compare, [Dst, Src, Src], 1, ALL;
    NeFx = "ne.fx", Compare, [Dst, Src, Src], 1, ALL;
    LtFx = "lt.fx", Compare, [Dst, Src, Src], 1, ALL;
    LeFx = "le.fx", Compare, [Dst, Src, Src], 1, ALL;
    GtFx = "gt.fx", Compare, [Dst, Src, Src], 1, ALL;
    GeFx = "ge.fx", Compare, [Dst, Src, Src], 1, ALL;
    EqI32 = "eq.i32", Compare, [Dst, Src, Src], 1, ALL;
    NeI32 = "ne.i32", Compare, [Dst, Src, Src], 1, ALL;
    LtI32 = "lt.i32", Compare, [Dst, Src, Src], 1, ALL;
    LeI32 = "le.i32", Compare, [Dst, Src, Src], 1, ALL;
    GtI32 = "gt.i32", Compare, [Dst, Src, Src], 1, ALL;
    GeI32 = "ge.i32", Compare, [Dst, Src, Src], 1, ALL;
    // Logic.
    And = "and", Logic, [Dst, Src, Src], 1, ALL;
    Or = "or", Logic, [Dst, Src, Src], 1, ALL;
    Not = "not", Logic, [Dst, Src], 1, ALL;
    Select = "select", Logic, [Dst, Src, Src, Src], 1, ALL;
    // Conversions (round-half-even, saturating).
    I2Fx = "i2fx", Convert, [Dst, Src], 1, ALL;
    Fx2I = "fx2i", Convert, [Dst, Src], 1, ALL;
    // Vectors.
    Vec2 = "vec2", Vector, [Dst, Src, Src], 1, ALL;
    Vec3 = "vec3", Vector, [Dst, Src, Src, Src], 1, ALL;
    X = "x", Vector, [Dst, Src], 1, ALL;
    Y = "y", Vector, [Dst, Src], 1, ALL;
    Z = "z", Vector, [Dst, Src], 1, ALL;
    DotV2 = "dot.v2", Vector, [Dst, Src, Src], 2, ALL;
    DotV3 = "dot.v3", Vector, [Dst, Src, Src], 3, ALL;
    LengthV2 = "length.v2", Vector, [Dst, Src], 4, ALL;
    LengthV3 = "length.v3", Vector, [Dst, Src], 4, ALL;
    NormalizeV2 = "normalize.v2", Vector, [Dst, Src], 6, ALL;
    NormalizeV3 = "normalize.v3", Vector, [Dst, Src], 6, ALL;
    Rotate2 = "rotate2", Vector, [Dst, Src, Src], 8, ALL;
    // Intrinsic call with a closed name.
    Call = "call", Intrinsic, [Dst, Intrinsic], 0, ALL;
    // Outputs.
    StOut = "st.out", Output, [OutField, Src], 1, FIELD_DRAW;
    StState = "st.state", Output, [State, Src], 1, SPAWN_UPDATE;
    StPos = "st.pos", Output, [Src], 1, DRAW;
    Recycle = "recycle", Output, [], 1, UPDATE;
    // Structured control flow.
    If = "if", Control, [Src], 1, ALL;
    Else = "else", Control, [], 0, ALL;
    End = "end", Control, [], 0, ALL;
    Loop = "loop", Control, [Trip, Dst], 1, ALL;
    BreakIf = "break_if", Control, [Src], 1, ALL;
    ContinueIf = "continue_if", Control, [Src], 1, ALL;
}

impl Opcode {
    /// The table row of this opcode.
    #[must_use]
    pub fn spec(self) -> &'static OpcodeSpec {
        &OPCODES[self as usize]
    }

    #[must_use]
    pub fn mnemonic(self) -> &'static str {
        self.spec().mnemonic
    }

    /// Looks a mnemonic up in the closed table.
    #[must_use]
    pub fn parse(mnemonic: &str) -> Option<Self> {
        OPCODES
            .iter()
            .find(|spec| spec.mnemonic == mnemonic)
            .map(|spec| spec.opcode)
    }
}

/// Kind of one intrinsic argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArgKind {
    /// A source register.
    Src,
    /// A constant octave count (`noise.fbm2`).
    Octaves,
}

/// One row of the intrinsic table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntrinsicSpec {
    pub intrinsic: Intrinsic,
    pub name: &'static str,
    pub args: &'static [ArgKind],
    /// Work units per call; for `noise.fbm2` per octave.
    pub cost: u16,
    pub cost_per_octave: bool,
}

macro_rules! intrinsics {
    ($($variant:ident = $name:literal, [$($arg:ident),*], $cost:literal, $per_octave:literal;)+) => {
        /// Closed intrinsic set of IR version 1.
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum Intrinsic { $($variant),+ }

        /// The intrinsic table, in [`Intrinsic`] declaration order.
        pub const INTRINSICS: &[IntrinsicSpec] = &[$(IntrinsicSpec {
            intrinsic: Intrinsic::$variant,
            name: $name,
            args: &[$(ArgKind::$arg),*],
            cost: $cost,
            cost_per_octave: $per_octave,
        }),+];
    };
}

intrinsics! {
    Sin = "sin", [Src], 4, false;
    Cos = "cos", [Src], 4, false;
    Atan2 = "atan2", [Src, Src], 4, false;
    Sqrt = "sqrt", [Src], 4, false;
    Exp = "exp", [Src], 4, false;
    Log = "log", [Src], 4, false;
    Pow = "pow", [Src, Src], 8, false;
    NoiseValue2 = "noise.value2", [Src], 16, false;
    NoiseSimplex2 = "noise.simplex2", [Src], 32, false;
    NoiseSimplex3 = "noise.simplex3", [Src], 64, false;
    NoiseFbm2 = "noise.fbm2", [Src, Octaves], 16, true;
    RandHash = "rand.hash", [Src], 2, false;
    RandUnit = "rand.unit", [Src], 2, false;
    RandRange = "rand.range", [Src, Src], 2, false;
    ColorRgb = "color.rgb", [Src, Src, Src], 2, false;
    ColorRgba = "color.rgba", [Src, Src, Src, Src], 2, false;
    ColorMixSrgb = "color.mix.srgb", [Src, Src, Src], 4, false;
    ColorMixOklab = "color.mix.oklab", [Src, Src, Src], 16, false;
    GlyphRamp = "glyph.ramp", [Src], 2, false;
}

impl Intrinsic {
    #[must_use]
    pub fn spec(self) -> &'static IntrinsicSpec {
        &INTRINSICS[self as usize]
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        self.spec().name
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        INTRINSICS
            .iter()
            .find(|spec| spec.name == name)
            .map(|spec| spec.intrinsic)
    }
}

/// Largest number of operands any op can carry (`call`, a destination, the name and up to
/// four arguments).
pub const MAX_OPERANDS: usize = 6;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn tables_are_indexed_by_their_enums_and_names_are_unique() {
        for (index, spec) in OPCODES.iter().enumerate() {
            assert_eq!(spec.opcode as usize, index, "{}", spec.mnemonic);
            assert_eq!(Opcode::parse(spec.mnemonic), Some(spec.opcode));
            assert!(spec.operands.len() <= MAX_OPERANDS);
        }
        let mnemonics: BTreeSet<_> = OPCODES.iter().map(|spec| spec.mnemonic).collect();
        assert_eq!(mnemonics.len(), OPCODES.len());
        for (index, spec) in INTRINSICS.iter().enumerate() {
            assert_eq!(spec.intrinsic as usize, index, "{}", spec.name);
            assert_eq!(Intrinsic::parse(spec.name), Some(spec.intrinsic));
            assert!(2 + spec.args.len() <= MAX_OPERANDS, "{}", spec.name);
            assert!(spec.cost > 0);
        }
        let names: BTreeSet<_> = INTRINSICS.iter().map(|spec| spec.name).collect();
        assert_eq!(names.len(), INTRINSICS.len());
    }

    #[test]
    fn role_restricted_ops_match_the_design() {
        assert!(Opcode::LdCell.spec().roles.contains(Role::Field));
        assert!(!Opcode::LdCell.spec().roles.contains(Role::ParticleDraw));
        assert!(Opcode::Recycle.spec().roles.contains(Role::ParticleUpdate));
        for role in [Role::Field, Role::ParticleSpawn, Role::ParticleDraw] {
            assert!(!Opcode::Recycle.spec().roles.contains(role));
        }
        assert!(!Opcode::StState.spec().roles.contains(Role::ParticleDraw));
        assert!(!Opcode::StOut.spec().roles.contains(Role::ParticleUpdate));
        assert!(!Opcode::LdState.spec().roles.contains(Role::ParticleSpawn));
        assert!(Opcode::StPos.spec().roles.contains(Role::ParticleDraw));
        for role in Role::ALL {
            assert_eq!(Role::parse(role.key()), Some(role));
        }
        for ty in RegType::ALL {
            assert_eq!(RegType::parse(ty.key()), Some(ty));
        }
    }

    #[test]
    fn no_mnemonic_or_intrinsic_names_a_code_loading_concept() {
        for word in [
            "wgsl",
            "shader",
            "source",
            "entry_point",
            "command",
            "script",
            "wasm",
            "plugin",
            "code",
            "library",
            "eval",
            "jump",
            "goto",
            "call_indirect",
        ] {
            assert!(Opcode::parse(word).is_none(), "{word}");
            assert!(Intrinsic::parse(word).is_none(), "{word}");
        }
    }
}
