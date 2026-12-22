//! Structure-aware program generation and the VM oracle of the `program_vm` target (SDK-012).
//!
//! Raw bytes drive a generator of *typed, structured* programs (balanced `if`/`else`/`loop`
//! blocks, role-legal loads and stores, well-typed registers), so most inputs reach the VM
//! rather than stopping at the verifier. Header flags push programs to the static limits: 256
//! registers, 1,024 constants, 4,096 ops, 64 nested blocks, 3 nested loops, 16 state fields,
//! and occasionally inject one ill-typed or out-of-range operand so the verifier's rejections
//! are covered too. When the input runs out, a SplitMix64 stream seeded by the input continues
//! it, so the mapping stays deterministic.
//!
//! Oracles for every program the verifier accepts:
//!
//! - the canonical encoding decodes back to the same program;
//! - every invocation returns `Ok` and uses at most the verifier's static cost (fuel);
//! - a second run on a VM dirtied by other inputs is byte-identical;
//! - with fuel lowered below the work used, the VM stops cleanly with `Exhausted`.
//!
//! Shared by the fuzz targets and the sweeps via `#[path]`.

#![allow(dead_code)]

use ascii_program::fixed::ONE;
use ascii_program::ir::{Ident, Op, Operand, Program};
use ascii_program::limits::{
    MAX_BLOCK_NESTING, MAX_CONSTANTS, MAX_LOOP_NESTING, MAX_OPS_PER_PROGRAM, MAX_REGISTERS,
    MAX_STATE_FIELDS, MAX_STATIC_COST, MAX_TRIP_PRODUCT,
};
use ascii_program::opcodes::{
    CellField, INTRINSICS, Intrinsic, OPCODES, Opcode, OutField, PointerField, RegType, Role,
    TimeField,
};
use ascii_program::{
    CellInput, CellOutput, CustomName, DrawOutput, ExecError, ParamValue, SceneProgram, Uniforms,
    VerifiedProgram, VerifyContext, Vm, decode_sections, encode, intrinsic_signature, out_type,
    verify,
};

use crate::mutate::Rng;

/// Constants worth loading: zero, one, the extremes and their neighbours.
const INTERESTING: [i32; 14] = [
    0,
    1,
    -1,
    ONE,
    -ONE,
    ONE / 2,
    i32::MAX,
    i32::MIN,
    i32::MAX - 1,
    i32::MIN + 1,
    3 * ONE,
    0x7fe0_c0ff,
    0x0000_8000,
    -0x0000_8000,
];

/// The scene every generated program is verified against: one parameter of each kind and a
/// registered custom property of each syntax the VM loads.
#[must_use]
pub fn scene() -> SceneProgram {
    decode_sections(&serde_json::json!({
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
    .expect("the generator scene decodes")
    .expect("the generator scene has sections")
}

const PARAMS: [(&str, RegType); 5] = [
    ("speed", RegType::Fx),
    ("count", RegType::I32),
    ("on", RegType::Bool),
    ("tint", RegType::Color),
    ("mode", RegType::I32),
];
const VARS: [(&str, RegType); 4] = [
    ("--warp", RegType::Fx),
    ("--n", RegType::I32),
    ("--c", RegType::Color),
    ("--a", RegType::Fx),
];

/// Bytes first, then a stream seeded by the bytes.
pub struct Source<'a> {
    data: &'a [u8],
    at: usize,
    rng: Rng,
}

impl<'a> Source<'a> {
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for &byte in data {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        Self {
            data,
            at: 0,
            rng: Rng::new(hash),
        }
    }

    pub fn byte(&mut self) -> u8 {
        if let Some(&byte) = self.data.get(self.at) {
            self.at += 1;
            byte
        } else {
            self.rng.next_u64() as u8
        }
    }

    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes([self.byte(), self.byte()])
    }

    pub fn i32(&mut self) -> i32 {
        i32::from_le_bytes([self.byte(), self.byte(), self.byte(), self.byte()])
    }

    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else if n <= 256 {
            usize::from(self.byte()) % n
        } else {
            usize::from(self.u16()) % n
        }
    }

    pub fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    /// An interesting or raw 32-bit value.
    pub fn value(&mut self) -> i32 {
        if self.chance(2) {
            INTERESTING[self.below(INTERESTING.len())]
        } else {
            self.i32()
        }
    }
}

