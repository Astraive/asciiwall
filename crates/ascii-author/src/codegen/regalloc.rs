//! Linear-scan register allocation within the 256 typed registers of IR version 1.
//!
//! Every virtual register gets a live interval `[first, last]` in op order. Structured control
//! flow only jumps forward, except the back edge of a loop, so two adjustments make intervals
//! exact enough to share registers safely:
//!
//! - a register read before it is written on some path (or one that relies on the VM's zero
//!   initialisation, such as a return flag) is live from op 0;
//! - an interval that crosses a loop boundary covers the whole loop, so a value carried around
//!   the back edge is never overwritten inside the loop. A loop counter is written by the
//!   closing `end` too, so its interval reaches it.
//!
//! Registers of one type are then assigned in interval order, reusing the lowest free register
//! of that type, which keeps the result deterministic. A program that needs more than 256 at
//! once fails with [`Code::Cg001`] at the op where the pressure peaks.

use std::collections::{BTreeMap, BTreeSet};

use ascii_program::limits::MAX_REGISTERS;
use ascii_program::opcodes::{Opcode, RegType};

use super::lower::{VOperand, VProgram};
use crate::diagnostics::{Code, Diagnostic};

/// Physical register types and the virtual-to-physical map.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Allocation {
    pub regs: Vec<RegType>,
    pub map: Vec<Option<u16>>,
}

#[derive(Clone, Copy, Debug)]
struct Interval {
    first: usize,
    last: usize,
    /// First op that mentions the register (for diagnostics).
    seen: usize,
}

