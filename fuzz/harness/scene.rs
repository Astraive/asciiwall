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
    "{",
    "}",
    "[",
    "]",
    ",",
    ":",
    "\"",
    "\\",
    "\\u0000",
    "\\ud800",
    "null",
    "true",
    "false",
    "0",
    "-0",
    "1e400",
    "-1",
    "65536",
    "2147483648",
    "18446744073709551616",
    "0.5",
    "\"scene_version\"",
    "\"1.0\"",
    "\"1.3\"",
    "\"1.4\"",
    "\"nodes\"",
    "\"edges\"",
    "\"output\"",
    "\"controls\"",
    "\"seed\"",
    "\"id\"",
    "\"kind\"",
    "\"params\"",
    "\"from\"",
    "\"to\"",
    "\"layout\"",
    "\"programs\"",
    "\"style\"",
    "\"authoring\"",
    "\"ops\"",
    "\"regs\"",
    "\"consts\"",
    "\"role\"",
    "\"ir_version\"",
    "\"program-field\"",
    "\"particle-system\"",
    "\"overlay-layout\"",
    "\"starfield\"",
    "\"noise-field\"",
    "\"composite\"",
    "\"field\"",
    "\"particle-spawn\"",
    "\"particle-update\"",
    "\"particle-draw\"",
    "\"program\"",
    "\"spawn\"",
    "\"update\"",
    "\"draw\"",
    "\"capacity\"",
    "\"state\"",
    "\"emit_per_step_max\"",
    "\"widgets\"",
    "[\"loop\", 256, 0]",
    "[\"if\", 0]",
    "[\"else\"]",
    "[\"end\"]",
    "[\"ld.const\", 0, 0]",
    "[\"call\", 0, \"noise.fbm2\", 1, 6]",
    "[\"st.out\", \"intensity\", 0]",
    "[\"div.i32\", 0, 0, 0]",
    "\"fx\"",
    "\"i32\"",
    "\"vec3\"",
    "\"properties\"",
    "\"rules\"",
    "\"conditions\"",
    "\"keyframes\"",
    "\"animations\"",
    "\"transitions\"",
    "\"syntax\"",
    "\"initial\"",
    "{\"all\": [",
    "{\"any\": [",
    "{\"not\": ",
];

/// Compiles the lazily built scene schema validators. libFuzzer's per-input timeout covers
/// whatever the first input of each scene version triggers, and under AddressSanitizer the schema
/// compilation alone takes longer than that limit, so the targets call this while initialising.
pub fn warm_up() {
    for version in ["1.0", "1.1", "1.2", "1.3", "1.4"] {
        let document = format!("{{\"scene_version\":\"{version}\"}}");
        assert!(
            validate_scene_document(document.as_bytes()).is_err(),
            "a scene without nodes is rejected"
        );
    }
}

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
    assert_eq!(
        again.layout, validated.layout,
        "layout validation is idempotent"
    );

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
                spawn,
                update,
                draw,
                ..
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

/// Whether a scene input gets past validation (pool admission for the sweeps).
#[must_use]
pub fn accepted(input: &[u8]) -> bool {
    validate_scene_document(input).is_ok()
}

/// Numbers at the edges of the scene and program number types.
const JSON_NUMBERS: [&str; 18] = [
    "0",
    "-0",
    "1",
    "-1",
    "0.5",
    "255",
    "256",
    "4096",
    "65536",
    "-65536",
    "2147483647",
    "-2147483648",
    "4294967296",
    "9007199254740993",
    "18446744073709551616",
    "1e300",
    "-1e-300",
    "20001",
];

fn pointers(value: &serde_json::Value, at: &mut String, out: &mut Vec<String>) {
    out.push(at.clone());
    let len = at.len();
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                at.push('/');
                at.push_str(&key.replace('~', "~0").replace('/', "~1"));
                pointers(child, at, out);
                at.truncate(len);
            }
        }
        serde_json::Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                at.push('/');
                at.push_str(&index.to_string());
                pointers(child, at, out);
                at.truncate(len);
            }
        }
        _ => {}
    }
}

fn all_pointers(value: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    pointers(value, &mut String::new(), &mut out);
    out
}

