//! Dead-code removal on virtual-register ops.
//!
//! Lowering already drops statements after an unconditional `return`, `break` or `continue` and
//! the untaken branch of a constant condition. This pass removes what is left: pure ops whose
//! result is never read (an unused parameter load, a result flag no statement tests, the
//! computation of an unused `const`), and the control blocks that become empty. Ops with an
//! effect are kept: stores, `recycle`, control flow and `rand.range` (it advances the slot's
//! random stream, so removing an unused draw would change every later one).

use std::collections::HashSet;

use ascii_program::opcodes::{Intrinsic, OpClass, Opcode};

use super::lower::{VOp, VOperand, VProgram, VReg};

fn is_pure(op: &VOp) -> bool {
    match op.opcode.spec().class {
        OpClass::Load
        | OpClass::Arithmetic
        | OpClass::Compare
        | OpClass::Logic
        | OpClass::Convert
        | OpClass::Vector => true,
        OpClass::Intrinsic => !op
            .operands
            .iter()
            .any(|operand| *operand == VOperand::Intrinsic(Intrinsic::RandRange)),
        OpClass::Output | OpClass::Control => false,
    }
}

/// Removes dead ops and empty blocks until nothing changes.
pub fn remove_dead_code(program: &mut VProgram) {
    loop {
        let before = program.ops.len();
        remove_unread(program);
        remove_empty_blocks(program);
        if program.ops.len() == before {
            break;
        }
    }
}

fn remove_unread(program: &mut VProgram) {
    loop {
        let read: HashSet<VReg> = program
            .ops
            .iter()
            .flat_map(|op| {
                op.regs()
                    .filter(|(_, _, write)| !write)
                    .map(|(_, reg, _)| reg)
            })
            .collect();
        let before = program.ops.len();
        program
            .ops
            .retain(|op| !(is_pure(op) && op.dst().is_some_and(|dst| !read.contains(&dst))));
        if program.ops.len() == before {
            break;
        }
    }
}

fn remove_empty_blocks(program: &mut VProgram) {
    let ops = std::mem::take(&mut program.ops);
    let mut out: Vec<VOp> = Vec::with_capacity(ops.len());
    for op in ops {
        let last = out.last().map(|op| op.opcode);
        let second = out.len().checked_sub(2).map(|index| out[index].opcode);
        match (op.opcode, last, second) {
            // `if c end` and `loop n r end`.
            (Opcode::End, Some(Opcode::If | Opcode::Loop), _) => {
                out.pop();
            }
            // `if c else end`.
            (Opcode::End, Some(Opcode::Else), Some(Opcode::If)) => {
                out.pop();
                out.pop();
            }
            // `... else end`: an empty else branch.
            (Opcode::End, Some(Opcode::Else), _) => {
                out.pop();
                out.push(op);
            }
            _ => out.push(op),
        }
    }
    program.ops = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::Span;
    use ascii_program::opcodes::RegType;

    fn op(opcode: Opcode, regs: &[VReg]) -> VOp {
        VOp {
            opcode,
            operands: regs.iter().map(|reg| VOperand::Reg(*reg)).collect(),
            span: Span::default(),
        }
    }

    #[test]
    fn unread_pure_ops_and_empty_blocks_disappear() {
        let mut program = VProgram {
            regs: vec![RegType::Fx, RegType::Fx, RegType::Bool, RegType::Fx],
            zero_init: vec![false; 4],
            consts: vec![1],
            ops: vec![
                VOp {
                    opcode: Opcode::LdConst,
                    operands: vec![VOperand::Reg(0), VOperand::Const(0)],
                    span: Span::default(),
                },
                op(Opcode::AddFx, &[1, 0, 0]),
                op(Opcode::LtFx, &[2, 0, 1]),
                op(Opcode::If, &[2]),
                op(Opcode::MulFx, &[3, 0, 0]),
                op(Opcode::Else, &[]),
                op(Opcode::End, &[]),
                VOp {
                    opcode: Opcode::StOut,
                    operands: vec![
                        VOperand::Out(ascii_program::opcodes::OutField::Intensity),
                        VOperand::Reg(0),
                    ],
                    span: Span::default(),
                },
            ],
        };
        remove_dead_code(&mut program);
        let opcodes: Vec<Opcode> = program.ops.iter().map(|op| op.opcode).collect();
        assert_eq!(opcodes, [Opcode::LdConst, Opcode::StOut]);
    }

    #[test]
    fn random_draws_are_kept_even_when_unused() {
        let mut program = VProgram {
            regs: vec![RegType::Fx; 3],
            zero_init: vec![false; 3],
            consts: Vec::new(),
            ops: vec![VOp {
                opcode: Opcode::Call,
                operands: vec![
                    VOperand::Reg(2),
                    VOperand::Intrinsic(Intrinsic::RandRange),
                    VOperand::Reg(0),
                    VOperand::Reg(1),
                ],
                span: Span::default(),
            }],
        };
        remove_dead_code(&mut program);
        assert_eq!(program.ops.len(), 1);
    }
}