/// Allocates physical registers.
///
/// # Errors
/// [`Code::Cg001`] when more than 256 registers are live at once.
pub fn allocate(program: &VProgram) -> Result<Allocation, Box<Diagnostic>> {
    let count = program.regs.len();
    let mut intervals: Vec<Option<Interval>> = vec![None; count];
    let mut loops: Vec<(usize, usize)> = Vec::new();
    let mut open: Vec<(usize, Option<u32>)> = Vec::new();
    for (index, op) in program.ops.iter().enumerate() {
        for (_, reg, write) in op.regs() {
            let slot = &mut intervals[reg as usize];
            match slot {
                Some(interval) => interval.last = index,
                None => {
                    let read_first = !write;
                    *slot = Some(Interval {
                        first: if read_first { 0 } else { index },
                        last: index,
                        seen: index,
                    });
                }
            }
        }
        match op.opcode {
            Opcode::If => open.push((index, None)),
            Opcode::Loop => {
                let counter = op.operands.iter().find_map(|operand| match operand {
                    VOperand::Reg(reg) => Some(*reg),
                    _ => None,
                });
                open.push((index, counter));
            }
            Opcode::End => {
                if let Some((start, counter)) = open.pop()
                    && program.ops[start].opcode == Opcode::Loop
                {
                    loops.push((start, index));
                    if let Some(counter) = counter
                        && let Some(interval) = &mut intervals[counter as usize]
                    {
                        interval.last = interval.last.max(index);
                    }
                }
            }
            _ => {}
        }
    }
    for (reg, interval) in intervals.iter_mut().enumerate() {
        if let Some(interval) = interval
            && program.zero_init.get(reg).copied().unwrap_or(false)
        {
            interval.first = 0;
        }
    }
    // Extend intervals that cross a loop boundary to the whole loop, to a fixed point.
    loop {
        let mut changed = false;
        for interval in intervals.iter_mut().flatten() {
            for &(start, end) in &loops {
                let overlaps = interval.first <= end && interval.last >= start;
                let inside = interval.first >= start && interval.last <= end;
                if overlaps && !inside {
                    let first = interval.first.min(start);
                    let last = interval.last.max(end);
                    if first != interval.first || last != interval.last {
                        interval.first = first;
                        interval.last = last;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut order: Vec<usize> = (0..count).filter(|reg| intervals[*reg].is_some()).collect();
    order.sort_by_key(|reg| (intervals[*reg].map_or(0, |i| i.first), *reg));
    let mut allocation = Allocation {
        regs: Vec::new(),
        map: vec![None; count],
    };
    let mut free: BTreeMap<&'static str, BTreeSet<u16>> = BTreeMap::new();
    // Active intervals as (last, physical, type key).
    let mut active: Vec<(usize, u16, RegType)> = Vec::new();
    for reg in order {
        let Some(interval) = intervals[reg] else {
            continue;
        };
        let ty = program.regs[reg];
        active.retain(|(last, physical, ty)| {
            if *last < interval.first {
                free.entry(ty.key()).or_default().insert(*physical);
                false
            } else {
                true
            }
        });
        let reuse = free.get_mut(ty.key()).and_then(|set| set.pop_first());
        let physical = match reuse {
            Some(physical) => physical,
            None => {
                if allocation.regs.len() >= MAX_REGISTERS {
                    let span = program
                        .ops
                        .get(interval.seen)
                        .map(|op| op.span)
                        .unwrap_or_default();
                    return Err(Box::new(Diagnostic::error(
                        Code::Cg001,
                        span,
                        format!("the program needs more than {MAX_REGISTERS} registers at once"),
                    )
                    .with_label("register pressure peaks here")
                    .with_help("fewer values live at the same time: split long expressions, reuse `let` variables or move work into another layer")));
                }
                allocation.regs.push(ty);
                (allocation.regs.len() - 1) as u16
            }
        };
        allocation.map[reg] = Some(physical);
        active.push((interval.last, physical, ty));
    }
    Ok(allocation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::lower::VOp;
    use crate::diagnostics::Span;

    fn op(opcode: Opcode, operands: Vec<VOperand>) -> VOp {
        VOp {
            opcode,
            operands,
            span: Span::default(),
        }
    }

    #[test]
    fn values_carried_around_a_loop_keep_their_register() {
        use VOperand::Reg;
        // r0 = const; loop { r2 = r0 + r0 (dead after) ; r0 = r2 } ; out r0
        let program = VProgram {
            regs: vec![RegType::Fx, RegType::I32, RegType::Fx, RegType::Fx],
            zero_init: vec![false; 4],
            consts: vec![1],
            ops: vec![
                op(Opcode::LdConst, vec![Reg(0), VOperand::Const(0)]),
                op(Opcode::Loop, vec![VOperand::Trip(4), Reg(1)]),
                op(Opcode::AddFx, vec![Reg(2), Reg(0), Reg(0)]),
                op(Opcode::Mov, vec![Reg(0), Reg(2)]),
                op(Opcode::End, vec![]),
                op(Opcode::LdConst, vec![Reg(3), VOperand::Const(0)]),
                op(
                    Opcode::StOut,
                    vec![
                        VOperand::Out(ascii_program::opcodes::OutField::Intensity),
                        Reg(0),
                    ],
                ),
            ],
        };
        let allocation = allocate(&program).unwrap();
        let map = |reg: usize| allocation.map[reg].unwrap();
        assert_ne!(
            map(0),
            map(2),
            "the loop-carried value and the temporary overlap"
        );
        assert_ne!(map(0), map(3), "r0 is still live after the loop");
        // The temporary of the loop body is free after the loop.
        assert_eq!(map(3), map(2));
        assert_eq!(allocation.regs.len(), 3);
    }

    #[test]
    fn more_than_256_live_registers_is_a_coded_error() {
        use VOperand::Reg;
        let n = 300;
        let mut ops = Vec::new();
        for reg in 0..n {
            ops.push(op(Opcode::LdConst, vec![Reg(reg), VOperand::Const(0)]));
        }
        for reg in 0..n {
            ops.push(op(
                Opcode::StOut,
                vec![
                    VOperand::Out(ascii_program::opcodes::OutField::Intensity),
                    Reg(reg),
                ],
            ));
        }
        let program = VProgram {
            regs: vec![RegType::Fx; n as usize],
            zero_init: vec![false; n as usize],
            consts: vec![0],
            ops,
        };
        let error = allocate(&program).unwrap_err();
        assert_eq!(error.code, Code::Cg001);
    }
}
