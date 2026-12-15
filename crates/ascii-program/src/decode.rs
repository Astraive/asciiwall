//! Canonical, bounded decoding of the scene 1.4 sections and program node parameters.
//!
//! The decoder walks an already parsed (unique-key, depth-capped) JSON document. Every array
//! length is checked against its static limit before the IR for it is allocated, every number
//! must be a JSON integer within its field's range, every object is closed, and every error
//! carries an RFC 6901 pointer to the offending value. References that stay inside the
//! sections (parameters, custom properties, conditions, keyframes, animations, transitions)
//! are resolved here; references to scene nodes are resolved by [`crate::validate_bindings`].

use ascii_core::CancellationToken;
use serde_json::{Map, Value};

use crate::error::{ErrorCode as E, Path, ProgramError};
use crate::ir::{
    Authoring, CLOCK_FORMATS, CustomName, Ident, MAX_DESCRIPTION_SCALARS, MAX_GROUP_SCALARS,
    MAX_LABEL_SCALARS, Op, Operand, OverlayLayoutParams, ParamDecl, ParamKind,
    ParticleSystemParams, Program, ProgramFieldParams, SceneProgram, Text, Widget, WidgetKind,
    is_display_char,
};
use crate::limits::*;
use crate::opcodes::{
    ArgKind, CellField, IR_VERSION, Intrinsic, Opcode, OperandKind, OutField, PointerField,
    RegType, Role, TimeField,
};
use crate::style::{
    Animation, Applies, Call, Cmp, Condition, ContainerRef, Decl, Direction, EASING_KEYWORDS,
    ExprOp, ExprToken, FillMode, Iterations, KeyframeStop, Keyframes, Keyword, Leaf, MediaFeature,
    PlayState, PropertyDecl, PropertyName, Rule, STEP_POSITIONS, StyleFn, StyleTables, Syntax,
    Term, Transition, Unit, Value as StyleValue, ValueClass, property_spec,
};

type Result<T> = std::result::Result<T, ProgramError>;

/// The four top-level keys that scene 1.4 adds to scene 1.3.
pub const SECTION_KEYS: [&str; 4] = ["authoring", "params", "style", "programs"];

/// Ops decoded between two cancellation polls.
const CANCEL_POLL_OPS: usize = 256;

struct Cx<'c> {
    cancel: Option<&'c CancellationToken>,
    since_poll: usize,
}

impl Cx<'_> {
    fn poll(&mut self, path: &Path<'_>) -> Result<()> {
        self.since_poll += 1;
        if self.since_poll >= CANCEL_POLL_OPS {
            self.since_poll = 0;
            self.check(path)?;
        }
        Ok(())
    }

    fn check(&self, path: &Path<'_>) -> Result<()> {
        if self.cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(path.err(E::Cancelled, "decoding was cancelled"));
        }
        Ok(())
    }
}

/// Decodes the scene 1.4 sections of a scene document. Returns `None` when the document has
/// none of [`SECTION_KEYS`].
pub fn decode_sections(document: &Value) -> Result<Option<SceneProgram>> {
    decode_impl(document, None)
}

/// [`decode_sections`] that polls `cancel` between sections and every 256 ops.
pub fn decode_sections_cancellable(
    document: &Value,
    cancel: &CancellationToken,
) -> Result<Option<SceneProgram>> {
    decode_impl(document, Some(cancel))
}

fn decode_impl(
    document: &Value,
    cancel: Option<&CancellationToken>,
) -> Result<Option<SceneProgram>> {
    let root = Path::ROOT;
    let map = object(document, &root)?;
    if !SECTION_KEYS.iter().any(|key| map.contains_key(*key)) {
        return Ok(None);
    }
    let mut cx = Cx {
        cancel,
        since_poll: 0,
    };
    cx.check(&root)?;
    let authoring = match map.get("authoring") {
        Some(value) => Some(decode_authoring(value, &root.key("authoring"))?),
        None => None,
    };
    let params = match map.get("params") {
        Some(value) => Some(decode_params(value, &root.key("params"))?),
        None => None,
    };
    cx.check(&root)?;
    let param_slice = params.as_deref().unwrap_or_default();
    let style = match map.get("style") {
        Some(value) => Some(decode_style(
            value,
            &root.key("style"),
            param_slice,
            &mut cx,
        )?),
        None => None,
    };
    cx.check(&root)?;
    let programs = match map.get("programs") {
        Some(value) => {
            let properties = style
                .as_ref()
                .map_or(&[][..], |style| &style.properties[..]);
            Some(decode_programs(
                value,
                &root.key("programs"),
                param_slice,
                properties,
                &mut cx,
            )?)
        }
        None => None,
    };
    Ok(Some(SceneProgram {
        authoring,
        params,
        style,
        programs,
    }))
}

// ---------------------------------------------------------------------------------------------
// Primitive readers.

fn object<'v>(value: &'v Value, p: &Path<'_>) -> Result<&'v Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| p.err(E::WrongType, "expected an object"))
}

/// Rejects any key outside `allowed`.
fn closed(map: &Map<String, Value>, allowed: &[&str], p: &Path<'_>) -> Result<()> {
    if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(p
            .key(key)
            .err(E::UnknownField, "field is not part of the closed shape"));
    }
    Ok(())
}

fn field<'v>(map: &'v Map<String, Value>, key: &'static str, p: &Path<'_>) -> Result<&'v Value> {
    map.get(key)
        .ok_or_else(|| p.key(key).err(E::MissingField, "required field is missing"))
}

fn array<'v>(value: &'v Value, p: &Path<'_>, min: usize, max: usize) -> Result<&'v [Value]> {
    let items = value
        .as_array()
        .ok_or_else(|| p.err(E::WrongType, "expected an array"))?;
    if items.len() > max {
        return Err(p.err(E::LimitExceeded, "array exceeds its static limit"));
    }
    if items.len() < min {
        return Err(p.err(E::OutOfRange, "array has too few entries"));
    }
    Ok(items)
}

fn integer(value: &Value, p: &Path<'_>) -> Result<i64> {
    match value {
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                Ok(int)
            } else if number.is_u64() {
                Err(p.err(E::OutOfRange, "integer is out of range"))
            } else {
                Err(p.err(E::FloatLiteral, "only JSON integers are allowed here"))
            }
        }
        _ => Err(p.err(E::WrongType, "expected an integer")),
    }
}

fn int_in(value: &Value, p: &Path<'_>, min: i64, max: i64) -> Result<i64> {
    let int = integer(value, p)?;
    if (min..=max).contains(&int) {
        Ok(int)
    } else {
        Err(p.err(E::OutOfRange, "integer is out of range"))
    }
}

fn int32(value: &Value, p: &Path<'_>) -> Result<i32> {
    // In range by construction of the bounds.
    int_in(value, p, i64::from(i32::MIN), i64::from(i32::MAX)).map(|int| int as i32)
}

fn index(value: &Value, p: &Path<'_>, len: usize, detail: &'static str) -> Result<u16> {
    let int = integer(value, p)?;
    match usize::try_from(int) {
        Ok(position) if position < len => Ok(position as u16),
        _ => Err(p.err(E::DanglingReference, detail)),
    }
}

fn string<'v>(value: &'v Value, p: &Path<'_>) -> Result<&'v str> {
    value
        .as_str()
        .ok_or_else(|| p.err(E::WrongType, "expected a string"))
}

fn boolean(value: &Value, p: &Path<'_>) -> Result<bool> {
    value
        .as_bool()
        .ok_or_else(|| p.err(E::WrongType, "expected a boolean"))
}

fn ident(value: &Value, p: &Path<'_>) -> Result<Ident> {
    Ident::new(string(value, p)?).ok_or_else(|| {
        p.err(
            E::InvalidName,
            "expected an identifier matching ^[a-z][a-z0-9-]{0,63}$",
        )
    })
}

fn custom_name(value: &Value, p: &Path<'_>) -> Result<CustomName> {
    CustomName::new(string(value, p)?).ok_or_else(|| {
        p.err(
            E::InvalidName,
            "expected a custom property name --<identifier>",
        )
    })
}

fn text(value: &Value, p: &Path<'_>, max: usize) -> Result<Text> {
    Text::new(string(value, p)?, max).ok_or_else(|| {
        p.err(
            E::InvalidName,
            "text must be non-empty, bounded and free of control and bidi formatting characters",
        )
    })
}

fn keyword<T>(value: &Value, p: &Path<'_>, parse: impl Fn(&str) -> Option<T>) -> Result<T> {
    parse(string(value, p)?)
        .ok_or_else(|| p.err(E::UnknownKeyword, "value is not in its closed set"))
}

/// Parses canonical lowercase `#rrggbbaa`.
fn color(value: &Value, p: &Path<'_>) -> Result<[u8; 4]> {
    parse_color(string(value, p)?)
        .ok_or_else(|| p.err(E::InvalidName, "colour must be lowercase #rrggbbaa"))
}

