//! Static cost of a compiled program, computed exactly as the SDK-002 verifier does.
//!
//! The verifier is the authority: [`static_cost`] repeats its rule (both branches of an `if` at
//! their maximum, a loop body times its trip count, every op at its table cost plus the
//! intrinsic's cost per call or per octave), so the compiler's budget report and the
//! verifier's [`ascii_program::VerifiedProgram::static_cost`] agree for every program; a test
//! checks the two over the whole corpus. [`hot_spot`] attributes the cost to source spans so an
//! over-budget program points at the code that makes it expensive.

use std::collections::BTreeMap;

use ascii_program::ir::{Op, Operand, Program};
use ascii_program::opcodes::Opcode;

use crate::diagnostics::Span;

/// Work units of one execution of `op`.
#[must_use]
pub fn op_cost(op: &Op) -> u16 {
    let base = op.opcode.spec().cost;
    match (op.opcode, op.operands.get(1)) {
        (Opcode::Call, Some(Operand::Intrinsic(f))) => {
            let spec = f.spec();
            let octaves = op
                .operands
                .iter()
                .find_map(|operand| match operand {
                    Operand::Octaves(count) => Some(*count),
                    _ => None,
                })
                .unwrap_or(1);
            let per_call = if spec.cost_per_octave {
                spec.cost.saturating_mul(octaves)
            } else {
                spec.cost
            };
            base.saturating_add(per_call)
        }
        _ => base,
    }
}

enum Frame {
    If { before: u64, then_cost: Option<u64> },
    Loop { before: u64, trip: u64 },
}

/// Exact worst-case work units of one invocation (saturating, like the verifier).
#[must_use]
pub fn static_cost(program: &Program) -> u64 {
    let mut cost = 0_u64;
    let mut stack: Vec<Frame> = Vec::new();
    for op in &program.ops {
        let unit = u64::from(op_cost(op));
        match op.opcode {
            Opcode::If => {
                stack.push(Frame::If {
                    before: cost.saturating_add(unit),
                    then_cost: None,
                });
                cost = 0;
            }
            Opcode::Else => {
                if let Some(Frame::If { then_cost, .. }) = stack.last_mut() {
                    *then_cost = Some(cost);
                }
                cost = 0;
            }
            Opcode::Loop => {
                let trip = match op.operands.first() {
                    Some(Operand::Trip(trip)) => u64::from(*trip),
                    _ => 0,
                };
                stack.push(Frame::Loop {
                    before: cost.saturating_add(unit),
                    trip,
                });
                cost = 0;
            }
            Opcode::End => match stack.pop() {
                Some(Frame::If { before, then_cost }) => {
                    let (then_cost, else_cost) = match then_cost {
                        Some(then_cost) => (then_cost, cost),
                        None => (cost, 0),
                    };
                    cost = before.saturating_add(then_cost.max(else_cost));
                }
                Some(Frame::Loop { before, trip }) => {
                    cost = before.saturating_add(trip.saturating_mul(cost));
                }
                None => {}
            },
            _ => cost = cost.saturating_add(unit),
        }
    }
    cost
}

/// The source span whose ops contribute the most work, weighting each op by the trip counts
/// of the loops around it, with that weighted work. `spans` is parallel to `program.ops`.
#[must_use]
pub fn hot_spot(program: &Program, spans: &[Span]) -> Option<(Span, u64)> {
    // The trip count of each open block (`None` for an `if`).
    let mut blocks: Vec<Option<u64>> = Vec::new();
    let mut by_span: BTreeMap<Span, u64> = BTreeMap::new();
    for (op, span) in program.ops.iter().zip(spans) {
        let weight = blocks
            .iter()
            .flatten()
            .fold(1_u64, |product, trip| product.saturating_mul(*trip));
        let unit = u64::from(op_cost(op)).saturating_mul(weight);
        if unit > 0 {
            let entry = by_span.entry(*span).or_default();
            *entry = entry.saturating_add(unit);
        }
        match op.opcode {
            Opcode::If => blocks.push(None),
            Opcode::Loop => blocks.push(match op.operands.first() {
                Some(Operand::Trip(trip)) => Some(u64::from(*trip)),
                _ => Some(0),
            }),
            Opcode::End => {
                blocks.pop();
            }
            _ => {}
        }
    }
    by_span
        .into_iter()
        .max_by(|(a_span, a), (b_span, b)| a.cmp(b).then(b_span.cmp(a_span)))
}
