//! SDK-002 property tests: for random verified programs of every role, execution never panics,
//! never uses more work than the verifier's static cost, and two runs are byte-identical even
//! on a register file dirtied by another program. Random unverified programs never panic the
//! verifier.

use ascii_program::fixed::ONE;
use ascii_program::ir::{Ident, Op, Operand, Program};
use ascii_program::opcodes::{
    CellField, INTRINSICS, Intrinsic, OPCODES, Opcode, OutField, PointerField, RegType, Role,
    TimeField,
};
use ascii_program::{
    CellInput, CellOutput, CustomName, DrawOutput, ParamValue, SceneProgram, Uniforms,
    VerifiedProgram, VerifyContext, Vm, decode_sections, intrinsic_signature, out_type, verify,
};
use proptest::prelude::*;
use serde_json::json;

/// Register layout of every generated program: (type, first register, count).
const LAYOUT: [(RegType, u16, u16); 6] = [
    (RegType::Fx, 0, 8),
    (RegType::I32, 8, 4),
    (RegType::Bool, 12, 4),
    (RegType::Vec2, 16, 2),
    (RegType::Vec3, 18, 2),
    (RegType::Color, 20, 2),
];
const REGISTERS: usize = 22;
/// Interesting constants: zero, one, extremes and their neighbours.
const CONSTS: [i32; 10] = [
    0,
    1,
    -1,
    ONE,
    -ONE,
    ONE / 2,
    i32::MAX,
    i32::MIN,
    3 * ONE,
    0x7fe0_c0ff,
];

fn scene() -> SceneProgram {
    decode_sections(&json!({
        "scene_version": "1.4",
        "params": [
            { "id": "speed", "type": "number", "default": 65536, "min": -655360, "max": 655360, "label": "Speed" },
            { "id": "count", "type": "int", "default": 10, "min": -100, "max": 100, "label": "Count" },
            { "id": "on", "type": "bool", "default": true, "label": "On" },
            { "id": "tint", "type": "color", "default": "#ff8000ff", "label": "Tint" },
            { "id": "mode", "type": "choice", "default": "b", "options": ["a", "b", "c"], "label": "Mode" },
        ],
        "style": {
            "properties": [
                { "name": "--warp", "syntax": "number", "inherits": true, "initial": { "num": 65536 } },
                { "name": "--n", "syntax": "integer", "inherits": true, "initial": { "int": 3 } },
                { "name": "--c", "syntax": "color", "inherits": true, "initial": { "color": "#102030ff" } },
                { "name": "--a", "syntax": "angle", "inherits": true, "initial": { "angle": 5898240 } },
            ],
            "conditions": [], "rules": [], "keyframes": [], "animations": [], "transitions": [],
        },
    }))
    .unwrap()
    .unwrap()
}

/// Deterministic gene reader.
struct Genes<'a> {
    genes: &'a [u32],
    at: usize,
}

impl Genes<'_> {
    fn next(&mut self) -> u32 {
        let gene = self
            .genes
            .get(self.at % self.genes.len().max(1))
            .copied()
            .unwrap_or(0);
        self.at += 1;
        gene.rotate_left((self.at % 31) as u32) ^ (self.at as u32).wrapping_mul(0x9e37_79b9)
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n.max(1)
    }

    fn reg(&mut self, ty: RegType) -> Operand {
        let (_, first, count) = LAYOUT.iter().find(|(t, _, _)| *t == ty).unwrap();
        Operand::Reg(first + self.below(usize::from(*count)) as u16)
    }

    fn any_scalar(&mut self) -> RegType {
        [RegType::Fx, RegType::I32, RegType::Bool, RegType::Color][self.below(4)]
    }

    fn any_type(&mut self) -> RegType {
        LAYOUT[self.below(LAYOUT.len())].0
    }
}