pub(crate) fn parse_color(text: &str) -> Option<[u8; 4]> {
    let digits = text.strip_prefix('#')?.as_bytes();
    if digits.len() != 8
        || !digits
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return None;
    }
    let mut out = [0u8; 4];
    for (index, byte) in out.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&digits[index * 2..index * 2 + 2]).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let digits = text.as_bytes();
    if digits.len() != 64
        || !digits
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&digits[index * 2..index * 2 + 2]).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// `MAJOR.MINOR.PATCH` with an optional `-prerelease`, without leading zeros, at most 64 bytes.
fn is_semver(text: &str) -> bool {
    if text.len() > 64 {
        return false;
    }
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (text, None),
    };
    let numbers: Vec<&str> = core.split('.').collect();
    numbers.len() == 3
        && numbers.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
        })
        && pre.is_none_or(|pre| {
            !pre.is_empty()
                && pre
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
}

// ---------------------------------------------------------------------------------------------
// authoring and params.

fn decode_authoring(value: &Value, p: &Path<'_>) -> Result<Authoring> {
    let map = object(value, p)?;
    closed(
        map,
        &["compiler", "compiler_version", "input_sha256", "ir_version"],
        p,
    )?;
    let compiler = ident(field(map, "compiler", p)?, &p.key("compiler"))?;
    let vp = p.key("compiler_version");
    let version = string(field(map, "compiler_version", p)?, &vp)?;
    if !is_semver(version) {
        return Err(vp.err(
            E::InvalidName,
            "compiler_version must be a semantic version",
        ));
    }
    let ip = p.key("ir_version");
    let ir_version = integer(field(map, "ir_version", p)?, &ip)?;
    if ir_version != i64::from(IR_VERSION) {
        return Err(ip.err(E::UnsupportedIrVersion, "only IR version 1 is supported"));
    }
    let hp = p.key("input_sha256");
    let input_sha256 =
        parse_sha256(string(field(map, "input_sha256", p)?, &hp)?).ok_or_else(|| {
            hp.err(
                E::InvalidName,
                "input_sha256 must be 64 lowercase hex digits",
            )
        })?;
    Ok(Authoring {
        compiler,
        compiler_version: version.into(),
        ir_version: IR_VERSION,
        input_sha256,
    })
}

fn decode_params(value: &Value, p: &Path<'_>) -> Result<Vec<ParamDecl>> {
    let items = array(value, p, 0, MAX_PARAMS)?;
    let mut params: Vec<ParamDecl> = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let ip = p.index(position);
        let param = decode_param(item, &ip)?;
        if params.iter().any(|other| other.id == param.id) {
            return Err(ip
                .key("id")
                .err(E::DuplicateId, "parameter id is not unique"));
        }
        params.push(param);
    }
    Ok(params)
}

fn decode_param(value: &Value, p: &Path<'_>) -> Result<ParamDecl> {
    const COMMON: [&str; 5] = ["id", "type", "label", "group", "description"];
    let map = object(value, p)?;
    let tp = p.key("type");
    let kind_key = string(field(map, "type", p)?, &tp)?;
    let extra: &[&str] = match kind_key {
        "number" | "int" => &["default", "min", "max", "step"],
        "bool" | "color" => &["default"],
        "choice" => &["default", "options"],
        _ => return Err(tp.err(E::UnknownKeyword, "parameter type is not in its closed set")),
    };
    let allowed: Vec<&str> = COMMON.iter().chain(extra).copied().collect();
    closed(map, &allowed, p)?;
    let id = ident(field(map, "id", p)?, &p.key("id"))?;
    let label = text(field(map, "label", p)?, &p.key("label"), MAX_LABEL_SCALARS)?;
    let group = match map.get("group") {
        Some(value) => Some(text(value, &p.key("group"), MAX_GROUP_SCALARS)?),
        None => None,
    };
    let description = match map.get("description") {
        Some(value) => Some(text(value, &p.key("description"), MAX_DESCRIPTION_SCALARS)?),
        None => None,
    };
    let dp = p.key("default");
    let kind = match kind_key {
        "number" | "int" => {
            let mp = p.key("min");
            let xp = p.key("max");
            let min = int32(field(map, "min", p)?, &mp)?;
            let max = int32(field(map, "max", p)?, &xp)?;
            if min > max {
                return Err(xp.err(E::Inconsistent, "max is below min"));
            }
            let default = int32(field(map, "default", p)?, &dp)?;
            if !(min..=max).contains(&default) {
                return Err(dp.err(E::OutOfRange, "default is outside min..=max"));
            }
            let step = match map.get("step") {
                Some(value) => {
                    let sp = p.key("step");
                    let step = int32(value, &sp)?;
                    if step <= 0 {
                        return Err(sp.err(E::OutOfRange, "step must be positive"));
                    }
                    Some(step)
                }
                None => None,
            };
            if kind_key == "number" {
                ParamKind::Number {
                    default,
                    min,
                    max,
                    step,
                }
            } else {
                ParamKind::Int {
                    default,
                    min,
                    max,
                    step,
                }
            }
        }
        "bool" => ParamKind::Bool {
            default: boolean(field(map, "default", p)?, &dp)?,
        },
        "color" => ParamKind::Color {
            default: color(field(map, "default", p)?, &dp)?,
        },
        _ => {
            let op = p.key("options");
            let items = array(field(map, "options", p)?, &op, 1, MAX_CHOICE_OPTIONS)?;
            let mut options: Vec<Ident> = Vec::with_capacity(items.len());
            for (position, item) in items.iter().enumerate() {
                let item_path = op.index(position);
                let option = ident(item, &item_path)?;
                if options.contains(&option) {
                    return Err(item_path.err(E::DuplicateId, "choice option is not unique"));
                }
                options.push(option);
            }
            let default = ident(field(map, "default", p)?, &dp)?;
            if !options.contains(&default) {
                return Err(dp.err(E::DanglingReference, "default is not one of the options"));
            }
            ParamKind::Choice { default, options }
        }
    };
    Ok(ParamDecl {
        id,
        kind,
        label,
        group,
        description,
    })
}

// ---------------------------------------------------------------------------------------------
// Programs.

fn decode_programs(
    value: &Value,
    p: &Path<'_>,
    params: &[ParamDecl],
    properties: &[PropertyDecl],
    cx: &mut Cx<'_>,
) -> Result<Vec<Program>> {
    let items = array(value, p, 0, MAX_PROGRAMS)?;
    // Scene-wide op budget, checked on the array lengths before any op is decoded.
    let mut total = 0usize;
    for (position, item) in items.iter().enumerate() {
        if let Some(ops) = item.get("ops").and_then(Value::as_array) {
            total = total.saturating_add(ops.len());
            if total > MAX_OPS_PER_SCENE {
                return Err(p
                    .index(position)
                    .key("ops")
                    .err(E::LimitExceeded, "ops summed over the scene exceed 16384"));
            }
        }
    }
    let mut programs: Vec<Program> = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let ip = p.index(position);
        let program = decode_program(item, &ip, params, properties, cx)?;
        if programs.iter().any(|other| other.id == program.id) {
            return Err(ip.key("id").err(E::DuplicateId, "program id is not unique"));
        }
        programs.push(program);
    }
    Ok(programs)
}

enum Frame {
    If { open: usize, else_seen: bool },
    Loop { open: usize, product: u32 },
}

