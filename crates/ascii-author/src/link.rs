//! Linking the TypeScript program to the compiled stylesheet and the scene parameters
//! (SDK-007).
//!
//! The two languages meet only through typed custom properties, and data flows one way per
//! frame: parameters, then style, then programs.
//!
//! - A TypeScript `css.number/int/length/angle/color("--x")` read becomes an `ld.var` uniform
//!   load of the layer's computed custom property. The property must be declared by the
//!   stylesheet (in any rule, including one inside `@media`/`@container`, or with `@property`)
//!   and its type must match the read: [`Code::Lk001`] and [`Code::Lk002`] otherwise.
//! - A read of `--param-<name>` is the author parameter itself, an `ld.param` load; the
//!   parameter must exist with a matching type ([`Code::Lk003`]). CSS `var(--param-*)`
//!   references are resolved by the CSS front end against the same parameters.
//! - Programs have no op that writes a custom property or a parameter, so the TS/CSS dependency
//!   graph is acyclic by construction.
//!
//! The layer tree the stylesheet is matched against is built here from the HIR layers too, so
//! the compiled rules name exactly the nodes and widgets code generation emits.

use ascii_program::ir::{CustomName, Ident, ParamDecl, ParamKind};
use ascii_program::style::{PropertyDecl, Syntax};

use crate::css::{ElementKind, LayerTree};
use crate::diagnostics::{Code, Diagnostic, Span};
use crate::sdk_surface::CssKind;
use crate::ts::hir::{HirLayer, HirLayerKind, HirScene};

/// What a `css.*` read loads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CssBinding {
    /// `ld.var`: a computed custom property of the layer.
    Var(CustomName),
    /// `ld.param`: an author parameter read as `--param-<id>`.
    Param(Ident),
}

/// Resolves `css.*` reads against the declared properties and parameters.
#[derive(Clone, Copy, Debug)]
pub struct Linker<'a> {
    pub params: &'a [ParamDecl],
    pub properties: &'a [PropertyDecl],
}

/// Property types a read of `kind` accepts.
const fn accepts(kind: CssKind, syntax: Syntax) -> bool {
    matches!(
        (kind, syntax),
        (CssKind::Number, Syntax::Number)
            | (CssKind::Int, Syntax::Integer)
            | (CssKind::Length, Syntax::Length)
            | (CssKind::Angle, Syntax::Angle)
            | (CssKind::Color, Syntax::Color)
    )
}

const fn syntax_name(syntax: Syntax) -> &'static str {
    match syntax {
        Syntax::Number => "<number>",
        Syntax::Integer => "<integer>",
        Syntax::Length => "<length>",
        Syntax::Percentage => "<percentage>",
        Syntax::LengthPercentage => "<length-percentage>",
        Syntax::Color => "<color>",
        Syntax::Angle => "<angle>",
        Syntax::Time => "<time>",
        Syntax::Glyphs => "<glyphs>",
    }
}

/// The read that fits a property type, for help lines.
const fn reader_for(syntax: Syntax) -> Option<&'static str> {
    match syntax {
        Syntax::Number => Some("css.number"),
        Syntax::Integer => Some("css.int"),
        Syntax::Length => Some("css.length"),
        Syntax::Angle => Some("css.angle"),
        Syntax::Color => Some("css.color"),
        Syntax::Percentage | Syntax::LengthPercentage | Syntax::Time | Syntax::Glyphs => None,
    }
}

const fn param_accepts(kind: CssKind, param: &ParamKind) -> bool {
    matches!(
        (kind, param),
        (CssKind::Number, ParamKind::Number { .. })
            | (CssKind::Int, ParamKind::Int { .. })
            | (CssKind::Color, ParamKind::Color { .. })
    )
}

impl Linker<'_> {
    /// Resolves one read.
    ///
    /// # Errors
    /// [`Code::Lk001`] for an undeclared property, [`Code::Lk002`] for a type mismatch and
    /// [`Code::Lk003`] for a `--param-*` read of an unknown parameter or one of another type.
    pub fn css_read(
        &self,
        name: &CustomName,
        kind: CssKind,
        span: Span,
    ) -> Result<CssBinding, Box<Diagnostic>> {
        let read = format!("css.{}(\"{name}\")", kind.key());
        if let Some(id) = name.as_str().strip_prefix("--param-") {
            let Some(param) = self.params.iter().find(|param| param.id.as_str() == id) else {
                let mut diagnostic = Diagnostic::error(
                    Code::Lk003,
                    span,
                    format!("`{read}` reads parameter `{id}`, which is not declared"),
                )
                .with_label("unknown parameter");
                let known: Vec<String> = self
                    .params
                    .iter()
                    .map(|param| format!("--param-{}", param.id))
                    .collect();
                diagnostic = if known.is_empty() {
                    diagnostic.with_help("declare it in `defineScene({ params: { ... } })`")
                } else {
                    diagnostic.with_help(format!("declared parameters are {}", known.join(", ")))
                };
                return Err(Box::new(diagnostic));
            };
            if !param_accepts(kind, &param.kind) {
                return Err(Box::new(
                    Diagnostic::error(
                        Code::Lk003,
                        span,
                        format!(
                            "`{read}` reads a `{}` parameter as `{}`",
                            param.kind.key(),
                            kind.key()
                        ),
                    )
                    .with_label("type mismatch")
                    .with_help(match param.kind {
                        ParamKind::Number { .. } => "read it with `css.number`, or as `p.<name>`",
                        ParamKind::Int { .. } => "read it with `css.int`, or as `p.<name>`",
                        ParamKind::Color { .. } => "read it with `css.color`, or as `p.<name>`",
                        ParamKind::Bool { .. } | ParamKind::Choice { .. } => {
                            "read boolean and choice parameters as `p.<name>`"
                        }
                    }),
                ));
            }
            return Ok(CssBinding::Param(param.id.clone()));
        }
        let Some(property) = self
            .properties
            .iter()
            .find(|property| property.name == *name)
        else {
            let mut diagnostic = Diagnostic::error(
                Code::Lk001,
                span,
                format!("`{read}` reads `{name}`, which the stylesheet never declares"),
            )
            .with_label("undeclared custom property")
            .with_help(format!(
                "declare it in a rule (`#layer {{ {name}: ...; }}`) or register it with `@property {name} {{ ... }}`"
            ));
            if self.properties.is_empty() {
                diagnostic = diagnostic
                    .with_note("the scene has no stylesheet, or it declares no custom properties");
            }
            return Err(Box::new(diagnostic));
        };
        if !accepts(kind, property.syntax) {
            let mut diagnostic = Diagnostic::error(
                Code::Lk002,
                span,
                format!(
                    "`{read}` reads `{name}` as `{}`, but it is a `{}`",
                    kind.key(),
                    syntax_name(property.syntax)
                ),
            )
            .with_label("type mismatch");
            diagnostic = match reader_for(property.syntax) {
                Some(reader) => diagnostic.with_help(format!("read it with `{reader}(\"{name}\")`")),
                None => diagnostic.with_help(format!(
                    "a `{}` property cannot be read by a program; register it as `<number>`, `<length>`, `<angle>`, `<integer>` or `<color>`",
                    syntax_name(property.syntax)
                )),
            };
            return Err(Box::new(diagnostic));
        }
        Ok(CssBinding::Var(name.clone()))
    }
}