fn types(mnemonic: &str, genes: &mut Genes<'_>) -> Option<Vec<RegType>> {
    use RegType::{Bool, Fx, I32, Vec2, Vec3};
    let (stem, suffix) = mnemonic.rsplit_once('.').unwrap_or((mnemonic, ""));
    let scalar = match suffix {
        "fx" => Some(Fx),
        "i32" => Some(I32),
        _ => None,
    };
    let vector = match suffix {
        "v2" => Some(Vec2),
        "v3" => Some(Vec3),
        _ => None,
    };
    Some(match (stem, scalar, vector) {
        ("add" | "sub" | "mul" | "div" | "mod" | "min" | "max" | "step", Some(t), _) => {
            vec![t, t, t]
        }
        ("neg" | "abs" | "floor" | "ceil" | "round" | "fract" | "sign", Some(t), _) => vec![t, t],
        ("clamp" | "mix" | "smoothstep", Some(t), _) => vec![t, t, t, t],
        ("eq" | "ne" | "lt" | "le" | "gt" | "ge", Some(t), _) => vec![Bool, t, t],
        ("add" | "sub" | "mul", _, Some(v)) => vec![v, v, v],
        ("scale", _, Some(v)) => vec![v, v, Fx],
        ("mix", _, Some(v)) => vec![v, v, v, Fx],
        ("dot", _, Some(v)) => vec![Fx, v, v],
        ("length", _, Some(v)) => vec![Fx, v],
        ("normalize", _, Some(v)) => vec![v, v],
        ("and" | "or", _, _) => vec![Bool, Bool, Bool],
        ("not", _, _) => vec![Bool, Bool],
        ("select", _, _) => {
            let t = genes.any_type();
            vec![t, Bool, t, t]
        }
        ("i2fx", _, _) => vec![Fx, I32],
        ("fx2i", _, _) => vec![I32, Fx],
        ("vec2", _, _) => vec![Vec2, Fx, Fx],
        ("vec3", _, _) => vec![Vec3, Fx, Fx, Fx],
        ("x" | "y", _, _) => vec![Fx, if genes.below(2) == 0 { Vec2 } else { Vec3 }],
        ("z", _, _) => vec![Fx, Vec3],
        ("rotate2", _, _) => vec![Vec2, Vec2, Fx],
        ("mov", _, _) => {
            let t = genes.any_type();
            vec![t, t]
        }
        _ => return None,
    })
}

