//! SDK-002: every verifier rule has a rejecting fixture with a typed code, the verifier
//! re-checks hand-edited programs the compiler would never emit, and static costs are exact.

use ascii_program::fixed::ONE;
use ascii_program::ir::{Ident, Op, Operand, Program};
use ascii_program::opcodes::{CellField, Intrinsic, Opcode, OutField, PointerField, RegType, Role};
use ascii_program::{
    CellInput, CellOutput, DrawOutput, SceneProgram, Uniforms, VerifyCode, VerifyContext, Vm,
    decode_sections, verify,
};
use serde_json::json;

const FULL: &str = include_str!("fixtures/scene-1.4-full.json");

/// Declarations every fixture binds against.
fn scene() -> SceneProgram {
    decode_sections(&json!({
        "scene_version": "1.4",
        "params": [
            { "id": "speed", "type": "number", "default": 65536, "min": 0, "max": 655360, "label": "Speed" },
            { "id": "count", "type": "int", "default": 10, "min": 1, "max": 100, "label": "Count" },
            { "id": "tint", "type": "color", "default": "#ff8000ff", "label": "Tint" },
        ],
        "style": {
            "properties": [
                { "name": "--warp", "syntax": "number", "inherits": true, "initial": { "num": 65536 } },
                { "name": "--ramp", "syntax": "glyphs", "inherits": true, "initial": { "glyphs": [32, 46] } },
            ],
            "conditions": [], "rules": [], "keyframes": [], "animations": [], "transitions": [],
        },
    }))
    .unwrap()
    .unwrap()
}

fn ident(text: &str) -> Ident {
    Ident::new(text).unwrap()
}

fn op(mnemonic: &str, operands: Vec<Operand>) -> Op {
    Op {
        opcode: Opcode::parse(mnemonic).unwrap_or_else(|| panic!("{mnemonic}")),
        operands,
    }
}

fn r(index: u16) -> Operand {
    Operand::Reg(index)
}

fn regs(types: &[&str]) -> Vec<RegType> {
    types.iter().map(|ty| RegType::parse(ty).unwrap()).collect()
}

fn program(role: Role, types: &[&str], consts: &[i32], ops: Vec<Op>) -> Program {
    Program {
        id: ident("fixture"),
        role,
        ir_version: 1,
        regs: regs(types),
        consts: consts.to_vec(),
        ops,
    }
}

fn out_intensity(reg: u16) -> Op {
    op("st.out", vec![Operand::Out(OutField::Intensity), r(reg)])
}

struct Fixture {
    scene: SceneProgram,
    state: Vec<Ident>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            scene: scene(),
            state: vec![ident("x"), ident("y"), ident("z")],
        }
    }

    fn context(&self, pointer: bool) -> VerifyContext<'_> {
        VerifyContext {
            params: self.scene.params(),
            properties: &self.scene.style.as_ref().unwrap().properties,
            state: &self.state,
            pointer,
        }
    }

    #[track_caller]
    fn reject(&self, program: &Program, code: VerifyCode, at: Option<usize>) {
        let error = verify(program, &self.context(true)).expect_err("fixture must be rejected");
        assert_eq!(error.code, code, "{error}");
        if at.is_some() {
            assert_eq!(error.op, at, "{error}");
        }
    }

    #[track_caller]
    fn accept(&self, program: &Program) -> ascii_program::VerifiedProgram {
        verify(program, &self.context(true)).unwrap_or_else(|error| panic!("{error}"))
    }
}

