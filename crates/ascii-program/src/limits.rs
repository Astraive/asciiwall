//! Static limits of scene 1.4 (IR version 1).
//!
//! These are the proposed budgets of `docs/engine/ts-css-authoring.md` ("Budgets"). The
//! decoder enforces every one of them on the JSON array lengths and integer values before it
//! allocates the corresponding IR, and the closed JSON schema repeats them as `maxItems` and
//! `maximum` so that both layers agree. SDK-002 confirms or tightens them with measurements;
//! a change here is a scene-format change and needs a new IR version or feature.

/// Programs per scene.
pub const MAX_PROGRAMS: usize = 32;
/// Ops per program.
pub const MAX_OPS_PER_PROGRAM: usize = 4_096;
/// Ops summed over every program of a scene.
pub const MAX_OPS_PER_SCENE: usize = 16_384;
/// Declared registers per program.
pub const MAX_REGISTERS: usize = 256;
/// Constant-pool entries per program.
pub const MAX_CONSTANTS: usize = 1_024;
/// Nesting depth of `loop` blocks.
pub const MAX_LOOP_NESTING: usize = 3;
/// Product of the trip counts of nested loops (and the largest single trip count).
pub const MAX_TRIP_PRODUCT: u32 = 256;
/// Nesting depth of all structured blocks (`if` and `loop`) in one program.
pub const MAX_BLOCK_NESTING: usize = 64;
/// Static cost per invocation in work units. Enforced by the SDK-002 verifier; recorded here so
/// the compiler and the verifier share one number.
pub const MAX_STATIC_COST: u32 = 8_192;
/// Particle capacity of one particle system.
pub const MAX_PARTICLE_CAPACITY: u32 = 20_000;
/// Particle capacity summed over every particle system of a scene (matches
/// `scene.max-particles`).
pub const MAX_TOTAL_PARTICLE_CAPACITY: u32 = 20_000;
/// State fields of one particle record.
pub const MAX_STATE_FIELDS: usize = 16;
/// Program memory per scene (pools, registers, uniforms), allocated at activation. Enforced by
/// the SDK-002 preflight.
pub const MAX_PROGRAM_MEMORY_BYTES: u64 = 4 * 1024 * 1024;
/// Worst-case work per frame at the activation grid. Enforced by the SDK-002 preflight.
pub const MAX_FRAME_WORK_UNITS: u64 = 1 << 25;
/// Fixed steps one frame may catch up on, the preflight's `steps` factor. Equal to the scene
/// runtime's `MAX_CATCH_UP_STEPS` (`ascii-scene` asserts this at compile time).
pub const PREFLIGHT_CATCH_UP_STEPS: u8 = 8;
/// Author parameters per scene.
pub const MAX_PARAMS: usize = 64;
/// Options of one `choice` parameter.
pub const MAX_CHOICE_OPTIONS: usize = 32;
/// Custom property declarations per scene.
pub const MAX_CUSTOM_PROPERTIES: usize = 256;
/// Style rules per scene.
pub const MAX_STYLE_RULES: usize = 512;
/// Declarations per style rule or keyframe stop.
pub const MAX_DECLARATIONS: usize = 64;
/// Condition-tree nodes per scene.
pub const MAX_CONDITIONS: usize = 256;
/// Children of one `all`/`any` condition node.
pub const MAX_CONDITION_CHILDREN: usize = 16;
/// `@keyframes` blocks per scene.
pub const MAX_KEYFRAMES: usize = 32;
/// Stops per `@keyframes` block.
pub const MAX_KEYFRAME_STOPS: usize = 16;
/// Resolved animations per scene.
pub const MAX_ANIMATIONS: usize = 64;
/// Resolved transitions per scene.
pub const MAX_TRANSITIONS: usize = 64;
/// Animated property bindings per scene: each distinct property of each resolved animation's
/// keyframes, plus one per resolved transition (SDK-004).
pub const MAX_ANIMATED_BINDINGS: usize = 64;
/// Animations or transitions listed by one declaration.
pub const MAX_LIST_REFERENCES: usize = 16;
/// Tokens of one bounded expression (`calc()`, `min()`, `max()`, `clamp()`, `color-mix()`).
pub const MAX_EXPR_TOKENS: usize = 64;
/// Evaluation stack depth of one expression.
pub const MAX_EXPR_STACK: usize = 16;
/// Terms of one value list (for example `inset` or `grid-template-columns`).
pub const MAX_VALUE_LIST: usize = 16;
/// Function calls of one value (for example a `transform` list).
pub const MAX_VALUE_CALLS: usize = 8;
/// Arguments of one value function (a gradient with 16 stops needs 33).
pub const MAX_CALL_ARGS: usize = 40;
/// Gradient colour stops.
pub const MAX_GRADIENT_STOPS: usize = 16;
/// Glyphs of one glyph ramp or glyph set.
pub const MAX_GLYPHS: usize = 64;
/// Widgets of one overlay-layout node.
pub const MAX_WIDGETS: usize = 64;
/// Nesting depth of overlay widgets (the root box is depth 1).
pub const MAX_WIDGET_DEPTH: usize = 8;
/// Unicode scalar values of one text widget.
pub const MAX_WIDGET_TEXT_SCALARS: usize = 128;
/// Largest `noise.fbm2` octave count.
pub const MAX_FBM_OCTAVES: u16 = 6;
/// Animation and transition durations and delays, in milliseconds (one day).
pub const MAX_TIME_MS: i32 = 86_400_000;
/// Q16.16 one.
pub const Q16_ONE: i32 = 1 << 16;