/// One random well-typed, role-legal, non-control op (or `None` to skip this gene).
fn random_op(role: Role, genes: &mut Genes<'_>, state: &[Ident]) -> Option<Op> {
    let spec = &OPCODES[genes.below(OPCODES.len())];
    if !spec.roles.contains(role) {
        return None;
    }
    let operands = match spec.opcode {
        Opcode::If
        | Opcode::Else
        | Opcode::End
        | Opcode::Loop
        | Opcode::BreakIf
        | Opcode::ContinueIf => return None,
        Opcode::LdConst => vec![
            {
                let ty = genes.any_scalar();
                genes.reg(ty)
            },
            Operand::Const(genes.below(CONSTS.len()) as u16),
        ],
        Opcode::LdParam => {
            let (id, ty) = [
                ("speed", RegType::Fx),
                ("count", RegType::I32),
                ("on", RegType::Bool),
                ("tint", RegType::Color),
                ("mode", RegType::I32),
            ][genes.below(5)];
            vec![genes.reg(ty), Operand::Param(Ident::new(id).unwrap())]
        }
        Opcode::LdVar => {
            let (name, ty) = [
                ("--warp", RegType::Fx),
                ("--n", RegType::I32),
                ("--c", RegType::Color),
                ("--a", RegType::Fx),
            ][genes.below(4)];
            vec![genes.reg(ty), Operand::Var(CustomName::new(name).unwrap())]
        }
        Opcode::LdCell => {
            let field = CellField::ALL[genes.below(CellField::ALL.len())];
            let ty = match field {
                CellField::Pos | CellField::Uv | CellField::Px => RegType::Vec2,
                _ => RegType::I32,
            };
            vec![genes.reg(ty), Operand::Cell(field)]
        }
        Opcode::LdTime => {
            let field = TimeField::ALL[genes.below(TimeField::ALL.len())];
            let ty = if field == TimeField::Tick {
                RegType::I32
            } else {
                RegType::Fx
            };
            vec![genes.reg(ty), Operand::Time(field)]
        }
        Opcode::LdCycle => vec![genes.reg(RegType::Fx), genes.reg(RegType::Fx)],
        Opcode::LdPointer => {
            let field = PointerField::ALL[genes.below(PointerField::ALL.len())];
            let ty = match field {
                PointerField::Pos => RegType::Vec2,
                PointerField::X | PointerField::Y => RegType::Fx,
                _ => RegType::Bool,
            };
            vec![genes.reg(ty), Operand::Pointer(field)]
        }
        Opcode::LdState => vec![
            genes.reg(RegType::Fx),
            Operand::State(state[genes.below(state.len())].clone()),
        ],
        Opcode::LdSlot => vec![genes.reg(RegType::I32)],
        Opcode::Call => {
            let f = INTRINSICS[genes.below(INTRINSICS.len())].intrinsic;
            let (result, args) = intrinsic_signature(f);
            let mut operands = vec![genes.reg(result), Operand::Intrinsic(f)];
            operands.extend(args.iter().map(|ty| genes.reg(*ty)));
            if f == Intrinsic::NoiseFbm2 {
                operands.push(Operand::Octaves(1 + genes.below(6) as u16));
            }
            operands
        }
        Opcode::StOut => {
            let field = OutField::ALL[genes.below(OutField::ALL.len())];
            vec![Operand::Out(field), genes.reg(out_type(field))]
        }
        Opcode::StState => vec![
            Operand::State(state[genes.below(state.len())].clone()),
            genes.reg(RegType::Fx),
        ],
        Opcode::StPos => vec![genes.reg(RegType::Vec2)],
        Opcode::Recycle => vec![],
        opcode => {
            let types = types(opcode.mnemonic(), genes)?;
            types.into_iter().map(|ty| genes.reg(ty)).collect()
        }
    };
    Some(Op {
        opcode: spec.opcode,
        operands,
    })
}

/// A random structured program for `role`, closed with the role's required outputs.
fn random_program(role: Role, genes: &[u32], state: &[Ident]) -> Program {
    let mut genes = Genes { genes, at: 0 };
    let mut ops = Vec::new();
    // Open blocks: true for loops.
    let mut open: Vec<bool> = Vec::new();
    let mut else_allowed: Vec<bool> = Vec::new();
    let length = 4 + genes.below(60);
    for _ in 0..length {
        match genes.below(12) {
            0 if open.len() < 6 => {
                ops.push(Op {
                    opcode: Opcode::If,
                    operands: vec![genes.reg(RegType::Bool)],
                });
                open.push(false);
                else_allowed.push(true);
            }
            1 if open.iter().filter(|is_loop| **is_loop).count() < 2 => {
                let trip = 1 + genes.below(15) as u16;
                ops.push(Op {
                    opcode: Opcode::Loop,
                    operands: vec![Operand::Trip(trip), genes.reg(RegType::I32)],
                });
                open.push(true);
                else_allowed.push(false);
            }
            2 if !open.is_empty() => {
                if else_allowed.last() == Some(&true) && genes.below(2) == 0 {
                    ops.push(Op {
                        opcode: Opcode::Else,
                        operands: vec![],
                    });
                    *else_allowed.last_mut().unwrap() = false;
                } else {
                    ops.push(Op {
                        opcode: Opcode::End,
                        operands: vec![],
                    });
                    open.pop();
                    else_allowed.pop();
                }
            }
            3 if open.contains(&true) => ops.push(Op {
                opcode: if genes.below(2) == 0 {
                    Opcode::BreakIf
                } else {
                    Opcode::ContinueIf
                },
                operands: vec![genes.reg(RegType::Bool)],
            }),
            _ => {
                if let Some(op) = random_op(role, &mut genes, state) {
                    ops.push(op);
                }
            }
        }
    }
    for _ in open {
        ops.push(Op {
            opcode: Opcode::End,
            operands: vec![],
        });
    }
    match role {
        Role::Field => ops.push(Op {
            opcode: Opcode::StOut,
            operands: vec![Operand::Out(OutField::Intensity), genes.reg(RegType::Fx)],
        }),
        Role::ParticleSpawn => {
            for field in state {
                ops.push(Op {
                    opcode: Opcode::StState,
                    operands: vec![Operand::State(field.clone()), genes.reg(RegType::Fx)],
                });
            }
        }
        Role::ParticleDraw => ops.push(Op {
            opcode: Opcode::StPos,
            operands: vec![genes.reg(RegType::Vec2)],
        }),
        Role::ParticleUpdate => {}
    }
    let mut regs = Vec::with_capacity(REGISTERS);
    for (ty, _, count) in LAYOUT {
        regs.extend(std::iter::repeat_n(ty, usize::from(count)));
    }
    Program {
        id: Ident::new("random").unwrap(),
        role,
        ir_version: 1,
        regs,
        consts: CONSTS.to_vec(),
        ops,
    }
}

