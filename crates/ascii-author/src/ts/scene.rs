//! The scene declaration: `export default defineScene({ id, seed, params, presets, layers })`.
//!
//! Declarations are data. Their options must be literals (or `const`s of literals) and are
//! validated here into engine-ready values: parameter declarations become
//! `ascii_program::ParamDecl` with Q16.16 numbers, layers become HIR layers whose callbacks are
//! lowered into programs.

use std::collections::HashSet;

use ascii_program::ir::{
    CLOCK_FORMATS, Ident, MAX_DESCRIPTION_SCALARS, MAX_GROUP_SCALARS, MAX_LABEL_SCALARS, ParamDecl,
    ParamKind, Text, WidgetKind,
};
use ascii_program::limits::{
    MAX_CHOICE_OPTIONS, MAX_PARAMS, MAX_PARTICLE_CAPACITY, MAX_PROGRAMS, MAX_STATE_FIELDS,
    MAX_TOTAL_PARTICLE_CAPACITY, MAX_WIDGET_DEPTH, MAX_WIDGET_TEXT_SCALARS, MAX_WIDGETS,
};
use ascii_program::opcodes::Role;
use oxc_ast::ast::*;
use oxc_span::GetSpan;

use super::hir::*;
use super::lower::{Ann, FnDef, Lowerer, ParamInfo, parse_hex_color};
use super::numeric::{self, parse_literal};
use super::subset::{resolve, suggest};
use super::types::{ChoiceTy, RecordTy, Ty};
use crate::diagnostics::{Code, Diagnostic};
use crate::sdk_surface::{self, Declaration};

/// Deepest nesting of `group` layers.
const MAX_GROUP_DEPTH: usize = 8;
/// Most layers in a scene, counting group members.
const MAX_LAYERS: usize = 64;
/// Most presets.
const MAX_PRESETS: usize = 32;
/// Most CSS classes on one layer or widget.
const MAX_CLASSES: usize = 16;

impl<'l, 'p, 'a> Lowerer<'l, 'p, 'a> {
    pub(super) fn module(&mut self, program: &'p Program<'a>) -> Option<HirModule> {
        let export = program.body.iter().find_map(|statement| match statement {
            Statement::ExportDefaultDeclaration(export) => export.declaration.as_expression(),
            _ => None,
        })?;
        let Some(call) = self.declaration_call(export, Declaration::DefineScene) else {
            return self.fail(
                Code::Ts013,
                export.span(),
                "the default export must be `defineScene({ ... })`",
                "end the module with `export default defineScene({ id, params, layers })`",
            );
        };
        let [argument] = call.arguments.as_slice() else {
            return self.fail(
                Code::Ty005,
                call.span,
                "`defineScene` takes one options object",
                "",
            );
        };
        let options = self.options(argument.as_expression()?, "defineScene")?;
        let mut builder = SceneBuilder::default();
        let id = match options.get("id") {
            Some(value) => self.ident_option(value, "the scene id")?,
            None => {
                return self.fail(
                    Code::Ty003,
                    call.span,
                    "`defineScene` needs an `id`",
                    "add `id: \"my-scene\"`",
                );
            }
        };
        let seed = match options.get("seed") {
            Some(value) => {
                let seed = self.const_int(value, "`seed`")?;
                match u32::try_from(seed) {
                    Ok(seed) => Some(seed),
                    Err(_) => {
                        return self.fail(
                            Code::Ty002,
                            value.span(),
                            "`seed` must be 0 to 4294967295",
                            "",
                        );
                    }
                }
            }
            None => None,
        };
        let params = match options.get("params") {
            Some(value) => self.params_decl(value),
            None => Some(Vec::new()),
        };
        let params = params?;
        let presets = match options.get("presets") {
            Some(value) => self.presets(value, &params),
            None => Some(Vec::new()),
        };
        let Some(layers_value) = options.get("layers") else {
            return self.fail(
                Code::Ty003,
                call.span,
                "`defineScene` needs `layers`",
                "add `layers: [ ... ]`",
            );
        };
        let layers = self.layers(layers_value, &mut builder, 0);
        let (presets, layers) = (presets?, layers?);
        if builder.programs.len() > MAX_PROGRAMS {
            return self.fail(
                Code::Ts012,
                layers_value.span(),
                format!(
                    "the scene compiles to {} programs; the limit is {MAX_PROGRAMS}",
                    builder.programs.len()
                ),
                "",
            );
        }
        Some(HirModule {
            scene: HirScene {
                id,
                seed,
                params,
                presets,
                layers,
                span: self.sp(call.span),
            },
            programs: builder.programs,
        })
    }

    /// `callee(...)` where the callee is the SDK declaration builder `kind`.
    fn declaration_call(
        &self,
        expression: &'p Expression<'a>,
        kind: Declaration,
    ) -> Option<&'p CallExpression<'a>> {
        let Expression::CallExpression(call) = expression.without_parentheses() else {
            return None;
        };
        (self.declaration_of(&call.callee)? == kind).then_some(call)
    }

    fn declaration_of(&self, callee: &'p Expression<'a>) -> Option<Declaration> {
        let path = match callee.without_parentheses() {
            Expression::Identifier(ident) => self
                .checked
                .imports
                .get(&resolve(self.semantic, ident)?)?
                .clone(),
            Expression::StaticMemberExpression(member) => {
                let Expression::Identifier(object) = member.object.without_parentheses() else {
                    return None;
                };
                let namespace = self.checked.imports.get(&resolve(self.semantic, object)?)?;
                format!("{namespace}.{}", member.property.name.as_str())
            }
            _ => return None,
        };
        sdk_surface::declaration(&path).map(|declaration| declaration.declaration)
    }

    /// Follows `const` names to their initializer, for declaration data.
    fn data(&mut self, expression: &'p Expression<'a>) -> &'p Expression<'a> {
        let mut current = expression.without_parentheses();
        for _ in 0..32 {
            let Expression::Identifier(ident) = current else {
                break;
            };
            let Some(symbol) = resolve(self.semantic, ident) else {
                break;
            };
            let Some(init) = self
                .module_consts
                .get(&symbol)
                .and_then(|declarator| declarator.init.as_ref())
            else {
                break;
            };
            current = init.without_parentheses();
        }
        current
    }