/// Register file layout: the first register and count of each type.
#[derive(Clone, Debug)]
pub struct Layout {
    ranges: [(RegType, u16, u16); 6],
}

impl Layout {
    fn new(source: &mut Source<'_>, fill: bool) -> Self {
        let mut ranges = [(RegType::Fx, 0, 0); 6];
        let mut next = 0u16;
        for (slot, ty) in RegType::ALL.into_iter().enumerate() {
            let want = if fill {
                (MAX_REGISTERS / RegType::ALL.len()) as u16 + u16::from(slot < 4)
            } else {
                1 + source.below(12) as u16
            };
            let count = want.min(MAX_REGISTERS as u16 - next).max(1);
            ranges[slot] = (ty, next, count);
            next += count;
        }
        Self { ranges }
    }

    fn regs(&self) -> Vec<RegType> {
        let mut regs = Vec::new();
        for (ty, _, count) in self.ranges {
            regs.extend(std::iter::repeat_n(ty, usize::from(count)));
        }
        regs.truncate(MAX_REGISTERS);
        regs
    }

    fn reg(&self, ty: RegType, source: &mut Source<'_>) -> Operand {
        let (_, first, count) = self
            .ranges
            .iter()
            .find(|(t, _, _)| *t == ty)
            .copied()
            .unwrap();
        Operand::Reg(first + source.below(usize::from(count)) as u16)
    }
}

fn any_type(source: &mut Source<'_>) -> RegType {
    RegType::ALL[source.below(RegType::ALL.len())]
}

fn any_scalar(source: &mut Source<'_>) -> RegType {
    [RegType::Fx, RegType::I32, RegType::Bool, RegType::Color][source.below(4)]
}

/// Operand types of the plain register ops, from the mnemonic's stem and suffix.
fn register_types(mnemonic: &str, source: &mut Source<'_>) -> Option<Vec<RegType>> {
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
            let t = any_type(source);
            vec![t, Bool, t, t]
        }
        ("i2fx", _, _) => vec![Fx, I32],
        ("fx2i", _, _) => vec![I32, Fx],
        ("vec2", _, _) => vec![Vec2, Fx, Fx],
        ("vec3", _, _) => vec![Vec3, Fx, Fx, Fx],
        ("x" | "y", _, _) => vec![Fx, if source.chance(2) { Vec2 } else { Vec3 }],
        ("z", _, _) => vec![Fx, Vec3],
        ("rotate2", _, _) => vec![Vec2, Vec2, Fx],
        ("mov", _, _) => {
            let t = any_type(source);
            vec![t, t]
        }
        _ => return None,
    })
}