fn decode_program(
    value: &Value,
    p: &Path<'_>,
    params: &[ParamDecl],
    properties: &[PropertyDecl],
    cx: &mut Cx<'_>,
) -> Result<Program> {
    let map = object(value, p)?;
    closed(
        map,
        &["consts", "id", "ir_version", "ops", "regs", "role"],
        p,
    )?;
    let id = ident(field(map, "id", p)?, &p.key("id"))?;
    let role = keyword(field(map, "role", p)?, &p.key("role"), Role::parse)?;
    let vp = p.key("ir_version");
    let ir_version = integer(field(map, "ir_version", p)?, &vp)?;
    if ir_version != i64::from(IR_VERSION) {
        return Err(vp.err(E::UnsupportedIrVersion, "only IR version 1 is supported"));
    }
    let rp = p.key("regs");
    let reg_items = array(field(map, "regs", p)?, &rp, 0, MAX_REGISTERS)?;
    let mut regs = Vec::with_capacity(reg_items.len());
    for (position, item) in reg_items.iter().enumerate() {
        regs.push(keyword(item, &rp.index(position), RegType::parse)?);
    }
    let kp = p.key("consts");
    let const_items = array(field(map, "consts", p)?, &kp, 0, MAX_CONSTANTS)?;
    let mut consts = Vec::with_capacity(const_items.len());
    for (position, item) in const_items.iter().enumerate() {
        consts.push(int32(item, &kp.index(position))?);
    }
    let op_path = p.key("ops");
    let op_items = array(field(map, "ops", p)?, &op_path, 1, MAX_OPS_PER_PROGRAM)?;
    let mut ops = Vec::with_capacity(op_items.len());
    let mut stack: Vec<Frame> = Vec::new();
    let mut loops = 0usize;
    for (position, item) in op_items.iter().enumerate() {
        let opp = op_path.index(position);
        cx.poll(&opp)?;
        let op = decode_op(item, &opp, regs.len(), consts.len(), params, properties)?;
        if !op.opcode.spec().roles.contains(role) {
            return Err(opp
                .index(0)
                .err(E::RoleViolation, "op is not allowed in this program role"));
        }
        match op.opcode {
            Opcode::If => {
                if stack.len() == MAX_BLOCK_NESTING {
                    return Err(opp.err(E::LimitExceeded, "block nesting exceeds 64"));
                }
                stack.push(Frame::If {
                    open: position,
                    else_seen: false,
                });
            }
            Opcode::Loop => {
                if stack.len() == MAX_BLOCK_NESTING {
                    return Err(opp.err(E::LimitExceeded, "block nesting exceeds 64"));
                }
                if loops == MAX_LOOP_NESTING {
                    return Err(opp.err(E::LimitExceeded, "loop nesting exceeds 3"));
                }
                let Some(Operand::Trip(trip)) = op.operands.first() else {
                    unreachable!("loop operands are decoded by the table");
                };
                let outer = stack
                    .iter()
                    .rev()
                    .find_map(|frame| match frame {
                        Frame::Loop { product, .. } => Some(*product),
                        Frame::If { .. } => None,
                    })
                    .unwrap_or(1);
                let product = outer.saturating_mul(u32::from(*trip));
                if product > MAX_TRIP_PRODUCT {
                    return Err(opp.index(1).err(
                        E::LimitExceeded,
                        "product of nested loop trip counts exceeds 256",
                    ));
                }
                loops += 1;
                stack.push(Frame::Loop {
                    open: position,
                    product,
                });
            }
            Opcode::Else => match stack.last_mut() {
                Some(Frame::If { else_seen, .. }) if !*else_seen => *else_seen = true,
                _ => {
                    return Err(opp.err(E::UnbalancedControl, "else without an open if"));
                }
            },
            Opcode::End => match stack.pop() {
                Some(Frame::Loop { .. }) => loops -= 1,
                Some(Frame::If { .. }) => {}
                None => return Err(opp.err(E::UnbalancedControl, "end without an open block")),
            },
            Opcode::BreakIf | Opcode::ContinueIf if loops == 0 => {
                return Err(opp.err(
                    E::UnbalancedControl,
                    "break_if and continue_if are only allowed inside a loop",
                ));
            }
            _ => {}
        }
        ops.push(op);
    }
    if let Some(frame) = stack.last() {
        let open = match frame {
            Frame::If { open, .. } | Frame::Loop { open, .. } => *open,
        };
        return Err(op_path
            .index(open)
            .err(E::UnbalancedControl, "block is never closed with end"));
    }
    Ok(Program {
        id,
        role,
        ir_version: IR_VERSION,
        regs,
        consts,
        ops,
    })
}

fn decode_op(
    value: &Value,
    p: &Path<'_>,
    regs: usize,
    consts: usize,
    params: &[ParamDecl],
    properties: &[PropertyDecl],
) -> Result<Op> {
    let items = value
        .as_array()
        .ok_or_else(|| p.err(E::WrongType, "op must be an array [mnemonic, operands...]"))?;
    let Some(first) = items.first() else {
        return Err(p.err(E::OperandCount, "op must start with a mnemonic"));
    };
    let mp = p.index(0);
    let mnemonic = first
        .as_str()
        .ok_or_else(|| mp.err(E::WrongType, "mnemonic must be a string"))?;
    let opcode = Opcode::parse(mnemonic).ok_or_else(|| {
        mp.err(
            E::UnknownMnemonic,
            "mnemonic is not in the IR version 1 table",
        )
    })?;
    let spec = opcode.spec();
    let mut kinds: Vec<OperandKind> = spec.operands.to_vec();
    if opcode == Opcode::Call {
        // The intrinsic name fixes the remaining operand kinds.
        let np = p.index(2);
        let intrinsic = match items.get(2) {
            Some(name) => keyword(name, &np, Intrinsic::parse).map_err(|error| ProgramError {
                code: if error.code == E::UnknownKeyword {
                    E::UnknownIntrinsic
                } else {
                    error.code
                },
                detail: if error.code == E::UnknownKeyword {
                    "intrinsic is not in the IR version 1 table"
                } else {
                    error.detail
                },
                pointer: error.pointer,
            })?,
            None => return Err(p.err(E::OperandCount, "call needs a destination and an intrinsic")),
        };
        kinds.extend(intrinsic.spec().args.iter().map(|arg| match arg {
            ArgKind::Src => OperandKind::Src,
            ArgKind::Octaves => OperandKind::Octaves,
        }));
    }
    if items.len() - 1 != kinds.len() {
        return Err(p.err(E::OperandCount, "op has the wrong number of operands"));
    }
    let mut operands = Vec::with_capacity(kinds.len());
    for (offset, kind) in kinds.iter().enumerate() {
        let position = offset + 1;
        operands.push(decode_operand(
            &items[position],
            &p.index(position),
            *kind,
            regs,
            consts,
            params,
            properties,
        )?);
    }
    Ok(Op { opcode, operands })
}

