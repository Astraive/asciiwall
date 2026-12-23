#![deny(unsafe_code)]

//! Portable assignment state and ownership lifecycle; native presentation stays in host adapters.

mod assignment;

pub use assignment::{
    ApplyInput, AssignmentController, AssignmentHost, AssignmentSnapshot, AssignmentState, Blocker,
    Blockers, CompletionOutcome, PreparationCompletion, PreparationJob, ReasonCode, StopKind,
    StopToken, SwitchTransition,
};