/// One well-typed, role-legal, non-control op, or `None` to skip.
fn random_op(
    role: Role,
    layout: &Layout,
    consts: usize,
    state: &[Ident],
    pointer: bool,
    source: &mut Source<'_>,
) -> Option<Op> {
    let spec = &OPCODES[source.below(OPCODES.len())];
    if !spec.roles.contains(role) || (spec.opcode == Opcode::LdPointer && !pointer) {
        return None;
    }
    let reg = |ty, source: &mut Source<'_>| layout.reg(ty, source);
    let operands = match spec.opcode {
        Opcode::If
        | Opcode::Else
        | Opcode::End
        | Opcode::Loop
        | Opcode::BreakIf
        | Opcode::ContinueIf => return None,
        Opcode::LdConst => {
            let ty = any_scalar(source);
            vec![reg(ty, source), Operand::Const(source.below(consts) as u16)]
        }
        Opcode::LdParam => {
            let (id, ty) = PARAMS[source.below(PARAMS.len())];
            vec![reg(ty, source), Operand::Param(Ident::new(id).unwrap())]
        }
        Opcode::LdVar => {
            let (name, ty) = VARS[source.below(VARS.len())];
            vec![
                reg(ty, source),
                Operand::Var(CustomName::new(name).unwrap()),
            ]
        }
        Opcode::LdCell => {
            let field = CellField::ALL[source.below(CellField::ALL.len())];
            let ty = match field {
                CellField::Pos | CellField::Uv | CellField::Px => RegType::Vec2,
                _ => RegType::I32,
            };
            vec![reg(ty, source), Operand::Cell(field)]
        }
        Opcode::LdTime => {
            let field = TimeField::ALL[source.below(TimeField::ALL.len())];
            let ty = if field == TimeField::Tick {
                RegType::I32
            } else {
                RegType::Fx
            };
            vec![reg(ty, source), Operand::Time(field)]
        }
        Opcode::LdCycle => vec![reg(RegType::Fx, source), reg(RegType::Fx, source)],
        Opcode::LdPointer => {
            let field = PointerField::ALL[source.below(PointerField::ALL.len())];
            let ty = match field {
                PointerField::Pos => RegType::Vec2,
                PointerField::X | PointerField::Y => RegType::Fx,
                _ => RegType::Bool,
            };
            vec![reg(ty, source), Operand::Pointer(field)]
        }
        Opcode::LdState if !state.is_empty() => vec![
            reg(RegType::Fx, source),
            Operand::State(state[source.below(state.len())].clone()),
        ],
        Opcode::LdSlot => vec![reg(RegType::I32, source)],
        Opcode::Call => {
            let f = INTRINSICS[source.below(INTRINSICS.len())].intrinsic;
            let (result, args) = intrinsic_signature(f);
            let mut operands = vec![reg(result, source), Operand::Intrinsic(f)];
            operands.extend(args.iter().map(|ty| reg(*ty, source)));
            if f == Intrinsic::NoiseFbm2 {
                operands.push(Operand::Octaves(1 + source.below(6) as u16));
            }
            operands
        }
        Opcode::StOut => {
            let field = OutField::ALL[source.below(OutField::ALL.len())];
            vec![Operand::Out(field), reg(out_type(field), source)]
        }
        Opcode::StState if !state.is_empty() => vec![
            Operand::State(state[source.below(state.len())].clone()),
            reg(RegType::Fx, source),
        ],
        Opcode::StPos => vec![reg(RegType::Vec2, source)],
        Opcode::Recycle => vec![],
        Opcode::LdState | Opcode::StState => return None,
        opcode => {
            let types = register_types(opcode.mnemonic(), source)?;
            types.into_iter().map(|ty| reg(ty, source)).collect()
        }
    };
    Some(Op {
        opcode: spec.opcode,
        operands,
    })
}

/// Work units of one execution of `op`, as the verifier counts them.
fn op_cost(op: &Op) -> u64 {
    let spec = OPCODES
        .iter()
        .find(|spec| spec.opcode == op.opcode)
        .expect("every opcode has a spec");
    let mut cost = u64::from(spec.cost);
    let intrinsic = op.operands.iter().find_map(|operand| match operand {
        Operand::Intrinsic(f) => Some(*f),
        _ => None,
    });
    if let Some(f) = intrinsic {
        let spec = INTRINSICS
            .iter()
            .find(|spec| spec.intrinsic == f)
            .expect("every intrinsic has a spec");
        let octaves = op.operands.iter().find_map(|operand| match operand {
            Operand::Octaves(n) => Some(u64::from(*n)),
            _ => None,
        });
        cost += u64::from(spec.cost)
            * if spec.cost_per_octave {
                octaves.unwrap_or(1)
            } else {
                1
            };
    }
    cost
}

/// A generated program and the context it is verified in.
pub struct Generated {
    pub program: Program,
    pub state: Vec<Ident>,
    pub pointer: bool,
}