fn uniforms(scene: &SceneProgram, inputs: &[i32; 12]) -> Box<Uniforms> {
    let mut uniforms = Uniforms::new(inputs[0] as u64 ^ 0xabcd, 60);
    uniforms.load_defaults(scene);
    let params = scene.params();
    let _ = uniforms.set_param_value(params, "speed", ParamValue::Number(inputs[1] % 655_360));
    let _ = uniforms.set_param_value(params, "count", ParamValue::Int(inputs[2] % 100));
    uniforms.set_var(0, [inputs[3], 0, 0]);
    uniforms.set_var(3, [inputs[4], 0, 0]);
    for step in 0..(inputs[5].unsigned_abs() % 500) {
        uniforms
            .clock
            .advance(inputs[6].unsigned_abs() % (4 * ONE as u32) + step % 3);
    }
    uniforms.pointer.pos = [inputs[7], inputs[8]];
    uniforms.pointer.active = inputs[9] & 1 == 1;
    uniforms.pointer.down = inputs[9] & 2 == 2;
    uniforms.ramp_len = (inputs[10].unsigned_abs() % 70) as u16;
    uniforms
}

fn cell(inputs: &[i32; 12]) -> CellInput {
    CellInput {
        pos: [inputs[1], inputs[2]],
        uv: [inputs[3] & 0xffff, inputs[4] & 0xffff],
        px: [inputs[5], inputs[6]],
        col: inputs[7].rem_euclid(1024),
        row: inputs[8].rem_euclid(1024),
        cols: 1024,
        rows: 1024,
    }
}