fn decode_operand(
    value: &Value,
    p: &Path<'_>,
    kind: OperandKind,
    regs: usize,
    consts: usize,
    params: &[ParamDecl],
    properties: &[PropertyDecl],
) -> Result<Operand> {
    let numeric = matches!(
        kind,
        OperandKind::Dst
            | OperandKind::Src
            | OperandKind::Const
            | OperandKind::Trip
            | OperandKind::Octaves
    );
    if numeric && value.is_string() {
        return Err(p.err(E::OperandKind, "operand must be an integer index or count"));
    }
    if !numeric && value.is_number() {
        return Err(p.err(E::OperandKind, "operand must be a name"));
    }
    Ok(match kind {
        OperandKind::Dst | OperandKind::Src => {
            let int = integer(value, p)?;
            match usize::try_from(int) {
                Ok(position) if position < regs => Operand::Reg(position as u16),
                _ => return Err(p.err(E::OutOfRange, "register index is out of range")),
            }
        }
        OperandKind::Const => {
            let int = integer(value, p)?;
            match usize::try_from(int) {
                Ok(position) if position < consts => Operand::Const(position as u16),
                _ => return Err(p.err(E::OutOfRange, "constant index is out of range")),
            }
        }
        OperandKind::Trip => {
            Operand::Trip(int_in(value, p, 1, i64::from(MAX_TRIP_PRODUCT))? as u16)
        }
        OperandKind::Octaves => {
            Operand::Octaves(int_in(value, p, 1, i64::from(MAX_FBM_OCTAVES))? as u16)
        }
        OperandKind::Param => {
            let id = ident(value, p)?;
            if !params.iter().any(|param| param.id == id) {
                return Err(p.err(E::DanglingReference, "parameter is not declared in params"));
            }
            Operand::Param(id)
        }
        OperandKind::Var => {
            let name = custom_name(value, p)?;
            if !properties.iter().any(|property| property.name == name) {
                return Err(p.err(
                    E::DanglingReference,
                    "custom property is not declared in style.properties",
                ));
            }
            Operand::Var(name)
        }
        OperandKind::State => Operand::State(ident(value, p)?),
        OperandKind::CellField => Operand::Cell(keyword(value, p, CellField::parse)?),
        OperandKind::TimeField => Operand::Time(keyword(value, p, TimeField::parse)?),
        OperandKind::PointerField => Operand::Pointer(keyword(value, p, PointerField::parse)?),
        OperandKind::OutField => Operand::Out(keyword(value, p, OutField::parse)?),
        OperandKind::Intrinsic => {
            Operand::Intrinsic(Intrinsic::parse(string(value, p)?).ok_or_else(|| {
                p.err(
                    E::UnknownIntrinsic,
                    "intrinsic is not in the IR version 1 table",
                )
            })?)
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Node parameters.

fn path_for_node<'a>(nodes: &'a Path<'a>, node: usize) -> Path<'a> {
    nodes.index(node)
}

/// Decodes `program-field` parameters, reporting pointers below `/nodes/<node>/params`.
pub fn decode_program_field_at(value: &Value, node: Option<usize>) -> Result<ProgramFieldParams> {
    with_node_path(node, |p| decode_program_field(value, p))
}

/// Decodes `particle-system` parameters, reporting pointers below `/nodes/<node>/params`.
pub fn decode_particle_system_at(
    value: &Value,
    node: Option<usize>,
) -> Result<ParticleSystemParams> {
    with_node_path(node, |p| decode_particle_system(value, p))
}

/// Decodes `overlay-layout` parameters, reporting pointers below `/nodes/<node>/params`.
pub fn decode_overlay_layout_at(value: &Value, node: Option<usize>) -> Result<OverlayLayoutParams> {
    with_node_path(node, |p| decode_overlay_layout(value, p))
}

fn with_node_path<T>(
    node: Option<usize>,
    decode: impl FnOnce(&Path<'_>) -> Result<T>,
) -> Result<T> {
    let root = Path::ROOT;
    match node {
        Some(position) => {
            let nodes = root.key("nodes");
            let entry = path_for_node(&nodes, position);
            let params = entry.key("params");
            decode(&params)
        }
        None => decode(&root),
    }
}

fn decode_program_field(value: &Value, p: &Path<'_>) -> Result<ProgramFieldParams> {
    let map = object(value, p)?;
    closed(map, &["program"], p)?;
    Ok(ProgramFieldParams {
        program: ident(field(map, "program", p)?, &p.key("program"))?,
    })
}

fn decode_particle_system(value: &Value, p: &Path<'_>) -> Result<ParticleSystemParams> {
    let map = object(value, p)?;
    closed(
        map,
        &[
            "active_param",
            "capacity",
            "draw",
            "emit_per_step_max",
            "spawn",
            "state",
            "update",
        ],
        p,
    )?;
    let capacity = int_in(
        field(map, "capacity", p)?,
        &p.key("capacity"),
        1,
        i64::from(MAX_PARTICLE_CAPACITY),
    )? as u32;
    let sp = p.key("state");
    let items = array(field(map, "state", p)?, &sp, 1, MAX_STATE_FIELDS)?;
    let mut state: Vec<Ident> = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let ip = sp.index(position);
        let name = ident(item, &ip)?;
        if state.contains(&name) {
            return Err(ip.err(E::DuplicateId, "state field is not unique"));
        }
        state.push(name);
    }
    let ep = p.key("emit_per_step_max");
    let emit = int_in(
        field(map, "emit_per_step_max", p)?,
        &ep,
        1,
        i64::from(MAX_PARTICLE_CAPACITY),
    )? as u32;
    if emit > capacity {
        return Err(ep.err(E::OutOfRange, "emit_per_step_max exceeds capacity"));
    }
    let active_param = match map.get("active_param") {
        Some(value) => Some(ident(value, &p.key("active_param"))?),
        None => None,
    };
    Ok(ParticleSystemParams {
        capacity,
        state,
        spawn: ident(field(map, "spawn", p)?, &p.key("spawn"))?,
        update: ident(field(map, "update", p)?, &p.key("update"))?,
        draw: ident(field(map, "draw", p)?, &p.key("draw"))?,
        emit_per_step_max: emit,
        active_param,
    })
}

fn decode_overlay_layout(value: &Value, p: &Path<'_>) -> Result<OverlayLayoutParams> {
    let map = object(value, p)?;
    closed(map, &["widgets"], p)?;
    let wp = p.key("widgets");
    let items = array(field(map, "widgets", p)?, &wp, 1, MAX_WIDGETS)?;
    let mut widgets: Vec<Widget> = Vec::with_capacity(items.len());
    let mut depths: Vec<usize> = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let ip = wp.index(position);
        let widget_map = object(item, &ip)?;
        let tp = ip.key("type");
        let kind = keyword(field(widget_map, "type", &ip)?, &tp, WidgetKind::parse)?;
        let allowed: &[&str] = match kind {
            WidgetKind::Box => &["id", "type", "parent"],
            WidgetKind::Text => &["id", "type", "parent", "text"],
            WidgetKind::Clock => &["id", "type", "parent", "format"],
        };
        closed(widget_map, allowed, &ip)?;
        let id = ident(field(widget_map, "id", &ip)?, &ip.key("id"))?;
        if widgets.iter().any(|other| other.id == id) {
            return Err(ip
                .key("id")
                .err(E::DuplicateId, "widget id is not unique in this overlay"));
        }
        let parent = match (position, widget_map.get("parent")) {
            (0, None) => None,
            (0, Some(_)) => {
                return Err(ip
                    .key("parent")
                    .err(E::Inconsistent, "the root widget has no parent"));
            }
            (_, None) => {
                return Err(ip
                    .key("parent")
                    .err(E::MissingField, "required field is missing"));
            }
            (_, Some(value)) => {
                let pp = ip.key("parent");
                let parent = index(value, &pp, position, "parent must be an earlier widget")?;
                if widgets[usize::from(parent)].kind != WidgetKind::Box {
                    return Err(pp.err(E::ReferenceKind, "parent must be a box widget"));
                }
                Some(parent)
            }
        };
        if position == 0 && kind != WidgetKind::Box {
            return Err(tp.err(E::Inconsistent, "the root widget must be a box"));
        }
        let depth = parent.map_or(1, |parent| depths[usize::from(parent)] + 1);
        if depth > MAX_WIDGET_DEPTH {
            return Err(ip
                .key("parent")
                .err(E::LimitExceeded, "widget nesting exceeds 8"));
        }
        let text_value = match kind {
            WidgetKind::Text => Some(text(
                field(widget_map, "text", &ip)?,
                &ip.key("text"),
                MAX_WIDGET_TEXT_SCALARS,
            )?),
            _ => None,
        };
        let format = match kind {
            WidgetKind::Clock => {
                let fp = ip.key("format");
                let pattern = string(field(widget_map, "format", &ip)?, &fp)?;
                Some(
                    *CLOCK_FORMATS
                        .iter()
                        .find(|format| **format == pattern)
                        .ok_or_else(|| {
                            fp.err(
                                E::UnknownKeyword,
                                "clock format is not in the SCN-010 allowlist",
                            )
                        })?,
                )
            }
            _ => None,
        };
        depths.push(depth);
        widgets.push(Widget {
            id,
            kind,
            parent,
            text: text_value,
            format,
        });
    }
    Ok(OverlayLayoutParams { widgets })
}

// ---------------------------------------------------------------------------------------------
// Style tables.

struct StyleCx<'a> {
    params: &'a [ParamDecl],
    properties: &'a [PropertyDecl],
    animations: usize,
    transitions: usize,
}

/// Whether `var`, `param` and expressions are allowed (not in `@property` initial values or
/// conditions, which must be constant).
#[derive(Clone, Copy, Eq, PartialEq)]
enum Refs {
    Allowed,
    Constant,
}

const VALUE_KINDS: [(&str, &[&str]); 17] = [
    ("num", &["num"]),
    ("int", &["int"]),
    ("len", &["len", "unit"]),
    ("angle", &["angle"]),
    ("ms", &["ms"]),
    ("fr", &["fr"]),
    ("color", &["color"]),
    ("kw", &["kw"]),
    ("param", &["param"]),
    ("var", &["var", "fallback"]),
    ("expr", &["expr"]),
    ("list", &["list"]),
    ("call", &["call", "args"]),
    ("calls", &["calls"]),
    ("glyphs", &["glyphs"]),
    ("anims", &["anims"]),
    ("transitions", &["transitions"]),
];

fn value_kind(map: &Map<String, Value>, p: &Path<'_>) -> Result<&'static str> {
    let Some((kind, allowed)) = map
        .keys()
        .find_map(|key| VALUE_KINDS.iter().find(|(kind, _)| *kind == key.as_str()))
    else {
        return Err(match map.keys().next() {
            Some(key) => p
                .key(key)
                .err(E::UnknownField, "field is not part of the closed shape"),
            None => p.err(E::MissingField, "value object names no value kind"),
        });
    };
    closed(map, allowed, p)?;
    Ok(kind)
}

fn decode_leaf(
    value: &Value,
    p: &Path<'_>,
    refs: Refs,
    cx: &StyleCx<'_>,
    in_fallback: bool,
) -> Result<Leaf> {
    let map = object(value, p)?;
    let kind = value_kind(map, p)?;
    let at = |key: &'static str| p.key(key);
    Ok(match kind {
        "num" => Leaf::Num(int32(&map["num"], &at("num"))?),
        "int" => Leaf::Int(int32(&map["int"], &at("int"))?),
        "len" => Leaf::Len {
            value: int32(&map["len"], &at("len"))?,
            unit: keyword(field(map, "unit", p)?, &at("unit"), Unit::parse)?,
        },
        "angle" => Leaf::Angle(int32(&map["angle"], &at("angle"))?),
        "ms" => Leaf::Ms(int32(&map["ms"], &at("ms"))?),
        "fr" => Leaf::Fr(int_in(&map["fr"], &at("fr"), 0, i64::from(i32::MAX))? as i32),
        "color" => Leaf::Color(color(&map["color"], &at("color"))?),
        "kw" => Leaf::Kw(keyword(&map["kw"], &at("kw"), Keyword::parse)?),
        "param" | "var" if refs == Refs::Constant => {
            return Err(p.err(E::Inconsistent, "this value must be a constant"));
        }
        "param" => {
            let pp = at("param");
            let id = ident(&map["param"], &pp)?;
            if !cx.params.iter().any(|param| param.id == id) {
                return Err(pp.err(E::DanglingReference, "parameter is not declared in params"));
            }
            Leaf::Param(id)
        }
        "var" => {
            if in_fallback {
                return Err(p.err(E::Inconsistent, "a var() fallback cannot itself be a var()"));
            }
            let vp = at("var");
            let name = custom_name(&map["var"], &vp)?;
            if name.is_reserved() {
                return Err(vp.err(
                    E::InvalidName,
                    "read parameters with param, not var(--param-*)",
                ));
            }
            if !cx.properties.iter().any(|property| property.name == name) {
                return Err(vp.err(
                    E::DanglingReference,
                    "custom property is not declared in style.properties",
                ));
            }
            let fallback = match map.get("fallback") {
                Some(value) => Some(Box::new(decode_leaf(
                    value,
                    &at("fallback"),
                    refs,
                    cx,
                    true,
                )?)),
                None => None,
            };
            Leaf::Var { name, fallback }
        }
        _ => return Err(p.err(E::WrongType, "expected a single value")),
    })
}

fn decode_term(value: &Value, p: &Path<'_>, refs: Refs, cx: &StyleCx<'_>) -> Result<Term> {
    let map = object(value, p)?;
    if value_kind(map, p)? != "expr" {
        return decode_leaf(value, p, refs, cx, false).map(Term::Leaf);
    }
    if refs == Refs::Constant {
        return Err(p.err(E::Inconsistent, "this value must be a constant"));
    }
    let ep = p.key("expr");
    let items = array(&map["expr"], &ep, 1, MAX_EXPR_TOKENS)?;
    let mut tokens = Vec::with_capacity(items.len());
    let mut depth = 0usize;
    for (position, item) in items.iter().enumerate() {
        let tp = ep.index(position);
        if let Some(name) = item.as_str() {
            let op = ExprOp::parse(name).ok_or_else(|| {
                tp.err(
                    E::UnknownKeyword,
                    "expression operator is not in its closed set",
                )
            })?;
            if depth < op.arity() {
                return Err(tp.err(E::Inconsistent, "expression stack underflow"));
            }
            depth = depth - op.arity() + 1;
            tokens.push(ExprToken::Op(op));
        } else {
            let leaf = decode_leaf(item, &tp, refs, cx, false)?;
            if matches!(leaf, Leaf::Kw(_)) {
                return Err(tp.err(E::Inconsistent, "keywords cannot appear in an expression"));
            }
            depth += 1;
            if depth > MAX_EXPR_STACK {
                return Err(tp.err(E::LimitExceeded, "expression stack exceeds 16"));
            }
            tokens.push(ExprToken::Leaf(leaf));
        }
    }
    if depth != 1 {
        return Err(ep.err(E::Inconsistent, "expression must leave exactly one result"));
    }
    Ok(Term::Expr(tokens))
}

fn decode_call(
    map: &Map<String, Value>,
    p: &Path<'_>,
    refs: Refs,
    cx: &StyleCx<'_>,
) -> Result<Call> {
    let function = keyword(field(map, "call", p)?, &p.key("call"), StyleFn::parse)?;
    let ap = p.key("args");
    let items = array(field(map, "args", p)?, &ap, 1, MAX_CALL_ARGS)?;
    let mut args = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        args.push(decode_term(item, &ap.index(position), refs, cx)?);
    }
    Ok(Call { function, args })
}

fn decode_style_value(
    value: &Value,
    p: &Path<'_>,
    refs: Refs,
    cx: &StyleCx<'_>,
) -> Result<StyleValue> {
    let map = object(value, p)?;
    let kind = value_kind(map, p)?;
    Ok(match kind {
        "list" => {
            let lp = p.key("list");
            let items = array(&map["list"], &lp, 1, MAX_VALUE_LIST)?;
            let mut terms = Vec::with_capacity(items.len());
            for (position, item) in items.iter().enumerate() {
                terms.push(decode_term(item, &lp.index(position), refs, cx)?);
            }
            StyleValue::List(terms)
        }
        "call" => StyleValue::Call(decode_call(map, p, refs, cx)?),
        "calls" => {
            let cp = p.key("calls");
            let items = array(&map["calls"], &cp, 1, MAX_VALUE_CALLS)?;
            let mut calls = Vec::with_capacity(items.len());
            for (position, item) in items.iter().enumerate() {
                let ip = cp.index(position);
                let call_map = object(item, &ip)?;
                closed(call_map, &["call", "args"], &ip)?;
                calls.push(decode_call(call_map, &ip, refs, cx)?);
            }
            StyleValue::Calls(calls)
        }
        "glyphs" => {
            let gp = p.key("glyphs");
            let items = array(&map["glyphs"], &gp, 1, MAX_GLYPHS)?;
            let mut glyphs = Vec::with_capacity(items.len());
            for (position, item) in items.iter().enumerate() {
                let ip = gp.index(position);
                let scalar = int_in(item, &ip, 0, 0x10_FFFF)? as u32;
                let glyph = char::from_u32(scalar)
                    .filter(|c| is_display_char(*c))
                    .ok_or_else(|| {
                        ip.err(
                            E::OutOfRange,
                            "glyph must be a printable Unicode scalar value",
                        )
                    })?;
                glyphs.push(glyph);
            }
            StyleValue::Glyphs(glyphs)
        }
        "anims" | "transitions" => {
            let (len, detail) = if kind == "anims" {
                (cx.animations, "animation index is out of range")
            } else {
                (cx.transitions, "transition index is out of range")
            };
            let lp = p.key(kind);
            let items = array(&map[kind], &lp, 1, MAX_LIST_REFERENCES)?;
            let mut indices = Vec::with_capacity(items.len());
            for (position, item) in items.iter().enumerate() {
                indices.push(index(item, &lp.index(position), len, detail)?);
            }
            if kind == "anims" {
                StyleValue::Animations(indices)
            } else {
                StyleValue::Transitions(indices)
            }
        }
        _ => StyleValue::Term(decode_term(value, p, refs, cx)?),
    })
}

// --- class checks -----------------------------------------------------------------------------

fn leaf_fits(leaf: &Leaf, class: ValueClass, keywords: &[&str]) -> bool {
    match leaf {
        Leaf::Var { fallback, .. } => fallback
            .as_deref()
            .is_none_or(|fallback| leaf_fits(fallback, class, keywords)),
        Leaf::Param(_) => true,
        Leaf::Kw(keyword) => keywords.contains(&keyword.as_str()),
        Leaf::Color(_) => class == ValueClass::Color,
        Leaf::Len { .. } => class == ValueClass::Length,
        Leaf::Num(value) => {
            class == ValueClass::Number
                || (*value == 0 && matches!(class, ValueClass::Length | ValueClass::Angle))
        }
        Leaf::Int(_) => class == ValueClass::Integer,
        Leaf::Angle(_) => class == ValueClass::Angle,
        Leaf::Ms(_) => class == ValueClass::Time,
        Leaf::Fr(_) => false,
    }
}

fn term_fits(term: &Term, class: ValueClass, keywords: &[&str]) -> bool {
    match term {
        Term::Leaf(leaf) => leaf_fits(leaf, class, keywords),
        Term::Expr(_) => matches!(
            class,
            ValueClass::Color
                | ValueClass::Length
                | ValueClass::Number
                | ValueClass::Integer
                | ValueClass::Angle
                | ValueClass::Time
        ),
    }
}

fn is_keyword(term: &Term, allowed: &[&str]) -> bool {
    matches!(term, Term::Leaf(Leaf::Kw(keyword)) if allowed.contains(&keyword.as_str()))
}

fn mismatch(p: &Path<'_>) -> ProgramError {
    p.err(
        E::WrongType,
        "value does not fit the property's value class",
    )
}

fn check_class(
    value: &StyleValue,
    class: ValueClass,
    keywords: &[&str],
    p: &Path<'_>,
) -> Result<()> {
    let scalar = |term: &Term| term_fits(term, class, keywords);
    let fits = match (class, value) {
        (
            ValueClass::Color
            | ValueClass::Length
            | ValueClass::Number
            | ValueClass::Integer
            | ValueClass::Angle
            | ValueClass::Time
            | ValueClass::Keyword,
            StyleValue::Term(term),
        ) => scalar(term),
        (ValueClass::LengthList(_), StyleValue::Term(term)) => {
            term_fits(term, ValueClass::Length, keywords)
        }
        (ValueClass::LengthList(max), StyleValue::List(terms)) => {
            terms.len() <= usize::from(max)
                && terms
                    .iter()
                    .all(|term| term_fits(term, ValueClass::Length, keywords))
        }
        (ValueClass::Transform, StyleValue::Term(term)) => is_keyword(term, keywords),
        (ValueClass::Transform, StyleValue::Call(call)) => {
            call.function.is_transform() && check_call(call, p).is_ok()
        }
        (ValueClass::Transform, StyleValue::Calls(calls)) => calls
            .iter()
            .all(|call| call.function.is_transform() && check_call(call, p).is_ok()),
        (ValueClass::Image, StyleValue::Term(term)) => is_keyword(term, keywords),
        (ValueClass::Image, StyleValue::Call(call)) => {
            call.function.is_gradient() && check_call(call, p).is_ok()
        }
        (ValueClass::Animations, StyleValue::Term(term))
        | (ValueClass::Transitions, StyleValue::Term(term)) => is_keyword(term, keywords),
        (ValueClass::Animations, StyleValue::Animations(_))
        | (ValueClass::Transitions, StyleValue::Transitions(_))
        | (ValueClass::Glyphs, StyleValue::Glyphs(_)) => true,
        (ValueClass::Glyphs, StyleValue::Term(Term::Leaf(Leaf::Var { fallback: None, .. }))) => {
            true
        }
        (ValueClass::Tracks, StyleValue::Term(term)) => {
            is_keyword(term, keywords) || track_fits(term)
        }
        (ValueClass::Tracks, StyleValue::List(terms)) => terms.iter().all(track_fits),
        (ValueClass::Placement, StyleValue::Term(term)) => placement_fits(term),
        (ValueClass::Placement, StyleValue::List(terms)) => {
            terms.len() <= 2 && terms.iter().all(placement_fits)
        }
        (ValueClass::Easing, StyleValue::Term(term)) => is_keyword(term, EASING_KEYWORDS),
        (ValueClass::Easing, StyleValue::Call(call)) => {
            call.function.is_easing() && check_call(call, p).is_ok()
        }
        _ => false,
    };
    if !fits {
        // Report the precise argument error of a call when that is the cause.
        match value {
            StyleValue::Call(call) => check_call(call, p)?,
            StyleValue::Calls(calls) => {
                let cp = p.key("calls");
                for (position, call) in calls.iter().enumerate() {
                    check_call(call, &cp.index(position))?;
                }
            }
            _ => {}
        }
        return Err(mismatch(p));
    }
    Ok(())
}

fn track_fits(term: &Term) -> bool {
    match term {
        Term::Leaf(Leaf::Fr(_) | Leaf::Len { .. } | Leaf::Var { .. } | Leaf::Param(_)) => true,
        Term::Leaf(Leaf::Num(0)) => true,
        Term::Leaf(Leaf::Kw(keyword)) => keyword.as_str() == "auto",
        Term::Expr(_) => true,
        Term::Leaf(_) => false,
    }
}

fn placement_fits(term: &Term) -> bool {
    match term {
        Term::Leaf(Leaf::Int(line)) => *line != 0,
        Term::Leaf(Leaf::Kw(keyword)) => keyword.as_str() == "auto",
        _ => false,
    }
}

fn is_color_term(term: &Term) -> bool {
    match term {
        Term::Leaf(Leaf::Color(_) | Leaf::Var { .. } | Leaf::Param(_)) | Term::Expr(_) => true,
        Term::Leaf(Leaf::Kw(keyword)) => keyword.as_str() == "currentcolor",
        Term::Leaf(_) => false,
    }
}

fn is_position_term(term: &Term, angles: bool) -> bool {
    match term {
        Term::Leaf(Leaf::Len { .. } | Leaf::Num(0)) => true,
        Term::Leaf(Leaf::Angle(_)) => angles,
        _ => false,
    }
}

/// Checks the argument shapes of a value function.
fn check_call(call: &Call, p: &Path<'_>) -> Result<()> {
    let ap = p.key("args");
    let args = &call.args;
    let count = |min: usize, max: usize| -> Result<()> {
        if (min..=max).contains(&args.len()) {
            Ok(())
        } else {
            Err(ap.err(
                E::OperandCount,
                "function has the wrong number of arguments",
            ))
        }
    };
    let each = |class: ValueClass| -> Result<()> {
        for (position, arg) in args.iter().enumerate() {
            if !term_fits(arg, class, &[]) {
                return Err(ap
                    .index(position)
                    .err(E::WrongType, "argument has the wrong value class"));
            }
        }
        Ok(())
    };
    match call.function {
        StyleFn::Translate => {
            count(1, 2)?;
            each(ValueClass::Length)
        }
        StyleFn::Scale => {
            count(1, 2)?;
            each(ValueClass::Number)
        }
        StyleFn::Rotate => {
            count(1, 1)?;
            each(ValueClass::Angle)
        }
        StyleFn::LinearGradient | StyleFn::RadialGradient | StyleFn::ConicGradient => {
            count(2, MAX_CALL_ARGS)?;
            let lead = match (call.function, args.first()) {
                (
                    StyleFn::LinearGradient | StyleFn::ConicGradient,
                    Some(Term::Leaf(Leaf::Angle(_))),
                ) => 1,
                (StyleFn::RadialGradient, Some(term))
                    if is_keyword(term, &["circle", "ellipse"]) =>
                {
                    1
                }
                _ => 0,
            };
            let angles = call.function == StyleFn::ConicGradient;
            let mut stops = 0usize;
            let mut positions_after_stop = 0usize;
            for (position, arg) in args.iter().enumerate().skip(lead) {
                let item = ap.index(position);
                if is_color_term(arg) {
                    stops += 1;
                    positions_after_stop = 0;
                } else if is_position_term(arg, angles) && stops > 0 && positions_after_stop < 2 {
                    positions_after_stop += 1;
                } else {
                    return Err(item.err(
                        E::WrongType,
                        "gradient argument is not a colour stop or stop position",
                    ));
                }
            }
            if !(2..=MAX_GRADIENT_STOPS).contains(&stops) {
                return Err(ap.err(E::LimitExceeded, "a gradient needs 2 to 16 colour stops"));
            }
            Ok(())
        }
        StyleFn::CubicBezier => {
            count(4, 4)?;
            each(ValueClass::Number)?;
            for position in [0, 2] {
                if let Term::Leaf(Leaf::Num(x)) = args[position]
                    && !(0..=Q16_ONE).contains(&x)
                {
                    return Err(ap
                        .index(position)
                        .err(E::OutOfRange, "cubic-bezier x must be in 0..=1"));
                }
            }
            Ok(())
        }
        StyleFn::Steps => {
            count(1, 2)?;
            match &args[0] {
                Term::Leaf(Leaf::Int(steps)) if *steps >= 1 => {}
                _ => {
                    return Err(ap
                        .index(0)
                        .err(E::WrongType, "steps() needs a positive integer count"));
                }
            }
            if let Some(position) = args.get(1)
                && !is_keyword(position, STEP_POSITIONS)
            {
                return Err(ap.index(1).err(
                    E::UnknownKeyword,
                    "steps() position is not in its closed set",
                ));
            }
            Ok(())
        }
        StyleFn::Linear => {
            count(2, 32)?;
            let mut outputs = 0usize;
            for (position, arg) in args.iter().enumerate() {
                match arg {
                    Term::Leaf(Leaf::Num(_)) => outputs += 1,
                    Term::Leaf(Leaf::Len {
                        unit: Unit::Percent,
                        ..
                    }) if position > 0 => {}
                    _ => {
                        return Err(ap.index(position).err(
                            E::WrongType,
                            "linear() takes numbers with optional percentages",
                        ));
                    }
                }
            }
            if outputs < 2 {
                return Err(ap.err(E::OperandCount, "linear() needs at least two points"));
            }
            Ok(())
        }
    }
}

// --- tables -----------------------------------------------------------------------------------

struct Resolved {
    name: PropertyName,
    class: ValueClass,
    keywords: &'static [&'static str],
    applies: Applies,
    inherited: bool,
    animatable: bool,
}

fn resolve_property(value: &Value, p: &Path<'_>, properties: &[PropertyDecl]) -> Result<Resolved> {
    let name = string(value, p)?;
    if let Some(spec) = property_spec(name) {
        return Ok(Resolved {
            name: PropertyName::Supported(spec),
            class: spec.class,
            keywords: spec.keywords,
            applies: spec.applies,
            inherited: spec.inherited,
            animatable: spec.animatable,
        });
    }
    if !name.starts_with("--") {
        return Err(p.err(E::UnknownKeyword, "property is not supported"));
    }
    let custom = custom_name(value, p)?;
    let Some(decl) = properties.iter().find(|decl| decl.name == custom) else {
        return Err(p.err(
            E::DanglingReference,
            "custom property is not declared in style.properties",
        ));
    };
    Ok(Resolved {
        name: PropertyName::Custom(custom),
        class: decl.syntax.class(),
        keywords: &[],
        applies: Applies::Any,
        inherited: decl.inherits,
        animatable: true,
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum DeclTarget {
    Root,
    Layer,
    Widget,
    Keyframe,
}

struct Marks {
    animations: Vec<bool>,
    transitions: Vec<bool>,
}

fn decode_decls(
    value: &Value,
    p: &Path<'_>,
    cx: &StyleCx<'_>,
    target: DeclTarget,
    marks: &mut Marks,
) -> Result<Vec<Decl>> {
    let items = array(value, p, 1, MAX_DECLARATIONS)?;
    let mut decls: Vec<Decl> = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let ip = p.index(position);
        let map = object(item, &ip)?;
        closed(map, &["prop", "value"], &ip)?;
        let pp = ip.key("prop");
        let resolved = resolve_property(field(map, "prop", &ip)?, &pp, cx.properties)?;
        let applies = match target {
            DeclTarget::Root => resolved.inherited,
            DeclTarget::Layer => resolved.applies != Applies::Widgets,
            DeclTarget::Widget => resolved.applies != Applies::Layers,
            DeclTarget::Keyframe => resolved.animatable,
        };
        if !applies {
            return Err(pp.err(
                E::Inconsistent,
                match target {
                    DeclTarget::Root => "only inherited properties can be set on :root",
                    DeclTarget::Layer => "property applies to overlay widgets only",
                    DeclTarget::Widget => "property applies to layers only",
                    DeclTarget::Keyframe => "property is not animatable",
                },
            ));
        }
        if decls.iter().any(|decl| decl.prop == resolved.name) {
            return Err(pp.err(E::DuplicateId, "property is declared twice in one block"));
        }
        let vp = ip.key("value");
        let value = decode_style_value(field(map, "value", &ip)?, &vp, Refs::Allowed, cx)?;
        check_class(&value, resolved.class, resolved.keywords, &vp)?;
        match &value {
            StyleValue::Animations(indices) => {
                for index in indices {
                    marks.animations[usize::from(*index)] = true;
                }
            }
            StyleValue::Transitions(indices) => {
                for index in indices {
                    marks.transitions[usize::from(*index)] = true;
                }
            }
            _ => {}
        }
        decls.push(Decl {
            prop: resolved.name,
            value,
        });
    }
    Ok(decls)
}

fn decode_style(
    value: &Value,
    p: &Path<'_>,
    params: &[ParamDecl],
    cx: &mut Cx<'_>,
) -> Result<StyleTables> {
    let map = object(value, p)?;
    const TABLES: [&str; 6] = [
        "animations",
        "conditions",
        "keyframes",
        "properties",
        "rules",
        "transitions",
    ];
    closed(map, &TABLES, p)?;
    for table in TABLES {
        field(map, table, p)?;
    }

    // Custom properties first: every other table may reference them.
    let pp = p.key("properties");
    let items = array(&map["properties"], &pp, 0, MAX_CUSTOM_PROPERTIES)?;
    let mut properties: Vec<PropertyDecl> = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let ip = pp.index(position);
        let prop_map = object(item, &ip)?;
        closed(prop_map, &["inherits", "initial", "name", "syntax"], &ip)?;
        let np = ip.key("name");
        let name = custom_name(field(prop_map, "name", &ip)?, &np)?;
        if name.is_reserved() {
            return Err(np.err(
                E::InvalidName,
                "--param-* is reserved for author parameters",
            ));
        }
        if property_spec(name.as_str()).is_some() {
            return Err(np.err(
                E::InvalidName,
                "SDK-registered properties cannot be redeclared",
            ));
        }
        if properties.iter().any(|other| other.name == name) {
            return Err(np.err(E::DuplicateId, "custom property is declared twice"));
        }
        let syntax = keyword(
            field(prop_map, "syntax", &ip)?,
            &ip.key("syntax"),
            Syntax::parse,
        )?;
        let inherits = boolean(field(prop_map, "inherits", &ip)?, &ip.key("inherits"))?;
        let vp = ip.key("initial");
        let constant_cx = StyleCx {
            params,
            properties: &[],
            animations: 0,
            transitions: 0,
        };
        let initial = decode_style_value(
            field(prop_map, "initial", &ip)?,
            &vp,
            Refs::Constant,
            &constant_cx,
        )?;
        check_class(&initial, syntax.class(), &[], &vp)?;
        properties.push(PropertyDecl {
            name,
            syntax,
            inherits,
            initial,
        });
    }
    cx.check(p)?;

    // Conditions: children reference earlier entries only.
    let cp = p.key("conditions");
    let items = array(&map["conditions"], &cp, 0, MAX_CONDITIONS)?;
    let mut conditions: Vec<Condition> = Vec::with_capacity(items.len());
    let mut condition_used = vec![false; items.len()];
    let constant_cx = StyleCx {
        params,
        properties: &properties,
        animations: 0,
        transitions: 0,
    };
    for (position, item) in items.iter().enumerate() {
        let ip = cp.index(position);
        let condition = decode_condition(item, &ip, position, &constant_cx, &mut condition_used)?;
        conditions.push(condition);
    }
    cx.check(p)?;

    // Keyframes.
    let kp = p.key("keyframes");
    let items = array(&map["keyframes"], &kp, 0, MAX_KEYFRAMES)?;
    let mut keyframes: Vec<Keyframes> = Vec::with_capacity(items.len());
    let keyframe_cx = StyleCx {
        params,
        properties: &properties,
        animations: 0,
        transitions: 0,
    };
    let mut no_marks = Marks {
        animations: Vec::new(),
        transitions: Vec::new(),
    };
    for (position, item) in items.iter().enumerate() {
        let ip = kp.index(position);
        let block = object(item, &ip)?;
        closed(block, &["name", "stops"], &ip)?;
        let name = ident(field(block, "name", &ip)?, &ip.key("name"))?;
        if keyframes.iter().any(|other| other.name == name) {
            return Err(ip
                .key("name")
                .err(E::DuplicateId, "keyframes name is not unique"));
        }
        let sp = ip.key("stops");
        let stop_items = array(field(block, "stops", &ip)?, &sp, 1, MAX_KEYFRAME_STOPS)?;
        let mut stops: Vec<KeyframeStop> = Vec::with_capacity(stop_items.len());
        for (stop_position, stop) in stop_items.iter().enumerate() {
            let stp = sp.index(stop_position);
            let stop_map = object(stop, &stp)?;
            closed(stop_map, &["at", "decls", "easing"], &stp)?;
            let ap = stp.key("at");
            let at = int_in(field(stop_map, "at", &stp)?, &ap, 0, i64::from(Q16_ONE))? as i32;
            if stops.last().is_some_and(|previous| previous.at >= at) {
                return Err(ap.err(E::Inconsistent, "keyframe offsets must increase strictly"));
            }
            let easing = match stop_map.get("easing") {
                Some(value) => {
                    let ep = stp.key("easing");
                    let easing = decode_style_value(value, &ep, Refs::Allowed, &keyframe_cx)?;
                    check_class(&easing, ValueClass::Easing, &[], &ep)?;
                    Some(easing)
                }
                None => None,
            };
            let decls = decode_decls(
                field(stop_map, "decls", &stp)?,
                &stp.key("decls"),
                &keyframe_cx,
                DeclTarget::Keyframe,
                &mut no_marks,
            )?;
            stops.push(KeyframeStop { at, easing, decls });
        }
        keyframes.push(Keyframes { name, stops });
    }
    cx.check(p)?;

    // Animations.
    let ap = p.key("animations");
    let items = array(&map["animations"], &ap, 0, MAX_ANIMATIONS)?;
    let mut animations: Vec<Animation> = Vec::with_capacity(items.len());
    let mut keyframes_used = vec![false; keyframes.len()];
    for (position, item) in items.iter().enumerate() {
        let ip = ap.index(position);
        let anim = object(item, &ip)?;
        closed(
            anim,
            &[
                "delay_ms",
                "direction",
                "duration_ms",
                "easing",
                "fill_mode",
                "iterations",
                "keyframes",
                "play_state",
            ],
            &ip,
        )?;
        let keyframe = index(
            field(anim, "keyframes", &ip)?,
            &ip.key("keyframes"),
            keyframes.len(),
            "keyframes index is out of range",
        )?;
        keyframes_used[usize::from(keyframe)] = true;
        let ip_iter = ip.key("iterations");
        let iterations_value = field(anim, "iterations", &ip)?;
        let iterations = if iterations_value.is_string() {
            if iterations_value.as_str() != Some("infinite") {
                return Err(ip_iter.err(
                    E::UnknownKeyword,
                    "iterations must be a Q16.16 count or \"infinite\"",
                ));
            }
            Iterations::Infinite
        } else {
            Iterations::Finite(int_in(iterations_value, &ip_iter, 0, i64::from(i32::MAX))? as i32)
        };
        let ep = ip.key("easing");
        let easing = decode_style_value(
            field(anim, "easing", &ip)?,
            &ep,
            Refs::Allowed,
            &keyframe_cx,
        )?;
        check_class(&easing, ValueClass::Easing, &[], &ep)?;
        animations.push(Animation {
            keyframes: keyframe,
            duration_ms: int_in(
                field(anim, "duration_ms", &ip)?,
                &ip.key("duration_ms"),
                0,
                i64::from(MAX_TIME_MS),
            )? as i32,
            delay_ms: int_in(
                field(anim, "delay_ms", &ip)?,
                &ip.key("delay_ms"),
                -i64::from(MAX_TIME_MS),
                i64::from(MAX_TIME_MS),
            )? as i32,
            iterations,
            direction: keyword(
                field(anim, "direction", &ip)?,
                &ip.key("direction"),
                Direction::parse,
            )?,
            fill_mode: keyword(
                field(anim, "fill_mode", &ip)?,
                &ip.key("fill_mode"),
                FillMode::parse,
            )?,
            play_state: keyword(
                field(anim, "play_state", &ip)?,
                &ip.key("play_state"),
                PlayState::parse,
            )?,
            easing,
        });
    }

    // Transitions.
    let tp = p.key("transitions");
    let items = array(&map["transitions"], &tp, 0, MAX_TRANSITIONS)?;
    let mut transitions: Vec<Transition> = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let ip = tp.index(position);
        let transition = object(item, &ip)?;
        closed(
            transition,
            &["delay_ms", "duration_ms", "easing", "prop"],
            &ip,
        )?;
        let pp = ip.key("prop");
        let resolved = resolve_property(field(transition, "prop", &ip)?, &pp, &properties)?;
        if !resolved.animatable {
            return Err(pp.err(E::Inconsistent, "property is not animatable"));
        }
        let ep = ip.key("easing");
        let easing = decode_style_value(
            field(transition, "easing", &ip)?,
            &ep,
            Refs::Allowed,
            &keyframe_cx,
        )?;
        check_class(&easing, ValueClass::Easing, &[], &ep)?;
        transitions.push(Transition {
            prop: resolved.name,
            duration_ms: int_in(
                field(transition, "duration_ms", &ip)?,
                &ip.key("duration_ms"),
                0,
                i64::from(MAX_TIME_MS),
            )? as i32,
            delay_ms: int_in(
                field(transition, "delay_ms", &ip)?,
                &ip.key("delay_ms"),
                -i64::from(MAX_TIME_MS),
                i64::from(MAX_TIME_MS),
            )? as i32,
            easing,
        });
    }
    if crate::style::animated_bindings(&keyframes, &animations, transitions.len())
        > MAX_ANIMATED_BINDINGS
    {
        return Err(p.err(
            E::LimitExceeded,
            "animations and transitions bind more than 64 animated property bindings",
        ));
    }
    cx.check(p)?;

    // Rules, in cascade order.
    let rp = p.key("rules");
    let items = array(&map["rules"], &rp, 0, MAX_STYLE_RULES)?;
    let mut rules: Vec<Rule> = Vec::with_capacity(items.len());
    let rule_cx = StyleCx {
        params,
        properties: &properties,
        animations: animations.len(),
        transitions: transitions.len(),
    };
    let mut marks = Marks {
        animations: vec![false; animations.len()],
        transitions: vec![false; transitions.len()],
    };
    for (position, item) in items.iter().enumerate() {
        let ip = rp.index(position);
        let rule = object(item, &ip)?;
        closed(rule, &["decls", "node", "when", "widget"], &ip)?;
        let node = match rule.get("node") {
            Some(value) => Some(ident(value, &ip.key("node"))?),
            None => None,
        };
        let widget = match rule.get("widget") {
            Some(value) => {
                let wp = ip.key("widget");
                if node.is_none() {
                    return Err(wp.err(E::Inconsistent, "a widget rule must name its overlay node"));
                }
                Some(ident(value, &wp)?)
            }
            None => None,
        };
        let when = match rule.get("when") {
            Some(value) => {
                let condition = index(
                    value,
                    &ip.key("when"),
                    conditions.len(),
                    "condition index is out of range",
                )?;
                condition_used[usize::from(condition)] = true;
                Some(condition)
            }
            None => None,
        };
        let target = match (&node, &widget) {
            (None, _) => DeclTarget::Root,
            (Some(_), None) => DeclTarget::Layer,
            (Some(_), Some(_)) => DeclTarget::Widget,
        };
        let decls = decode_decls(
            field(rule, "decls", &ip)?,
            &ip.key("decls"),
            &rule_cx,
            target,
            &mut marks,
        )?;
        rules.push(Rule {
            node,
            widget,
            when,
            decls,
        });
    }

    // Indexed tables carry no dead entries.
    for (table, used) in [
        ("conditions", &condition_used),
        ("keyframes", &keyframes_used),
        ("animations", &marks.animations),
        ("transitions", &marks.transitions),
    ] {
        if let Some(position) = used.iter().position(|used| !used) {
            return Err(p
                .key(table)
                .index(position)
                .err(E::Unreferenced, "table entry is never referenced"));
        }
    }

    Ok(StyleTables {
        properties,
        conditions,
        rules,
        keyframes,
        animations,
        transitions,
    })
}

fn decode_condition(
    value: &Value,
    p: &Path<'_>,
    position: usize,
    cx: &StyleCx<'_>,
    used: &mut [bool],
) -> Result<Condition> {
    let map = object(value, p)?;
    let children = |key: &'static str, used: &mut [bool]| -> Result<Vec<u16>> {
        let lp = p.key(key);
        let items = array(&map[key], &lp, 2, MAX_CONDITION_CHILDREN)?;
        let mut out = Vec::with_capacity(items.len());
        for (child_position, item) in items.iter().enumerate() {
            let child = index(
                item,
                &lp.index(child_position),
                position,
                "condition children must be earlier entries",
            )?;
            used[usize::from(child)] = true;
            out.push(child);
        }
        Ok(out)
    };
    if map.contains_key("all") {
        closed(map, &["all"], p)?;
        return Ok(Condition::All(children("all", used)?));
    }
    if map.contains_key("any") {
        closed(map, &["any"], p)?;
        return Ok(Condition::Any(children("any", used)?));
    }
    if map.contains_key("not") {
        closed(map, &["not"], p)?;
        let child = index(
            &map["not"],
            &p.key("not"),
            position,
            "condition children must be earlier entries",
        )?;
        used[usize::from(child)] = true;
        return Ok(Condition::Not(child));
    }
    let container = if map.contains_key("container") {
        closed(map, &["cmp", "container", "feature", "value"], p)?;
        let rp = p.key("container");
        let reference = object(&map["container"], &rp)?;
        closed(reference, &["node", "widget"], &rp)?;
        Some(ContainerRef {
            node: ident(field(reference, "node", &rp)?, &rp.key("node"))?,
            widget: match reference.get("widget") {
                Some(value) => Some(ident(value, &rp.key("widget"))?),
                None => None,
            },
        })
    } else {
        closed(map, &["cmp", "feature", "value"], p)?;
        None
    };
    let fp = p.key("feature");
    let feature = keyword(field(map, "feature", p)?, &fp, MediaFeature::parse)?;
    if container.is_some() && !feature.container_feature() {
        return Err(fp.err(E::Inconsistent, "container queries take size features only"));
    }
    let cmp_path = p.key("cmp");
    let cmp = keyword(field(map, "cmp", p)?, &cmp_path, Cmp::parse)?;
    let vp = p.key("value");
    let value = decode_leaf(field(map, "value", p)?, &vp, Refs::Constant, cx, false)?;
    let fits = match (feature.keywords(), &value) {
        (Some(keywords), Leaf::Kw(keyword)) => {
            if cmp != Cmp::Eq {
                return Err(cmp_path.err(E::Inconsistent, "keyword features compare with eq only"));
            }
            keywords.contains(&keyword.as_str())
        }
        (Some(_), _) => false,
        (None, Leaf::Len { unit, .. }) => {
            matches!(feature, MediaFeature::Width | MediaFeature::Height)
                && unit.valid_in_condition()
        }
        (None, Leaf::Num(number)) => {
            matches!(
                feature,
                MediaFeature::AspectRatio | MediaFeature::Resolution
            ) && *number > 0
        }
        (None, _) => false,
    };
    if !fits {
        return Err(vp.err(E::WrongType, "value does not fit the media feature"));
    }
    Ok(match container {
        Some(container) => Condition::Container {
            container,
            feature,
            cmp,
            value,
        },
        None => Condition::Media {
            feature,
            cmp,
            value,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_versions_and_hashes_are_canonical() {
        for good in ["0.1.0", "1.20.3", "1.0.0-rc.1"] {
            assert!(is_semver(good), "{good}");
        }
        for bad in ["1.0", "01.0.0", "1.0.0-", "1.0.0+meta", "a.b.c", ""] {
            assert!(!is_semver(bad), "{bad}");
        }
        assert!(parse_sha256(&"ab".repeat(32)).is_some());
        assert!(parse_sha256(&"AB".repeat(32)).is_none());
        assert_eq!(parse_color("#ff8000cc"), Some([255, 128, 0, 204]));
        assert_eq!(parse_color("#FF8000CC"), None);
        assert_eq!(parse_color("#ff8000"), None);
    }
}