/// Generates one program from `data`.
#[must_use]
pub fn generate(data: &[u8]) -> Generated {
    let mut source = Source::new(data);
    let role = Role::ALL[source.below(4)];
    let flags = source.byte();
    let fill_registers = flags & 0x01 != 0;
    let many_consts = flags & 0x02 != 0;
    let long = flags & 0x04 != 0;
    let pointer = flags & 0x08 == 0;
    let deep = flags & 0x10 != 0;
    let inject = flags & 0x20 != 0 && source.chance(2);
    let wide_state = flags & 0x40 != 0;

    let layout = Layout::new(&mut source, fill_registers);
    let const_count = if many_consts {
        MAX_CONSTANTS - source.below(4)
    } else {
        1 + source.below(24)
    };
    let consts: Vec<i32> = (0..const_count).map(|_| source.value()).collect();
    let state: Vec<Ident> = if role == Role::Field {
        Vec::new()
    } else {
        let count = if wide_state {
            MAX_STATE_FIELDS
        } else {
            1 + source.below(4)
        };
        (0..count)
            .map(|i| Ident::new(&format!("s{i}")).unwrap())
            .collect()
    };

    let length = if long {
        MAX_OPS_PER_PROGRAM - 64 - source.below(256)
    } else {
        4 + source.below(120)
    };
    let mut ops: Vec<Op> = Vec::with_capacity(length + 80);
    // Open blocks: the loop's trip count (0 for an `if`) and whether an `if` may still take an
    // `else`.
    let mut open: Vec<(u32, bool)> = Vec::new();
    let max_blocks = if deep { MAX_BLOCK_NESTING } else { 6 };
    // Most programs stay inside the static budgets (trip product, cost) so they reach the VM;
    // one in sixteen ignores them so the verifier's rejections stay covered.
    let respect_budgets = !source.chance(16);
    let mut cost: u64 = 0;
    let mut attempts = 0usize;
    while ops.len() < length && attempts < length * 8 {
        attempts += 1;
        let loops = open.iter().filter(|(trip, _)| *trip > 0).count();
        let product: u32 = open
            .iter()
            .filter(|(trip, _)| *trip > 0)
            .map(|(trip, _)| *trip)
            .product();
        let op = match source.below(if deep { 6 } else { 12 }) {
            0 if open.len() < max_blocks => {
                open.push((0, true));
                Op {
                    opcode: Opcode::If,
                    operands: vec![layout.reg(RegType::Bool, &mut source)],
                }
            }
            1 if loops < MAX_LOOP_NESTING && open.len() < max_blocks => {
                let room = (MAX_TRIP_PRODUCT / product.max(1)).max(1) as usize;
                let span = if respect_budgets && long {
                    // A long program spends its cost budget on length, not iterations.
                    1
                } else if respect_budgets {
                    room.min(if source.chance(8) { 256 } else { 16 })
                } else {
                    300
                };
                let trip = 1 + source.below(span) as u16;
                open.push((u32::from(trip), false));
                Op {
                    opcode: Opcode::Loop,
                    operands: vec![Operand::Trip(trip), layout.reg(RegType::I32, &mut source)],
                }
            }
            2 if !open.is_empty() => {
                let (_, else_allowed) = open.last().copied().unwrap();
                if else_allowed && source.chance(2) {
                    open.last_mut().unwrap().1 = false;
                    Op {
                        opcode: Opcode::Else,
                        operands: vec![],
                    }
                } else {
                    open.pop();
                    Op {
                        opcode: Opcode::End,
                        operands: vec![],
                    }
                }
            }
            3 if loops > 0 => Op {
                opcode: if source.chance(2) {
                    Opcode::BreakIf
                } else {
                    Opcode::ContinueIf
                },
                operands: vec![layout.reg(RegType::Bool, &mut source)],
            },
            _ => {
                let Some(op) = random_op(role, &layout, consts.len(), &state, pointer, &mut source)
                else {
                    continue;
                };
                let unit = op_cost(&op);
                if respect_budgets {
                    // Long programs keep to the cheapest ops so they fit the cost budget.
                    if long && unit > 1 {
                        continue;
                    }
                    // Reserve room for the closing ends and the role's required stores.
                    let reserve = 64 + 4 * state.len() as u64;
                    if cost + unit * u64::from(product) + reserve > u64::from(MAX_STATIC_COST) {
                        break;
                    }
                }
                op
            }
        };
        cost += op_cost(&op) * u64::from(product);
        ops.push(op);
    }
    for _ in 0..open.len() {
        ops.push(Op {
            opcode: Opcode::End,
            operands: vec![],
        });
    }
    match role {
        Role::Field => ops.push(Op {
            opcode: Opcode::StOut,
            operands: vec![
                Operand::Out(OutField::Intensity),
                layout.reg(RegType::Fx, &mut source),
            ],
        }),
        Role::ParticleSpawn => {
            for field in &state {
                ops.push(Op {
                    opcode: Opcode::StState,
                    operands: vec![
                        Operand::State(field.clone()),
                        layout.reg(RegType::Fx, &mut source),
                    ],
                });
            }
        }
        Role::ParticleDraw => ops.push(Op {
            opcode: Opcode::StPos,
            operands: vec![layout.reg(RegType::Vec2, &mut source)],
        }),
        Role::ParticleUpdate => {}
    }
    ops.truncate(MAX_OPS_PER_PROGRAM);
    if inject && !ops.is_empty() {
        // One hostile operand: an out-of-range register, constant or trip, or a swapped kind.
        let at = source.below(ops.len());
        let op = &mut ops[at];
        if !op.operands.is_empty() {
            let position = source.below(op.operands.len());
            op.operands[position] = match source.below(5) {
                0 => Operand::Reg(MAX_REGISTERS as u16 + source.below(8) as u16),
                1 => Operand::Const(const_count as u16 + source.below(4) as u16),
                2 => Operand::Trip(0),
                3 => Operand::Octaves(source.u16()),
                _ => Operand::Reg(source.u16()),
            };
        } else {
            op.operands.push(Operand::Reg(0));
        }
    }
    Generated {
        program: Program {
            id: Ident::new("generated").unwrap(),
            role,
            ir_version: 1,
            regs: layout.regs(),
            consts,
            ops,
        },
        state,
        pointer,
    }
}

