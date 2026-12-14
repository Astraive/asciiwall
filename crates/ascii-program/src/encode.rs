//! Canonical encoding of the IR back to JSON.
//!
//! Object keys are sorted (serde_json's map is ordered), absent optional fields are omitted
//! and every number is an integer, so `encode(decode(document))` reproduces a canonical
//! document byte for byte and the compiler's output can be compared with `--check`.

use serde_json::{Map, Value, json};

use crate::ir::{
    Authoring, Op, Operand, OverlayLayoutParams, ParamDecl, ParamKind, ParticleSystemParams,
    Program, ProgramFieldParams, SceneProgram,
};
use crate::style::{
    Animation, Call, Condition, Decl, ExprToken, Iterations, KeyframeStop, Keyframes, Leaf,
    PropertyDecl, Rule, StyleTables, Term, Transition, Value as StyleValue,
};

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn color(rgba: [u8; 4]) -> Value {
    Value::String(format!("#{}", hex(&rgba)))
}

/// Writes the present scene 1.4 sections into a scene document object.
pub fn encode_sections(program: &SceneProgram, document: &mut Map<String, Value>) {
    if let Some(authoring) = &program.authoring {
        document.insert("authoring".into(), encode_authoring(authoring));
    }
    if let Some(params) = &program.params {
        document.insert(
            "params".into(),
            Value::Array(params.iter().map(encode_param).collect()),
        );
    }
    if let Some(style) = &program.style {
        document.insert("style".into(), encode_style(style));
    }
    if let Some(programs) = &program.programs {
        document.insert(
            "programs".into(),
            Value::Array(programs.iter().map(encode_program).collect()),
        );
    }
}

fn encode_authoring(authoring: &Authoring) -> Value {
    json!({
        "compiler": authoring.compiler.as_str(),
        "compiler_version": &*authoring.compiler_version,
        "input_sha256": hex(&authoring.input_sha256),
        "ir_version": authoring.ir_version,
    })
}

fn encode_param(param: &ParamDecl) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), param.id.as_str().into());
    out.insert("type".into(), param.kind.key().into());
    out.insert("label".into(), param.label.as_str().into());
    if let Some(group) = &param.group {
        out.insert("group".into(), group.as_str().into());
    }
    if let Some(description) = &param.description {
        out.insert("description".into(), description.as_str().into());
    }
    match &param.kind {
        ParamKind::Number {
            default,
            min,
            max,
            step,
        }
        | ParamKind::Int {
            default,
            min,
            max,
            step,
        } => {
            out.insert("default".into(), (*default).into());
            out.insert("min".into(), (*min).into());
            out.insert("max".into(), (*max).into());
            if let Some(step) = step {
                out.insert("step".into(), (*step).into());
            }
        }
        ParamKind::Bool { default } => {
            out.insert("default".into(), (*default).into());
        }
        ParamKind::Color { default } => {
            out.insert("default".into(), color(*default));
        }
        ParamKind::Choice { default, options } => {
            out.insert("default".into(), default.as_str().into());
            out.insert(
                "options".into(),
                options.iter().map(|option| option.as_str()).collect(),
            );
        }
    }
    Value::Object(out)
}

fn encode_program(program: &Program) -> Value {
    json!({
        "id": program.id.as_str(),
        "role": program.role.key(),
        "ir_version": program.ir_version,
        "regs": program.regs.iter().map(|ty| ty.key()).collect::<Vec<_>>(),
        "consts": program.consts,
        "ops": program.ops.iter().map(encode_op).collect::<Vec<_>>(),
    })
}

/// Encodes one op as `[mnemonic, operands...]`.
#[must_use]
pub fn encode_op(op: &Op) -> Value {
    let mut out = Vec::with_capacity(op.operands.len() + 1);
    out.push(Value::from(op.opcode.mnemonic()));
    out.extend(op.operands.iter().map(|operand| match operand {
        Operand::Reg(value)
        | Operand::Const(value)
        | Operand::Trip(value)
        | Operand::Octaves(value) => Value::from(*value),
        Operand::Param(name) | Operand::State(name) => name.as_str().into(),
        Operand::Var(name) => name.as_str().into(),
        Operand::Cell(field) => field.key().into(),
        Operand::Time(field) => field.key().into(),
        Operand::Pointer(field) => field.key().into(),
        Operand::Out(field) => field.key().into(),
        Operand::Intrinsic(intrinsic) => intrinsic.name().into(),
    }));
    Value::Array(out)
}