/// Structure-aware mutation of a JSON document: one to four edits of its value tree (numeric
/// extremes, type swaps, string swaps, deleted or duplicated members and elements, subtrees
/// transplanted within the document or from another seed, deep wrapping), re-serialised. Most
/// results stay valid JSON, so they reach the schema, binding, verifier and VM layers instead of
/// stopping at the JSON parser. `None` when `input` is not JSON.
pub fn mutate_json(
    input: &[u8],
    seeds: &[Vec<u8>],
    rng: &mut crate::mutate::Rng,
) -> Option<Vec<u8>> {
    use serde_json::Value;
    let mut root: Value = serde_json::from_slice(input).ok()?;
    let edits = if rng.chance(4) { 1 + rng.below(4) } else { 1 };
    for _ in 0..edits {
        let paths = all_pointers(&root);
        let path = paths[rng.below(paths.len())].clone();
        let donor: Option<Value> = if rng.chance(2) {
            seeds
                .get(rng.below(seeds.len()))
                .and_then(|other| serde_json::from_slice::<Value>(other).ok())
                .map(|other| {
                    let other_paths = all_pointers(&other);
                    other
                        .pointer(&other_paths[rng.below(other_paths.len())])
                        .cloned()
                        .unwrap_or(Value::Null)
                })
        } else {
            let from = &paths[rng.below(paths.len())];
            root.pointer(from).cloned()
        };
        let strings: Vec<String> = paths
            .iter()
            .filter_map(|p| root.pointer(p).and_then(Value::as_str).map(str::to_owned))
            .collect();
        let target = root.pointer_mut(&path)?;
        match rng.below(12) {
            // Small perturbation of a number: off-by-one, doubling, halving, sign.
            10 | 11 if target.is_number() => {
                let n = target.as_f64().unwrap_or(0.0);
                let next = match rng.below(5) {
                    0 => n + 1.0,
                    1 => n - 1.0,
                    2 => n * 2.0,
                    3 => (n / 2.0).trunc(),
                    _ => -n,
                };
                *target = if next.fract() == 0.0 && next.abs() < 9.0e15 {
                    Value::from(next as i64)
                } else {
                    serde_json::Number::from_f64(next).map_or(Value::Null, Value::Number)
                };
            }
            0 | 1 => {
                let number = JSON_NUMBERS[rng.below(JSON_NUMBERS.len())];
                *target = serde_json::from_str(number).unwrap_or(Value::Null);
            }
            2 => {
                *target = match rng.below(4) {
                    0 => Value::Null,
                    1 => Value::Bool(rng.chance(2)),
                    2 => Value::Array(Vec::new()),
                    _ => Value::Object(serde_json::Map::new()),
                };
            }
            3 if !strings.is_empty() => {
                *target = Value::String(strings[rng.below(strings.len())].clone());
            }
            4 => match target {
                Value::Object(map) if !map.is_empty() => {
                    let key = map.keys().nth(rng.below(map.len())).cloned().unwrap();
                    map.remove(&key);
                }
                Value::Array(items) if !items.is_empty() => {
                    items.remove(rng.below(items.len()));
                }
                _ => *target = Value::Null,
            },
            5 => match target {
                Value::Array(items) if !items.is_empty() => {
                    let item = items[rng.below(items.len())].clone();
                    let times = [1, 2, 16, 300][rng.below(4)];
                    for _ in 0..times {
                        items.push(item.clone());
                    }
                }
                Value::String(text) => {
                    let times = [2, 64, 4096][rng.below(3)];
                    *text = text.repeat(times);
                }
                _ => {}
            },
            6 | 7 => {
                if let Some(donor) = donor {
                    *target = donor;
                }
            }
            8 => {
                let depth = [1, 8, 64, 200][rng.below(4)];
                let mut wrapped = target.take();
                for _ in 0..depth {
                    wrapped = Value::Array(vec![wrapped]);
                }
                *target = wrapped;
            }
            _ => {
                if let (Value::Object(map), Some(donor)) = (target, donor) {
                    let keys = [
                        "id", "kind", "params", "programs", "style", "layout", "state", "capacity",
                        "ops", "regs", "consts", "role", "program", "spawn", "update", "draw",
                        "widgets", "when", "set",
                    ];
                    map.insert(keys[rng.below(keys.len())].to_owned(), donor);
                }
            }
        }
    }
    serde_json::to_vec(&root).ok()
}
