//! Typed lowering from the checked oxc AST to HIR.
//!
//! The lowering infers the subset's types, folds the constants that must be known at compile
//! time (loop bounds, declaration options), checks loop trip counts against the SDK-001 limits
//! and inlines author helper functions, so the HIR it produces has no calls other than SDK
//! intrinsics. Inlining doubles as specialisation: a helper's context parameters (`ctx`, `p`)
//! take the concrete context of each call site. Every error is a coded diagnostic; the
//! lowering never panics on any AST the subset pass accepted, and its recursion is bounded by
//! the subset pass's depth limit plus the number of distinct (non-recursive) helpers.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use ascii_program::ir::{CustomName, Ident};
use ascii_program::limits::{MAX_LOOP_NESTING, MAX_TRIP_PRODUCT};
use ascii_program::opcodes::Role;
use oxc_ast::ast::*;
use oxc_semantic::{Semantic, SymbolId};
use oxc_span::GetSpan;

use super::TsLimits;
use super::hir::*;
use super::numeric::{self, parse_literal};
use super::subset::{Checked, resolve, suggest};
use super::types::{MAX_RECORD_FIELDS, MAX_TUPLE_ELEMENTS, MAX_TYPE_DEPTH, RecordTy, Ty};
use crate::diagnostics::{Code, Diagnostic, Label, Span};
use crate::sdk_surface::{
    self, Builtin, CELL_OUT_FIELDS, Capability, Context, CssKind, Lowering, MemberValue,
    SdkFunction, SdkMethod, SdkType, TypeName,
};

pub fn lower<'p, 'a>(
    program: &'p Program<'a>,
    semantic: &'p Semantic<'a>,
    base: u32,
    limits: &'p TsLimits,
    checked: &'p Checked,
    cancel: &'p AtomicBool,
    diagnostics: &'p mut Vec<Diagnostic>,
) -> Option<HirModule> {
    let mut lowerer = Lowerer::new(
        program,
        semantic,
        base,
        limits,
        checked,
        cancel,
        diagnostics,
    );
    lowerer.module(program)
}

/// A helper or callback definition.
#[derive(Clone, Copy)]
pub(super) enum FnDef<'p, 'a> {
    Function(&'p Function<'a>),
    Arrow(&'p ArrowFunctionExpression<'a>),
}

impl<'p, 'a> FnDef<'p, 'a> {
    pub(super) fn params(self) -> &'p FormalParameters<'a> {
        match self {
            Self::Function(function) => &function.params,
            Self::Arrow(arrow) => &arrow.params,
        }
    }

    pub(super) fn return_type(self) -> Option<&'p TSTypeAnnotation<'a>> {
        match self {
            Self::Function(function) => function.return_type.as_deref(),
            Self::Arrow(arrow) => arrow.return_type.as_deref(),
        }
    }

    pub(super) fn span(self) -> oxc_span::Span {
        match self {
            Self::Function(function) => function.span,
            Self::Arrow(arrow) => arrow.span,
        }
    }
}

/// What a name or member path denotes during lowering.
#[derive(Clone)]
pub(super) enum Thing<'p, 'a> {
    Value(Expr),
    Context(Context),
    /// The particle state record (`s` of update and draw).
    State(RecordTy),
    /// An SDK namespace or function path (`math`, `math.sin`, `vec2`).
    Sdk(String),
    Method(Context, &'static SdkMethod),
    Function(FnDef<'p, 'a>, String),
}

/// Environment entry of a symbol.
#[derive(Clone)]
pub(super) enum Binding<'p, 'a> {
    Local(LocalId),
    /// A read-only input bound to a callback parameter (the spawn slot).
    Input(ExprKind, Ty),
    Context(Context),
    State(RecordTy),
    Function(FnDef<'p, 'a>, String),
    /// A local `const` with an integer literal initializer: re-lowered at each use so it adapts
    /// to `int` or `number` like the literal itself.
    Literal(&'p Expression<'a>),
    /// A declaration that failed to check: its uses stay silent instead of cascading.
    Poisoned,
}

/// Resolved type annotation.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Ann {
    Value(Ty),
    Contexts(Vec<Context>),
    CellOut,
    DrawOut,
}

/// The function frame being lowered (the program itself or an inlined helper).
struct Frame {
    /// Expected type of returned values, if known.
    ret: Option<Ty>,
    /// The program's role result rules apply (field and draw outputs).
    out: Option<OutKind>,
    /// Type of the first returned value, for unannotated helpers.
    seen: Option<Ty>,
    name: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OutKind {
    Cell,
    Draw,
}

/// State of the program under construction.
pub(super) struct ProgramBuilder {
    pub layer: Ident,
    pub locals: Vec<HirLocal>,
    pub capabilities: Vec<Capability>,
    pub param_reads: BTreeSet<String>,
    pub css_reads: Vec<(CustomName, CssKind)>,
    pub nodes: u32,
    pub overflowed: bool,
    /// Active loops: trip count and span, outermost first.
    pub loops: Vec<(u32, Span)>,
    pub counters: HashSet<LocalId>,
    pub max_nesting: u32,
    pub max_product: u32,
    pub inline_depth: usize,
}

/// Parameter facts used for typing `p.<name>` and folding loop bounds.
#[derive(Clone, Debug)]
pub(super) struct ParamInfo {
    pub ty: Ty,
    /// Declared maximum of an `int` parameter.
    pub int_max: Option<i32>,
}

pub(super) struct Lowerer<'l, 'p, 'a> {
    pub semantic: &'p Semantic<'a>,
    pub base: u32,
    pub limits: &'l TsLimits,
    pub checked: &'l Checked,
    pub cancel: &'l AtomicBool,
    pub diags: &'l mut Vec<Diagnostic>,
    /// Module-level `const` declarators that are not functions.
    pub module_consts: HashMap<SymbolId, &'p VariableDeclarator<'a>>,
    /// Module-level helper functions.
    pub module_functions: HashMap<SymbolId, (FnDef<'p, 'a>, String)>,
    /// Module-level interfaces and type aliases.
    pub type_decls: HashMap<SymbolId, TypeDecl<'p, 'a>>,
    pub type_cache: HashMap<SymbolId, Option<Ann>>,
    pub resolving_types: HashSet<SymbolId>,
    pub resolving_consts: Vec<SymbolId>,
    pub params: HashMap<String, ParamInfo>,
    pub env: HashMap<SymbolId, Binding<'p, 'a>>,
    /// Integer values of local `const`s, for loop bounds.
    pub local_ints: HashMap<SymbolId, i64>,
    frames: Vec<Frame>,
    pub prog: Option<ProgramBuilder>,
}

#[derive(Clone, Copy)]
pub(super) enum TypeDecl<'p, 'a> {
    Interface(&'p TSInterfaceDeclaration<'a>),
    Alias(&'p TSTypeAliasDeclaration<'a>),
}