/// Encodes `program-field` parameters.
#[must_use]
pub fn encode_program_field(params: &ProgramFieldParams) -> Value {
    json!({ "program": params.program.as_str() })
}

/// Encodes `particle-system` parameters.
#[must_use]
pub fn encode_particle_system(params: &ParticleSystemParams) -> Value {
    let mut out = Map::new();
    out.insert("capacity".into(), params.capacity.into());
    out.insert(
        "state".into(),
        params.state.iter().map(|name| name.as_str()).collect(),
    );
    out.insert("spawn".into(), params.spawn.as_str().into());
    out.insert("update".into(), params.update.as_str().into());
    out.insert("draw".into(), params.draw.as_str().into());
    out.insert("emit_per_step_max".into(), params.emit_per_step_max.into());
    if let Some(active) = &params.active_param {
        out.insert("active_param".into(), active.as_str().into());
    }
    Value::Object(out)
}

/// Encodes `overlay-layout` parameters.
#[must_use]
pub fn encode_overlay_layout(params: &OverlayLayoutParams) -> Value {
    let widgets = params
        .widgets
        .iter()
        .map(|widget| {
            let mut out = Map::new();
            out.insert("id".into(), widget.id.as_str().into());
            out.insert("type".into(), widget.kind.key().into());
            if let Some(parent) = widget.parent {
                out.insert("parent".into(), parent.into());
            }
            if let Some(text) = &widget.text {
                out.insert("text".into(), text.as_str().into());
            }
            if let Some(format) = widget.format {
                out.insert("format".into(), format.into());
            }
            Value::Object(out)
        })
        .collect::<Vec<_>>();
    json!({ "widgets": widgets })
}

fn encode_style(style: &StyleTables) -> Value {
    json!({
        "properties": style.properties.iter().map(encode_property).collect::<Vec<_>>(),
        "conditions": style.conditions.iter().map(encode_condition).collect::<Vec<_>>(),
        "rules": style.rules.iter().map(encode_rule).collect::<Vec<_>>(),
        "keyframes": style.keyframes.iter().map(encode_keyframes).collect::<Vec<_>>(),
        "animations": style.animations.iter().map(encode_animation).collect::<Vec<_>>(),
        "transitions": style.transitions.iter().map(encode_transition).collect::<Vec<_>>(),
    })
}

fn encode_property(property: &PropertyDecl) -> Value {
    json!({
        "name": property.name.as_str(),
        "syntax": property.syntax.key(),
        "inherits": property.inherits,
        "initial": encode_value(&property.initial),
    })
}

fn encode_condition(condition: &Condition) -> Value {
    match condition {
        Condition::Media {
            feature,
            cmp,
            value,
        } => json!({ "feature": feature.key(), "cmp": cmp.key(), "value": encode_leaf(value) }),
        Condition::Container {
            container,
            feature,
            cmp,
            value,
        } => {
            let mut reference = Map::new();
            reference.insert("node".into(), container.node.as_str().into());
            if let Some(widget) = &container.widget {
                reference.insert("widget".into(), widget.as_str().into());
            }
            json!({
                "container": reference,
                "feature": feature.key(),
                "cmp": cmp.key(),
                "value": encode_leaf(value),
            })
        }
        Condition::All(children) => json!({ "all": children }),
        Condition::Any(children) => json!({ "any": children }),
        Condition::Not(child) => json!({ "not": child }),
    }
}

fn encode_decls(decls: &[Decl]) -> Value {
    Value::Array(
        decls
            .iter()
            .map(|decl| json!({ "prop": decl.prop.as_str(), "value": encode_value(&decl.value) }))
            .collect(),
    )
}