/// Host inputs of one invocation.
#[derive(Clone, Copy, Debug)]
pub struct Inputs(pub [i32; 12]);

impl Inputs {
    #[must_use]
    pub fn from_source(source: &mut Source<'_>) -> Self {
        let mut values = [0; 12];
        for value in &mut values {
            *value = source.value();
        }
        Self(values)
    }
}

/// A uniform block with the scene's defaults, then hostile custom-property values (the host
/// sets those from the CSS evaluator, so the VM must be total over every register value),
/// bounded parameters, an advanced clock and a pointer.
#[must_use]
pub fn uniforms(scene: &SceneProgram, inputs: &Inputs) -> Box<Uniforms> {
    let v = inputs.0;
    let mut uniforms = Uniforms::new(v[0] as u64 ^ 0xabcd, 60);
    uniforms.load_defaults(scene);
    let params = scene.params();
    for param in params {
        // Out-of-range values are refused by the uniform block; that is part of the contract.
        let _ = uniforms.set_param_value(params, param.id.as_str(), ParamValue::Number(v[1]));
        let _ = uniforms.set_param_value(params, param.id.as_str(), ParamValue::Int(v[2] % 101));
    }
    let properties = scene
        .style
        .as_ref()
        .map_or(0, |style| style.properties.len());
    for slot in 0..properties.min(ascii_program::limits::MAX_CUSTOM_PROPERTIES) {
        let value = v[(3 + slot) % 12];
        uniforms.set_var(slot, [value, value.rotate_left(7), v[4]]);
    }
    for step in 0..(v[5].unsigned_abs() % 300) {
        uniforms
            .clock
            .advance(v[6].unsigned_abs() % (4 * ONE as u32) + step % 3);
    }
    uniforms.pointer.pos = [v[7], v[8]];
    uniforms.pointer.active = v[9] & 1 == 1;
    uniforms.pointer.down = v[9] & 2 == 2;
    uniforms.ramp_len = (v[10].unsigned_abs() % 70) as u16;
    uniforms
}

fn cell(inputs: &Inputs) -> CellInput {
    let v = inputs.0;
    let cols = 1 + v[11].rem_euclid(4096);
    let rows = 1 + v[10].rem_euclid(4096);
    CellInput {
        pos: [v[1], v[2]],
        uv: [v[3] & 0xffff, v[4] & 0xffff],
        px: [v[5], v[6]],
        col: v[7].rem_euclid(cols),
        row: v[8].rem_euclid(rows),
        cols,
        rows,
    }
}

