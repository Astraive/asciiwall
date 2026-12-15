//! Scene 1.4 program IR (SDK-001).
//!
//! TypeScript and CSS scenes compile to *data*: author parameters, style tables evaluated on
//! the MON-004 responsive layout layer, and bounded programs in a closed, structured,
//! fixed-point instruction set. This leaf crate owns that data model:
//!
//! - [`ir`] and [`style`]: the typed IR,
//! - [`limits`]: the static limits of IR version 1,
//! - [`opcodes`]: the opcode and intrinsic tables, as data,
//! - [`decode_sections`] and the node decoders: canonical, bounded decoding with RFC 6901
//!   pointers in every error,
//! - [`validate_bindings`]: references between the sections and the scene's nodes,
//! - [`encode`]: canonical encoding,
//! - [`verify()`]: the verifier, the only constructor of [`VerifiedProgram`] (SDK-002),
//! - [`vm`]: the bounded, total, fixed-point interpreter of verified programs,
//! - [`fixed`], [`intrinsics`] and [`noise`]: the deterministic math library with its pinned
//!   [`tables`],
//! - [`color`] and [`style_math`]: CSS colour science (`hsl()`, `hwb()`, OKLab/OKLCh,
//!   `color-mix()`) and the style expression evaluator shared by the CSS compiler and the
//!   engine's style evaluator (SDK-003), built on the same fixed-point library and tables,
//! - [`preflight()`]: the scene-level work and memory budget check before allocation.
//!
//! Packages never contain executable code (SEC-007): a program is
//! a JSON array of enumerated mnemonics and integer operands that only selects and
//! parameterises engine-owned operations, and the VM runs nothing but verified programs.

mod bind;
pub mod color;
mod decode;
pub mod encode;
mod error;
pub mod fixed;
pub mod intrinsics;
pub mod ir;
pub mod limits;
pub mod noise;
pub mod opcodes;
mod preflight;
mod scene;
pub mod style;
pub mod style_math;
pub mod tables;
mod verify;
pub mod vm;

pub use bind::{NodeBinding, NodeRef, validate_bindings};
pub use decode::{
    SECTION_KEYS, decode_overlay_layout_at, decode_particle_system_at, decode_program_field_at,
    decode_sections, decode_sections_cancellable,
};
pub use error::{ErrorCode, ProgramError};
pub use ir::{
    Authoring, CLOCK_FORMATS, CustomName, Ident, Op, Operand, OverlayLayoutParams, ParamDecl,
    ParamKind, ParticleSystemParams, Program, ProgramFieldParams, ProgramNodeKind,
    SCENE_PROGRAM_FEATURE, SceneProgram, Text, Widget, WidgetKind,
};
pub use opcodes::IR_VERSION;
pub use preflight::{
    DRAWN_PARTICLE_BYTES, FIELD_CELL_BYTES, LayerPlan, PARTICLE_SLOT_OVERHEAD_BYTES,
    PreflightError, PreflightErrorKind, ProgramCost, check as check_cost, field_memory, layer_cost,
    particle_memory, preflight,
};
pub use scene::{SceneVerifyError, VerifiedLayer, VerifiedScene, verify_scene};
pub use verify::{
    VerifiedProgram, VerifyCode, VerifyContext, VerifyError, intrinsic_signature, out_type,
    param_type, var_type, verify,
};
pub use vm::{
    CellInput, CellOutput, DrawOutput, ExecError, ParamValue, PointerUniform, SceneClock,
    UniformError, Uniforms, UpdateResult, Vm,
};

macro_rules! serde_via_codec {
    ($ty:ty, $decode:path, $encode:path) => {
        impl serde::Serialize for $ty {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serde::Serialize::serialize(&$encode(self), serializer)
            }
        }

        /// Deserializes through the canonical decoder, so serde and validation share one path.
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
                $decode(&value, None).map_err(serde::de::Error::custom)
            }
        }
    };
}

serde_via_codec!(
    ProgramFieldParams,
    decode_program_field_at,
    encode::encode_program_field
);
serde_via_codec!(
    ParticleSystemParams,
    decode_particle_system_at,
    encode::encode_particle_system
);
serde_via_codec!(
    OverlayLayoutParams,
    decode_overlay_layout_at,
    encode::encode_overlay_layout
);
