//! Cross-references between the scene 1.4 sections and the scene's nodes.

use crate::error::{ErrorCode as E, ProgramError, err_at};
use crate::ir::{
    OverlayLayoutParams, ParamKind, ParticleSystemParams, Program, ProgramFieldParams, SceneProgram,
};
use crate::limits::MAX_TOTAL_PARTICLE_CAPACITY;
use crate::opcodes::Role;
use crate::style::{Condition, ContainerRef};

/// What the binding checks need to know about one scene node.
#[derive(Clone, Copy, Debug)]
pub enum NodeBinding<'a> {
    ProgramField(&'a ProgramFieldParams),
    ParticleSystem(&'a ParticleSystemParams),
    OverlayLayout(&'a OverlayLayoutParams),
    /// Any other registry node: a valid style or container target, nothing more.
    Builtin,
}

/// One scene node, in document order (its position is its index in `/nodes`).
#[derive(Clone, Copy, Debug)]
pub struct NodeRef<'a> {
    pub id: &'a str,
    pub binding: NodeBinding<'a>,
}

/// Resolves node -> program, program -> state field, node -> parameter and style -> node/widget
/// references, enforces the scene-wide particle capacity and rejects unreferenced programs.
///
/// `program` is `None` when the document has no scene 1.4 sections.
pub fn validate_bindings(
    program: Option<&SceneProgram>,
    nodes: &[NodeRef<'_>],
) -> Result<(), ProgramError> {
    let empty = SceneProgram::default();
    let scene = program.unwrap_or(&empty);
    let programs = scene.programs();
    let mut used = vec![false; programs.len()];
    let mut total_capacity = 0u32;

    let mut resolve =
        |node: usize, key: &str, id: &str, role: Role| -> Result<usize, ProgramError> {
            let pointer = || format!("/nodes/{node}/params/{key}");
            let Some(position) = programs
                .iter()
                .position(|program| program.id.as_str() == id)
            else {
                return Err(err_at(
                    pointer(),
                    E::DanglingReference,
                    "program is not declared in programs",
                ));
            };
            if programs[position].role != role {
                return Err(err_at(
                    pointer(),
                    E::ReferenceKind,
                    "program has the wrong role for this slot",
                ));
            }
            used[position] = true;
            Ok(position)
        };

    for (index, node) in nodes.iter().enumerate() {
        match node.binding {
            NodeBinding::ProgramField(params) => {
                resolve(index, "program", params.program.as_str(), Role::Field)?;
            }
            NodeBinding::ParticleSystem(params) => {
                let slots = [
                    ("spawn", params.spawn.as_str(), Role::ParticleSpawn),
                    ("update", params.update.as_str(), Role::ParticleUpdate),
                    ("draw", params.draw.as_str(), Role::ParticleDraw),
                ];
                for (key, id, role) in slots {
                    let position = resolve(index, key, id, role)?;
                    check_state_fields(&programs[position], position, params)?;
                }
                total_capacity = total_capacity.saturating_add(params.capacity);
                if total_capacity > MAX_TOTAL_PARTICLE_CAPACITY {
                    return Err(err_at(
                        format!("/nodes/{index}/params/capacity"),
                        E::LimitExceeded,
                        "particle capacity summed over the scene exceeds 20000",
                    ));
                }
                if let Some(active) = &params.active_param {
                    let pointer = format!("/nodes/{index}/params/active_param");
                    match scene.param(active.as_str()) {
                        None => {
                            return Err(err_at(
                                pointer,
                                E::DanglingReference,
                                "parameter is not declared in params",
                            ));
                        }
                        Some(param) if !matches!(param.kind, ParamKind::Int { .. }) => {
                            return Err(err_at(
                                pointer,
                                E::ReferenceKind,
                                "active_param must be an int parameter",
                            ));
                        }
                        Some(_) => {}
                    }
                }
            }
            NodeBinding::OverlayLayout(_) | NodeBinding::Builtin => {}
        }
    }
    if let Some(position) = used.iter().position(|used| !used) {
        return Err(err_at(
            format!("/programs/{position}"),
            E::Unreferenced,
            "program is not referenced by any node",
        ));
    }

    if let Some(style) = &scene.style {
        for (position, rule) in style.rules.iter().enumerate() {
            if let Some(node) = &rule.node {
                check_target(
                    nodes,
                    &format!("/style/rules/{position}"),
                    node.as_str(),
                    rule.widget.as_ref().map(|widget| widget.as_str()),
                )?;
            }
        }
        for (position, condition) in style.conditions.iter().enumerate() {
            if let Condition::Container {
                container: ContainerRef { node, widget },
                ..
            } = condition
            {
                check_target(
                    nodes,
                    &format!("/style/conditions/{position}/container"),
                    node.as_str(),
                    widget.as_ref().map(|widget| widget.as_str()),
                )?;
            }
        }
    }
    Ok(())
}

fn check_state_fields(
    program: &Program,
    position: usize,
    params: &ParticleSystemParams,
) -> Result<(), ProgramError> {
    for (op, operand, name) in program.state_fields() {
        if !params.state.contains(name) {
            return Err(err_at(
                format!("/programs/{position}/ops/{op}/{}", operand + 1),
                E::DanglingReference,
                "state field is not declared by the particle system",
            ));
        }
    }
    Ok(())
}

fn check_target(
    nodes: &[NodeRef<'_>],
    base: &str,
    node: &str,
    widget: Option<&str>,
) -> Result<(), ProgramError> {
    let Some(target) = nodes.iter().find(|candidate| candidate.id == node) else {
        return Err(err_at(
            format!("{base}/node"),
            E::DanglingReference,
            "node does not exist",
        ));
    };
    if let Some(widget) = widget {
        let NodeBinding::OverlayLayout(overlay) = target.binding else {
            return Err(err_at(
                format!("{base}/node"),
                E::ReferenceKind,
                "widgets exist only in overlay-layout nodes",
            ));
        };
        if overlay.widget(widget).is_none() {
            return Err(err_at(
                format!("{base}/widget"),
                E::DanglingReference,
                "widget does not exist in the overlay",
            ));
        }
    }
    Ok(())
}