#[test]
fn type_mismatch_is_rejected() {
    let f = Fixture::new();
    // add.fx with an i32 operand.
    f.reject(
        &program(
            Role::Field,
            &["fx", "i32"],
            &[],
            vec![op("add.fx", vec![r(0), r(0), r(1)]), out_intensity(0)],
        ),
        VerifyCode::TypeMismatch,
        Some(0),
    );
    // A vector into a scalar output, an i32 condition, a constant into a vector.
    for (types, ops) in [
        (
            &["vec2"][..],
            vec![op("st.out", vec![Operand::Out(OutField::Intensity), r(0)])],
        ),
        (
            &["i32", "fx"][..],
            vec![op("if", vec![r(0)]), op("end", vec![]), out_intensity(1)],
        ),
        (
            &["vec2", "fx"][..],
            vec![
                op("ld.const", vec![r(0), Operand::Const(0)]),
                out_intensity(1),
            ],
        ),
        (
            &["fx", "fx"][..],
            vec![op("x", vec![r(0), r(1)]), out_intensity(0)],
        ),
        (
            &["color", "fx", "i32"][..],
            vec![op("select", vec![r(1), r(2), r(1), r(1)]), out_intensity(1)],
        ),
    ] {
        let consts = [ONE];
        f.reject(
            &program(Role::Field, types, &consts, ops),
            VerifyCode::TypeMismatch,
            Some(0),
        );
    }
    // The cell position loaded into a scalar register.
    f.reject(
        &program(
            Role::Field,
            &["fx"],
            &[],
            vec![
                op("ld.cell", vec![r(0), Operand::Cell(CellField::Pos)]),
                out_intensity(0),
            ],
        ),
        VerifyCode::TypeMismatch,
        Some(0),
    );
    // Intrinsic argument types come from the closed signature table.
    f.reject(
        &program(
            Role::Field,
            &["fx", "fx"],
            &[],
            vec![
                op(
                    "call",
                    vec![r(0), Operand::Intrinsic(Intrinsic::NoiseSimplex2), r(1)],
                ),
                out_intensity(0),
            ],
        ),
        VerifyCode::TypeMismatch,
        Some(0),
    );
}

#[test]
fn unbalanced_blocks_are_rejected() {
    let f = Fixture::new();
    let types = &["fx", "bool"];
    for (ops, at) in [
        (vec![op("if", vec![r(1)]), out_intensity(0)], 0),
        (vec![op("else", vec![]), out_intensity(0)], 0),
        (vec![out_intensity(0), op("end", vec![])], 1),
        (
            vec![
                op("if", vec![r(1)]),
                op("else", vec![]),
                op("else", vec![]),
                op("end", vec![]),
                out_intensity(0),
            ],
            2,
        ),
        (vec![op("break_if", vec![r(1)]), out_intensity(0)], 0),
        (
            vec![
                op("if", vec![r(1)]),
                op("continue_if", vec![r(1)]),
                op("end", vec![]),
                out_intensity(0),
            ],
            1,
        ),
    ] {
        f.reject(
            &program(Role::Field, types, &[], ops),
            VerifyCode::UnbalancedControl,
            Some(at),
        );
    }
}

#[test]
fn non_constant_loops_are_rejected() {
    let f = Fixture::new();
    // A hand-edited program that takes the trip count from a register.
    for trip in [
        r(0),
        Operand::Trip(0),
        Operand::Trip(257),
        Operand::Const(0),
    ] {
        let ops = vec![
            op("loop", vec![trip.clone(), r(0)]),
            op("end", vec![]),
            out_intensity(1),
        ];
        let program = program(Role::Field, &["i32", "fx"], &[4], ops);
        let error = verify(&program, &f.context(true)).unwrap_err();
        assert_eq!(error.code, VerifyCode::NonConstantLoop, "{trip:?}: {error}");
        assert_eq!((error.op, error.operand), (Some(0), Some(0)));
    }
}

#[test]
fn loop_trip_products_and_nesting_are_bounded() {
    let f = Fixture::new();
    let nested = |trips: &[u16]| {
        let mut ops = Vec::new();
        for (depth, trip) in trips.iter().enumerate() {
            ops.push(op("loop", vec![Operand::Trip(*trip), r(depth as u16)]));
        }
        ops.extend(trips.iter().map(|_| op("end", vec![])));
        ops.push(out_intensity(4));
        program(Role::Field, &["i32", "i32", "i32", "i32", "fx"], &[], ops)
    };
    // At the limit: 16 x 16 = 256 and 4 x 8 x 8 = 256.
    f.accept(&nested(&[16, 16]));
    f.accept(&nested(&[4, 8, 8]));
    f.accept(&nested(&[256]));
    // Just over: 16 x 17 and 2 x 8 x 17.
    f.reject(&nested(&[16, 17]), VerifyCode::TripProduct, Some(1));
    f.reject(&nested(&[2, 8, 17]), VerifyCode::TripProduct, Some(2));
    // Four nested loops, each of one trip.
    f.reject(&nested(&[1, 1, 1, 1]), VerifyCode::LoopNesting, Some(3));
    // Block nesting beyond 64 (ifs only).
    let mut ops = Vec::new();
    for _ in 0..65 {
        ops.push(op("if", vec![r(0)]));
    }
    for _ in 0..65 {
        ops.push(op("end", vec![]));
    }
    ops.push(out_intensity(1));
    f.reject(
        &program(Role::Field, &["bool", "fx"], &[], ops),
        VerifyCode::BlockNesting,
        Some(64),
    );
}