/// Runs one invocation; returns the outputs as bytes and the result.
pub fn invoke(
    vm: &mut Vm,
    program: &VerifiedProgram,
    uniforms: &Uniforms,
    inputs: &Inputs,
) -> (Vec<u8>, Result<u32, ExecError>) {
    let v = inputs.0;
    let slot = v[10].unsigned_abs() % 20_000;
    let fields = program.state_fields();
    let mut state: Vec<i32> = (0..fields).map(|i| v[(1 + i) % 12]).collect();
    let mut rng = v[11] as u64;
    match program.role() {
        Role::Field => {
            let mut out = CellOutput::default();
            let result = vm.run_field(program, uniforms, &cell(inputs), &mut out);
            (format!("{out:?}").into_bytes(), result)
        }
        Role::ParticleSpawn => {
            let result = vm.run_spawn(program, uniforms, slot, &mut rng, &mut state);
            (format!("{state:?}{rng}").into_bytes(), result)
        }
        Role::ParticleUpdate => {
            let result = vm.run_update(program, uniforms, slot, &mut rng, &mut state);
            let recycle = result.as_ref().is_ok_and(|r| r.recycle);
            (
                format!("{state:?}{rng}{recycle}").into_bytes(),
                result.map(|r| r.work),
            )
        }
        Role::ParticleDraw => {
            let mut out = DrawOutput::default();
            let result = vm.run_draw(program, uniforms, slot, &state, &mut out);
            (format!("{out:?}").into_bytes(), result)
        }
    }
}

/// The VM oracle for one verified program and one set of inputs.
pub fn exercise(program: &VerifiedProgram, scene: &SceneProgram, inputs: &Inputs, other: &Inputs) {
    let uniforms = uniforms(scene, inputs);
    let (first, result) = invoke(&mut Vm::new(), program, &uniforms, inputs);
    let work = match result {
        Ok(work) => work,
        Err(error) => panic!("a verified program failed in the VM: {error}"),
    };
    assert!(
        work <= program.static_cost() && work <= program.fuel(),
        "work {work} exceeds the static cost {}",
        program.static_cost()
    );

    // Dirty the register file and loop stack with another invocation, then repeat.
    let mut vm = Vm::new();
    let other_uniforms = self::uniforms(scene, other);
    let _ = invoke(&mut vm, program, &other_uniforms, other);
    let (second, again) = invoke(&mut vm, program, &uniforms, inputs);
    assert_eq!(first, second, "runs on a dirty VM are identical");
    assert_eq!(Ok(work), again, "work is identical on a dirty VM");

    // Lowered fuel: the VM must stop cleanly.
    if work > 0 {
        let limited = program.clone().with_fuel_limit(work - 1);
        let (_, limited_result) = invoke(&mut Vm::new(), &limited, &uniforms, inputs);
        match limited_result {
            Ok(used) => assert!(used < work, "lowered fuel is respected"),
            Err(error) => assert_eq!(error, ExecError::Exhausted, "lowered fuel stops cleanly"),
        }
    }
}

/// The `program_vm` oracle.
pub fn check_program(data: &[u8]) {
    let scene = scene();
    let generated = generate(data);
    let context = VerifyContext {
        params: scene.params(),
        properties: &scene.style.as_ref().unwrap().properties,
        state: &generated.state,
        pointer: generated.pointer,
    };
    let Ok(verified) = verify(&generated.program, &context) else {
        return;
    };

    // The canonical encoding of an accepted program decodes to the same program.
    let sections = SceneProgram {
        authoring: None,
        params: scene.params.clone(),
        style: scene.style.clone(),
        programs: Some(vec![generated.program.clone()]),
    };
    let mut document = serde_json::Map::new();
    encode::encode_sections(&sections, &mut document);
    let decoded = match decode_sections(&serde_json::Value::Object(document)) {
        Ok(Some(decoded)) => decoded,
        Ok(None) => panic!("an encoded program decoded to no sections"),
        Err(error) => panic!("a verified program fails the canonical decoder: {error}"),
    };
    assert_eq!(
        decoded.programs.as_deref(),
        Some(&[generated.program.clone()][..]),
        "verified programs round-trip canonically"
    );

    let mut source = Source::new(&data[data.len() / 2..]);
    for _ in 0..3 {
        let inputs = Inputs::from_source(&mut source);
        let other = Inputs::from_source(&mut source);
        exercise(&verified, &scene, &inputs, &other);
    }
}