/// Runs a verified program once on `vm`, returning its outputs as bytes and the work used.
fn run(
    vm: &mut Vm,
    program: &VerifiedProgram,
    uniforms: &Uniforms,
    inputs: &[i32; 12],
) -> (Vec<u8>, u32) {
    let mut bytes = Vec::new();
    let work = match program.role() {
        Role::Field => {
            let mut out = CellOutput::default();
            let work = vm
                .run_field(program, uniforms, &cell(inputs), &mut out)
                .unwrap();
            bytes.extend(format!("{out:?}").bytes());
            work
        }
        Role::ParticleSpawn => {
            let mut state = [7; 3];
            let mut rng = inputs[11] as u64;
            let work = vm
                .run_spawn(
                    program,
                    uniforms,
                    inputs[10].unsigned_abs() % 20_000,
                    &mut rng,
                    &mut state,
                )
                .unwrap();
            bytes.extend(format!("{state:?}{rng}").bytes());
            work
        }
        Role::ParticleUpdate => {
            let mut state = [inputs[1], inputs[2], inputs[3]];
            let mut rng = inputs[11] as u64;
            let result = vm
                .run_update(
                    program,
                    uniforms,
                    inputs[10].unsigned_abs() % 20_000,
                    &mut rng,
                    &mut state,
                )
                .unwrap();
            bytes.extend(format!("{state:?}{rng}{}", result.recycle).bytes());
            result.work
        }
        Role::ParticleDraw => {
            let state = [inputs[1], inputs[2], inputs[3]];
            let mut out = DrawOutput::default();
            let work = vm
                .run_draw(
                    program,
                    uniforms,
                    inputs[10].unsigned_abs() % 20_000,
                    &state,
                    &mut out,
                )
                .unwrap();
            bytes.extend(format!("{out:?}").bytes());
            work
        }
    };
    (bytes, work)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 384, ..ProptestConfig::default() })]

    #[test]
    fn verified_programs_are_total_bounded_and_deterministic(
        role_index in 0_usize..4,
        genes in proptest::collection::vec(any::<u32>(), 1..96),
        dirty in proptest::collection::vec(any::<u32>(), 1..32),
        inputs in any::<[i32; 12]>(),
    ) {
        let scene = scene();
        let state = [Ident::new("x").unwrap(), Ident::new("y").unwrap(), Ident::new("z").unwrap()];
        let role = Role::ALL[role_index];
        let context = VerifyContext {
            params: scene.params(),
            properties: &scene.style.as_ref().unwrap().properties,
            state: if role == Role::Field { &[] } else { &state },
            pointer: true,
        };
        let program = random_program(role, &genes, &state);
        let verified = match verify(&program, &context) {
            Ok(verified) => verified,
            // Over-cost random programs are legitimately rejected.
            Err(error) => {
                prop_assert_eq!(error.code, ascii_program::VerifyCode::CostExceeded, "{}", error);
                return Ok(());
            }
        };
        let uniforms = uniforms(&scene, &inputs);
        let (first, work) = run(&mut Vm::new(), &verified, &uniforms, &inputs);
        prop_assert!(work <= verified.static_cost(), "work {} > static {}", work, verified.static_cost());

        // A VM dirtied by another verified program gives byte-identical results.
        let mut vm = Vm::new();
        let other = random_program(role, &dirty, &state);
        if let Ok(other) = verify(&other, &context) {
            let _ = run(&mut vm, &other, &uniforms, &inputs);
        }
        let (second, again) = run(&mut vm, &verified, &uniforms, &inputs);
        prop_assert_eq!(first, second);
        prop_assert_eq!(work, again);
    }

    #[test]
    fn arbitrary_programs_never_panic_the_verifier(
        role_index in 0_usize..4,
        raw in proptest::collection::vec((0_usize..OPCODES.len(), proptest::collection::vec(0_u16..40, 0..6)), 1..64),
        pointer in any::<bool>(),
    ) {
        let scene = scene();
        let state = [Ident::new("x").unwrap()];
        let ops = raw
            .iter()
            .map(|(opcode, operands)| Op {
                opcode: OPCODES[*opcode].opcode,
                operands: operands
                    .iter()
                    .map(|value| match value % 5 {
                        0 => Operand::Const(*value),
                        1 => Operand::Trip(*value),
                        2 => Operand::Octaves(*value),
                        _ => Operand::Reg(*value),
                    })
                    .collect(),
            })
            .collect();
        let program = Program {
            id: Ident::new("garbage").unwrap(),
            role: Role::ALL[role_index],
            ir_version: 1,
            regs: vec![RegType::Fx, RegType::Bool, RegType::I32, RegType::Vec2],
            consts: vec![1, 2, 3],
            ops,
        };
        let context = VerifyContext {
            params: scene.params(),
            properties: &scene.style.as_ref().unwrap().properties,
            state: &state,
            pointer,
        };
        if let Ok(verified) = verify(&program, &context) {
            // Anything accepted must also run within its static cost.
            let inputs = [3; 12];
            let uniforms = uniforms(&scene, &inputs);
            let (_, work) = run(&mut Vm::new(), &verified, &uniforms, &inputs);
            prop_assert!(work <= verified.static_cost());
        }
    }
}