#[test]
fn unknown_bindings_are_rejected() {
    let f = Fixture::new();
    let field = |load: Op| program(Role::Field, &["fx"], &[], vec![load, out_intensity(0)]);
    f.reject(
        &field(op("ld.param", vec![r(0), Operand::Param(ident("nope"))])),
        VerifyCode::UnknownBinding,
        Some(0),
    );
    f.reject(
        &field(op(
            "ld.var",
            vec![
                r(0),
                Operand::Var(ascii_program::CustomName::new("--nope").unwrap()),
            ],
        )),
        VerifyCode::UnknownBinding,
        Some(0),
    );
    let update = program(
        Role::ParticleUpdate,
        &["fx"],
        &[],
        vec![op("ld.state", vec![r(0), Operand::State(ident("w"))])],
    );
    f.reject(&update, VerifyCode::UnknownBinding, Some(0));
    let store = program(
        Role::ParticleUpdate,
        &["fx"],
        &[],
        vec![op("st.state", vec![Operand::State(ident("w")), r(0)])],
    );
    f.reject(&store, VerifyCode::UnknownBinding, Some(0));
    // Declared, but of the wrong type for the register.
    f.reject(
        &program(
            Role::Field,
            &["i32", "fx"],
            &[],
            vec![
                op("ld.param", vec![r(0), Operand::Param(ident("speed"))]),
                out_intensity(1),
            ],
        ),
        VerifyCode::BindingType,
        Some(0),
    );
    f.reject(
        &program(
            Role::Field,
            &["fx"],
            &[],
            vec![
                op(
                    "ld.var",
                    vec![
                        r(0),
                        Operand::Var(ascii_program::CustomName::new("--ramp").unwrap()),
                    ],
                ),
                out_intensity(0),
            ],
        ),
        VerifyCode::BindingType,
        Some(0),
    );
}

#[test]
fn pointer_reads_need_the_declared_capability() {
    let f = Fixture::new();
    let reads = program(
        Role::Field,
        &["vec2", "fx"],
        &[],
        vec![
            op(
                "ld.pointer",
                vec![r(0), Operand::Pointer(PointerField::Pos)],
            ),
            op("x", vec![r(1), r(0)]),
            out_intensity(1),
        ],
    );
    let error = verify(&reads, &f.context(false)).unwrap_err();
    assert_eq!(error.code, VerifyCode::PointerCapability);
    assert_eq!(error.op, Some(0));
    let verified = verify(&reads, &f.context(true)).unwrap();
    assert!(verified.reads_pointer());
}

#[test]
fn missing_required_outputs_are_rejected() {
    let f = Fixture::new();
    // A field that stores nothing.
    f.reject(
        &program(
            Role::Field,
            &["fx"],
            &[],
            vec![op("abs.fx", vec![r(0), r(0)])],
        ),
        VerifyCode::MissingOutput,
        None,
    );
    // A field that stores only on one branch.
    f.reject(
        &program(
            Role::Field,
            &["fx", "bool"],
            &[],
            vec![op("if", vec![r(1)]), out_intensity(0), op("end", vec![])],
        ),
        VerifyCode::MissingOutput,
        None,
    );
    // Both branches store: accepted.
    f.accept(&program(
        Role::Field,
        &["fx", "bool"],
        &[],
        vec![
            op("if", vec![r(1)]),
            out_intensity(0),
            op("else", vec![]),
            op("st.out", vec![Operand::Out(OutField::Alpha), r(0)]),
            op("end", vec![]),
        ],
    ));
    // A store in a loop body after a break is not guaranteed; before it, it is.
    let looped = |store_first: bool| {
        let mut body = vec![op("break_if", vec![r(1)])];
        if store_first {
            body.insert(0, out_intensity(0));
        } else {
            body.push(out_intensity(0));
        }
        let mut ops = vec![op("loop", vec![Operand::Trip(2), r(2)])];
        ops.extend(body);
        ops.push(op("end", vec![]));
        program(Role::Field, &["fx", "bool", "i32"], &[], ops)
    };
    f.accept(&looped(true));
    f.reject(&looped(false), VerifyCode::MissingOutput, None);
    // A spawn program that initialises no state field on one path; one field suffices (the
    // record starts zeroed).
    let spawn = |guarded: bool| {
        let mut ops = vec![op("st.state", vec![Operand::State(ident("y")), r(0)])];
        if guarded {
            ops.insert(0, op("if", vec![r(1)]));
            ops.push(op("end", vec![]));
        }
        program(Role::ParticleSpawn, &["fx", "bool"], &[], ops)
    };
    f.accept(&spawn(false));
    f.reject(&spawn(true), VerifyCode::MissingOutput, None);
    // A draw program without a position.
    let draw = program(Role::ParticleDraw, &["fx"], &[], vec![out_intensity(0)]);
    f.reject(&draw, VerifyCode::MissingOutput, None);
}

