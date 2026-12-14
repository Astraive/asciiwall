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
//! - [`encode`]: canonical encoding.
//!
//! There is no interpreter here. Typing, cost verification and execution are SDK-002; style
//! evaluation is SDK-003. Packages never contain executable code (SEC-007): a program is a
//! JSON array of enumerated mnemonics and integer operands that only selects and parameterises
//! engine-owned operations.

mod bind;
pub mod color;
mod decode;
pub mod encode;
mod error;
pub mod fixed;
pub mod ir;
pub mod limits;
pub mod opcodes;
pub mod style;
pub mod style_math;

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
