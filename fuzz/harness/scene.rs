//! Oracle of the `scene13_validate_verify` target (SDK-012): arbitrary bytes through the
//! package's scene validation (JSON depth and duplicate keys, the versioned schemas 1.0 to 1.4,
//! the scene 1.3 responsive layout, scene 1.4 program decoding, binding validation,
//! verification and the import preflight).
//!
//! - Validation terminates without a panic.
//! - An accepted document re-serialises to a document that validates to the same scene
//!   (validation is idempotent on its own output).
//! - Every program of an accepted scene 1.4 document verifies again in its node context, passes
//!   the import preflight, and runs in the VM within its static cost (see `program.rs`).
//!
//! Shared by the fuzz targets and the sweeps via `#[path]`.

#![allow(dead_code)]

use ascii_package::{Scene, SceneNode, validate_scene_document};
use ascii_program::{NodeBinding, NodeRef, verify_scene};

/// Largest input the target accepts (the validator's own cap is checked first, so a larger
/// input only exercises that branch).
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;

/// Tokens the scene-document mutator inserts.
pub const SCENE_DICT: &[&str] = &[
    "{", "}", "[", "]", ",", ":", "\"", "\\", "\\u0000", "\\ud800", "null", "true", "false", "0",
    "-0", "1e400", "-1", "65536", "2147483648", "18446744073709551616", "0.5", "\"scene_version\"",
    "\"1.0\"", "\"1.3\"", "\"1.4\"", "\"nodes\"", "\"edges\"", "\"output\"", "\"controls\"",
    "\"seed\"", "\"id\"", "\"kind\"", "\"params\"", "\"from\"", "\"to\"", "\"layout\"",
    "\"programs\"", "\"style\"", "\"authoring\"", "\"ops\"", "\"regs\"", "\"consts\"", "\"role\"",
    "\"ir_version\"", "\"program-field\"", "\"particle-system\"", "\"overlay-layout\"",
    "\"starfield\"", "\"noise-field\"", "\"composite\"", "\"field\"", "\"particle-spawn\"",
    "\"particle-update\"", "\"particle-draw\"", "\"program\"", "\"spawn\"", "\"update\"", "\"draw\"",
    "\"capacity\"", "\"state\"", "\"emit_per_step_max\"", "\"widgets\"", "[\"loop\", 256, 0]",
    "[\"if\", 0]", "[\"else\"]", "[\"end\"]", "[\"ld.const\", 0, 0]", "[\"call\", 0, \"noise.fbm2\", 1, 6]",
    "[\"st.out\", \"intensity\", 0]", "[\"div.i32\", 0, 0, 0]", "\"fx\"", "\"i32\"", "\"vec3\"",
    "\"properties\"", "\"rules\"", "\"conditions\"", "\"keyframes\"", "\"animations\"",
    "\"transitions\"", "\"syntax\"", "\"initial\"", "{\"all\": [", "{\"any\": [", "{\"not\": ",
];

/// The scene oracle.
pub fn check_scene(input: &[u8]) {
    if input.len() > MAX_INPUT_BYTES {
        return;
    }
    let Ok(validated) = validate_scene_document(input) else {
        return;
    };

    // Idempotence: the validated scene re-serialises to a document that validates to itself.
    let mut value = serde_json::to_value(&validated.scene).expect("a validated scene serialises");
    if let Some(layout) = &validated.layout {
        value
            .as_object_mut()
            .expect("a scene serialises to an object")
            .insert(
                "layout".into(),
                serde_json::to_value(layout).expect("a validated layout serialises"),
            );
    }
    let text = serde_json::to_vec(&value).expect("a scene value serialises");
    let again = match validate_scene_document(&text) {
        Ok(again) => again,
        Err(error) => panic!(
            "a validated scene does not re-validate: {} ({})",
            error,
            String::from_utf8_lossy(&text)
        ),
    };
    assert_eq!(again.scene, validated.scene, "validation is idempotent");
    assert_eq!(again.layout, validated.layout, "layout validation is idempotent");

    verify_and_run(&validated.scene);
}

/// Re-verifies, preflights and runs every program of a validated scene 1.4 document.
pub fn verify_and_run(scene: &Scene) {
    let Some(program) = scene.program.as_deref() else {
        return;
    };
    let nodes: Vec<NodeRef<'_>> = scene
        .nodes
        .iter()
        .map(|node| NodeRef {
            // verify_scene resolves programs through bindings only; ids were checked by
            // validate_bindings during validation.
            id: "",
            binding: match node {
                SceneNode::ProgramField { params, .. } => NodeBinding::ProgramField(params),
                SceneNode::ParticleSystem { params, .. } => NodeBinding::ParticleSystem(params),
                SceneNode::OverlayLayout { params, .. } => NodeBinding::OverlayLayout(params),
                _ => NodeBinding::Builtin,
            },
        })
        .collect();
    let verified = match verify_scene(program, &nodes, true) {
        Ok(verified) => verified,
        Err(error) => panic!("a validated scene fails verification: {error}"),
    };
    if let Err(error) = verified.preflight(|_| 0, ascii_program::limits::PREFLIGHT_CATCH_UP_STEPS) {
        panic!("a validated scene fails the import preflight: {error}");
    }
    let mut source = crate::program::Source::new(&[]);
    for layer in verified.layers() {
        let programs: Vec<&ascii_program::VerifiedProgram> = match layer {
            ascii_program::VerifiedLayer::Field { program, .. } => vec![program],
            ascii_program::VerifiedLayer::Particles {
                spawn, update, draw, ..
            } => vec![spawn, update, draw],
        };
        for verified_program in programs {
            for _ in 0..2 {
                let inputs = crate::program::Inputs::from_source(&mut source);
                let other = crate::program::Inputs::from_source(&mut source);
                crate::program::exercise(verified_program, program, &inputs, &other);
            }
        }
    }
}