#[test]
fn structural_and_role_rules_are_rejected() {
    let f = Fixture::new();
    let mut versioned = program(Role::Field, &["fx"], &[], vec![out_intensity(0)]);
    versioned.ir_version = 2;
    f.reject(&versioned, VerifyCode::UnsupportedIrVersion, None);
    f.reject(
        &program(Role::Field, &[], &[], vec![]),
        VerifyCode::EmptyProgram,
        None,
    );
    f.reject(
        &program(Role::Field, &["fx"], &[], vec![out_intensity(3)]),
        VerifyCode::RegisterIndex,
        Some(0),
    );
    f.reject(
        &program(
            Role::Field,
            &["fx"],
            &[],
            vec![
                op("ld.const", vec![r(0), Operand::Const(0)]),
                out_intensity(0),
            ],
        ),
        VerifyCode::ConstantIndex,
        Some(0),
    );
    f.reject(
        &program(
            Role::Field,
            &["fx"],
            &[],
            vec![op("add.fx", vec![r(0), r(0)]), out_intensity(0)],
        ),
        VerifyCode::OperandCount,
        Some(0),
    );
    f.reject(
        &program(
            Role::Field,
            &["fx"],
            &[],
            vec![
                op("add.fx", vec![r(0), r(0), Operand::Const(0)]),
                out_intensity(0),
            ],
        ),
        VerifyCode::OperandKind,
        Some(0),
    );
    // recycle outside particle-update, ld.cell outside field, st.state in draw.
    f.reject(
        &program(
            Role::Field,
            &["fx"],
            &[],
            vec![op("recycle", vec![]), out_intensity(0)],
        ),
        VerifyCode::RoleViolation,
        Some(0),
    );
    f.reject(
        &program(
            Role::ParticleDraw,
            &["vec2"],
            &[],
            vec![
                op("ld.cell", vec![r(0), Operand::Cell(CellField::Pos)]),
                op("st.pos", vec![r(0)]),
            ],
        ),
        VerifyCode::RoleViolation,
        Some(0),
    );
    let mut long = vec![out_intensity(0); 4_097];
    long[0] = out_intensity(0);
    f.reject(
        &program(Role::Field, &["fx"], &[], long),
        VerifyCode::LimitExceeded,
        None,
    );
    f.reject(
        &program(Role::Field, &vec!["fx"; 257], &[], vec![out_intensity(0)]),
        VerifyCode::LimitExceeded,
        None,
    );
    f.reject(
        &Program {
            consts: vec![0; 1_025],
            ..program(Role::Field, &["fx"], &[], vec![out_intensity(0)])
        },
        VerifyCode::LimitExceeded,
        None,
    );
}