/// Expected types of the fields of a field program's or draw program's output.
fn out_fields(kind: OutKind) -> Vec<(&'static str, Ty)> {
    let mut fields: Vec<(&'static str, Ty)> = Vec::new();
    if kind == OutKind::Draw {
        fields.push(("pos", Ty::Vec2));
    }
    for (name, ty) in CELL_OUT_FIELDS {
        fields.push((name, Ty::from_sdk(*ty).unwrap_or(Ty::Number)));
    }
    fields
}

/// The declared result type of a role.
pub(super) fn role_result(role: Role, state: Option<&RecordTy>) -> Ty {
    let out = |kind| {
        Ty::Record(RecordTy {
            fields: out_fields(kind)
                .into_iter()
                .map(|(name, ty)| (name.to_owned(), ty))
                .collect(),
        })
    };
    match role {
        Role::Field => out(OutKind::Cell),
        Role::ParticleDraw => out(OutKind::Draw),
        Role::ParticleSpawn => Ty::Record(state.cloned().unwrap_or_default()),
        Role::ParticleUpdate => {
            Ty::Nullable(Box::new(Ty::Record(state.cloned().unwrap_or_default())))
        }
    }
}

impl<'l, 'p, 'a> Lowerer<'l, 'p, 'a> {
    fn new(
        program: &'p Program<'a>,
        semantic: &'p Semantic<'a>,
        base: u32,
        limits: &'l TsLimits,
        checked: &'l Checked,
        cancel: &'l AtomicBool,
        diags: &'l mut Vec<Diagnostic>,
    ) -> Self {
        let mut lowerer = Self {
            semantic,
            base,
            limits,
            checked,
            cancel,
            diags,
            module_consts: HashMap::new(),
            module_functions: HashMap::new(),
            type_decls: HashMap::new(),
            type_cache: HashMap::new(),
            resolving_types: HashSet::new(),
            resolving_consts: Vec::new(),
            params: HashMap::new(),
            env: HashMap::new(),
            local_ints: HashMap::new(),
            frames: Vec::new(),
            prog: None,
        };
        lowerer.collect(program);
        lowerer
    }

    fn collect(&mut self, program: &'p Program<'a>) {
        for statement in &program.body {
            match statement {
                Statement::VariableDeclaration(declaration) => {
                    for declarator in &declaration.declarations {
                        let BindingPattern::BindingIdentifier(id) = &declarator.id else {
                            continue;
                        };
                        let Some(symbol) = id.symbol_id.get() else {
                            continue;
                        };
                        match &declarator.init {
                            Some(Expression::ArrowFunctionExpression(arrow)) => {
                                self.module_functions
                                    .insert(symbol, (FnDef::Arrow(arrow), id.name.to_string()));
                            }
                            Some(Expression::FunctionExpression(function)) => {
                                self.module_functions.insert(
                                    symbol,
                                    (FnDef::Function(function), id.name.to_string()),
                                );
                            }
                            _ => {
                                self.module_consts.insert(symbol, declarator);
                            }
                        }
                    }
                }
                Statement::FunctionDeclaration(function) => {
                    if let Some(id) = &function.id
                        && let Some(symbol) = id.symbol_id.get()
                    {
                        self.module_functions
                            .insert(symbol, (FnDef::Function(function), id.name.to_string()));
                    }
                }
                Statement::TSInterfaceDeclaration(interface) => {
                    if let Some(symbol) = interface.id.symbol_id.get() {
                        self.type_decls
                            .insert(symbol, TypeDecl::Interface(interface));
                    }
                }
                Statement::TSTypeAliasDeclaration(alias) => {
                    if let Some(symbol) = alias.id.symbol_id.get() {
                        self.type_decls.insert(symbol, TypeDecl::Alias(alias));
                    }
                }
                _ => {}
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Diagnostics helpers.

    pub(super) fn sp(&self, span: oxc_span::Span) -> Span {
        super::subset::span(self.base, span)
    }

    pub(super) fn err(
        &mut self,
        code: Code,
        at: oxc_span::Span,
        message: impl Into<String>,
    ) -> &mut Diagnostic {
        let span = self.sp(at);
        self.diags.push(Diagnostic::error(code, span, message));
        self.diags.last_mut().expect("just pushed")
    }

    pub(super) fn fail<T>(
        &mut self,
        code: Code,
        at: oxc_span::Span,
        message: impl Into<String>,
        help: &str,
    ) -> Option<T> {
        let diagnostic = self.err(code, at, message);
        if !help.is_empty() {
            diagnostic.help = Some(help.to_owned());
        }
        None
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Counts one HIR node; reports once and returns false when the program grows too large.
    fn node(&mut self, at: Span) -> bool {
        let limit = self.limits.max_program_nodes;
        let Some(prog) = self.prog.as_mut() else {
            return true;
        };
        prog.nodes = prog.nodes.saturating_add(1);
        if prog.nodes > limit {
            if !prog.overflowed {
                prog.overflowed = true;
                self.diags.push(
                    Diagnostic::error(
                        Code::Ts012,
                        at,
                        format!("the program grows past {limit} operations after inlining helpers"),
                    )
                    .with_help(
                        "call large helpers fewer times, or move repeated work out of loops",
                    ),
                );
            }
            return false;
        }
        true
    }

    fn mk(&mut self, kind: ExprKind, ty: Ty, at: oxc_span::Span) -> Option<Expr> {
        let span = self.sp(at);
        self.node(span).then_some(Expr { kind, ty, span })
    }

    fn stmt_node(&mut self, kind: StmtKind, at: oxc_span::Span) -> Option<Stmt> {
        let span = self.sp(at);
        self.node(span).then_some(Stmt { kind, span })
    }

    fn new_local(
        &mut self,
        name: &str,
        ty: Ty,
        mutable: bool,
        at: oxc_span::Span,
    ) -> Option<LocalId> {
        let span = self.sp(at);
        let prog = self.prog.as_mut()?;
        let id = LocalId::try_from(prog.locals.len()).ok()?;
        prog.locals.push(HirLocal {
            name: name.to_owned(),
            ty,
            mutable,
            span,
        });
        Some(id)
    }

    fn local_ty(&self, id: LocalId) -> Option<&Ty> {
        self.prog
            .as_ref()?
            .locals
            .get(id as usize)
            .map(|local| &local.ty)
    }

    // -----------------------------------------------------------------------------------------
    // Type annotations.

    pub(super) fn annotation(&mut self, ty: &'p TSType<'a>) -> Option<Ann> {
        self.annotation_at(ty, 0)
    }

    fn annotation_at(&mut self, ty: &'p TSType<'a>, depth: usize) -> Option<Ann> {
        if depth > MAX_TYPE_DEPTH {
            return self.fail(
                Code::Ts012,
                ty.span(),
                format!("types nest deeper than {MAX_TYPE_DEPTH} levels"),
                "",
            );
        }
        match ty {
            TSType::TSNumberKeyword(_) => Some(Ann::Value(Ty::Number)),
            TSType::TSBooleanKeyword(_) => Some(Ann::Value(Ty::Bool)),
            TSType::TSNullKeyword(_) => Some(Ann::Value(Ty::Null)),
            TSType::TSParenthesizedType(inner) => {
                self.annotation_at(&inner.type_annotation, depth + 1)
            }
            TSType::TSTypeReference(reference) => self.type_reference(reference, depth),
            TSType::TSTypeQuery(query) => {
                // `typeof params.$values` names the parameter values.
                if type_query_names_params(query) {
                    Some(Ann::Contexts(vec![Context::Params]))
                } else {
                    self.fail(
                        Code::Ty006,
                        query.span,
                        "`typeof` types are only allowed as `typeof params.$values`",
                        "write the type, or use `Params<typeof params>`",
                    )
                }
            }
            TSType::TSUnionType(union) => {
                let mut contexts = Vec::new();
                let mut values = Vec::new();
                let mut has_null = false;
                for member in &union.types {
                    match self.annotation_at(member, depth + 1)? {
                        Ann::Contexts(list) => contexts.extend(list),
                        Ann::Value(Ty::Null) => has_null = true,
                        Ann::Value(value) => values.push(value),
                        Ann::CellOut | Ann::DrawOut => {
                            return self.fail(
                                Code::Ty006,
                                member.span(),
                                "output types cannot be part of a union",
                                "",
                            );
                        }
                    }
                }
                if values.is_empty() && !contexts.is_empty() && !has_null {
                    return Some(Ann::Contexts(contexts));
                }
                if contexts.is_empty() && values.len() == 1 && has_null {
                    let value = values.pop()?;
                    if matches!(value, Ty::Record(_)) {
                        return Some(Ann::Value(Ty::Nullable(Box::new(value))));
                    }
                }
                self.fail(
                    Code::Ty006,
                    union.span,
                    "unions are only allowed as `State | null` or a union of context types",
                    "values have one type; use `param.choice` for alternatives",
                )
            }
            TSType::TSTupleType(tuple) => {
                if tuple.element_types.len() > MAX_TUPLE_ELEMENTS {
                    return self.fail(
                        Code::Ts012,
                        tuple.span,
                        format!("tuples have at most {MAX_TUPLE_ELEMENTS} elements"),
                        "",
                    );
                }
                let mut elements = Vec::new();
                for element in &tuple.element_types {
                    let Some(element_ty) = element.as_ts_type() else {
                        return self.fail(
                            Code::Ts009,
                            element.span(),
                            "optional and rest tuple elements have no fixed length",
                            "",
                        );
                    };
                    let element_ty = match element_ty {
                        TSType::TSNamedTupleMember(member) => {
                            match member.element_type.as_ts_type() {
                                Some(inner) => inner,
                                None => {
                                    return self.fail(
                                        Code::Ts009,
                                        member.span,
                                        "optional tuple elements have no fixed length",
                                        "",
                                    );
                                }
                            }
                        }
                        other => other,
                    };
                    elements.push(self.value_annotation_at(element_ty, depth + 1)?);
                }
                Some(Ann::Value(Ty::Tuple(elements)))
            }
            TSType::TSTypeLiteral(literal) => {
                let record = self.record_members(&literal.members, literal.span, depth)?;
                Some(Ann::Value(Ty::Record(record)))
            }
            TSType::TSArrayType(array) => self.fail(
                Code::Ts009,
                array.span,
                "arrays have no fixed length",
                "use a fixed-length tuple such as `[number, number]`",
            ),
            TSType::TSStringKeyword(keyword) => self.fail(
                Code::Ts011,
                keyword.span,
                "strings are not data in programs",
                "",
            ),
            TSType::TSLiteralType(literal) => self.fail(
                Code::Ty006,
                literal.span,
                "literal types are not supported",
                "compare `p.<choice>` with a string literal instead",
            ),
            other => self.fail(
                Code::Ty006,
                other.span(),
                "this type is not part of the authoring subset",
                "use number, int, boolean, vec2, vec3, Color, Glyph, records or fixed tuples",
            ),
        }
    }

    fn value_annotation_at(&mut self, ty: &'p TSType<'a>, depth: usize) -> Option<Ty> {
        match self.annotation_at(ty, depth)? {
            Ann::Value(Ty::Null) | Ann::Value(Ty::Nullable(_)) => self.fail(
                Code::Ty006,
                ty.span(),
                "`null` is only allowed as the result of a particle update",
                "",
            ),
            Ann::Value(value) => Some(value),
            Ann::Contexts(_) => self.fail(
                Code::Ty006,
                ty.span(),
                "context objects cannot be stored in data",
                "store the values you need instead",
            ),
            Ann::CellOut | Ann::DrawOut => self.fail(
                Code::Ty006,
                ty.span(),
                "output records cannot be stored in data",
                "",
            ),
        }
    }

    fn record_members(
        &mut self,
        members: &'p [TSSignature<'a>],
        at: oxc_span::Span,
        depth: usize,
    ) -> Option<RecordTy> {
        if members.len() > MAX_RECORD_FIELDS {
            return self.fail(
                Code::Ts012,
                at,
                format!("records have at most {MAX_RECORD_FIELDS} fields"),
                "",
            );
        }
        let mut record = RecordTy::default();
        for member in members {
            let TSSignature::TSPropertySignature(property) = member else {
                return self.fail(Code::Ty006, member.span(), "records hold fields only", "");
            };
            let Some(name) = property.key.static_name() else {
                return self.fail(
                    Code::Ts009,
                    property.key.span(),
                    "field names must be static",
                    "",
                );
            };
            let Some(name) = name.into_cow_str() else {
                return self.fail(
                    Code::Ts009,
                    property.key.span(),
                    "field names cannot contain lone UTF-16 surrogates",
                    "",
                );
            };
            let Some(annotation) = &property.type_annotation else {
                return self.fail(
                    Code::Ty006,
                    property.span,
                    format!("field `{name}` needs a type"),
                    "",
                );
            };
            let ty = self.value_annotation_at(&annotation.type_annotation, depth + 1)?;
            if record.field(&name).is_some() {
                return self.fail(
                    Code::Ty003,
                    property.span,
                    format!("field `{name}` is declared twice"),
                    "",
                );
            }
            record.fields.push((name.into_owned(), ty));
        }
        Some(record)
    }

    fn type_reference(&mut self, reference: &'p TSTypeReference<'a>, depth: usize) -> Option<Ann> {
        let TSTypeName::IdentifierReference(ident) = &reference.type_name else {
            return self.fail(
                Code::Ty006,
                reference.span,
                "qualified type names are not supported",
                "",
            );
        };
        let name = ident.name.as_str();
        if let Some(symbol) = resolve(self.semantic, ident) {
            if let Some(export) = self.checked.imports.get(&symbol) {
                let export = export.clone();
                return self.sdk_type(&export, reference);
            }
            if let Some(decl) = self.type_decls.get(&symbol).copied() {
                return self.declared_type(symbol, decl, depth);
            }
            return self.fail(
                Code::Ty006,
                reference.span,
                format!("`{name}` is not a type of the authoring subset"),
                "declare interfaces and type aliases at module scope",
            );
        }
        // Ambient SDK types (`int`, `vec2`, `Color`, ...) resolve without an import.
        if sdk_surface::type_decl(name).is_some() {
            return self.sdk_type(name, reference);
        }
        let diagnostic = self.err(
            Code::Ty006,
            reference.span,
            format!("unknown type `{name}`"),
        );
        diagnostic.help = suggest(name, sdk_surface::TYPES.iter().map(|ty| ty.name))
            .map(|best| format!("did you mean `{best}`?"));
        None
    }

    fn sdk_type(&mut self, name: &str, reference: &TSTypeReference<'a>) -> Option<Ann> {
        let Some(decl) = sdk_surface::type_decl(name) else {
            return self.fail(
                Code::Ty006,
                reference.span,
                format!("`{name}` is a value, not a type"),
                "",
            );
        };
        if reference.type_arguments.is_some() && decl.kind != TypeName::Context(Context::Params) {
            return self.fail(
                Code::Ty006,
                reference.span,
                format!("`{name}` takes no type arguments"),
                "",
            );
        }
        Some(match decl.kind {
            TypeName::Value(sdk) => Ann::Value(Ty::from_sdk(sdk)?),
            TypeName::Context(context) => Ann::Contexts(vec![context]),
            TypeName::CellOut => Ann::CellOut,
            TypeName::DrawOut => Ann::DrawOut,
        })
    }

    fn declared_type(
        &mut self,
        symbol: SymbolId,
        decl: TypeDecl<'p, 'a>,
        depth: usize,
    ) -> Option<Ann> {
        if let Some(cached) = self.type_cache.get(&symbol) {
            return cached.clone();
        }
        if !self.resolving_types.insert(symbol) {
            let at = match decl {
                TypeDecl::Interface(interface) => interface.span,
                TypeDecl::Alias(alias) => alias.span,
            };
            return self.fail(Code::Ty006, at, "recursive types have no fixed size", "");
        }
        let resolved = match decl {
            TypeDecl::Interface(interface) => self
                .record_members(&interface.body.body, interface.span, depth + 1)
                .map(|record| Ann::Value(Ty::Record(record))),
            TypeDecl::Alias(alias) => self.annotation_at(&alias.type_annotation, depth + 1),
        };
        self.resolving_types.remove(&symbol);
        self.type_cache.insert(symbol, resolved.clone());
        resolved
    }

    // -----------------------------------------------------------------------------------------
    // Programs.

    /// Lowers one layer callback into a program.
    pub(super) fn program(
        &mut self,
        layer: &Ident,
        role: Role,
        callback: FnDef<'p, 'a>,
        name: &str,
        state: Option<&RecordTy>,
    ) -> Option<HirProgram> {
        self.prog = Some(ProgramBuilder {
            layer: layer.clone(),
            locals: Vec::new(),
            capabilities: Vec::new(),
            param_reads: BTreeSet::new(),
            css_reads: Vec::new(),
            nodes: 0,
            overflowed: false,
            loops: Vec::new(),
            counters: HashSet::new(),
            max_nesting: 0,
            max_product: 1,
            inline_depth: 0,
        });
        let saved_env = std::mem::take(&mut self.env);
        let errors_before = self.error_count();
        let result = self.program_inner(role, callback, name, state);
        self.env = saved_env;
        let prog = self.prog.take()?;
        let body = result?;
        if self.error_count() > errors_before || prog.overflowed {
            return None;
        }
        Some(HirProgram {
            layer: prog.layer,
            role,
            span: self.sp(callback.span()),
            locals: prog.locals,
            body,
            result: role_result(role, state),
            capabilities: prog.capabilities,
            param_reads: prog.param_reads,
            css_reads: prog.css_reads,
            loop_nesting: prog.max_nesting,
            trip_product: prog.max_product,
            node_count: prog.nodes,
        })
    }

    fn error_count(&self) -> usize {
        self.diags.iter().filter(|d| d.is_error()).count()
    }

    fn program_inner(
        &mut self,
        role: Role,
        callback: FnDef<'p, 'a>,
        name: &str,
        state: Option<&RecordTy>,
    ) -> Option<Block> {
        // Parameters the role supplies, in order.
        let state_binding =
            |state: Option<&RecordTy>| Binding::State(state.cloned().unwrap_or_default());
        let supplied: Vec<(Binding<'p, 'a>, &str)> = match role {
            Role::Field => vec![
                (Binding::Context(Context::Cell), "Cell"),
                (Binding::Context(Context::Time), "Time"),
                (Binding::Context(Context::Params), "Params"),
                (Binding::Context(Context::FieldCtx), "FieldCtx"),
            ],
            Role::ParticleSpawn => vec![
                (Binding::Input(ExprKind::Slot, Ty::Int), "int"),
                (Binding::Context(Context::Rng), "Rng"),
                (Binding::Context(Context::Params), "Params"),
            ],
            Role::ParticleUpdate => vec![
                (state_binding(state), "State"),
                (Binding::Context(Context::StepCtx), "StepCtx"),
                (Binding::Context(Context::Params), "Params"),
            ],
            Role::ParticleDraw => vec![
                (state_binding(state), "State"),
                (Binding::Context(Context::DrawCtx), "DrawCtx"),
                (Binding::Context(Context::Params), "Params"),
            ],
        };
        let params = callback.params();
        if params.items.len() > supplied.len() {
            let expected: Vec<&str> = supplied.iter().map(|(_, ty)| *ty).collect();
            return self.fail(
                Code::Ty005,
                params.span,
                format!(
                    "a {} callback takes at most {} parameters ({})",
                    role.key(),
                    supplied.len(),
                    expected.join(", ")
                ),
                "",
            );
        }
        for (param, (binding, _)) in params.items.iter().zip(supplied) {
            let BindingPattern::BindingIdentifier(id) = &param.pattern else {
                return None;
            };
            if let Some(annotation) = &param.type_annotation {
                self.check_param_annotation(&annotation.type_annotation, &binding)?;
            }
            if let Some(symbol) = id.symbol_id.get() {
                self.env.insert(symbol, binding);
            }
        }
        let out = match role {
            Role::Field => Some(OutKind::Cell),
            Role::ParticleDraw => Some(OutKind::Draw),
            _ => None,
        };
        let ret = match role {
            Role::ParticleSpawn => Some(Ty::Record(state.cloned().unwrap_or_default())),
            Role::ParticleUpdate => Some(Ty::Nullable(Box::new(Ty::Record(
                state.cloned().unwrap_or_default(),
            )))),
            _ => None,
        };
        if let Some(annotation) = callback.return_type() {
            self.check_return_annotation(&annotation.type_annotation, role, out, ret.as_ref())?;
        }
        self.frames.push(Frame {
            ret,
            out,
            seen: None,
            name: name.to_owned(),
        });
        let body = self.function_body(callback);
        self.frames.pop();
        let body = body?;
        if !block_returns(&body) {
            return self.fail(
                Code::Ty008,
                callback.span(),
                format!("`{name}` does not return a value on every path"),
                "end every path with `return`",
            );
        }
        Some(body)
    }

    fn check_param_annotation(
        &mut self,
        ty: &'p TSType<'a>,
        binding: &Binding<'p, 'a>,
    ) -> Option<()> {
        let ann = self.annotation(ty)?;
        let ok = match (&ann, binding) {
            (Ann::Contexts(list), Binding::Context(context)) => list.contains(context),
            (Ann::Value(Ty::Record(record)), Binding::State(state)) => record.same_shape(state),
            (Ann::Value(value), Binding::Input(_, ty)) => value == ty,
            _ => false,
        };
        if ok {
            return Some(());
        }
        let expected = match binding {
            Binding::Context(context) => context.type_name().to_owned(),
            Binding::State(state) => Ty::Record(state.clone()).to_string(),
            Binding::Input(_, ty) => ty.to_string(),
            _ => "?".to_owned(),
        };
        self.fail(
            Code::Ty003,
            ty.span(),
            format!("this parameter receives `{expected}`"),
            "",
        )
    }

    fn check_return_annotation(
        &mut self,
        ty: &'p TSType<'a>,
        role: Role,
        out: Option<OutKind>,
        ret: Option<&Ty>,
    ) -> Option<()> {
        let ann = self.annotation(ty)?;
        let ok = match (&ann, out, ret) {
            (Ann::CellOut, Some(OutKind::Cell), _) | (Ann::DrawOut, Some(OutKind::Draw), _) => true,
            (Ann::Value(value), None, Some(expected)) => {
                value == expected || value.assignable_to(expected) && role == Role::ParticleUpdate
            }
            _ => false,
        };
        if ok {
            Some(())
        } else {
            let expected = role_result(role, None);
            self.fail(
                Code::Ty003,
                ty.span(),
                format!("a {} callback returns `{expected}`", role.key()),
                "",
            )
        }
    }

    fn function_body(&mut self, function: FnDef<'p, 'a>) -> Option<Block> {
        match function {
            FnDef::Function(function) => {
                let body = function.body.as_ref()?;
                self.block(&body.statements)
            }
            FnDef::Arrow(arrow) => match &arrow.body {
                ArrowFunctionBody::FunctionBody(body) => self.block(&body.statements),
                other => {
                    let expression = other.as_expression()?;
                    let value = self.return_value(expression)?;
                    let stmt = self.stmt_node(StmtKind::Return(Some(value)), expression.span())?;
                    Some(Block { stmts: vec![stmt] })
                }
            },
        }
    }

    // -----------------------------------------------------------------------------------------
    // Statements.

    fn block(&mut self, statements: &'p [Statement<'a>]) -> Option<Block> {
        // Function declarations are hoisted within their block.
        for statement in statements {
            if let Statement::FunctionDeclaration(function) = statement
                && let Some(id) = &function.id
                && let Some(symbol) = id.symbol_id.get()
            {
                self.env.insert(
                    symbol,
                    Binding::Function(FnDef::Function(function), id.name.to_string()),
                );
            }
        }
        let mut block = Block::default();
        let mut ok = true;
        for statement in statements {
            if self.cancelled() {
                return None;
            }
            match self.stmt(statement, &mut block) {
                Some(()) => {}
                None => ok = false,
            }
            if self.prog.as_ref().is_some_and(|prog| prog.overflowed) {
                return None;
            }
        }
        ok.then_some(block)
    }

    fn stmt(&mut self, statement: &'p Statement<'a>, out: &mut Block) -> Option<()> {
        match statement {
            Statement::EmptyStatement(_) | Statement::FunctionDeclaration(_) => Some(()),
            Statement::BlockStatement(block) => {
                let inner = self.block(&block.body)?;
                out.stmts.extend(inner.stmts);
                Some(())
            }
            Statement::VariableDeclaration(declaration) => self.declaration(declaration, out),
            Statement::ExpressionStatement(statement) => self.effect(&statement.expression, out),
            Statement::IfStatement(statement) => {
                let cond = self.condition(&statement.test)?;
                let then_block = self.sub_block(&statement.consequent);
                let else_block = match &statement.alternate {
                    Some(alternate) => self.sub_block(alternate),
                    None => Some(Block::default()),
                };
                let stmt = self.stmt_node(
                    StmtKind::If {
                        cond,
                        then_block: then_block?,
                        else_block: else_block?,
                    },
                    statement.span,
                )?;
                out.stmts.push(stmt);
                Some(())
            }
            Statement::ForStatement(statement) => self.for_loop(statement, out),
            Statement::ForOfStatement(statement) => self.for_of(statement, out),
            Statement::BreakStatement(statement) => {
                let stmt = self.stmt_node(StmtKind::Break, statement.span)?;
                out.stmts.push(stmt);
                Some(())
            }
            Statement::ContinueStatement(statement) => {
                let stmt = self.stmt_node(StmtKind::Continue, statement.span)?;
                out.stmts.push(stmt);
                Some(())
            }
            Statement::ReturnStatement(statement) => {
                let Some(argument) = &statement.argument else {
                    return self.fail(
                        Code::Ty008,
                        statement.span,
                        "`return` needs a value",
                        "programs and helpers always return a value",
                    );
                };
                let value = self.return_value(argument)?;
                let stmt = self.stmt_node(StmtKind::Return(Some(value)), statement.span)?;
                out.stmts.push(stmt);
                Some(())
            }
            Statement::TSTypeAliasDeclaration(alias) => self.fail(
                Code::Ty006,
                alias.span,
                "declare type aliases at module scope",
                "",
            ),
            Statement::TSInterfaceDeclaration(interface) => self.fail(
                Code::Ty006,
                interface.span,
                "declare interfaces at module scope",
                "",
            ),
            other => self.fail(
                Code::Ts013,
                other.span(),
                "this statement is not part of the authoring subset",
                "",
            ),
        }
    }

    fn sub_block(&mut self, statement: &'p Statement<'a>) -> Option<Block> {
        let mut block = Block::default();
        match statement {
            Statement::BlockStatement(inner) => return self.block(&inner.body),
            other => self.stmt(other, &mut block)?,
        }
        Some(block)
    }

    fn declaration(
        &mut self,
        declaration: &'p VariableDeclaration<'a>,
        out: &mut Block,
    ) -> Option<()> {
        let mutable = declaration.kind == VariableDeclarationKind::Let;
        let mut ok = true;
        for declarator in &declaration.declarations {
            if self.declarator(declarator, mutable, out).is_none() {
                ok = false;
            }
        }
        ok.then_some(())
    }

    fn declarator(
        &mut self,
        declarator: &'p VariableDeclarator<'a>,
        mutable: bool,
        out: &mut Block,
    ) -> Option<()> {
        let result = self.declarator_inner(declarator, mutable, out);
        if result.is_none()
            && let BindingPattern::BindingIdentifier(id) = &declarator.id
            && let Some(symbol) = id.symbol_id.get()
        {
            self.env.insert(symbol, Binding::Poisoned);
        }
        result
    }

    fn declarator_inner(
        &mut self,
        declarator: &'p VariableDeclarator<'a>,
        mutable: bool,
        out: &mut Block,
    ) -> Option<()> {
        let BindingPattern::BindingIdentifier(id) = &declarator.id else {
            return None;
        };
        let symbol = id.symbol_id.get()?;
        let name = id.name.to_string();
        let Some(init) = &declarator.init else {
            return self.fail(
                Code::Ts013,
                declarator.span,
                "a declaration needs a value",
                "",
            );
        };
        if !mutable {
            match init.without_parentheses() {
                Expression::ArrowFunctionExpression(arrow) => {
                    self.env
                        .insert(symbol, Binding::Function(FnDef::Arrow(arrow), name));
                    return Some(());
                }
                Expression::FunctionExpression(function) => {
                    self.env
                        .insert(symbol, Binding::Function(FnDef::Function(function), name));
                    return Some(());
                }
                _ => {}
            }
        }
        let expected = match &declarator.type_annotation {
            Some(annotation) => Some(self.value_annotation_at(&annotation.type_annotation, 0)?),
            None => None,
        };
        if !mutable && expected.is_none() && is_int_literal(init) {
            self.env.insert(symbol, Binding::Literal(init));
            if let Some(value) = self.const_int_quiet(init) {
                self.local_ints.insert(symbol, value);
            }
            return Some(());
        }
        if !mutable && expected.is_none() {
            // `const ptr = ctx.pointer` aliases a context: no runtime value.
            if let Some(thing) = self.peek_context(init) {
                self.env.insert(symbol, thing);
                return Some(());
            }
        }
        let value = self.value(init, expected.as_ref())?;
        let value = match &expected {
            Some(expected) => self.coerce(value, expected, init.span())?,
            None => value,
        };
        if matches!(value.ty, Ty::Null | Ty::Nullable(_)) {
            return self.fail(
                Code::Ty003,
                init.span(),
                "`null` can only be returned from a particle update",
                "",
            );
        }
        if !mutable && let Some(constant) = self.const_int_quiet(init) {
            self.local_ints.insert(symbol, constant);
        }
        let local = self.new_local(&name, value.ty.clone(), mutable, id.span)?;
        self.env.insert(symbol, Binding::Local(local));
        let stmt = self.stmt_node(StmtKind::Let { local, init: value }, declarator.span)?;
        out.stmts.push(stmt);
        Some(())
    }

    /// If `expression` denotes a context object (`ctx.pointer`, `p`), its binding.
    fn peek_context(&mut self, expression: &'p Expression<'a>) -> Option<Binding<'p, 'a>> {
        match expression.without_parentheses() {
            Expression::Identifier(ident) => match self.env.get(&resolve(self.semantic, ident)?)? {
                Binding::Context(context) => Some(Binding::Context(*context)),
                Binding::State(state) => Some(Binding::State(state.clone())),
                _ => None,
            },
            Expression::StaticMemberExpression(member) => {
                let Binding::Context(owner) = self.peek_context(&member.object)? else {
                    return None;
                };
                match sdk_surface::member(owner, member.property.name.as_str())?.value {
                    MemberValue::Context(context) => Some(Binding::Context(context)),
                    MemberValue::Input(..) => None,
                }
            }
            _ => None,
        }
    }

    fn effect(&mut self, expression: &'p Expression<'a>, out: &mut Block) -> Option<()> {
        match expression.without_parentheses() {
            Expression::AssignmentExpression(assignment) => {
                let (place, place_ty, place_expr) = self.place(&assignment.left)?;
                let value = match assignment.operator {
                    AssignmentOperator::Assign => {
                        let value = self.value(&assignment.right, Some(&place_ty))?;
                        self.coerce(value, &place_ty, assignment.right.span())?
                    }
                    operator => {
                        let op = match operator {
                            AssignmentOperator::Addition => BinaryOp::Add,
                            AssignmentOperator::Subtraction => BinaryOp::Sub,
                            AssignmentOperator::Multiplication => BinaryOp::Mul,
                            AssignmentOperator::Division => BinaryOp::Div,
                            AssignmentOperator::Remainder => BinaryOp::Rem,
                            _ => return None,
                        };
                        let right = self.value(&assignment.right, Some(&place_ty))?;
                        let combined = self.arith(op, place_expr, right, assignment.span)?;
                        self.coerce(combined, &place_ty, assignment.span)?
                    }
                };
                let stmt = self.stmt_node(StmtKind::Assign { place, value }, assignment.span)?;
                out.stmts.push(stmt);
                Some(())
            }
            Expression::UpdateExpression(update) => {
                let SimpleAssignmentTarget::AssignmentTargetIdentifier(ident) = &update.argument
                else {
                    return None;
                };
                let (place, ty, current) = self.place_ident(ident, update.span)?;
                let one = match ty {
                    Ty::Int => self.mk(ExprKind::Const(Const::Int(1)), Ty::Int, update.span)?,
                    Ty::Number => self.mk(
                        ExprKind::Const(Const::Number(numeric::Q16_SCALE as i32)),
                        Ty::Number,
                        update.span,
                    )?,
                    other => {
                        return self.fail(
                            Code::Ty003,
                            update.span,
                            format!("`++`/`--` need a number or int, found `{other}`"),
                            "",
                        );
                    }
                };
                let op = if update.operator == UpdateOperator::Increment {
                    BinaryOp::Add
                } else {
                    BinaryOp::Sub
                };
                let value = self.mk(
                    ExprKind::Binary(op, Box::new(current), Box::new(one)),
                    ty,
                    update.span,
                )?;
                let stmt = self.stmt_node(StmtKind::Assign { place, value }, update.span)?;
                out.stmts.push(stmt);
                Some(())
            }
            other => self.fail(
                Code::Ts013,
                other.span(),
                "this expression statement has no effect",
                "",
            ),
        }
    }

    /// An assignment target: the place, its type and an expression reading its current value.
    fn place(&mut self, target: &'p AssignmentTarget<'a>) -> Option<(Place, Ty, Expr)> {
        match target {
            AssignmentTarget::AssignmentTargetIdentifier(ident) => {
                self.place_ident(ident, ident.span)
            }
            AssignmentTarget::StaticMemberExpression(member) => {
                let (mut place, ty, current) = self.place_expr(&member.object)?;
                let (index, field_ty) =
                    self.field_of(&ty, member.property.name.as_str(), member.property.span)?;
                place.path.push(index);
                let read = self.mk(
                    ExprKind::Field(Box::new(current), index),
                    field_ty.clone(),
                    member.span,
                )?;
                Some((place, field_ty, read))
            }
            AssignmentTarget::ComputedMemberExpression(member) => {
                let (mut place, ty, current) = self.place_expr(&member.object)?;
                let index = self.constant_index(&member.expression, &ty)?;
                let field_ty = element_type(&ty, index)?;
                place.path.push(index);
                let read = self.mk(
                    ExprKind::Field(Box::new(current), index),
                    field_ty.clone(),
                    member.span,
                )?;
                Some((place, field_ty, read))
            }
            other => self.fail(
                Code::Ts013,
                other.span(),
                "only variables and their fields can be assigned",
                "",
            ),
        }
    }

    fn place_expr(&mut self, expression: &'p Expression<'a>) -> Option<(Place, Ty, Expr)> {
        match expression.without_parentheses() {
            Expression::Identifier(ident) => self.place_ident(ident, ident.span),
            Expression::StaticMemberExpression(member) => {
                let (mut place, ty, current) = self.place_expr(&member.object)?;
                let (index, field_ty) =
                    self.field_of(&ty, member.property.name.as_str(), member.property.span)?;
                place.path.push(index);
                let read = self.mk(
                    ExprKind::Field(Box::new(current), index),
                    field_ty.clone(),
                    member.span,
                )?;
                Some((place, field_ty, read))
            }
            Expression::ComputedMemberExpression(member) => {
                let (mut place, ty, current) = self.place_expr(&member.object)?;
                let index = self.constant_index(&member.expression, &ty)?;
                let field_ty = element_type(&ty, index)?;
                place.path.push(index);
                let read = self.mk(
                    ExprKind::Field(Box::new(current), index),
                    field_ty.clone(),
                    member.span,
                )?;
                Some((place, field_ty, read))
            }
            other => self.fail(
                Code::Ts013,
                other.span(),
                "only variables and their fields can be assigned",
                "",
            ),
        }
    }

    fn place_ident(
        &mut self,
        ident: &'p IdentifierReference<'a>,
        at: oxc_span::Span,
    ) -> Option<(Place, Ty, Expr)> {
        let name = ident.name.as_str();
        let binding =
            resolve(self.semantic, ident).and_then(|symbol| self.env.get(&symbol).cloned());
        if let Some(Binding::Poisoned) = binding {
            return None;
        }
        let Some(Binding::Local(local)) = binding else {
            return self.fail(
                Code::Ty003,
                at,
                format!("`{name}` cannot be assigned"),
                "only `let` variables of this function can change",
            );
        };
        let (ty, mutable) = {
            let prog = self.prog.as_ref()?;
            let info = prog.locals.get(local as usize)?;
            (info.ty.clone(), info.mutable)
        };
        if self
            .prog
            .as_ref()
            .is_some_and(|prog| prog.counters.contains(&local))
        {
            return self.fail(
                Code::Ts005,
                at,
                format!("the loop counter `{name}` cannot be changed in the loop body"),
                "the trip count must stay a compile-time constant; use `break` or `continue`",
            );
        }
        if !mutable {
            return self.fail(
                Code::Ty003,
                at,
                format!("`{name}` is a constant"),
                "declare it with `let`",
            );
        }
        let read = self.mk(ExprKind::Local(local), ty.clone(), ident.span)?;
        Some((
            Place {
                local,
                path: Vec::new(),
            },
            ty,
            read,
        ))
    }

    fn condition(&mut self, test: &'p Expression<'a>) -> Option<Expr> {
        let cond = self.value(test, Some(&Ty::Bool))?;
        if cond.ty != Ty::Bool {
            return self.fail(
                Code::Ty003,
                test.span(),
                format!("conditions must be `boolean`, found `{}`", cond.ty),
                "compare explicitly, for example `x != 0`",
            );
        }
        Some(cond)
    }

    // -----------------------------------------------------------------------------------------
    // Loops (SDK-TS005).

    fn for_loop(&mut self, statement: &'p ForStatement<'a>, out: &mut Block) -> Option<()> {
        let shape_help = "write `for (let i = start; i < N; i++)` with a constant `N`, or `for (const i of range(N))`";
        let Some(ForStatementInit::VariableDeclaration(init)) = &statement.init else {
            return self.fail(
                Code::Ts005,
                statement.span,
                "a `for` loop must declare its counter",
                shape_help,
            );
        };
        let [declarator] = init.declarations.as_slice() else {
            return self.fail(
                Code::Ts005,
                init.span,
                "a `for` loop declares exactly one counter",
                shape_help,
            );
        };
        let BindingPattern::BindingIdentifier(counter_id) = &declarator.id else {
            return None;
        };
        let counter_symbol = counter_id.symbol_id.get()?;
        let Some(start_expr) = &declarator.init else {
            return self.fail(
                Code::Ts005,
                declarator.span,
                "the loop counter needs a start value",
                shape_help,
            );
        };
        let start = self.const_int(start_expr, "the loop start")?;
        let Ok(start) = i32::try_from(start) else {
            return self.fail(
                Code::Ty002,
                start_expr.span(),
                "the loop start is outside the `int` range",
                "",
            );
        };
        let Some(test) = &statement.test else {
            return self.fail(
                Code::Ts005,
                statement.span,
                "a `for` loop needs a bound",
                shape_help,
            );
        };
        let Expression::BinaryExpression(compare) = test.without_parentheses() else {
            return self.fail(
                Code::Ts005,
                test.span(),
                "the loop test must be `i < N` or `i <= N`",
                shape_help,
            );
        };
        let inclusive = match compare.operator {
            BinaryOperator::LessThan => false,
            BinaryOperator::LessEqualThan => true,
            _ => {
                return self.fail(
                    Code::Ts005,
                    compare.span,
                    "the loop test must be `i < N` or `i <= N`",
                    shape_help,
                );
            }
        };
        if !matches!(compare.left.without_parentheses(), Expression::Identifier(ident) if resolve(self.semantic, ident) == Some(counter_symbol))
        {
            return self.fail(
                Code::Ts005,
                compare.left.span(),
                "the loop test must compare the counter",
                shape_help,
            );
        }
        let update_ok = match statement
            .update
            .as_ref()
            .map(Expression::without_parentheses)
        {
            Some(Expression::UpdateExpression(update)) => {
                update.operator == UpdateOperator::Increment
                    && matches!(&update.argument, SimpleAssignmentTarget::AssignmentTargetIdentifier(ident) if resolve(self.semantic, ident) == Some(counter_symbol))
            }
            Some(Expression::AssignmentExpression(assignment)) => {
                assignment.operator == AssignmentOperator::Addition
                    && matches!(&assignment.left, AssignmentTarget::AssignmentTargetIdentifier(ident) if resolve(self.semantic, ident) == Some(counter_symbol))
                    && self.const_int_quiet(&assignment.right) == Some(1)
            }
            _ => false,
        };
        if !update_ok {
            let at = statement
                .update
                .as_ref()
                .map_or(statement.span, GetSpan::span);
            return self.fail(
                Code::Ts005,
                at,
                "the loop must step its counter by one (`i++`)",
                shape_help,
            );
        }
        let (end, limit) = self.loop_bound(&compare.right)?;
        let end = if inclusive { end.checked_add(1)? } else { end };
        let trip = end.saturating_sub(i64::from(start)).max(0);
        let limit = limit.map(|bound| LoopLimit { bound, inclusive });
        self.emit_loop(
            counter_id,
            counter_symbol,
            start,
            trip,
            limit,
            &statement.body,
            statement.span,
            compare.right.span(),
            out,
        )
    }

    fn for_of(&mut self, statement: &'p ForOfStatement<'a>, out: &mut Block) -> Option<()> {
        let ForStatementLeft::VariableDeclaration(left) = &statement.left else {
            return None;
        };
        let [declarator] = left.declarations.as_slice() else {
            return self.fail(
                Code::Ts005,
                left.span,
                "a `for...of` loop declares exactly one variable",
                "",
            );
        };
        let BindingPattern::BindingIdentifier(counter_id) = &declarator.id else {
            return None;
        };
        let counter_symbol = counter_id.symbol_id.get()?;
        let Expression::CallExpression(call) = statement.right.without_parentheses() else {
            return None;
        };
        let [argument] = call.arguments.as_slice() else {
            return self.fail(
                Code::Ty005,
                call.span,
                "`range` takes exactly one argument",
                "write `range(n)`",
            );
        };
        let argument = argument.as_expression()?;
        let (end, limit) = self.loop_bound(argument)?;
        let trip = end.max(0);
        let limit = limit.map(|bound| LoopLimit {
            bound,
            inclusive: false,
        });
        self.emit_loop(
            counter_id,
            counter_symbol,
            0,
            trip,
            limit,
            &statement.body,
            statement.span,
            argument.span(),
            out,
        )
    }

    /// Folds a loop bound: an integer constant, or an `int` parameter's declared maximum (the
    /// parameter then also stops the loop at run time).
    fn loop_bound(&mut self, bound: &'p Expression<'a>) -> Option<(i64, Option<Expr>)> {
        if let Some(value) = self.const_int_quiet(bound) {
            return Some((value, None));
        }
        if let Some((name, at)) = self.param_member(bound) {
            let Some(info) = self.params.get(&name).cloned() else {
                return self.fail(
                    Code::Ty004,
                    at,
                    format!("there is no parameter `{name}`"),
                    "",
                );
            };
            let Some(max) = info.int_max else {
                return self.fail(
                    Code::Ts005,
                    at,
                    format!(
                        "loop bound `p.{name}` is not an `int` parameter with a declared maximum"
                    ),
                    "bound loops with `param.int({ min, max })`, a constant or `range(n)`",
                );
            };
            if let Some(prog) = self.prog.as_mut() {
                prog.param_reads.insert(name.clone());
            }
            let ident = Ident::new(&name)?;
            let expr = self.mk(ExprKind::Param(ident), Ty::Int, at)?;
            return Some((i64::from(max), Some(expr)));
        }
        let diagnostic = self.err(
            Code::Ts005,
            bound.span(),
            "loop bound is not a compile-time constant",
        );
        diagnostic.primary.message = describe_bound(bound);
        diagnostic.help = Some("declare a maximum (`param.int({ max: 64 })`) and loop to it, or loop to `range(64)` with `if (i >= n) break`".to_owned());
        None
    }

    /// `p.name` where `p` is bound to the parameters context.
    fn param_member(&self, expression: &'p Expression<'a>) -> Option<(String, oxc_span::Span)> {
        let Expression::StaticMemberExpression(member) = expression.without_parentheses() else {
            return None;
        };
        let Expression::Identifier(object) = member.object.without_parentheses() else {
            return None;
        };
        match self.env.get(&resolve(self.semantic, object)?)? {
            Binding::Context(Context::Params) => {
                Some((member.property.name.to_string(), member.span))
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_loop(
        &mut self,
        counter_id: &'p BindingIdentifier<'a>,
        counter_symbol: SymbolId,
        start: i32,
        trip: i64,
        limit: Option<LoopLimit>,
        body: &'p Statement<'a>,
        at: oxc_span::Span,
        bound_at: oxc_span::Span,
        out: &mut Block,
    ) -> Option<()> {
        let max_trip = i64::from(MAX_TRIP_PRODUCT);
        if trip > max_trip {
            let diagnostic = self.err(
                Code::Ts005,
                bound_at,
                format!("the loop runs {trip} times; the limit is {MAX_TRIP_PRODUCT}"),
            );
            diagnostic.primary.message = "trip count over the limit".to_owned();
            diagnostic.help = Some(
                "reduce the bound; per-cell and per-particle work is bounded statically".to_owned(),
            );
            return None;
        }
        let trip = trip as u32;
        let span = self.sp(at);
        let (nesting, product, outer) = {
            let prog = self.prog.as_ref()?;
            let product = prog
                .loops
                .iter()
                .try_fold(trip.max(1), |acc, (t, _)| acc.checked_mul((*t).max(1)));
            (prog.loops.len() + 1, product, prog.loops.clone())
        };
        if nesting > MAX_LOOP_NESTING {
            let mut diagnostic = Diagnostic::error(
                Code::Ts005,
                span,
                format!("loops nest {nesting} deep; the limit is {MAX_LOOP_NESTING}"),
            )
            .with_help("flatten the loops or move work out of them");
            for (_, outer_span) in &outer {
                diagnostic = diagnostic.with_secondary(*outer_span, "enclosing loop");
            }
            self.diags.push(diagnostic);
            return None;
        }
        let product = match product {
            Some(product) if product <= MAX_TRIP_PRODUCT => product,
            _ => {
                let mut diagnostic = Diagnostic::error(
                    Code::Ts005,
                    span,
                    format!("nested loops run more than {MAX_TRIP_PRODUCT} iterations in total"),
                )
                .with_label("innermost loop")
                .with_help("the product of nested trip counts is limited; reduce the bounds");
                for (outer_trip, outer_span) in &outer {
                    diagnostic = diagnostic.with_secondary(
                        *outer_span,
                        format!("enclosing loop runs {outer_trip} times"),
                    );
                }
                self.diags.push(diagnostic);
                return None;
            }
        };
        let counter = self.new_local(counter_id.name.as_str(), Ty::Int, false, counter_id.span)?;
        self.env.insert(counter_symbol, Binding::Local(counter));
        {
            let prog = self.prog.as_mut()?;
            prog.loops.push((trip, span));
            prog.counters.insert(counter);
            prog.max_nesting = prog.max_nesting.max(nesting as u32);
            prog.max_product = prog.max_product.max(product);
        }
        let body = self.sub_block(body);
        if let Some(prog) = self.prog.as_mut() {
            prog.loops.pop();
            prog.counters.remove(&counter);
        }
        let stmt = self.stmt_node(
            StmtKind::Loop {
                counter,
                start,
                trip,
                limit,
                body: body?,
            },
            at,
        )?;
        out.stmts.push(stmt);
        Some(())
    }

    // -----------------------------------------------------------------------------------------
    // Returns.

    fn return_value(&mut self, argument: &'p Expression<'a>) -> Option<Expr> {
        let frame = self.frames.last()?;
        let (ret, out) = (frame.ret.clone(), frame.out);
        if let Some(kind) = out {
            return self.out_record(argument, kind);
        }
        if let Expression::NullLiteral(literal) = argument.without_parentheses() {
            return match &ret {
                Some(Ty::Nullable(_)) => self.mk(ExprKind::Null, Ty::Null, literal.span),
                _ => self.fail(
                    Code::Ty003,
                    literal.span,
                    "`null` can only be returned from a particle update",
                    "",
                ),
            };
        }
        let expected = ret;
        let value = self.value(argument, expected.as_ref())?;
        let value = match &expected {
            Some(expected) => self.coerce(value, expected, argument.span())?,
            None => value,
        };
        let frame = self.frames.last_mut()?;
        match &frame.seen {
            None => frame.seen = Some(value.ty.clone()),
            Some(seen) if value.ty.assignable_to(seen) => {
                let seen = seen.clone();
                return self.conform(value, &seen);
            }
            Some(seen) => {
                let message = format!(
                    "`{}` returns `{seen}` on one path and `{}` on another",
                    frame.name, value.ty
                );
                return self.fail(
                    Code::Ty003,
                    argument.span(),
                    message,
                    "annotate the return type",
                );
            }
        }
        Some(value)
    }

    /// The output record of a field or draw program.
    fn out_record(&mut self, argument: &'p Expression<'a>, kind: OutKind) -> Option<Expr> {
        let allowed = out_fields(kind);
        let value = match argument.without_parentheses() {
            Expression::ObjectExpression(object) => {
                let hint = RecordTy {
                    fields: allowed
                        .iter()
                        .map(|(name, ty)| ((*name).to_owned(), ty.clone()))
                        .collect(),
                };
                self.object(object, Some(&hint))?
            }
            other => self.value(other, None)?,
        };
        let Ty::Record(record) = &value.ty else {
            return self.fail(
                Code::Ty003,
                argument.span(),
                format!(
                    "a {} program returns a record of outputs, found `{}`",
                    if kind == OutKind::Cell {
                        "field"
                    } else {
                        "draw"
                    },
                    value.ty
                ),
                "",
            );
        };
        for (name, ty) in &record.fields {
            match allowed.iter().find(|(allowed, _)| allowed == name) {
                Some((_, expected)) if ty == expected || (*name == "glyph" && *ty == Ty::Int) => {}
                Some((_, expected)) => {
                    return self.fail(
                        Code::Ty003,
                        argument.span(),
                        format!("output `{name}` must be `{expected}`, found `{ty}`"),
                        "",
                    );
                }
                None => {
                    let names: Vec<&str> = allowed.iter().map(|(name, _)| *name).collect();
                    let diagnostic = self.err(
                        Code::Ty004,
                        argument.span(),
                        format!("`{name}` is not an output"),
                    );
                    diagnostic.help = Some(format!("outputs are {}", names.join(", ")));
                    return None;
                }
            }
        }
        if kind == OutKind::Draw && record.field("pos").is_none() {
            return self.fail(
                Code::Ty003,
                argument.span(),
                "a draw program must return `pos`",
                "return `{ pos: vec2(x, y), ... }`",
            );
        }
        Some(value)
    }

    // -----------------------------------------------------------------------------------------
    // Expressions.

    /// Lowers an expression to a runtime value. `expected` steers untyped numeric literals.
    pub(super) fn value(
        &mut self,
        expression: &'p Expression<'a>,
        expected: Option<&Ty>,
    ) -> Option<Expr> {
        match self.thing(expression, expected)? {
            Thing::Value(value) => Some(value),
            Thing::Context(context) => self.fail(
                Code::Ty003,
                expression.span(),
                format!("`{}` is a context object, not a value", context.type_name()),
                "read one of its members",
            ),
            Thing::State(record) => self.mk(ExprKind::State, Ty::Record(record), expression.span()),
            Thing::Sdk(path) => {
                if sdk_surface::NAMESPACES.contains(&path.as_str()) {
                    self.fail(
                        Code::Ty003,
                        expression.span(),
                        format!("`{path}` is a namespace, not a value"),
                        "",
                    )
                } else if sdk_surface::declaration(&path).is_some() || path == "param" {
                    self.fail(Code::Ty003, expression.span(), format!("`{path}` is a declaration builder; it can only be used in the scene declaration"), "")
                } else {
                    self.fail(
                        Code::Ts010,
                        expression.span(),
                        format!("`{path}` is a function; functions are not values"),
                        "call it",
                    )
                }
            }
            Thing::Method(owner, method) => self.fail(
                Code::Ts010,
                expression.span(),
                format!(
                    "`{}.{}` is a method; functions are not values",
                    owner.type_name(),
                    method.name
                ),
                "call it",
            ),
            Thing::Function(_, name) => self.fail(
                Code::Ts010,
                expression.span(),
                format!("`{name}` is a function; functions are not values"),
                "call it",
            ),
        }
    }

    fn thing(
        &mut self,
        expression: &'p Expression<'a>,
        expected: Option<&Ty>,
    ) -> Option<Thing<'p, 'a>> {
        if self.cancelled() {
            return None;
        }
        match expression {
            Expression::ParenthesizedExpression(inner) => self.thing(&inner.expression, expected),
            Expression::TSSatisfiesExpression(node) => self.thing(&node.expression, expected),
            Expression::TSAsExpression(node) => self.thing(&node.expression, expected),
            Expression::NumericLiteral(literal) => self.number(literal, false, expected).map(Thing::Value),
            Expression::BooleanLiteral(literal) => self.mk(ExprKind::Const(Const::Bool(literal.value)), Ty::Bool, literal.span).map(Thing::Value),
            Expression::NullLiteral(literal) => match expected {
                Some(Ty::Nullable(_)) => self.mk(ExprKind::Null, Ty::Null, literal.span).map(Thing::Value),
                _ => self.fail(Code::Ty003, literal.span, "`null` can only be returned from a particle update", ""),
            },
            Expression::StringLiteral(literal) => self.fail(
                Code::Ts011,
                literal.span,
                "strings are not values in programs",
                "strings appear only as ids, labels, CSS property names (`css.number(\"--x\")`) and colour literals (`color.hex(\"#ffffff\")`)",
            ),
            Expression::TemplateLiteral(template) => self.fail(Code::Ts011, template.span, "strings are not values in programs", ""),
            Expression::Identifier(ident) => self.identifier(ident, expected),
            Expression::UnaryExpression(unary) => self.unary(unary, expected).map(Thing::Value),
            Expression::BinaryExpression(binary) => self.binary(binary, expected).map(Thing::Value),
            Expression::LogicalExpression(logical) => {
                let op = match logical.operator {
                    LogicalOperator::And => BinaryOp::And,
                    LogicalOperator::Or => BinaryOp::Or,
                    LogicalOperator::Coalesce => return None,
                };
                let left = self.value(&logical.left, Some(&Ty::Bool))?;
                let right = self.value(&logical.right, Some(&Ty::Bool))?;
                if left.ty != Ty::Bool || right.ty != Ty::Bool {
                    let found = if left.ty != Ty::Bool { &left.ty } else { &right.ty };
                    return self.fail(Code::Ty003, logical.span, format!("`{}` needs `boolean` operands, found `{found}`", op.symbol()), "compare explicitly");
                }
                self.mk(ExprKind::Binary(op, Box::new(left), Box::new(right)), Ty::Bool, logical.span).map(Thing::Value)
            }
            Expression::ConditionalExpression(conditional) => {
                let cond = self.condition(&conditional.test)?;
                let (then_value, else_value) = self.unify_pair(&conditional.consequent, &conditional.alternate, expected)?;
                let joined = match (&then_value.ty, &else_value.ty) {
                    (Ty::Null, Ty::Record(_)) => Some(Ty::Nullable(Box::new(else_value.ty.clone()))),
                    (Ty::Record(_), Ty::Null) => Some(Ty::Nullable(Box::new(then_value.ty.clone()))),
                    (Ty::Null, Ty::Nullable(_)) => Some(else_value.ty.clone()),
                    (Ty::Nullable(_), Ty::Null) => Some(then_value.ty.clone()),
                    (a, b) if b.assignable_to(a) => Some(a.clone()),
                    (Ty::Nullable(inner), b) if b.assignable_to(inner) => Some(then_value.ty.clone()),
                    (a, Ty::Nullable(inner)) if a.assignable_to(inner) => Some(else_value.ty.clone()),
                    _ => None,
                };
                let Some(joined) = joined else {
                    return self.fail(
                        Code::Ty003,
                        conditional.span,
                        format!("the branches have different types: `{}` and `{}`", then_value.ty, else_value.ty),
                        "",
                    );
                };
                // Prefer the expected type's field order when it fits.
                let ty = match expected {
                    Some(expected) if joined.assignable_to(expected) => match (expected, &joined) {
                        (Ty::Nullable(_), Ty::Nullable(_)) | (Ty::Record(_), Ty::Record(_)) | (Ty::Tuple(_), Ty::Tuple(_)) => expected.clone(),
                        (Ty::Nullable(inner), _) if !matches!(joined, Ty::Null) => (**inner).clone(),
                        _ => joined,
                    },
                    _ => joined,
                };
                let then_value = self.conform(then_value, &ty)?;
                let else_value = self.conform(else_value, &ty)?;
                self.mk(ExprKind::Cond(Box::new(cond), Box::new(then_value), Box::new(else_value)), ty, conditional.span).map(Thing::Value)
            }
            Expression::ObjectExpression(object) => {
                let hint = match expected {
                    Some(Ty::Record(record)) => Some(record),
                    Some(Ty::Nullable(inner)) => match inner.as_ref() {
                        Ty::Record(record) => Some(record),
                        _ => None,
                    },
                    _ => None,
                };
                self.object(object, hint).map(Thing::Value)
            }
            Expression::ArrayExpression(array) => {
                let hint = match expected {
                    Some(Ty::Tuple(elements)) => Some(elements.as_slice()),
                    _ => None,
                };
                self.tuple(array, hint).map(Thing::Value)
            }
            Expression::StaticMemberExpression(member) => {
                let object = self.thing(&member.object, None)?;
                self.member(object, member.property.name.as_str(), member.property.span, member.span)
            }
            Expression::ComputedMemberExpression(member) => self.computed_member(member),
            Expression::CallExpression(call) => self.call(call, expected).map(Thing::Value),
            other => self.fail(Code::Ts013, other.span(), "this expression is not part of the authoring subset", ""),
        }
    }

    fn number(
        &mut self,
        literal: &'p NumericLiteral<'a>,
        negate: bool,
        expected: Option<&Ty>,
    ) -> Option<Expr> {
        let raw = literal
            .raw
            .as_ref()
            .map_or_else(|| literal.value.to_string(), |raw| raw.as_str().to_owned());
        let Ok(parsed) = parse_literal(&raw) else {
            return self.fail(
                Code::Ty002,
                literal.span,
                format!("`{raw}` is not a supported numeric literal"),
                "",
            );
        };
        let sign = if negate { -1 } else { 1 };
        let at = literal.span;
        if expected == Some(&Ty::Int) {
            if !parsed.integral {
                return self.fail(
                    Code::Ty001,
                    at,
                    format!("`{raw}` is not an integer, but an `int` is expected here"),
                    "use an integer literal, or convert with `int(...)`",
                );
            }
            let value = parsed
                .int
                .map(|v| v * sign)
                .and_then(|v| i32::try_from(v).ok());
            let Some(value) = value else {
                return self.fail(
                    Code::Ty002,
                    at,
                    format!("`{raw}` is outside the `int` range"),
                    "",
                );
            };
            return self.mk(ExprKind::Const(Const::Int(value)), Ty::Int, at);
        }
        let value = parsed.q16.map(|v| v * sign).and_then(numeric::q16_in_range);
        let Some(value) = value else {
            return self.fail(
                Code::Ty002,
                at,
                format!(
                    "`{}{raw}` is outside the Q16.16 `number` range (about -32768 to 32767.99998)",
                    if negate { "-" } else { "" }
                ),
                "use an `int` for large counts, or scale the value down",
            );
        };
        self.mk(ExprKind::Const(Const::Number(value)), Ty::Number, at)
    }

    fn identifier(
        &mut self,
        ident: &'p IdentifierReference<'a>,
        expected: Option<&Ty>,
    ) -> Option<Thing<'p, 'a>> {
        let name = ident.name.as_str();
        let Some(symbol) = resolve(self.semantic, ident) else {
            return self.fail(Code::Ty004, ident.span, format!("cannot find `{name}`"), "");
        };
        if let Some(binding) = self.env.get(&symbol).cloned() {
            return match binding {
                Binding::Local(local) => {
                    let ty = self.local_ty(local)?.clone();
                    self.mk(ExprKind::Local(local), ty, ident.span)
                        .map(Thing::Value)
                }
                Binding::Input(kind, ty) => self.mk(kind, ty, ident.span).map(Thing::Value),
                Binding::Context(context) => Some(Thing::Context(context)),
                Binding::State(record) => Some(Thing::State(record)),
                Binding::Function(def, name) => Some(Thing::Function(def, name)),
                Binding::Poisoned => None,
                Binding::Literal(init) => {
                    let value = self.value(init, expected)?;
                    Some(Thing::Value(Expr {
                        span: self.sp(ident.span),
                        ..value
                    }))
                }
            };
        }
        if let Some(export) = self.checked.imports.get(&symbol) {
            return Some(Thing::Sdk(export.clone()));
        }
        if let Some((def, name)) = self.module_functions.get(&symbol).cloned() {
            return Some(Thing::Function(def, name));
        }
        if let Some(declarator) = self.module_consts.get(&symbol).copied() {
            return self.module_const(symbol, declarator, ident, expected);
        }
        // A local declared later in its block (temporal dead zone), or a type-only name.
        self.fail(
            Code::Ty004,
            ident.span,
            format!("`{name}` is not defined at this point"),
            "declare values before using them",
        )
    }

    fn module_const(
        &mut self,
        symbol: SymbolId,
        declarator: &'p VariableDeclarator<'a>,
        ident: &'p IdentifierReference<'a>,
        expected: Option<&Ty>,
    ) -> Option<Thing<'p, 'a>> {
        let name = ident.name.as_str();
        let Some(init) = &declarator.init else {
            return None;
        };
        if self.resolving_consts.contains(&symbol) {
            return self.fail(
                Code::Ty007,
                ident.span,
                format!("`{name}` is defined in terms of itself"),
                "",
            );
        }
        if self.resolving_consts.len() > 64 {
            return self.fail(
                Code::Ts012,
                ident.span,
                "module constants refer to each other too deeply",
                "",
            );
        }
        if is_declaration_call(init, self) {
            return self.fail(
                Code::Ty003,
                ident.span,
                format!("`{name}` holds declarations, not values"),
                "read parameters through the callback's `p` argument, for example `p.speed`",
            );
        }
        let annotated = match &declarator.type_annotation {
            Some(annotation) => Some(self.value_annotation_at(&annotation.type_annotation, 0)?),
            None => None,
        };
        let expected = annotated.as_ref().or(expected);
        self.resolving_consts.push(symbol);
        let value = self.value(init, expected);
        self.resolving_consts.pop();
        let mut value = value?;
        if let Some(annotated) = &annotated {
            value = self.coerce(value, annotated, init.span())?;
        }
        value.span = self.sp(ident.span);
        Some(Thing::Value(value))
    }

    fn unary(&mut self, unary: &'p UnaryExpression<'a>, expected: Option<&Ty>) -> Option<Expr> {
        match unary.operator {
            UnaryOperator::UnaryNegation => {
                if let Expression::NumericLiteral(literal) = unary.argument.without_parentheses() {
                    let value = self.number(literal, true, expected)?;
                    return Some(Expr {
                        span: self.sp(unary.span),
                        ..value
                    });
                }
                let operand = self.value(&unary.argument, expected)?;
                if !(operand.ty.is_numeric() || operand.ty.is_vector()) {
                    return self.fail(
                        Code::Ty003,
                        unary.span,
                        format!("`-` needs a number, int or vector, found `{}`", operand.ty),
                        "",
                    );
                }
                let ty = operand.ty.clone();
                self.mk(
                    ExprKind::Unary(UnaryOp::Neg, Box::new(operand)),
                    ty,
                    unary.span,
                )
            }
            UnaryOperator::LogicalNot => {
                let operand = self.value(&unary.argument, Some(&Ty::Bool))?;
                if operand.ty != Ty::Bool {
                    return self.fail(
                        Code::Ty003,
                        unary.span,
                        format!("`!` needs a `boolean`, found `{}`", operand.ty),
                        "compare explicitly",
                    );
                }
                self.mk(
                    ExprKind::Unary(UnaryOp::Not, Box::new(operand)),
                    Ty::Bool,
                    unary.span,
                )
            }
            _ => None,
        }
    }

    /// Lowers two operands so an untyped integer literal on one side takes the other side's
    /// type (`c.col + 1` is `int`, `x * 2` is `number`).
    fn unify_pair(
        &mut self,
        left: &'p Expression<'a>,
        right: &'p Expression<'a>,
        expected: Option<&Ty>,
    ) -> Option<(Expr, Expr)> {
        let left_literal = is_int_literal_or_const(left, self);
        let right_literal = is_int_literal_or_const(right, self);
        let numeric_expected = expected.filter(|ty| ty.is_numeric());
        if left_literal && !right_literal {
            let r = self.value(right, numeric_expected)?;
            let hint =
                r.ty.is_numeric()
                    .then(|| r.ty.clone())
                    .or_else(|| numeric_expected.cloned());
            let l = self.value(left, hint.as_ref())?;
            Some((l, r))
        } else if right_literal && !left_literal {
            let l = self.value(left, numeric_expected)?;
            let hint =
                l.ty.is_numeric()
                    .then(|| l.ty.clone())
                    .or_else(|| numeric_expected.cloned());
            let r = self.value(right, hint.as_ref())?;
            Some((l, r))
        } else {
            let l = self.value(left, expected);
            let r = self.value(right, expected);
            Some((l?, r?))
        }
    }

    fn binary(&mut self, binary: &'p BinaryExpression<'a>, expected: Option<&Ty>) -> Option<Expr> {
        use BinaryOperator as B;
        let at = binary.span;
        match binary.operator {
            B::Addition | B::Subtraction | B::Multiplication | B::Division | B::Remainder => {
                let op = match binary.operator {
                    B::Addition => BinaryOp::Add,
                    B::Subtraction => BinaryOp::Sub,
                    B::Multiplication => BinaryOp::Mul,
                    B::Division => BinaryOp::Div,
                    _ => BinaryOp::Rem,
                };
                let (left, right) = self.unify_pair(&binary.left, &binary.right, expected)?;
                self.arith(op, left, right, at)
            }
            B::LessThan | B::LessEqualThan | B::GreaterThan | B::GreaterEqualThan => {
                let op = match binary.operator {
                    B::LessThan => BinaryOp::Lt,
                    B::LessEqualThan => BinaryOp::Le,
                    B::GreaterThan => BinaryOp::Gt,
                    _ => BinaryOp::Ge,
                };
                let (left, right) = self.unify_pair(&binary.left, &binary.right, None)?;
                self.mixing(&left, &right, at, op)?;
                if !left.ty.is_numeric() {
                    return self.fail(
                        Code::Ty003,
                        at,
                        format!("`{}` compares numbers, found `{}`", op.symbol(), left.ty),
                        "",
                    );
                }
                self.mk(
                    ExprKind::Binary(op, Box::new(left), Box::new(right)),
                    Ty::Bool,
                    at,
                )
            }
            B::Equality | B::StrictEquality | B::Inequality | B::StrictInequality => {
                let op = if matches!(binary.operator, B::Equality | B::StrictEquality) {
                    BinaryOp::Eq
                } else {
                    BinaryOp::Ne
                };
                if let Some(value) = self.choice_compare(binary, op) {
                    return value;
                }
                let (left, right) = self.unify_pair(&binary.left, &binary.right, None)?;
                self.mixing(&left, &right, at, op)?;
                if left.ty != right.ty
                    || !matches!(left.ty, Ty::Number | Ty::Int | Ty::Bool | Ty::Glyph)
                {
                    return self.fail(
                        Code::Ty003,
                        at,
                        format!("`{}` compares numbers, ints or booleans of one type, found `{}` and `{}`", op.symbol(), left.ty, right.ty),
                        "compare vector, colour and record components one by one",
                    );
                }
                self.mk(
                    ExprKind::Binary(op, Box::new(left), Box::new(right)),
                    Ty::Bool,
                    at,
                )
            }
            _ => None,
        }
    }

    /// `p.mode === "warp"`: a choice parameter against one of its options.
    fn choice_compare(
        &mut self,
        binary: &'p BinaryExpression<'a>,
        op: BinaryOp,
    ) -> Option<Option<Expr>> {
        let (value_side, literal) = match (
            binary.left.without_parentheses(),
            binary.right.without_parentheses(),
        ) {
            (other, Expression::StringLiteral(literal)) => (other, literal),
            (Expression::StringLiteral(literal), other) => (other, literal),
            _ => return None,
        };
        let value = match self.value(value_side, None) {
            Some(value) => value,
            None => return Some(None),
        };
        let Ty::Choice(choice) = &value.ty else {
            return Some(self.fail(
                Code::Ts011,
                literal.span,
                "strings are not values in programs",
                "only `choice` parameters compare with string literals",
            ));
        };
        let Some(text) = literal.value.as_str() else {
            return Some(self.fail(
                Code::Ty004,
                literal.span,
                "choice options cannot contain lone UTF-16 surrogates",
                "",
            ));
        };
        let Some(index) = choice.options.iter().position(|option| option == text) else {
            let diagnostic = self.err(
                Code::Ty004,
                literal.span,
                format!("\"{text}\" is not an option of `{}`", choice.param),
            );
            diagnostic.help = Some(format!(
                "options are {}",
                choice
                    .options
                    .iter()
                    .map(|o| format!("\"{o}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            return Some(None);
        };
        let ty = value.ty.clone();
        let Ok(index) = u16::try_from(index) else {
            return Some(None);
        };
        let constant = match self.mk(ExprKind::Const(Const::Choice(index)), ty, literal.span) {
            Some(constant) => constant,
            None => return Some(None),
        };
        Some(self.mk(
            ExprKind::Binary(op, Box::new(value), Box::new(constant)),
            Ty::Bool,
            binary.span,
        ))
    }

    /// Reports `int`/`number` mixing (SDK-TY001).
    fn mixing(
        &mut self,
        left: &Expr,
        right: &Expr,
        at: oxc_span::Span,
        op: BinaryOp,
    ) -> Option<()> {
        if (left.ty == Ty::Int && right.ty == Ty::Number)
            || (left.ty == Ty::Number && right.ty == Ty::Int)
        {
            let (int_side, number_side) = if left.ty == Ty::Int {
                (left.span, right.span)
            } else {
                (right.span, left.span)
            };
            let at = self.sp(at);
            self.diags.push(
                Diagnostic::error(
                    Code::Ty001,
                    at,
                    format!("`{}` mixes `int` and `number`", op.symbol()),
                )
                .with_secondary(int_side, "this is an `int`")
                .with_secondary(number_side, "this is a `number`")
                .with_help("convert explicitly with `num(...)` or `int(...)`"),
            );
            return None;
        }
        Some(())
    }

    /// Typed arithmetic.
    fn arith(&mut self, op: BinaryOp, left: Expr, right: Expr, at: oxc_span::Span) -> Option<Expr> {
        self.mixing(&left, &right, at, op)?;
        let ty = match (&left.ty, &right.ty, op) {
            (Ty::Number, Ty::Number, _) => Ty::Number,
            (Ty::Int, Ty::Int, _) => Ty::Int,
            (a, b, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) if a == b && a.is_vector() => {
                a.clone()
            }
            (a, Ty::Number, BinaryOp::Mul) if a.is_vector() => a.clone(),
            (Ty::Number, b, BinaryOp::Mul) if b.is_vector() => b.clone(),
            (a, b, _) => {
                let help = if (a.is_vector() || b.is_vector()) && op == BinaryOp::Div {
                    "multiply by `1 / x` instead"
                } else if matches!(a, Ty::Color) || matches!(b, Ty::Color) {
                    "use `color.mix` to blend colours"
                } else {
                    ""
                };
                return self.fail(
                    Code::Ty003,
                    at,
                    format!("`{}` is not defined for `{a}` and `{b}`", op.symbol()),
                    help,
                );
            }
        };
        self.mk(
            ExprKind::Binary(op, Box::new(left), Box::new(right)),
            ty,
            at,
        )
    }

    /// Checks that `value` has type `expected`.
    pub(super) fn coerce(
        &mut self,
        value: Expr,
        expected: &Ty,
        at: oxc_span::Span,
    ) -> Option<Expr> {
        if value.ty.assignable_to(expected) {
            return self.conform(value, expected);
        }
        if (value.ty == Ty::Int && *expected == Ty::Number)
            || (value.ty == Ty::Number && *expected == Ty::Int)
        {
            return self.fail(
                Code::Ty001,
                at,
                format!("expected `{expected}`, found `{}`", value.ty),
                "convert explicitly with `num(...)` or `int(...)`",
            );
        }
        self.fail(
            Code::Ty003,
            at,
            format!("expected `{expected}`, found `{}`", value.ty),
            "",
        )
    }

    /// Gives a value that is assignable to `expected` exactly the type `expected`: records of
    /// the same shape are rebuilt in the expected field order (record field indices follow the
    /// type), recursively through records and tuples. A record literal is reordered in place;
    /// any other value is evaluated once into a temporary.
    fn conform(&mut self, value: Expr, expected: &Ty) -> Option<Expr> {
        let target = match expected {
            Ty::Nullable(inner) if !matches!(value.ty, Ty::Null | Ty::Nullable(_)) => {
                inner.as_ref()
            }
            other => other,
        };
        if value.ty == *target || matches!(value.ty, Ty::Null) {
            return Some(value);
        }
        let span = value.span;
        if let ExprKind::Cond(cond, then_value, else_value) = value.kind {
            let then_value = self.conform(*then_value, expected)?;
            let else_value = self.conform(*else_value, expected)?;
            let ty = if matches!(then_value.ty, Ty::Nullable(_))
                || matches!(else_value.ty, Ty::Null | Ty::Nullable(_))
            {
                expected.clone()
            } else {
                target.clone()
            };
            return Some(Expr {
                kind: ExprKind::Cond(cond, Box::new(then_value), Box::new(else_value)),
                ty,
                span,
            });
        }
        match (&value.ty, target) {
            (Ty::Record(have), Ty::Record(want)) if have.same_shape(want) => {
                let (have, want) = (have.clone(), want.clone());
                if let ExprKind::Record(values) = value.kind {
                    let mut slots: Vec<Option<Expr>> = values.into_iter().map(Some).collect();
                    let mut ordered = Vec::with_capacity(want.fields.len());
                    for (name, ty) in &want.fields {
                        let (index, _) = have.field(name)?;
                        let field = slots.get_mut(index)?.take()?;
                        ordered.push(self.conform(field, ty)?);
                    }
                    return self.node(span).then_some(Expr {
                        kind: ExprKind::Record(ordered),
                        ty: target.clone(),
                        span,
                    });
                }
                let temp = self.temp(&value.ty, span)?;
                let mut ordered = Vec::with_capacity(want.fields.len());
                for (name, ty) in &want.fields {
                    let (index, field_ty) = have.field(name)?;
                    let read = self.read_temp(temp, &value.ty, span)?;
                    let field = Expr {
                        kind: ExprKind::Field(Box::new(read), u16::try_from(index).ok()?),
                        ty: field_ty.clone(),
                        span,
                    };
                    ordered.push(self.conform(field, ty)?);
                }
                self.wrap_temp(temp, value, ExprKind::Record(ordered), target.clone(), span)
            }
            (Ty::Tuple(have), Ty::Tuple(want)) if have.len() == want.len() => {
                let have = have.clone();
                if let ExprKind::Tuple(values) = value.kind {
                    let mut out = Vec::with_capacity(values.len());
                    for (element, ty) in values.into_iter().zip(want) {
                        out.push(self.conform(element, ty)?);
                    }
                    return self.node(span).then_some(Expr {
                        kind: ExprKind::Tuple(out),
                        ty: target.clone(),
                        span,
                    });
                }
                let temp = self.temp(&value.ty, span)?;
                let mut out = Vec::with_capacity(want.len());
                for (index, (element_ty, ty)) in have.iter().zip(want).enumerate() {
                    let read = self.read_temp(temp, &value.ty, span)?;
                    let element = Expr {
                        kind: ExprKind::Field(Box::new(read), u16::try_from(index).ok()?),
                        ty: element_ty.clone(),
                        span,
                    };
                    out.push(self.conform(element, ty)?);
                }
                self.wrap_temp(temp, value, ExprKind::Tuple(out), target.clone(), span)
            }
            _ => Some(value),
        }
    }

    fn temp(&mut self, ty: &Ty, span: Span) -> Option<LocalId> {
        let prog = self.prog.as_mut()?;
        let id = LocalId::try_from(prog.locals.len()).ok()?;
        prog.locals.push(HirLocal {
            name: "%tmp".to_owned(),
            ty: ty.clone(),
            mutable: false,
            span,
        });
        Some(id)
    }

    fn read_temp(&mut self, temp: LocalId, ty: &Ty, span: Span) -> Option<Expr> {
        self.node(span).then(|| Expr {
            kind: ExprKind::Local(temp),
            ty: ty.clone(),
            span,
        })
    }

    /// `inline %conform(temp = value) { return rebuilt }`.
    fn wrap_temp(
        &mut self,
        temp: LocalId,
        value: Expr,
        rebuilt: ExprKind,
        ty: Ty,
        span: Span,
    ) -> Option<Expr> {
        if !self.node(span) {
            return None;
        }
        let ret = Stmt {
            kind: StmtKind::Return(Some(Expr {
                kind: rebuilt,
                ty: ty.clone(),
                span,
            })),
            span,
        };
        let kind = ExprKind::Inline(Box::new(Inline {
            function: "%conform".to_owned(),
            args: vec![(temp, value)],
            body: Block { stmts: vec![ret] },
        }));
        Some(Expr { kind, ty, span })
    }

    fn object(
        &mut self,
        object: &'p ObjectExpression<'a>,
        hint: Option<&RecordTy>,
    ) -> Option<Expr> {
        if object.properties.len() > MAX_RECORD_FIELDS {
            return self.fail(
                Code::Ts012,
                object.span,
                format!("records have at most {MAX_RECORD_FIELDS} fields"),
                "",
            );
        }
        let mut fields: Vec<(String, Expr)> = Vec::new();
        for property in &object.properties {
            match property {
                ObjectPropertyKind::ObjectProperty(property) => {
                    let name = property.key.static_name()?.into_cow_str()?;
                    let expected =
                        hint.and_then(|record| record.field(&name).map(|(_, ty)| ty.clone()));
                    let value = self.value(&property.value, expected.as_ref())?;
                    if let Some((_, existing)) =
                        fields.iter_mut().find(|(field, _)| field == name.as_ref())
                    {
                        *existing = value;
                    } else {
                        fields.push((name.into_owned(), value));
                    }
                }
                ObjectPropertyKind::SpreadProperty(spread) => {
                    let source = self.value(&spread.argument, None)?;
                    let Ty::Record(record) = source.ty.clone() else {
                        return self.fail(
                            Code::Ty003,
                            spread.span,
                            format!("only records can be spread, found `{}`", source.ty),
                            "",
                        );
                    };
                    for (index, (name, ty)) in record.fields.iter().enumerate() {
                        let index = u16::try_from(index).ok()?;
                        let field = self.mk(
                            ExprKind::Field(Box::new(source.clone()), index),
                            ty.clone(),
                            spread.span,
                        )?;
                        if let Some((_, existing)) =
                            fields.iter_mut().find(|(field, _)| field == name)
                        {
                            *existing = field;
                        } else {
                            fields.push((name.clone(), field));
                        }
                    }
                }
            }
        }
        for (name, value) in &fields {
            if matches!(value.ty, Ty::Null | Ty::Nullable(_)) {
                return self.fail(
                    Code::Ty003,
                    object.span,
                    format!("field `{name}` cannot be `null`"),
                    "",
                );
            }
        }
        let (fields, values) = fields
            .into_iter()
            .map(|(name, value)| ((name, value.ty.clone()), value))
            .unzip();
        self.mk(
            ExprKind::Record(values),
            Ty::Record(RecordTy { fields }),
            object.span,
        )
    }

    fn tuple(&mut self, array: &'p ArrayExpression<'a>, hint: Option<&[Ty]>) -> Option<Expr> {
        if array.elements.len() > MAX_TUPLE_ELEMENTS {
            return self.fail(
                Code::Ts012,
                array.span,
                format!("tuples have at most {MAX_TUPLE_ELEMENTS} elements"),
                "",
            );
        }
        let mut values = Vec::new();
        for (index, element) in array.elements.iter().enumerate() {
            let expression = element.as_expression()?;
            let expected = hint.and_then(|elements| elements.get(index));
            values.push(self.value(expression, expected)?);
        }
        let ty = Ty::Tuple(values.iter().map(|value| value.ty.clone()).collect());
        self.mk(ExprKind::Tuple(values), ty, array.span)
    }

    fn field_of(&mut self, ty: &Ty, name: &str, at: oxc_span::Span) -> Option<(u16, Ty)> {
        let found = match ty {
            Ty::Record(record) => record.field(name).map(|(index, ty)| (index, ty.clone())),
            Ty::Vec2 => match name {
                "x" => Some((0, Ty::Number)),
                "y" => Some((1, Ty::Number)),
                _ => None,
            },
            Ty::Vec3 => match name {
                "x" => Some((0, Ty::Number)),
                "y" => Some((1, Ty::Number)),
                "z" => Some((2, Ty::Number)),
                _ => None,
            },
            _ => None,
        };
        match found {
            Some((index, ty)) => Some((u16::try_from(index).ok()?, ty)),
            None => {
                let diagnostic = self.err(Code::Ty004, at, format!("`{ty}` has no field `{name}`"));
                if let Ty::Record(record) = ty {
                    diagnostic.help =
                        suggest(name, record.fields.iter().map(|(field, _)| field.as_str()))
                            .map(|best| format!("did you mean `{best}`?"));
                }
                None
            }
        }
    }

    fn member(
        &mut self,
        object: Thing<'p, 'a>,
        name: &str,
        name_at: oxc_span::Span,
        at: oxc_span::Span,
    ) -> Option<Thing<'p, 'a>> {
        match object {
            Thing::Value(value) => {
                let (index, ty) = self.field_of(&value.ty.clone(), name, name_at)?;
                self.mk(ExprKind::Field(Box::new(value), index), ty, at)
                    .map(Thing::Value)
            }
            Thing::State(record) => {
                let state = self.mk(ExprKind::State, Ty::Record(record.clone()), at)?;
                let (index, ty) = self.field_of(&Ty::Record(record), name, name_at)?;
                self.mk(ExprKind::Field(Box::new(state), index), ty, at)
                    .map(Thing::Value)
            }
            Thing::Context(Context::Params) => self.param_read(name, name_at, at).map(Thing::Value),
            Thing::Context(owner) => {
                if let Some(member) = sdk_surface::member(owner, name) {
                    if let Some(capability) = member.capability {
                        self.require(capability);
                    }
                    return match member.value {
                        MemberValue::Context(context) => Some(Thing::Context(context)),
                        MemberValue::Input(input, ty) => {
                            let ty = Ty::from_sdk(ty)?;
                            self.mk(ExprKind::Input(input), ty, at).map(Thing::Value)
                        }
                    };
                }
                if let Some(method) = sdk_surface::method(owner, name) {
                    return Some(Thing::Method(owner, method));
                }
                let names: Vec<&str> = sdk_surface::MEMBERS
                    .iter()
                    .filter(|m| m.owner == owner)
                    .map(|m| m.name)
                    .chain(
                        sdk_surface::METHODS
                            .iter()
                            .filter(|m| m.owner == owner)
                            .map(|m| m.name),
                    )
                    .collect();
                let diagnostic = self.err(
                    Code::Ty004,
                    name_at,
                    format!("`{}` has no member `{name}`", owner.type_name()),
                );
                diagnostic.help = Some(format!("members are {}", names.join(", ")));
                None
            }
            Thing::Sdk(path) => {
                let full = format!("{path}.{name}");
                if let Some(constant) = sdk_surface::constant(&full) {
                    return self
                        .mk(ExprKind::Const(Const::Number(constant.q16)), Ty::Number, at)
                        .map(Thing::Value);
                }
                if sdk_surface::function(&full).is_some()
                    || sdk_surface::declaration(&full).is_some()
                {
                    return Some(Thing::Sdk(full));
                }
                let diagnostic = self.err(
                    Code::Ty004,
                    name_at,
                    format!("`{path}` has no member `{name}`"),
                );
                let members = sdk_surface::namespace_members(&path);
                diagnostic.help = suggest(name, members.iter().copied())
                    .map(|best| format!("did you mean `{path}.{best}`?"));
                None
            }
            Thing::Method(..) | Thing::Function(..) => {
                self.fail(Code::Ty003, at, "functions have no members", "")
            }
        }
    }

    fn param_read(
        &mut self,
        name: &str,
        name_at: oxc_span::Span,
        at: oxc_span::Span,
    ) -> Option<Expr> {
        let Some(info) = self.params.get(name).cloned() else {
            let mut names: Vec<String> = self.params.keys().cloned().collect();
            names.sort();
            let diagnostic = self.err(
                Code::Ty004,
                name_at,
                format!("there is no parameter `{name}`"),
            );
            diagnostic.help = suggest(name, names.iter().map(String::as_str))
                .map(|best| format!("did you mean `{best}`?"));
            return None;
        };
        if let Some(prog) = self.prog.as_mut() {
            prog.param_reads.insert(name.to_owned());
        }
        let ident = Ident::new(name)?;
        self.mk(ExprKind::Param(ident), info.ty, at)
    }

    fn require(&mut self, capability: Capability) {
        if let Some(prog) = self.prog.as_mut()
            && !prog.capabilities.contains(&capability)
        {
            prog.capabilities.push(capability);
        }
    }

    fn computed_member(
        &mut self,
        member: &'p ComputedMemberExpression<'a>,
    ) -> Option<Thing<'p, 'a>> {
        if let Expression::StringLiteral(literal) = member.expression.without_parentheses() {
            let object = self.thing(&member.object, None)?;
            return self.member(object, literal.value.as_str()?, literal.span, member.span);
        }
        let object = match self.thing(&member.object, None)? {
            Thing::Value(value) => value,
            Thing::State(record) => {
                self.mk(ExprKind::State, Ty::Record(record), member.object.span())?
            }
            _ => {
                return self.fail(
                    Code::Ts009,
                    member.expression.span(),
                    "computed access works only on fixed tuples",
                    "read members with `.name`",
                );
            }
        };
        let Ty::Tuple(elements) = &object.ty else {
            return self.fail(
                Code::Ts009,
                member.expression.span(),
                format!(
                    "computed access works only on fixed tuples, found `{}`",
                    object.ty
                ),
                "read record fields with `.name`",
            );
        };
        let elements = elements.clone();
        if let Some(index) = self.const_int_quiet(&member.expression) {
            let Some(ty) = usize::try_from(index)
                .ok()
                .and_then(|i| elements.get(i))
                .cloned()
            else {
                return self.fail(
                    Code::Ts009,
                    member.expression.span(),
                    format!(
                        "index {index} is outside the tuple of {} elements",
                        elements.len()
                    ),
                    "",
                );
            };
            let index = u16::try_from(index).ok()?;
            return self
                .mk(ExprKind::Field(Box::new(object), index), ty, member.span)
                .map(Thing::Value);
        }
        // A loop counter selects an element at run time; the elements must share one type.
        let index = self.value(&member.expression, Some(&Ty::Int))?;
        let is_counter = matches!(index.kind, ExprKind::Local(local) if self.prog.as_ref().is_some_and(|prog| prog.counters.contains(&local)));
        if !is_counter {
            return self.fail(
                Code::Ts009,
                member.expression.span(),
                "tuples can only be indexed by a constant or a loop counter",
                "",
            );
        }
        let Some(first) = elements.first().cloned() else {
            return self.fail(
                Code::Ts009,
                member.span,
                "an empty tuple cannot be indexed",
                "",
            );
        };
        if elements.iter().any(|ty| *ty != first) {
            return self.fail(
                Code::Ty003,
                member.span,
                "a tuple indexed by a loop counter needs elements of one type",
                "",
            );
        }
        self.mk(
            ExprKind::Index(Box::new(object), Box::new(index)),
            first,
            member.span,
        )
        .map(Thing::Value)
    }

    /// The element index of a constant computed key.
    fn constant_index(&mut self, key: &'p Expression<'a>, ty: &Ty) -> Option<u16> {
        let Some(index) = self.const_int_quiet(key) else {
            return self.fail(
                Code::Ts009,
                key.span(),
                "assignments need a constant index",
                "",
            );
        };
        let len = match ty {
            Ty::Tuple(elements) => elements.len(),
            _ => {
                return self.fail(
                    Code::Ts009,
                    key.span(),
                    format!("computed access works only on fixed tuples, found `{ty}`"),
                    "",
                );
            }
        };
        match usize::try_from(index) {
            Ok(i) if i < len => u16::try_from(i).ok(),
            _ => self.fail(
                Code::Ts009,
                key.span(),
                format!("index {index} is outside the tuple of {len} elements"),
                "",
            ),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Calls.

    fn call(&mut self, call: &'p CallExpression<'a>, expected: Option<&Ty>) -> Option<Expr> {
        if call.type_arguments.is_some() {
            return self.fail(
                Code::Ts013,
                call.span,
                "explicit type arguments are only allowed on `particles<State>(...)`",
                "",
            );
        }
        let callee = self.thing(&call.callee, None)?;
        let mut args = Vec::new();
        for argument in &call.arguments {
            args.push(argument.as_expression()?);
        }
        match callee {
            Thing::Sdk(path) => {
                if let Some(function) = sdk_surface::function(&path) {
                    self.sdk_call(function, &args, call)
                } else {
                    self.fail(
                        Code::Ts013,
                        call.span,
                        format!("`{path}` is a declaration builder; it can only be used in the scene declaration"),
                        "",
                    )
                }
            }
            Thing::Method(owner, method) => self.method_call(owner, method, &args, call),
            Thing::Function(def, name) => self.inline(def, &name, &args, call, expected),
            _ => self.fail(
                Code::Ty003,
                call.callee.span(),
                "this is not a function",
                "",
            ),
        }
    }

    fn sdk_call(
        &mut self,
        function: &'static SdkFunction,
        args: &[&'p Expression<'a>],
        call: &'p CallExpression<'a>,
    ) -> Option<Expr> {
        if function.path == "range" {
            return self.fail(
                Code::Ts004,
                call.span,
                "`range(n)` can only be iterated by `for...of`",
                "write `for (const i of range(n))`",
            );
        }
        if args.len() != function.params.len() {
            return self.fail(
                Code::Ty005,
                call.span,
                format!(
                    "`{}` takes {} argument{}, found {}",
                    function.path,
                    function.params.len(),
                    if function.params.len() == 1 { "" } else { "s" },
                    args.len()
                ),
                &format!("signature: {}", function.signature()),
            );
        }
        // Compile-time builtins.
        match function.lowering {
            Lowering::Builtin(Builtin::ColorHex) => {
                let (text, at) = self.string_arg(args[0], "a colour literal")?;
                let Some(rgba) = parse_hex_color(text) else {
                    return self.fail(
                        Code::Ty003,
                        at,
                        format!("\"{text}\" is not a `#rrggbb` or `#rrggbbaa` colour"),
                        "",
                    );
                };
                return self.mk(ExprKind::Const(Const::Color(rgba)), Ty::Color, call.span);
            }
            Lowering::Builtin(Builtin::CssRead(kind)) => {
                let (text, at) = self.string_arg(args[0], "a custom property name")?;
                let Some(name) = CustomName::new(text) else {
                    return self.fail(
                        Code::Ty003,
                        at,
                        format!("\"{text}\" is not a custom property name"),
                        "names look like \"--glow\": `--` then lower-case letters, digits and `-`",
                    );
                };
                if let Some(prog) = self.prog.as_mut()
                    && !prog
                        .css_reads
                        .iter()
                        .any(|(existing, k)| *existing == name && *k == kind)
                {
                    prog.css_reads.push((name.clone(), kind));
                }
                let ty = Ty::from_sdk(function.ret)?;
                return self.mk(ExprKind::Css { name, kind }, ty, call.span);
            }
            Lowering::Builtin(Builtin::ToInt) => {
                if is_int_literal(args[0]) {
                    return self.value(args[0], Some(&Ty::Int));
                }
                let value = self.value(args[0], Some(&Ty::Number))?;
                return match value.ty {
                    Ty::Int => Some(value),
                    Ty::Number => self.mk(
                        ExprKind::Convert(Conversion::NumberToInt, Box::new(value)),
                        Ty::Int,
                        call.span,
                    ),
                    other => self.fail(
                        Code::Ty003,
                        args[0].span(),
                        format!("`int` converts a number, found `{other}`"),
                        "",
                    ),
                };
            }
            Lowering::Builtin(Builtin::ToNum) => {
                if is_int_literal(args[0]) {
                    return self.value(args[0], Some(&Ty::Number));
                }
                let value = self.value(args[0], Some(&Ty::Int))?;
                return match value.ty {
                    Ty::Number => Some(value),
                    Ty::Int => self.mk(
                        ExprKind::Convert(Conversion::IntToNumber, Box::new(value)),
                        Ty::Number,
                        call.span,
                    ),
                    other => self.fail(
                        Code::Ty003,
                        args[0].span(),
                        format!("`num` converts an int, found `{other}`"),
                        "",
                    ),
                };
            }
            _ => {}
        }
        // Instantiate the generic parameter from the non-literal arguments.
        let mut generic_ty: Option<Ty> = None;
        let mut lowered: Vec<Option<Expr>> = vec![None; args.len()];
        if let Some(generic) = function.generic {
            for (index, param) in function.params.iter().enumerate() {
                if param.ty == SdkType::T && !is_int_literal_or_const(args[index], self) {
                    let value = self.value(args[index], None)?;
                    if generic_ty.is_none() {
                        let allowed = value
                            .ty
                            .to_sdk()
                            .is_some_and(|sdk| generic.members().contains(&sdk));
                        if !allowed {
                            return self.fail(
                                Code::Ty003,
                                args[index].span(),
                                format!(
                                    "`{}` accepts {}, found `{}`",
                                    function.path,
                                    generic.ts_constraint(),
                                    value.ty
                                ),
                                "",
                            );
                        }
                        generic_ty = Some(value.ty.clone());
                    }
                    lowered[index] = Some(value);
                }
            }
            if generic_ty.is_none() {
                generic_ty = Ty::from_sdk(generic.members()[0]);
            }
        }
        let mut values = Vec::new();
        for (index, param) in function.params.iter().enumerate() {
            let expected = match param.ty {
                SdkType::T => generic_ty.clone(),
                SdkType::ConstInt => {
                    let value = self.const_int(
                        args[index],
                        &format!("`{}` argument `{}`", function.path, param.name),
                    )?;
                    if function.path == "noise.fbm2"
                        && !(1..=i64::from(ascii_program::limits::MAX_FBM_OCTAVES)).contains(&value)
                    {
                        return self.fail(
                            Code::Ty003,
                            args[index].span(),
                            format!(
                                "`octaves` must be 1 to {}, found {value}",
                                ascii_program::limits::MAX_FBM_OCTAVES
                            ),
                            "",
                        );
                    }
                    let value = i32::try_from(value).ok()?;
                    values.push(self.mk(
                        ExprKind::Const(Const::Int(value)),
                        Ty::Int,
                        args[index].span(),
                    )?);
                    continue;
                }
                other => Ty::from_sdk(other),
            };
            let value = match lowered[index].take() {
                Some(value) => value,
                None => self.value(args[index], expected.as_ref())?,
            };
            let value = match &expected {
                Some(expected) => self.coerce(value, expected, args[index].span())?,
                None => value,
            };
            values.push(value);
        }
        let ret = match function.ret {
            SdkType::T => generic_ty.clone()?,
            other => Ty::from_sdk(other)?,
        };
        let target = match function.lowering {
            Lowering::Op(_) => {
                CallTarget::Op(function.opcode_for(generic_ty.as_ref().and_then(Ty::to_sdk))?)
            }
            Lowering::Intrinsic(intrinsic) => CallTarget::Intrinsic(intrinsic),
            Lowering::Builtin(builtin) => CallTarget::Builtin(builtin),
        };
        if let Some(capability) = function.capability {
            self.require(capability);
        }
        self.mk(
            ExprKind::Call {
                path: function.path,
                target,
                args: values,
            },
            ret,
            call.span,
        )
    }

    fn method_call(
        &mut self,
        owner: Context,
        method: &'static SdkMethod,
        args: &[&'p Expression<'a>],
        call: &'p CallExpression<'a>,
    ) -> Option<Expr> {
        if args.len() != method.params.len() {
            return self.fail(
                Code::Ty005,
                call.span,
                format!(
                    "`{}.{}` takes {} argument(s), found {}",
                    owner.type_name(),
                    method.name,
                    method.params.len(),
                    args.len()
                ),
                "",
            );
        }
        let mut values = Vec::new();
        for (param, argument) in method.params.iter().zip(args) {
            let expected = Ty::from_sdk(param.ty)?;
            let value = self.value(argument, Some(&expected))?;
            values.push(self.coerce(value, &expected, argument.span())?);
        }
        let target = match method.lowering {
            Lowering::Op(ops) => CallTarget::Op(*ops.first()?),
            Lowering::Intrinsic(intrinsic) => CallTarget::Intrinsic(intrinsic),
            Lowering::Builtin(builtin) => CallTarget::Builtin(builtin),
        };
        let path = match (owner, method.name) {
            (Context::Rng, "unit") => "rng.unit",
            (Context::Rng, "range") => "rng.range",
            (_, "cycle") => "time.cycle",
            _ => method.name,
        };
        self.mk(
            ExprKind::Call {
                path,
                target,
                args: values,
            },
            Ty::from_sdk(method.ret)?,
            call.span,
        )
    }

    /// Inlines an author function at a call site. Context arguments bind the callee's
    /// parameters directly; value arguments are evaluated once into fresh locals.
    fn inline(
        &mut self,
        def: FnDef<'p, 'a>,
        name: &str,
        args: &[&'p Expression<'a>],
        call: &'p CallExpression<'a>,
        expected: Option<&Ty>,
    ) -> Option<Expr> {
        let params = def.params();
        if args.len() != params.items.len() {
            return self.fail(
                Code::Ty005,
                call.span,
                format!(
                    "`{name}` takes {} argument(s), found {}",
                    params.items.len(),
                    args.len()
                ),
                "",
            );
        }
        let depth = self.prog.as_ref().map_or(0, |prog| prog.inline_depth);
        if depth > self.limits.max_functions {
            return self.fail(
                Code::Ts006,
                call.span,
                format!("`{name}` is inlined too deeply"),
                "helpers cannot recurse",
            );
        }
        let mut bindings: Vec<(SymbolId, Binding<'p, 'a>)> = Vec::new();
        let mut inline_args: Vec<(LocalId, Expr)> = Vec::new();
        for (param, argument) in params.items.iter().zip(args) {
            let BindingPattern::BindingIdentifier(id) = &param.pattern else {
                return None;
            };
            let symbol = id.symbol_id.get()?;
            let annotation = match &param.type_annotation {
                Some(annotation) => Some(self.annotation(&annotation.type_annotation)?),
                None => None,
            };
            if let Some(context) = self.peek_context(argument) {
                let ok = match (&annotation, &context) {
                    (None, _) => true,
                    (Some(Ann::Contexts(list)), Binding::Context(context)) => {
                        list.contains(context)
                    }
                    (Some(Ann::Value(Ty::Record(record))), Binding::State(state)) => {
                        record.same_shape(state)
                    }
                    _ => false,
                };
                if !ok {
                    return self.fail(
                        Code::Ty003,
                        argument.span(),
                        format!("argument does not match the type of `{}`", id.name.as_str()),
                        "",
                    );
                }
                if let Binding::State(state) = &context {
                    // The state record is a value too; bind it as one so helpers can read it.
                    let value =
                        self.mk(ExprKind::State, Ty::Record(state.clone()), argument.span())?;
                    let local =
                        self.new_local(id.name.as_str(), value.ty.clone(), false, id.span)?;
                    inline_args.push((local, value));
                    bindings.push((symbol, Binding::Local(local)));
                } else {
                    bindings.push((symbol, context));
                }
                continue;
            }
            let expected_arg = match &annotation {
                Some(Ann::Value(value)) => Some(value.clone()),
                Some(Ann::Contexts(list)) => {
                    let names: Vec<&str> = list.iter().map(|c| c.type_name()).collect();
                    return self.fail(
                        Code::Ty003,
                        argument.span(),
                        format!("`{}` expects {}", id.name.as_str(), names.join(" | ")),
                        "",
                    );
                }
                Some(_) => {
                    return self.fail(
                        Code::Ty006,
                        param.span,
                        "output types cannot be parameters",
                        "",
                    );
                }
                None => None,
            };
            if let Some(Ann::Value(Ty::Null | Ty::Nullable(_))) = &annotation {
                return self.fail(
                    Code::Ty006,
                    param.span,
                    "`null` cannot be a parameter type",
                    "",
                );
            }
            let value = self.value(argument, expected_arg.as_ref())?;
            let value = match &expected_arg {
                Some(expected) => self.coerce(value, expected, argument.span())?,
                None => value,
            };
            let local = self.new_local(id.name.as_str(), value.ty.clone(), false, id.span)?;
            inline_args.push((local, value));
            bindings.push((symbol, Binding::Local(local)));
        }
        let ret = match def.return_type() {
            Some(annotation) => match self.annotation(&annotation.type_annotation)? {
                Ann::Value(Ty::Null | Ty::Nullable(_)) => {
                    return self.fail(
                        Code::Ty006,
                        annotation.span,
                        "helpers cannot return `null`; only a particle update can",
                        "",
                    );
                }
                Ann::Value(value) => Some(value),
                _ => {
                    return self.fail(
                        Code::Ty006,
                        annotation.span,
                        "helpers return values; outputs are returned by the callback itself",
                        "",
                    );
                }
            },
            None => expected.cloned(),
        };
        // Bind parameters, saving whatever the symbols were bound to before.
        let saved: Vec<(SymbolId, Option<Binding<'p, 'a>>)> = bindings
            .into_iter()
            .map(|(symbol, binding)| (symbol, self.env.insert(symbol, binding)))
            .collect();
        if let Some(prog) = self.prog.as_mut() {
            prog.inline_depth += 1;
        }
        self.frames.push(Frame {
            ret: ret.clone(),
            out: None,
            seen: None,
            name: name.to_owned(),
        });
        let body = self.function_body(def);
        let frame = self.frames.pop();
        if let Some(prog) = self.prog.as_mut() {
            prog.inline_depth -= 1;
        }
        for (symbol, previous) in saved {
            match previous {
                Some(binding) => self.env.insert(symbol, binding),
                None => self.env.remove(&symbol),
            };
        }
        let body = body?;
        if !block_returns(&body) {
            let called_at = self.sp(call.span);
            let diagnostic = self.err(
                Code::Ty008,
                def.span(),
                format!("`{name}` does not return a value on every path"),
            );
            diagnostic
                .secondary
                .push(Label::new(called_at, "called here"));
            diagnostic.help = Some("end every path with `return`".to_owned());
            return None;
        }
        let ty = ret.or_else(|| frame.and_then(|frame| frame.seen))?;
        self.mk(
            ExprKind::Inline(Box::new(Inline {
                function: name.to_owned(),
                args: inline_args,
                body,
            })),
            ty,
            call.span,
        )
    }

    fn string_arg(
        &mut self,
        argument: &'p Expression<'a>,
        what: &str,
    ) -> Option<(&'a str, oxc_span::Span)> {
        let (text, at) = match argument.without_parentheses() {
            Expression::StringLiteral(literal) => (literal.value.as_str(), literal.span),
            Expression::TemplateLiteral(template)
                if template.expressions.is_empty() && template.quasis.len() == 1 =>
            {
                (
                    template.quasis[0]
                        .value
                        .cooked
                        .and_then(|cooked| cooked.as_str()),
                    template.span,
                )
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
            Some(text) => Some((text, at)),
            None => self.fail(
                Code::Ty007,
                at,
                format!("{what} must be a valid UTF-8 string literal"),
                "",
            ),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Compile-time integer folding (loop bounds, capacities, octaves).

    /// Folds an integer constant or reports SDK-TY007 for `what`.
    pub(super) fn const_int(&mut self, expression: &'p Expression<'a>, what: &str) -> Option<i64> {
        match self.const_int_quiet(expression) {
            Some(value) => Some(value),
            None => self.fail(
                Code::Ty007,
                expression.span(),
                format!("{what} must be an integer known at compile time"),
                "use an integer literal or a `const` of one",
            ),
        }
    }

    /// Folds literals, `const`s of them and `+ - * / %` (exact division only) without
    /// reporting. Values stay within +/-2^40.
    pub(super) fn const_int_quiet(&self, expression: &'p Expression<'a>) -> Option<i64> {
        self.fold_int(expression, 0)
    }

    fn fold_int(&self, expression: &'p Expression<'a>, depth: usize) -> Option<i64> {
        const LIMIT: i64 = 1 << 40;
        if depth > 64 {
            return None;
        }
        let checked = |value: i64| (-LIMIT..=LIMIT).contains(&value).then_some(value);
        match expression {
            Expression::ParenthesizedExpression(inner) => {
                self.fold_int(&inner.expression, depth + 1)
            }
            Expression::NumericLiteral(literal) => {
                let raw = literal.raw.as_ref()?.as_str();
                let parsed = parse_literal(raw).ok()?;
                parsed.integral.then_some(parsed.int?)
            }
            Expression::UnaryExpression(unary)
                if unary.operator == UnaryOperator::UnaryNegation =>
            {
                checked(-self.fold_int(&unary.argument, depth + 1)?)
            }
            Expression::BinaryExpression(binary) => {
                let left = self.fold_int(&binary.left, depth + 1)?;
                let right = self.fold_int(&binary.right, depth + 1)?;
                let value = match binary.operator {
                    BinaryOperator::Addition => left.checked_add(right)?,
                    BinaryOperator::Subtraction => left.checked_sub(right)?,
                    BinaryOperator::Multiplication => left.checked_mul(right)?,
                    BinaryOperator::Division if right != 0 && left % right == 0 => left / right,
                    BinaryOperator::Remainder if right != 0 => left.rem_euclid(right),
                    _ => return None,
                };
                checked(value)
            }
            Expression::Identifier(ident) => {
                let symbol = resolve(self.semantic, ident)?;
                if let Some(value) = self.local_ints.get(&symbol) {
                    return Some(*value);
                }
                if let Some(Binding::Literal(init)) = self.env.get(&symbol) {
                    return self.fold_int(init, depth + 1);
                }
                let declarator = self.module_consts.get(&symbol)?;
                self.fold_int(declarator.init.as_ref()?, depth + 1)
            }
            Expression::CallExpression(call) => {
                // `int(n)` of a constant.
                let Expression::Identifier(callee) = call.callee.without_parentheses() else {
                    return None;
                };
                let export = self.checked.imports.get(&resolve(self.semantic, callee)?)?;
                if export != "int" || call.arguments.len() != 1 {
                    return None;
                }
                self.fold_int(call.arguments[0].as_expression()?, depth + 1)
            }
            _ => None,
        }
    }
}

/// Whether every path through `block` ends in `return`.
pub(super) fn block_returns(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match &stmt.kind {
        StmtKind::Return(_) => true,
        StmtKind::If {
            then_block,
            else_block,
            ..
        } => block_returns(then_block) && block_returns(else_block),
        _ => false,
    })
}

fn element_type(ty: &Ty, index: u16) -> Option<Ty> {
    match ty {
        Ty::Tuple(elements) => elements.get(usize::from(index)).cloned(),
        _ => None,
    }
}

/// An integer literal, possibly negated or parenthesized.
pub(super) fn is_int_literal(expression: &Expression<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::NumericLiteral(literal) => literal
            .raw
            .as_ref()
            .and_then(|raw| parse_literal(raw.as_str()).ok())
            .is_some_and(|parsed| parsed.integral),
        Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::UnaryNegation => {
            is_int_literal(&unary.argument)
        }
        _ => false,
    }
}

/// An integer literal, or a name bound to one (which adapts to `int` or `number` like the
/// literal).
fn is_int_literal_or_const<'p, 'a>(
    expression: &'p Expression<'a>,
    lowerer: &Lowerer<'_, 'p, 'a>,
) -> bool {
    if is_int_literal(expression) {
        return true;
    }
    let Expression::Identifier(ident) = expression.without_parentheses() else {
        return false;
    };
    let Some(symbol) = resolve(lowerer.semantic, ident) else {
        return false;
    };
    if let Some(Binding::Literal(_)) = lowerer.env.get(&symbol) {
        return true;
    }
    lowerer
        .module_consts
        .get(&symbol)
        .is_some_and(|declarator| {
            declarator.type_annotation.is_none()
                && declarator.init.as_ref().is_some_and(is_int_literal)
        })
}

fn is_declaration_call<'p, 'a>(
    expression: &'p Expression<'a>,
    lowerer: &Lowerer<'_, 'p, 'a>,
) -> bool {
    match expression.without_parentheses() {
        Expression::CallExpression(call) => match call.callee.without_parentheses() {
            Expression::Identifier(ident) => resolve(lowerer.semantic, ident)
                .and_then(|symbol| lowerer.checked.imports.get(&symbol))
                .is_some_and(|export| sdk_surface::declaration(export).is_some()),
            Expression::StaticMemberExpression(member) => {
                matches!(member.object.without_parentheses(),
                Expression::Identifier(ident) if resolve(lowerer.semantic, ident)
                    .and_then(|symbol| lowerer.checked.imports.get(&symbol))
                    .is_some_and(|export| export == "param"))
            }
            _ => false,
        },
        Expression::ObjectExpression(object) => {
            object.properties.iter().any(|property| match property {
                ObjectPropertyKind::ObjectProperty(property) => {
                    is_declaration_call(&property.value, lowerer)
                }
                ObjectPropertyKind::SpreadProperty(_) => false,
            })
        }
        _ => false,
    }
}

fn type_query_names_params(query: &TSTypeQuery<'_>) -> bool {
    // `typeof <name>.$values` or `typeof <name>`.
    match &query.expr_name {
        TSTypeQueryExprName::QualifiedName(name) => name.right.name.as_str() == "$values",
        _ => false,
    }
}

fn describe_bound(bound: &Expression<'_>) -> String {
    match bound.without_parentheses() {
        Expression::StaticMemberExpression(member) => {
            format!("`{}` is not a compile-time constant", member_text(member))
        }
        Expression::Identifier(ident) => {
            format!("`{}` is not a compile-time constant", ident.name.as_str())
        }
        _ => "not a compile-time constant".to_owned(),
    }
}

fn member_text(member: &StaticMemberExpression<'_>) -> String {
    match member.object.without_parentheses() {
        Expression::Identifier(ident) => {
            format!("{}.{}", ident.name.as_str(), member.property.name.as_str())
        }
        Expression::StaticMemberExpression(inner) => {
            format!("{}.{}", member_text(inner), member.property.name.as_str())
        }
        _ => member.property.name.to_string(),
    }
}

/// `#rrggbb` or `#rrggbbaa` (either case) to sRGBA8.
pub(super) fn parse_hex_color(text: &str) -> Option<[u8; 4]> {
    let hex = text.strip_prefix('#')?;
    if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |index: usize| u8::from_str_radix(&hex[index..index + 2], 16).ok();
    Some([
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if hex.len() == 8 { byte(6)? } else { 255 },
    ])
}