#[test]
fn edge_case_arithmetic_through_the_vm_is_total() {
    // i32::MIN / -1, division by zero, sqrt of negatives, atan2(0, 0), log(0).
    let scene = scene();
    let context = VerifyContext {
        params: scene.params(),
        properties: &scene.style.as_ref().unwrap().properties,
        state: &[],
        pointer: false,
    };
    let reg = Operand::Reg;
    let op = |mnemonic: &str, operands: Vec<Operand>| Op {
        opcode: Opcode::parse(mnemonic).unwrap(),
        operands,
    };
    let call = |d: u16, f: Intrinsic, args: &[u16]| {
        let mut operands = vec![reg(d), Operand::Intrinsic(f)];
        operands.extend(args.iter().map(|a| reg(*a)));
        Op {
            opcode: Opcode::Call,
            operands,
        }
    };
    let program = Program {
        id: Ident::new("edges").unwrap(),
        role: Role::Field,
        ir_version: 1,
        regs: vec![
            RegType::I32,
            RegType::I32,
            RegType::I32,
            RegType::Fx,
            RegType::Fx,
            RegType::Fx,
            RegType::Fx,
            RegType::Fx,
            RegType::Fx,
        ],
        consts: vec![i32::MIN, -1, 0, -ONE],
        ops: vec![
            op("ld.const", vec![reg(0), Operand::Const(0)]),
            op("ld.const", vec![reg(1), Operand::Const(1)]),
            op("div.i32", vec![reg(2), reg(0), reg(1)]),
            op("ld.const", vec![reg(3), Operand::Const(0)]),
            op("ld.const", vec![reg(4), Operand::Const(2)]),
            op("div.fx", vec![reg(5), reg(3), reg(4)]),
            op("ld.const", vec![reg(6), Operand::Const(3)]),
            call(7, Intrinsic::Sqrt, &[6]),
            call(8, Intrinsic::Atan2, &[4, 4]),
            call(6, Intrinsic::Log, &[4]),
            op("add.fx", vec![reg(5), reg(5), reg(7)]),
            op("add.fx", vec![reg(5), reg(5), reg(8)]),
            op("st.out", vec![Operand::Out(OutField::Intensity), reg(5)]),
            op("st.out", vec![Operand::Out(OutField::Alpha), reg(6)]),
            op("st.out", vec![Operand::Out(OutField::Glyph), reg(2)]),
        ],
    };
    let verified = verify(&program, &context).unwrap();
    let mut out = CellOutput::default();
    Vm::new()
        .run_field(
            &verified,
            &Uniforms::new(0, 60),
            &CellInput::default(),
            &mut out,
        )
        .unwrap();
    assert_eq!(out.glyph, Some(i32::MAX)); // i32::MIN / -1 saturates
    assert_eq!(out.intensity, Some(0)); // MIN / 0 = 0, sqrt(-1) = 0, atan2(0, 0) = 0
    assert_eq!(out.alpha, Some(i32::MIN)); // log(0) is the minimum value
}

#[test]
fn the_generator_produces_mostly_verified_programs_of_every_role() {
    // Guards the property test: random programs must exercise the VM, not the rejection path.
    let scene = scene();
    let state = [
        Ident::new("x").unwrap(),
        Ident::new("y").unwrap(),
        Ident::new("z").unwrap(),
    ];
    for role in Role::ALL {
        let context = VerifyContext {
            params: scene.params(),
            properties: &scene.style.as_ref().unwrap().properties,
            state: if role == Role::Field { &[] } else { &state },
            pointer: true,
        };
        let mut accepted = 0;
        let mut ops = 0;
        for seed in 0..200_u32 {
            let genes: Vec<u32> = (0..64)
                .map(|i| (seed * 7_919 + i).wrapping_mul(2_654_435_761))
                .collect();
            let program = random_program(role, &genes, &state);
            match verify(&program, &context) {
                Ok(_) => {
                    accepted += 1;
                    ops += program.ops.len();
                }
                Err(error) => assert_eq!(
                    error.code,
                    ascii_program::VerifyCode::CostExceeded,
                    "{role:?}: {error}"
                ),
            }
        }
        assert!(accepted >= 150, "{role:?}: only {accepted} of 200 verified");
        assert!(
            ops >= accepted * 8,
            "{role:?}: programs too short ({ops} ops)"
        );
    }
}