fn encode_rule(rule: &Rule) -> Value {
    let mut out = Map::new();
    if let Some(node) = &rule.node {
        out.insert("node".into(), node.as_str().into());
    }
    if let Some(widget) = &rule.widget {
        out.insert("widget".into(), widget.as_str().into());
    }
    if let Some(when) = rule.when {
        out.insert("when".into(), when.into());
    }
    out.insert("decls".into(), encode_decls(&rule.decls));
    Value::Object(out)
}

fn encode_keyframes(keyframes: &Keyframes) -> Value {
    json!({
        "name": keyframes.name.as_str(),
        "stops": keyframes.stops.iter().map(encode_stop).collect::<Vec<_>>(),
    })
}

fn encode_stop(stop: &KeyframeStop) -> Value {
    let mut out = Map::new();
    out.insert("at".into(), stop.at.into());
    if let Some(easing) = &stop.easing {
        out.insert("easing".into(), encode_value(easing));
    }
    out.insert("decls".into(), encode_decls(&stop.decls));
    Value::Object(out)
}

fn encode_animation(animation: &Animation) -> Value {
    json!({
        "keyframes": animation.keyframes,
        "duration_ms": animation.duration_ms,
        "delay_ms": animation.delay_ms,
        "iterations": match animation.iterations {
            Iterations::Finite(count) => Value::from(count),
            Iterations::Infinite => Value::from("infinite"),
        },
        "direction": animation.direction.key(),
        "fill_mode": animation.fill_mode.key(),
        "play_state": animation.play_state.key(),
        "easing": encode_value(&animation.easing),
    })
}

fn encode_transition(transition: &Transition) -> Value {
    json!({
        "prop": transition.prop.as_str(),
        "duration_ms": transition.duration_ms,
        "delay_ms": transition.delay_ms,
        "easing": encode_value(&transition.easing),
    })
}

fn encode_leaf(leaf: &Leaf) -> Value {
    match leaf {
        Leaf::Num(value) => json!({ "num": value }),
        Leaf::Int(value) => json!({ "int": value }),
        Leaf::Len { value, unit } => json!({ "len": value, "unit": unit.key() }),
        Leaf::Angle(value) => json!({ "angle": value }),
        Leaf::Ms(value) => json!({ "ms": value }),
        Leaf::Fr(value) => json!({ "fr": value }),
        Leaf::Color(rgba) => json!({ "color": color(*rgba) }),
        Leaf::Kw(keyword) => json!({ "kw": keyword.as_str() }),
        Leaf::Param(id) => json!({ "param": id.as_str() }),
        Leaf::Var { name, fallback } => match fallback {
            Some(fallback) => json!({ "var": name.as_str(), "fallback": encode_leaf(fallback) }),
            None => json!({ "var": name.as_str() }),
        },
    }
}

fn encode_term(term: &Term) -> Value {
    match term {
        Term::Leaf(leaf) => encode_leaf(leaf),
        Term::Expr(tokens) => json!({
            "expr": tokens
                .iter()
                .map(|token| match token {
                    ExprToken::Leaf(leaf) => encode_leaf(leaf),
                    ExprToken::Op(op) => Value::from(op.key()),
                })
                .collect::<Vec<_>>()
        }),
    }
}

fn encode_call(call: &Call) -> Value {
    json!({
        "call": call.function.key(),
        "args": call.args.iter().map(encode_term).collect::<Vec<_>>(),
    })
}

/// Encodes one style value.
#[must_use]
pub fn encode_value(value: &StyleValue) -> Value {
    match value {
        StyleValue::Term(term) => encode_term(term),
        StyleValue::List(terms) => {
            json!({ "list": terms.iter().map(encode_term).collect::<Vec<_>>() })
        }
        StyleValue::Call(call) => encode_call(call),
        StyleValue::Calls(calls) => {
            json!({ "calls": calls.iter().map(encode_call).collect::<Vec<_>>() })
        }
        StyleValue::Glyphs(glyphs) => {
            json!({ "glyphs": glyphs.iter().map(|glyph| u32::from(*glyph)).collect::<Vec<_>>() })
        }
        StyleValue::Animations(indices) => json!({ "anims": indices }),
        StyleValue::Transitions(indices) => json!({ "transitions": indices }),
    }
}