    /// An options object: unknown keys are errors.
    fn options(&mut self, expression: &'p Expression<'a>, owner: &str) -> Option<Options<'p, 'a>> {
        let allowed =
            sdk_surface::declaration(owner).map_or(&[][..], |declaration| declaration.options);
        self.object_entries(expression, owner, Some(allowed))
    }

    fn object_entries(
        &mut self,
        expression: &'p Expression<'a>,
        owner: &str,
        allowed: Option<&[&str]>,
    ) -> Option<Options<'p, 'a>> {
        let data = self.data(expression);
        let Expression::ObjectExpression(object) = data else {
            return self.fail(
                Code::Ty007,
                expression.span(),
                format!("{owner} expects an object literal"),
                "",
            );
        };
        let mut entries = Options {
            entries: Vec::new(),
        };
        let mut ok = true;
        for property in &object.properties {
            let ObjectPropertyKind::ObjectProperty(property) = property else {
                self.fail::<()>(
                    Code::Ty007,
                    property.span(),
                    "spread is not allowed in declarations",
                    "list each option",
                );
                ok = false;
                continue;
            };
            let Some(name) = property.key.static_name() else {
                ok = false;
                continue;
            };
            let Some(name) = name.into_cow_str() else {
                self.fail::<()>(
                    Code::Ty007,
                    property.key.span(),
                    "declaration keys cannot contain lone UTF-16 surrogates",
                    "",
                );
                ok = false;
                continue;
            };
            if let Some(allowed) = allowed
                && !allowed.contains(&name.as_ref())
            {
                let diagnostic = self.err(
                    Code::Ty004,
                    property.key.span(),
                    format!("`{owner}` has no option `{name}`"),
                );
                diagnostic.help = suggest(name.as_ref(), allowed.iter().copied())
                    .map(|best| format!("did you mean `{best}`?"))
                    .or_else(|| Some(format!("options are {}", allowed.join(", "))));
                ok = false;
                continue;
            }
            if entries
                .entries
                .iter()
                .any(|(existing, _, _)| existing.as_str() == name.as_ref())
            {
                self.fail::<()>(
                    Code::Ty003,
                    property.key.span(),
                    format!("option `{name}` is given twice"),
                    "",
                );
                ok = false;
                continue;
            }
            entries
                .entries
                .push((name.into_owned(), &property.value, property.key.span()));
        }
        ok.then_some(entries)
    }

    fn string_option(
        &mut self,
        expression: &'p Expression<'a>,
        what: &str,
    ) -> Option<(&'a str, oxc_span::Span)> {
        let data = self.data(expression);
        let text = match data {
            Expression::StringLiteral(literal) => literal.value.as_str(),
            Expression::TemplateLiteral(template)
                if template.expressions.is_empty() && template.quasis.len() == 1 =>
            {
                template.quasis[0]
                    .value
                    .cooked
                    .and_then(|cooked| cooked.as_str())
            }
            other => {
                return self.fail(
                    Code::Ty007,
                    other.span(),
                    format!("{what} must be a string literal"),
                    "",
                );
            }
        };
        match text {
            Some(text) => Some((text, data.span())),
            None => self.fail(
                Code::Ty007,
                data.span(),
                format!("{what} must be a valid Unicode string"),
                "",
            ),
        }
    }

    fn ident_option(&mut self, expression: &'p Expression<'a>, what: &str) -> Option<Ident> {
        let (text, at) = self.string_option(expression, what)?;
        match Ident::new(text) {
            Some(ident) => Some(ident),
            None => self.fail(
                Code::Ty003,
                at,
                format!("{what} \"{text}\" must match `^[a-z][a-z0-9-]{{0,63}}$`"),
                "use lower-case letters, digits and `-`, starting with a letter",
            ),
        }
    }

    fn text_option(
        &mut self,
        expression: &'p Expression<'a>,
        what: &str,
        max: usize,
    ) -> Option<Text> {
        let (text, at) = self.string_option(expression, what)?;
        match Text::new(text, max) {
            Some(text) => Some(text),
            None => self.fail(
                Code::Ty003,
                at,
                format!("{what} must be 1 to {max} characters without control or bidirectional formatting characters"),
                "",
            ),
        }
    }

    fn bool_option(&mut self, expression: &'p Expression<'a>, what: &str) -> Option<bool> {
        match self.data(expression) {
            Expression::BooleanLiteral(literal) => Some(literal.value),
            other => self.fail(
                Code::Ty007,
                other.span(),
                format!("{what} must be `true` or `false`"),
                "",
            ),
        }
    }

    /// A Q16.16 number option: a literal, a negated literal, or a `const` of one.
    fn number_option(&mut self, expression: &'p Expression<'a>, what: &str) -> Option<i32> {
        let data = self.data(expression);
        let (literal, negate) = match data {
            Expression::NumericLiteral(literal) => (literal, false),
            Expression::UnaryExpression(unary)
                if unary.operator == UnaryOperator::UnaryNegation =>
            {
                match self.data(&unary.argument) {
                    Expression::NumericLiteral(literal) => (literal, true),
                    other => {
                        return self.fail(
                            Code::Ty007,
                            other.span(),
                            format!("{what} must be a number literal"),
                            "",
                        );
                    }
                }
            }
            other => {
                return self.fail(
                    Code::Ty007,
                    other.span(),
                    format!("{what} must be a number literal"),
                    "",
                );
            }
        };
        let raw = literal
            .raw
            .as_ref()
            .map(|raw| raw.as_str().to_owned())
            .unwrap_or_default();
        let parsed = parse_literal(&raw).ok();
        let value = parsed
            .and_then(|parsed| parsed.q16)
            .map(|value| if negate { -value } else { value })
            .and_then(numeric::q16_in_range);
        match value {
            Some(value) => Some(value),
            None => self.fail(
                Code::Ty002,
                data.span(),
                format!("{what} is outside the Q16.16 range"),
                "",
            ),
        }
    }