/// Element ids of the overlay widgets, in widget order, per overlay layer: an author id or a
/// generated `<kind>-<n>` that collides with no other widget of the overlay.
#[must_use]
pub fn widget_ids(layer: &HirLayer) -> Vec<Ident> {
    let HirLayerKind::Overlay { widgets } = &layer.kind else {
        return Vec::new();
    };
    let taken: std::collections::BTreeSet<&str> = widgets
        .iter()
        .filter_map(|widget| widget.id.as_ref().map(Ident::as_str))
        .collect();
    let mut generated = std::collections::BTreeSet::new();
    widgets
        .iter()
        .enumerate()
        .map(|(index, widget)| {
            if let Some(id) = &widget.id {
                return id.clone();
            }
            let mut n = index;
            loop {
                let candidate = format!("{}-{n}", widget.kind.key());
                // `box-0`, `text-3`, `clock-12` always match the identifier pattern.
                if !taken.contains(candidate.as_str())
                    && !generated.contains(&candidate)
                    && let Some(ident) = Ident::new(&candidate)
                {
                    generated.insert(candidate);
                    return ident;
                }
                n += 1;
            }
        })
        .collect()
}

/// The layer tree of the scene, for matching the stylesheet: layers in pre-order, group members
/// under their group and overlay widgets under their overlay.
///
/// # Errors
/// A tree the CSS front end cannot represent (duplicate ids, too many elements), as an
/// [`Code::Cg003`] diagnostic at the offending layer.
pub fn layer_tree(scene: &HirScene) -> Result<LayerTree, Box<Diagnostic>> {
    let mut tree = LayerTree::new();
    for layer in &scene.layers {
        add_layer(&mut tree, layer, None)?;
    }
    Ok(tree)
}

fn add_layer(
    tree: &mut LayerTree,
    layer: &HirLayer,
    parent: Option<usize>,
) -> Result<(), Box<Diagnostic>> {
    let kind = match layer.kind {
        HirLayerKind::Field { .. } => ElementKind::Field,
        HirLayerKind::Particles(_) => ElementKind::Particles,
        HirLayerKind::Overlay { .. } => ElementKind::Overlay,
        HirLayerKind::Builtin { .. } => ElementKind::Builtin,
        HirLayerKind::Group { .. } => ElementKind::Group,
    };
    let fail = |error: crate::css::TreeError| {
        Box::new(Diagnostic::error(
            Code::Cg003,
            layer.span,
            format!("layer `{}` cannot be styled: {error:?}", layer.id),
        ))
    };
    let classes: Vec<&str> = layer.classes.iter().map(Ident::as_str).collect();
    let index = tree
        .add(layer.id.as_str(), kind, &classes, parent)
        .map_err(fail)?;
    match &layer.kind {
        HirLayerKind::Group { layers } => {
            for child in layers {
                add_layer(tree, child, Some(index))?;
            }
        }
        HirLayerKind::Overlay { widgets } => {
            let ids = widget_ids(layer);
            let mut elements: Vec<usize> = Vec::with_capacity(widgets.len());
            for (widget, id) in widgets.iter().zip(&ids) {
                let kind = match widget.kind {
                    ascii_program::WidgetKind::Box => ElementKind::Box,
                    ascii_program::WidgetKind::Text => ElementKind::Text,
                    ascii_program::WidgetKind::Clock => ElementKind::Clock,
                };
                let parent = match widget.parent {
                    Some(parent) => elements.get(usize::from(parent)).copied(),
                    None => Some(index),
                };
                let classes: Vec<&str> = widget.classes.iter().map(Ident::as_str).collect();
                let element = tree
                    .add(id.as_str(), kind, &classes, parent)
                    .map_err(fail)?;
                elements.push(element);
            }
        }
        _ => {}
    }
    Ok(())
}