#[test]
fn static_cost_is_exact_and_bounded() {
    let f = Fixture::new();
    // ld.const(1) + if(1) + max(add 1, mul+mul 2) + loop(1) + 4 x (add 1 + break_if 1) + st.out(1)
    let ops = vec![
        op("ld.const", vec![r(1), Operand::Const(0)]),
        op("if", vec![r(1)]),
        op("add.fx", vec![r(0), r(0), r(0)]),
        op("else", vec![]),
        op("mul.fx", vec![r(0), r(0), r(0)]),
        op("mul.fx", vec![r(0), r(0), r(0)]),
        op("end", vec![]),
        op("loop", vec![Operand::Trip(4), r(2)]),
        op("add.fx", vec![r(0), r(0), r(0)]),
        op("break_if", vec![r(3)]),
        op("end", vec![]),
        out_intensity(0),
    ];
    let verified = f.accept(&program(
        Role::Field,
        &["fx", "bool", "i32", "bool"],
        &[0],
        ops,
    ));
    assert_eq!(verified.static_cost(), 1 + (1 + 2) + (1 + 4 * 2) + 1);
    // The worst path (else branch, no break) uses exactly the static cost.
    let uniforms = Uniforms::new(1, 60);
    let mut out = CellOutput::default();
    let work = Vm::new()
        .run_field(&verified, &uniforms, &CellInput::default(), &mut out)
        .unwrap();
    assert_eq!(work, verified.static_cost());
    // Intrinsic costs come from the table; fbm2 is charged per octave.
    let fbm = f.accept(&program(
        Role::Field,
        &["vec2", "fx"],
        &[],
        vec![
            op(
                "call",
                vec![
                    r(1),
                    Operand::Intrinsic(Intrinsic::NoiseFbm2),
                    r(0),
                    Operand::Octaves(6),
                ],
            ),
            out_intensity(1),
        ],
    ));
    assert_eq!(fbm.static_cost(), 6 * 16 + 1);
    // 256 trips of 3D simplex (64) + loop overhead exceed 8192.
    let costly = program(
        Role::Field,
        &["vec3", "fx", "i32"],
        &[],
        vec![
            op("loop", vec![Operand::Trip(256), r(2)]),
            op(
                "call",
                vec![r(1), Operand::Intrinsic(Intrinsic::NoiseSimplex3), r(0)],
            ),
            op("end", vec![]),
            out_intensity(1),
        ],
    );
    f.reject(&costly, VerifyCode::CostExceeded, None);
    // 127 trips x 64 + 1 + 1 = 8130: inside the limit.
    let mut inside = costly.clone();
    inside.ops[0] = op("loop", vec![Operand::Trip(127), r(2)]);
    assert_eq!(f.accept(&inside).static_cost(), 1 + 127 * 64 + 1);
}

#[test]
fn the_reference_document_verifies_with_exact_costs() {
    let document: serde_json::Value = serde_json::from_str(FULL).unwrap();
    let scene = decode_sections(&document).unwrap().unwrap();
    let properties = &scene.style.as_ref().unwrap().properties;
    let state = [ident("x"), ident("y"), ident("z")];
    let context = |state| VerifyContext {
        params: scene.params(),
        properties,
        state,
        pointer: true,
    };
    let empty: &[Ident] = &[];
    let costs: Vec<(String, u32)> = scene
        .programs()
        .iter()
        .map(|program| {
            let state = if program.role == Role::Field {
                empty
            } else {
                &state[..]
            };
            let verified = verify(program, &context(state)).unwrap();
            (program.id.to_string(), verified.static_cost())
        })
        .collect();
    assert_eq!(
        costs,
        [
            // ld.cell x ld.const mul sin(4) ld.var mul fbm2(16 x 4) add
            // loop(1 + 4 x (i2fx lt if(1 + 1) break_if)) ld.param st.out st.out
            ("aurora".to_owned(), 4 + 4 + 2 + 64 + 1 + (1 + 4 * 5) + 3),
            // 3 ld.const, 3 rand.range (2), 3 st.state, ld.param
            ("stars-spawn".to_owned(), 3 + 3 * 2 + 3 + 1),
            // 9 single-unit ops, if(1 + recycle 1), st.state
            ("stars-update".to_owned(), 9 + 2 + 1),
            (
                "stars-draw".to_owned(),
                3 + 2 + 2 + 1 + 1 + 2 + 1 + 1 + 2 + 1
            ),
        ]
    );
    // The draw program reads the pointer: without the capability it is rejected.
    let draw = scene.program("stars-draw").unwrap();
    let error = verify(
        draw,
        &VerifyContext {
            pointer: false,
            ..context(&state[..])
        },
    )
    .unwrap_err();
    assert_eq!(error.code, VerifyCode::PointerCapability);
    assert_eq!(error.pointer(3), "/programs/3/ops/6");
}