    fn int_option(&mut self, expression: &'p Expression<'a>, what: &str) -> Option<i32> {
        let value = self.const_int(expression, what)?;
        match i32::try_from(value) {
            Ok(value) => Some(value),
            Err(_) => self.fail(
                Code::Ty002,
                expression.span(),
                format!("{what} is outside the `int` range"),
                "",
            ),
        }
    }

    fn classes(&mut self, expression: &'p Expression<'a>) -> Option<Vec<Ident>> {
        let data = self.data(expression);
        let Expression::ArrayExpression(array) = data else {
            return self.fail(
                Code::Ty007,
                data.span(),
                "`class` must be an array of string literals",
                "write `class: [\"glow\"]`",
            );
        };
        if array.elements.len() > MAX_CLASSES {
            return self.fail(
                Code::Ts012,
                array.span,
                format!("at most {MAX_CLASSES} classes"),
                "",
            );
        }
        let mut classes = Vec::new();
        for element in &array.elements {
            let class = self.ident_option(element.as_expression()?, "a class name")?;
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
        Some(classes)
    }

    // -----------------------------------------------------------------------------------------
    // Parameters.

    fn params_decl(&mut self, expression: &'p Expression<'a>) -> Option<Vec<HirParam>> {
        let entries = self.object_entries(expression, "params", None)?;
        if entries.entries.len() > MAX_PARAMS {
            return self.fail(
                Code::Ts012,
                expression.span(),
                format!("at most {MAX_PARAMS} parameters"),
                "",
            );
        }
        let mut params = Vec::new();
        let mut ok = true;
        for (name, value, key_at) in entries.entries {
            match self.param(&name, value, key_at) {
                Some(param) => params.push(param),
                None => ok = false,
            }
        }
        if !ok {
            return None;
        }
        for param in &params {
            let (ty, int_max) = match &param.decl.kind {
                ParamKind::Number { .. } => (Ty::Number, None),
                ParamKind::Int { max, .. } => (Ty::Int, Some(*max)),
                ParamKind::Bool { .. } => (Ty::Bool, None),
                ParamKind::Color { .. } => (Ty::Color, None),
                ParamKind::Choice { options, .. } => (
                    Ty::Choice(ChoiceTy {
                        param: param.decl.id.to_string(),
                        options: options.iter().map(ToString::to_string).collect(),
                    }),
                    None,
                ),
            };
            self.params
                .insert(param.decl.id.to_string(), ParamInfo { ty, int_max });
        }
        Some(params)
    }

    fn param(
        &mut self,
        name: &str,
        value: &'p Expression<'a>,
        key_at: oxc_span::Span,
    ) -> Option<HirParam> {
        let Some(id) = Ident::new(name) else {
            return self.fail(
                Code::Ty003,
                key_at,
                format!("parameter id `{name}` must match `^[a-z][a-z0-9-]{{0,63}}$`"),
                "use lower-case names such as `speed` or `star-color` (read the latter as `p[\"star-color\"]`)",
            );
        };
        let data = self.data(value);
        let Expression::CallExpression(call) = data else {
            return self.fail(
                Code::Ty007,
                data.span(),
                format!("parameter `{name}` must be declared with `param.*(...)`"),
                "",
            );
        };
        let Some(kind) = self.declaration_of(&call.callee) else {
            return self.fail(
                Code::Ty007,
                call.span,
                format!("parameter `{name}` must be declared with `param.*(...)`"),
                "",
            );
        };
        let path = match kind {
            Declaration::ParamNumber => "param.number",
            Declaration::ParamInt => "param.int",
            Declaration::ParamBool => "param.bool",
            Declaration::ParamColor => "param.color",
            Declaration::ParamChoice => "param.choice",
            _ => {
                return self.fail(
                    Code::Ty007,
                    call.span,
                    format!("parameter `{name}` must be declared with `param.*(...)`"),
                    "",
                );
            }
        };
        let [argument] = call.arguments.as_slice() else {
            return self.fail(
                Code::Ty005,
                call.span,
                format!("`{path}` takes one options object"),
                "",
            );
        };
        let options = self.options(argument.as_expression()?, path)?;
        let label = match options.get("label") {
            Some(value) => self.text_option(value, "`label`", MAX_LABEL_SCALARS)?,
            None => Text::new(name, MAX_LABEL_SCALARS)?,
        };
        let group = match options.get("group") {
            Some(value) => Some(self.text_option(value, "`group`", MAX_GROUP_SCALARS)?),
            None => None,
        };
        let description = match options.get("description") {
            Some(value) => {
                Some(self.text_option(value, "`description`", MAX_DESCRIPTION_SCALARS)?)
            }
            None => None,
        };
        let need = |lowerer: &mut Self, key: &str| -> Option<&'p Expression<'a>> {
            match options.get(key) {
                Some(value) => Some(value),
                None => lowerer.fail(
                    Code::Ty003,
                    call.span,
                    format!("`{path}` needs `{key}`"),
                    "",
                ),
            }
        };
        let kind = match kind {
            Declaration::ParamNumber | Declaration::ParamInt => {
                let int = kind == Declaration::ParamInt;
                let read = |lowerer: &mut Self, value: &'p Expression<'a>, what: &str| {
                    if int {
                        lowerer.int_option(value, what)
                    } else {
                        lowerer.number_option(value, what)
                    }
                };
                let (default_at, min_at, max_at) = (
                    need(self, "default")?,
                    need(self, "min")?,
                    need(self, "max")?,
                );
                let default = read(self, default_at, "`default`")?;
                let min = read(self, min_at, "`min`")?;
                let max = read(self, max_at, "`max`")?;
                let step = match options.get("step") {
                    Some(value) => Some(read(self, value, "`step`")?),
                    None => None,
                };
                if min > max {
                    return self.fail(
                        Code::Ty003,
                        min_at.span(),
                        "`min` is greater than `max`",
                        "",
                    );
                }
                if default < min || default > max {
                    return self.fail(
                        Code::Ty003,
                        default_at.span(),
                        "`default` is outside `min..max`",
                        "values are validated, never clamped",
                    );
                }
                if let Some(step) = step
                    && step <= 0
                {
                    return self.fail(Code::Ty003, call.span, "`step` must be positive", "");
                }
                if int {
                    ParamKind::Int {
                        default,
                        min,
                        max,
                        step,
                    }
                } else {
                    ParamKind::Number {
                        default,
                        min,
                        max,
                        step,
                    }
                }
            }
            Declaration::ParamBool => {
                let value = need(self, "default")?;
                ParamKind::Bool {
                    default: self.bool_option(value, "`default`")?,
                }
            }
            Declaration::ParamColor => {
                let value = need(self, "default")?;
                let (text, at) = self.string_option(value, "`default`")?;
                let Some(rgba) = parse_hex_color(text) else {
                    return self.fail(
                        Code::Ty003,
                        at,
                        format!("\"{text}\" is not a `#rrggbb` or `#rrggbbaa` colour"),
                        "",
                    );
                };
                ParamKind::Color { default: rgba }
            }
            _ => {
                let options_value = need(self, "options")?;
                let Expression::ArrayExpression(array) = self.data(options_value) else {
                    return self.fail(
                        Code::Ty007,
                        options_value.span(),
                        "`options` must be an array of string literals",
                        "",
                    );
                };
                if array.elements.is_empty() || array.elements.len() > MAX_CHOICE_OPTIONS {
                    return self.fail(
                        Code::Ty003,
                        array.span,
                        format!("a choice has 1 to {MAX_CHOICE_OPTIONS} options"),
                        "",
                    );
                }
                let mut choices: Vec<Ident> = Vec::new();
                for element in &array.elements {
                    let option = self.ident_option(element.as_expression()?, "a choice option")?;
                    if choices.contains(&option) {
                        return self.fail(
                            Code::Ty003,
                            element.span(),
                            format!("option \"{option}\" is listed twice"),
                            "",
                        );
                    }
                    choices.push(option);
                }
                let default_value = need(self, "default")?;
                let default = self.ident_option(default_value, "`default`")?;
                if !choices.contains(&default) {
                    return self.fail(
                        Code::Ty003,
                        default_value.span(),
                        format!("\"{default}\" is not one of the options"),
                        "",
                    );
                }
                ParamKind::Choice {
                    default,
                    options: choices,
                }
            }
        };
        Some(HirParam {
            decl: ParamDecl {
                id,
                kind,
                label,
                group,
                description,
            },
            span: self.sp(call.span),
        })
    }

    fn presets(
        &mut self,
        expression: &'p Expression<'a>,
        params: &[HirParam],
    ) -> Option<Vec<HirPreset>> {
        let entries = self.object_entries(expression, "presets", None)?;
        if entries.entries.len() > MAX_PRESETS {
            return self.fail(
                Code::Ts012,
                expression.span(),
                format!("at most {MAX_PRESETS} presets"),
                "",
            );
        }
        let mut presets = Vec::new();
        for (name, value, key_at) in entries.entries {
            let Some(id) = Ident::new(&name) else {
                return self.fail(
                    Code::Ty003,
                    key_at,
                    format!("preset id `{name}` must match `^[a-z][a-z0-9-]{{0,63}}$`"),
                    "",
                );
            };
            let values = self.object_entries(value, "a preset", None)?;
            let mut preset = HirPreset {
                id,
                values: Vec::new(),
                span: self.sp(value.span()),
            };
            for (param_name, param_value, param_at) in values.entries {
                let Some(param) = params
                    .iter()
                    .find(|param| param.decl.id.as_str() == param_name)
                else {
                    let diagnostic = self.err(
                        Code::Ty004,
                        param_at,
                        format!("there is no parameter `{param_name}`"),
                    );
                    diagnostic.help =
                        suggest(&param_name, params.iter().map(|p| p.decl.id.as_str()))
                            .map(|best| format!("did you mean `{best}`?"));
                    return None;
                };
                let value = match &param.decl.kind {
                    ParamKind::Number { min, max, .. } => {
                        let value = self.number_option(param_value, "a preset value")?;
                        if value < *min || value > *max {
                            return self.fail(
                                Code::Ty003,
                                param_value.span(),
                                format!("preset value is outside the bounds of `{param_name}`"),
                                "",
                            );
                        }
                        PresetValue::Number(value)
                    }
                    ParamKind::Int { min, max, .. } => {
                        let value = self.int_option(param_value, "a preset value")?;
                        if value < *min || value > *max {
                            return self.fail(
                                Code::Ty003,
                                param_value.span(),
                                format!("preset value is outside the bounds of `{param_name}`"),
                                "",
                            );
                        }
                        PresetValue::Int(value)
                    }
                    ParamKind::Bool { .. } => {
                        PresetValue::Bool(self.bool_option(param_value, "a preset value")?)
                    }
                    ParamKind::Color { .. } => {
                        let (text, at) = self.string_option(param_value, "a preset colour")?;
                        match parse_hex_color(text) {
                            Some(rgba) => PresetValue::Color(rgba),
                            None => {
                                return self.fail(
                                    Code::Ty003,
                                    at,
                                    format!("\"{text}\" is not a `#rrggbb` or `#rrggbbaa` colour"),
                                    "",
                                );
                            }
                        }
                    }
                    ParamKind::Choice { options, .. } => {
                        let choice = self.ident_option(param_value, "a preset choice")?;
                        if !options.contains(&choice) {
                            return self.fail(
                                Code::Ty003,
                                param_value.span(),
                                format!("\"{choice}\" is not an option of `{param_name}`"),
                                "",
                            );
                        }
                        PresetValue::Choice(choice)
                    }
                };
                let param_id = param.decl.id.clone();
                preset.values.push((param_id, value));
            }
            presets.push(preset);
        }
        Some(presets)
    }

    // -----------------------------------------------------------------------------------------
    // Layers.

    fn layers(
        &mut self,
        expression: &'p Expression<'a>,
        builder: &mut SceneBuilder,
        depth: usize,
    ) -> Option<Vec<HirLayer>> {
        if depth > MAX_GROUP_DEPTH {
            return self.fail(
                Code::Ts012,
                expression.span(),
                format!("groups nest deeper than {MAX_GROUP_DEPTH} levels"),
                "",
            );
        }
        let data = self.data(expression);
        let Expression::ArrayExpression(array) = data else {
            return self.fail(
                Code::Ty007,
                data.span(),
                "`layers` must be an array literal of layer declarations",
                "",
            );
        };
        let mut layers = Vec::new();
        let mut ok = true;
        for element in &array.elements {
            let Some(element) = element.as_expression() else {
                ok = false;
                continue;
            };
            builder.layer_count += 1;
            if builder.layer_count > MAX_LAYERS {
                return self.fail(
                    Code::Ts012,
                    element.span(),
                    format!("the scene has more than {MAX_LAYERS} layers"),
                    "",
                );
            }
            match self.layer(element, builder, depth) {
                Some(layer) => layers.push(layer),
                None => ok = false,
            }
            if self.cancelled() {
                return None;
            }
        }
        ok.then_some(layers)
    }

    fn layer(
        &mut self,
        expression: &'p Expression<'a>,
        builder: &mut SceneBuilder,
        depth: usize,
    ) -> Option<HirLayer> {
        let data = self.data(expression);
        let Expression::CallExpression(call) = data else {
            return self.fail(Code::Ty007, data.span(), "a layer is `field(...)`, `particles(...)`, `overlay(...)`, `builtin(...)` or `group(...)`", "");
        };
        let kind = self.declaration_of(&call.callee);
        let path = match kind {
            Some(Declaration::Field) => "field",
            Some(Declaration::Particles) => "particles",
            Some(Declaration::Overlay) => "overlay",
            Some(Declaration::Builtin) => "builtin",
            Some(Declaration::Group) => "group",
            _ => return self.fail(Code::Ty007, call.span, "a layer is `field(...)`, `particles(...)`, `overlay(...)`, `builtin(...)` or `group(...)`", ""),
        };
        if call.type_arguments.is_some() && path != "particles" {
            return self.fail(
                Code::Ts013,
                call.span,
                format!("`{path}` takes no type arguments"),
                "",
            );
        }
        let args: Vec<&'p Expression<'a>> = call
            .arguments
            .iter()
            .filter_map(Argument::as_expression)
            .collect();
        let Some(first) = args.first() else {
            return self.fail(
                Code::Ty005,
                call.span,
                format!("`{path}` needs a layer id"),
                "",
            );
        };
        let id = self.ident_option(first, "the layer id")?;
        if !builder.ids.insert(id.to_string()) {
            return self.fail(
                Code::Ty003,
                first.span(),
                format!("layer id \"{id}\" is used twice"),
                "",
            );
        }
        let arity = |lowerer: &mut Self, min: usize, max: usize| -> Option<()> {
            if args.len() < min || args.len() > max {
                let expected = if min == max {
                    format!("{min}")
                } else {
                    format!("{min} or {max}")
                };
                return lowerer.fail(
                    Code::Ty005,
                    call.span,
                    format!("`{path}` takes {expected} arguments, found {}", args.len()),
                    "",
                );
            }
            Some(())
        };
        let mut classes = Vec::new();
        let kind = match path {
            "field" => {
                arity(self, 2, 3)?;
                if let Some(options) = args.get(2) {
                    classes = self.layer_options(options, "field")?;
                }
                let (callback, name) = self.callback(args[1], "the field function")?;
                let program = self.program(&id, Role::Field, callback, &name, None)?;
                HirLayerKind::Field {
                    program: builder.add(program)?,
                }
            }
            "particles" => {
                arity(self, 2, 2)?;
                let (particles, layer_classes) = self.particles(&id, call, args[1], builder)?;
                classes = layer_classes;
                HirLayerKind::Particles(particles)
            }
            "overlay" => {
                arity(self, 2, 3)?;
                if let Some(options) = args.get(2) {
                    classes = self.layer_options(options, "overlay")?;
                }
                HirLayerKind::Overlay {
                    widgets: self.overlay(&id, args[1])?,
                }
            }
            "builtin" => {
                arity(self, 3, 4)?;
                if let Some(options) = args.get(3) {
                    classes = self.layer_options(options, "builtin")?;
                }
                let kind = self.ident_option(args[1], "the built-in node kind")?;
                HirLayerKind::Builtin {
                    kind,
                    params: self.builtin_params(args[2])?,
                }
            }
            _ => {
                arity(self, 2, 3)?;
                if let Some(options) = args.get(2) {
                    classes = self.layer_options(options, "group")?;
                }
                HirLayerKind::Group {
                    layers: self.layers(args[1], builder, depth + 1)?,
                }
            }
        };
        Some(HirLayer {
            id,
            classes,
            kind,
            span: self.sp(call.span),
        })
    }

    fn layer_options(&mut self, expression: &'p Expression<'a>, owner: &str) -> Option<Vec<Ident>> {
        let options = self.options(expression, owner)?;
        match options.get("class") {
            Some(value) => self.classes(value),
            None => Some(Vec::new()),
        }
    }

    /// A callback: an inline arrow or function, or the name of a helper.
    fn callback(
        &mut self,
        expression: &'p Expression<'a>,
        what: &str,
    ) -> Option<(FnDef<'p, 'a>, String)> {
        match expression.without_parentheses() {
            Expression::ArrowFunctionExpression(arrow) => {
                Some((FnDef::Arrow(arrow), "<callback>".to_owned()))
            }
            Expression::FunctionExpression(function) => {
                Some((FnDef::Function(function), "<callback>".to_owned()))
            }
            Expression::Identifier(ident) => {
                if let Some(found) = resolve(self.semantic, ident)
                    .and_then(|symbol| self.module_functions.get(&symbol).cloned())
                {
                    return Some(found);
                }
                self.fail(
                    Code::Ty003,
                    ident.span,
                    format!("{what} must be a function"),
                    "",
                )
            }
            other => self.fail(
                Code::Ty003,
                other.span(),
                format!("{what} must be a function"),
                "",
            ),
        }
    }

    fn particles(
        &mut self,
        id: &Ident,
        call: &'p CallExpression<'a>,
        spec: &'p Expression<'a>,
        builder: &mut SceneBuilder,
    ) -> Option<(HirParticles, Vec<Ident>)> {
        let options = self.options(spec, "particles")?;
        let classes = match options.get("class") {
            Some(value) => self.classes(value)?,
            None => Vec::new(),
        };
        let Some(capacity_value) = options.get("capacity") else {
            return self.fail(
                Code::Ty003,
                spec.span(),
                "`particles` needs a `capacity`",
                "",
            );
        };
        let capacity = self.const_int(capacity_value, "`capacity`")?;
        let capacity = match u32::try_from(capacity) {
            Ok(capacity) if (1..=MAX_PARTICLE_CAPACITY).contains(&capacity) => capacity,
            _ => {
                return self.fail(
                    Code::Ty003,
                    capacity_value.span(),
                    format!("`capacity` must be 1 to {MAX_PARTICLE_CAPACITY}"),
                    "",
                );
            }
        };
        builder.total_capacity = builder.total_capacity.saturating_add(capacity);
        if builder.total_capacity > MAX_TOTAL_PARTICLE_CAPACITY {
            return self.fail(
                Code::Ty003,
                capacity_value.span(),
                format!("particle capacity over all systems exceeds {MAX_TOTAL_PARTICLE_CAPACITY}"),
                "",
            );
        }
        let emit = match options.get("emit") {
            Some(value) => {
                let emit = self.object_entries(value, "emit", Some(&["perStepMax"]))?;
                match emit.get("perStepMax") {
                    Some(value) => {
                        let emit = self.const_int(value, "`perStepMax`")?;
                        match u32::try_from(emit) {
                            Ok(emit) if (1..=capacity).contains(&emit) => emit,
                            _ => {
                                return self.fail(
                                    Code::Ty003,
                                    value.span(),
                                    format!("`perStepMax` must be 1 to the capacity ({capacity})"),
                                    "",
                                );
                            }
                        }
                    }
                    None => capacity,
                }
            }
            None => capacity,
        };
        let active_param = match options.get("active") {
            Some(value) => Some(self.active(value)?),
            None => None,
        };
        let callbacks: Vec<(&str, Role)> = vec![
            ("spawn", Role::ParticleSpawn),
            ("update", Role::ParticleUpdate),
            ("draw", Role::ParticleDraw),
        ];
        let mut defs = Vec::new();
        for (key, role) in &callbacks {
            let Some(value) = options.get(key) else {
                return self.fail(
                    Code::Ty003,
                    spec.span(),
                    format!("`particles` needs `{key}`"),
                    "",
                );
            };
            defs.push((*role, self.callback(value, &format!("`{key}`"))?));
        }
        let state = self.state_type(call, &defs)?;
        let mut ids = Vec::new();
        for (role, (def, name)) in defs {
            let program = self.program(id, role, def, &name, Some(&state));
            ids.push(program.and_then(|program| builder.add(program)));
        }
        let [Some(spawn), Some(update), Some(draw)] = ids[..] else {
            return None;
        };
        Some((
            HirParticles {
                capacity,
                state,
                emit_per_step_max: emit,
                active_param,
                spawn,
                update,
                draw,
            },
            classes,
        ))
    }

    /// `active: (p) => p.count`: an `int` parameter that sets the live count.
    fn active(&mut self, expression: &'p Expression<'a>) -> Option<Ident> {
        let help = "write `active: (p) => p.count` with an `int` parameter";
        let Expression::ArrowFunctionExpression(arrow) = expression.without_parentheses() else {
            return self.fail(
                Code::Ty003,
                expression.span(),
                "`active` must be `(p) => p.<int parameter>`",
                help,
            );
        };
        let [param] = arrow.params.items.as_slice() else {
            return self.fail(
                Code::Ty005,
                arrow.params.span,
                "`active` takes the parameters as its only argument",
                help,
            );
        };
        let BindingPattern::BindingIdentifier(param_id) = &param.pattern else {
            return None;
        };
        let body = match &arrow.body {
            ArrowFunctionBody::FunctionBody(body) => match body.statements.as_slice() {
                [Statement::ReturnStatement(statement)] => statement.argument.as_ref(),
                _ => None,
            },
            other => other.as_expression(),
        };
        let Some(Expression::StaticMemberExpression(member)) =
            body.map(Expression::without_parentheses)
        else {
            return self.fail(
                Code::Ty003,
                arrow.span,
                "`active` must return one parameter",
                help,
            );
        };
        let names_param = matches!(member.object.without_parentheses(), Expression::Identifier(ident) if resolve(self.semantic, ident) == param_id.symbol_id.get());
        if !names_param {
            return self.fail(
                Code::Ty003,
                member.span,
                "`active` must return one parameter",
                help,
            );
        }
        let name = member.property.name.as_str();
        match self.params.get(name).map(|info| info.ty.clone()) {
            Some(Ty::Int) => Ident::new(name),
            Some(other) => self.fail(
                Code::Ty003,
                member.span,
                format!("`{name}` is `{other}`; `active` needs an `int` parameter"),
                help,
            ),
            None => self.fail(
                Code::Ty004,
                member.property.span,
                format!("there is no parameter `{name}`"),
                help,
            ),
        }
    }

    /// The particle state record: `particles<State>`, or the annotations of the callbacks.
    fn state_type(
        &mut self,
        call: &'p CallExpression<'a>,
        defs: &[(Role, (FnDef<'p, 'a>, String))],
    ) -> Option<RecordTy> {
        let mut source: Option<(&'p TSType<'a>, oxc_span::Span)> = None;
        if let Some(arguments) = &call.type_arguments {
            let [argument] = arguments.params.as_slice() else {
                return self.fail(
                    Code::Ty005,
                    arguments.span,
                    "`particles` takes one type argument: the state record",
                    "",
                );
            };
            source = Some((argument, argument.span()));
        } else {
            for (role, (def, _)) in defs {
                let annotation = match role {
                    Role::ParticleSpawn => def
                        .return_type()
                        .map(|annotation| &annotation.type_annotation),
                    _ => def
                        .params()
                        .items
                        .first()
                        .and_then(|param| param.type_annotation.as_ref())
                        .map(|annotation| &annotation.type_annotation),
                };
                if let Some(annotation) = annotation {
                    source = Some((annotation, annotation.span()));
                    break;
                }
            }
        }
        let Some((ty, at)) = source else {
            return self.fail(
                Code::Ty007,
                call.span,
                "the particle state type is unknown",
                "write `particles<State>(...)` with `interface State { x: number; ... }`",
            );
        };
        let record = match self.annotation(ty)? {
            Ann::Value(Ty::Record(record)) => record,
            _ => {
                return self.fail(
                    Code::Ty003,
                    at,
                    "the particle state must be a record of numbers",
                    "",
                );
            }
        };
        if record.fields.is_empty() || record.fields.len() > MAX_STATE_FIELDS {
            return self.fail(
                Code::Ty003,
                at,
                format!("the particle state has 1 to {MAX_STATE_FIELDS} fields"),
                "",
            );
        }
        for (name, ty) in &record.fields {
            if Ident::new(name).is_none() {
                return self.fail(
                    Code::Ty003,
                    at,
                    format!("state field `{name}` must match `^[a-z][a-z0-9-]{{0,63}}$`"),
                    "use lower-case field names",
                );
            }
            if !ty.is_numeric() {
                return self.fail(
                    Code::Ty003,
                    at,
                    format!("state field `{name}` is `{ty}`; state fields are `number` or `int`"),
                    "",
                );
            }
        }
        Some(record)
    }

    // -----------------------------------------------------------------------------------------
    // Overlay widgets.

    fn overlay(&mut self, layer: &Ident, builder_fn: &'p Expression<'a>) -> Option<Vec<HirWidget>> {
        let help = "write `overlay(\"hud\", (o) => o.box({ class: [\"corner\"] }, [o.clock({ format: \"HH:mm\" })]))`";
        let Expression::ArrowFunctionExpression(arrow) = builder_fn.without_parentheses() else {
            return self.fail(
                Code::Ty003,
                builder_fn.span(),
                "the overlay builder must be an arrow function",
                help,
            );
        };
        let [param] = arrow.params.items.as_slice() else {
            return self.fail(
                Code::Ty005,
                arrow.params.span,
                "the overlay builder takes one argument",
                help,
            );
        };
        let BindingPattern::BindingIdentifier(param_id) = &param.pattern else {
            return None;
        };
        let builder_symbol = param_id.symbol_id.get()?;
        let root = match &arrow.body {
            ArrowFunctionBody::FunctionBody(body) => match body.statements.as_slice() {
                [Statement::ReturnStatement(statement)] => statement.argument.as_ref(),
                _ => None,
            },
            other => other.as_expression(),
        };
        let Some(root) = root else {
            return self.fail(
                Code::Ty003,
                arrow.span,
                "the overlay builder must return one widget tree",
                help,
            );
        };
        let mut widgets = Vec::new();
        // Explicit work list instead of recursion: (expression, parent index, depth).
        let mut pending: Vec<(&'p Expression<'a>, Option<u16>, usize)> = vec![(root, None, 1)];
        while let Some((expression, parent, depth)) = pending.pop() {
            if depth > MAX_WIDGET_DEPTH {
                return self.fail(
                    Code::Ts012,
                    expression.span(),
                    format!("widgets nest deeper than {MAX_WIDGET_DEPTH} levels"),
                    "",
                );
            }
            if widgets.len() >= MAX_WIDGETS {
                return self.fail(
                    Code::Ts012,
                    expression.span(),
                    format!("an overlay has at most {MAX_WIDGETS} widgets"),
                    "",
                );
            }
            let Expression::CallExpression(call) = expression.without_parentheses() else {
                return self.fail(
                    Code::Ty003,
                    expression.span(),
                    "a widget is `o.box(...)`, `o.text(...)` or `o.clock(...)`",
                    help,
                );
            };
            let Expression::StaticMemberExpression(callee) = call.callee.without_parentheses()
            else {
                return self.fail(
                    Code::Ty003,
                    call.span,
                    "a widget is `o.box(...)`, `o.text(...)` or `o.clock(...)`",
                    help,
                );
            };
            let on_builder = matches!(callee.object.without_parentheses(), Expression::Identifier(ident) if resolve(self.semantic, ident) == Some(builder_symbol));
            let kind = WidgetKind::parse(callee.property.name.as_str());
            let (true, Some(kind)) = (on_builder, kind) else {
                return self.fail(
                    Code::Ty003,
                    call.span,
                    "a widget is `o.box(...)`, `o.text(...)` or `o.clock(...)`",
                    help,
                );
            };
            if parent.is_none() && kind != WidgetKind::Box {
                return self.fail(
                    Code::Ty003,
                    call.span,
                    "the overlay root must be `o.box(...)`",
                    help,
                );
            }
            let args: Vec<&'p Expression<'a>> = call
                .arguments
                .iter()
                .filter_map(Argument::as_expression)
                .collect();
            let mut widget = HirWidget {
                kind,
                parent,
                id: None,
                classes: Vec::new(),
                text: None,
                format: None,
                span: self.sp(call.span),
            };
            let (options, children, text) = match kind {
                WidgetKind::Box => match args.as_slice() {
                    [] => (None, None, None),
                    [only] if matches!(self.data(only), Expression::ArrayExpression(_)) => {
                        (None, Some(*only), None)
                    }
                    [options] => (Some(*options), None, None),
                    [options, children] => (Some(*options), Some(*children), None),
                    _ => {
                        return self.fail(
                            Code::Ty005,
                            call.span,
                            "`o.box` takes an options object and an array of children",
                            help,
                        );
                    }
                },
                WidgetKind::Text => match args.as_slice() {
                    [text] => (None, None, Some(*text)),
                    [text, options] => (Some(*options), None, Some(*text)),
                    _ => {
                        return self.fail(
                            Code::Ty005,
                            call.span,
                            "`o.text` takes a string literal and an optional options object",
                            "",
                        );
                    }
                },
                WidgetKind::Clock => match args.as_slice() {
                    [options] => (Some(*options), None, None),
                    _ => {
                        return self.fail(
                            Code::Ty005,
                            call.span,
                            "`o.clock` takes an options object with a `format`",
                            "",
                        );
                    }
                },
            };
            if let Some(text) = text {
                widget.text =
                    Some(self.text_option(text, "widget text", MAX_WIDGET_TEXT_SCALARS)?);
            }
            if let Some(options) = options {
                let allowed: &[&str] = match kind {
                    WidgetKind::Clock => &["id", "class", "format"],
                    _ => &["id", "class"],
                };
                let entries = self.object_entries(options, "the widget", Some(allowed))?;
                if let Some(value) = entries.get("id") {
                    widget.id = Some(self.ident_option(value, "the widget id")?);
                }
                if let Some(value) = entries.get("class") {
                    widget.classes = self.classes(value)?;
                }
                if kind == WidgetKind::Clock {
                    let Some(value) = entries.get("format") else {
                        return self.fail(Code::Ty003, call.span, "`o.clock` needs a `format`", "");
                    };
                    let (text, at) = self.string_option(value, "the clock format")?;
                    let Some(format) = CLOCK_FORMATS.iter().copied().find(|format| *format == text)
                    else {
                        return self.fail(
                            Code::Ty003,
                            at,
                            format!("\"{text}\" is not a supported clock format"),
                            &format!("formats are {}", CLOCK_FORMATS.join(", ")),
                        );
                    };
                    widget.format = Some(format);
                }
            } else if kind == WidgetKind::Clock {
                return self.fail(Code::Ty003, call.span, "`o.clock` needs a `format`", "");
            }
            let index = u16::try_from(widgets.len()).ok()?;
            widgets.push(widget);
            if let Some(children) = children {
                let Expression::ArrayExpression(array) = self.data(children) else {
                    return self.fail(
                        Code::Ty007,
                        children.span(),
                        "widget children must be an array literal",
                        help,
                    );
                };
                // Reverse so the work list pops children in source order (pre-order).
                for child in array.elements.iter().rev() {
                    pending.push((child.as_expression()?, Some(index), depth + 1));
                }
            }
        }
        let mut ids = HashSet::new();
        for widget in &widgets {
            if let Some(id) = &widget.id
                && !ids.insert(id.clone())
            {
                let at = widget.span;
                self.diags.push(Diagnostic::error(
                    Code::Ty003,
                    at,
                    format!("widget id \"{id}\" is used twice in overlay \"{layer}\""),
                ));
                return None;
            }
        }
        Some(widgets)
    }

    fn builtin_params(
        &mut self,
        expression: &'p Expression<'a>,
    ) -> Option<Vec<(String, serde_json::Value)>> {
        let entries = self.object_entries(expression, "the built-in parameters", None)?;
        let mut params = Vec::new();
        for (name, value, _) in entries.entries {
            let json = self.json_literal(value, 0)?;
            params.push((name, json));
        }
        Some(params)
    }

    /// A finite number as JSON; `1e309` and other literals that overflow to an infinity have
    /// no JSON form and are rejected with a diagnostic.
    fn json_number(&mut self, value: f64, span: oxc_span::Span) -> Option<serde_json::Value> {
        match serde_json::Number::from_f64(value) {
            Some(number) => Some(serde_json::Value::Number(number)),
            None => self.fail(
                Code::Ty007,
                span,
                "built-in parameter numbers must be finite",
                "this literal overflows to an infinity",
            ),
        }
    }

    fn json_literal(
        &mut self,
        expression: &'p Expression<'a>,
        depth: usize,
    ) -> Option<serde_json::Value> {
        if depth > 4 {
            return self.fail(
                Code::Ts012,
                expression.span(),
                "built-in parameters nest too deeply",
                "",
            );
        }
        let data = self.data(expression);
        match data {
            Expression::BooleanLiteral(literal) => Some(serde_json::Value::Bool(literal.value)),
            Expression::StringLiteral(literal) => match literal.value.as_str() {
                Some(text) => Some(serde_json::Value::String(text.to_owned())),
                None => self.fail(
                    Code::Ty007,
                    literal.span,
                    "built-in parameter strings cannot contain lone UTF-16 surrogates",
                    "",
                ),
            },
            Expression::NumericLiteral(literal) => self.json_number(literal.value, literal.span),
            Expression::UnaryExpression(unary)
                if unary.operator == UnaryOperator::UnaryNegation =>
            {
                match self.data(&unary.argument) {
                    Expression::NumericLiteral(literal) => {
                        self.json_number(-literal.value, unary.span)
                    }
                    other => self.fail(
                        Code::Ty007,
                        other.span(),
                        "built-in parameters must be literals",
                        "",
                    ),
                }
            }
            Expression::ArrayExpression(array) => {
                let mut values = Vec::new();
                for element in &array.elements {
                    let Some(element_expression) = element.as_expression() else {
                        // A hole (`[1, , 2]`) or a spread (`[...xs]`) has no literal value.
                        return self.fail(
                            Code::Ty007,
                            array.span,
                            "built-in parameter arrays must list literal values",
                            "holes and spreads are not literals",
                        );
                    };
                    values.push(self.json_literal(element_expression, depth + 1)?);
                }
                Some(serde_json::Value::Array(values))
            }
            other => self.fail(
                Code::Ty007,
                other.span(),
                "built-in parameters must be literals",
                "they are validated by the built-in node's schema",
            ),
        }
    }
}

/// Collected options of a declaration object, in source order.
struct Options<'p, 'a> {
    entries: Vec<(String, &'p Expression<'a>, oxc_span::Span)>,
}

impl<'p, 'a> Options<'p, 'a> {
    fn get(&self, key: &str) -> Option<&'p Expression<'a>> {
        self.entries
            .iter()
            .find(|(name, _, _)| name == key)
            .map(|(_, value, _)| *value)
    }
}

#[derive(Default)]
struct SceneBuilder {
    programs: Vec<HirProgram>,
    ids: HashSet<String>,
    layer_count: usize,
    total_capacity: u32,
}

impl SceneBuilder {
    fn add(&mut self, program: HirProgram) -> Option<ProgramId> {
        let id = ProgramId::try_from(self.programs.len()).ok()?;
        self.programs.push(program);
        Some(id)
    }
}