#[test]
fn verified_programs_run_with_the_resolved_bindings() {
    let f = Fixture::new();
    let mut uniforms = Uniforms::new(7, 60);
    uniforms.load_defaults(&f.scene);
    // speed (1.0) * --warp (1.0) + count as fx (10) -> intensity 11.
    let field = f.accept(&program(
        Role::Field,
        &["fx", "fx", "i32", "fx", "color"],
        &[],
        vec![
            op("ld.param", vec![r(0), Operand::Param(ident("speed"))]),
            op(
                "ld.var",
                vec![
                    r(1),
                    Operand::Var(ascii_program::CustomName::new("--warp").unwrap()),
                ],
            ),
            op("mul.fx", vec![r(0), r(0), r(1)]),
            op("ld.param", vec![r(2), Operand::Param(ident("count"))]),
            op("i2fx", vec![r(3), r(2)]),
            op("add.fx", vec![r(0), r(0), r(3)]),
            op("ld.param", vec![r(4), Operand::Param(ident("tint"))]),
            out_intensity(0),
            op("st.out", vec![Operand::Out(OutField::Fg), r(4)]),
        ],
    ));
    let mut out = CellOutput::default();
    Vm::new()
        .run_field(&field, &uniforms, &CellInput::default(), &mut out)
        .unwrap();
    assert_eq!(out.intensity, Some(11 * ONE));
    assert_eq!(out.fg, Some(0xff80_00ff));
    assert_eq!(out.glyph, None);

    // Spawn, update (recycling) and draw share the state layout of the node.
    let spawn = f.accept(&program(
        Role::ParticleSpawn,
        &["fx", "fx", "i32"],
        &[ONE, -ONE],
        vec![
            op("ld.const", vec![r(0), Operand::Const(0)]),
            op("ld.slot", vec![r(2)]),
            op("i2fx", vec![r(1), r(2)]),
            op("st.state", vec![Operand::State(ident("x")), r(1)]),
            op("st.state", vec![Operand::State(ident("y")), r(0)]),
            op("ld.const", vec![r(0), Operand::Const(1)]),
            op("st.state", vec![Operand::State(ident("z")), r(0)]),
        ],
    ));
    let mut state = [0; 3];
    let mut rng = 5;
    Vm::new()
        .run_spawn(&spawn, &uniforms, 3, &mut rng, &mut state)
        .unwrap();
    assert_eq!(state, [3 * ONE, ONE, -ONE]);
    let update = f.accept(&program(
        Role::ParticleUpdate,
        &["fx", "fx", "bool"],
        &[0],
        vec![
            op("ld.state", vec![r(0), Operand::State(ident("z"))]),
            op("ld.const", vec![r(1), Operand::Const(0)]),
            op("lt.fx", vec![r(2), r(0), r(1)]),
            op("if", vec![r(2)]),
            op("recycle", vec![]),
            op("end", vec![]),
        ],
    ));
    let result = Vm::new()
        .run_update(&update, &uniforms, 3, &mut rng, &mut state)
        .unwrap();
    assert!(result.recycle);
    let draw = f.accept(&program(
        Role::ParticleDraw,
        &["fx", "fx", "vec2"],
        &[],
        vec![
            op("ld.state", vec![r(0), Operand::State(ident("x"))]),
            op("ld.state", vec![r(1), Operand::State(ident("y"))]),
            op("vec2", vec![r(2), r(0), r(1)]),
            op("st.pos", vec![r(2)]),
        ],
    ));
    let mut drawn = DrawOutput::default();
    Vm::new()
        .run_draw(&draw, &uniforms, 3, &state, &mut drawn)
        .unwrap();
    assert_eq!(drawn.pos, Some([3 * ONE, ONE]));
    // Entry points refuse programs of another role and mismatched state.
    assert!(
        Vm::new()
            .run_draw(&update, &uniforms, 0, &state, &mut drawn)
            .is_err()
    );
    assert!(
        Vm::new()
            .run_update(&update, &uniforms, 0, &mut rng, &mut [0; 2])
            .is_err()
    );
}

#[test]
fn parameter_values_are_validated_never_clamped() {
    use ascii_program::{ParamValue, UniformError};
    let f = Fixture::new();
    let mut uniforms = Uniforms::new(0, 60);
    let params = f.scene.params();
    assert_eq!(
        uniforms.set_param_value(params, "speed", ParamValue::Number(655_361)),
        Err(UniformError::OutOfRange)
    );
    assert_eq!(
        uniforms.set_param_value(params, "speed", ParamValue::Int(1)),
        Err(UniformError::WrongType)
    );
    assert_eq!(
        uniforms.set_param_value(params, "nope", ParamValue::Int(1)),
        Err(UniformError::UnknownParameter)
    );
    uniforms
        .set_param_value(params, "count", ParamValue::Int(100))
        .unwrap();
    assert_eq!(uniforms.param(1), [100, 0, 0]);
}
