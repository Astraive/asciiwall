//! Syntactic subset rules, input caps, the recursion check and the captured-mutation check.
//!
//! This pass walks the whole AST once with an explicit depth bound. It rejects every construct
//! outside the authoring subset with a coded diagnostic at the construct, enforces the size
//! caps on identifiers and literals, records SDK imports for the lowering, rejects recursion
//! from the call graph (SDK-TS006) and assignments to variables of an enclosing function
//! (SDK-TS010). Typing, constant folding and loop bounds are checked by the lowering.

use std::collections::{BTreeMap, HashMap, HashSet};

use oxc_ast::ast::*;
use oxc_semantic::{ScopeId, Semantic, SymbolId};
use oxc_span::GetSpan;

use super::TsLimits;
use crate::diagnostics::{Code, Diagnostic, Span};
use crate::sdk_surface::{self, CODE_GLOBALS, FORBIDDEN_GLOBALS, SDK_MODULE};

/// Facts gathered by the subset pass for the lowering.
#[derive(Debug, Default)]
pub struct Checked {
    /// SDK imports: local symbol to exported name.
    pub imports: HashMap<SymbolId, String>,
}

/// Member names that reach prototypes or object identity.
const PROTOTYPE_NAMES: &[&str] = &[
    "prototype",
    "__proto__",
    "constructor",
    "call",
    "apply",
    "bind",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

/// Declaration builders whose function arguments are layer callbacks.
const CALLBACK_DECLARATIONS: &[&str] = &["field", "particles", "overlay", "defineScene", "group"];

pub fn check(
    program: &Program<'_>,
    semantic: &Semantic<'_>,
    base: u32,
    limits: &TsLimits,
    diagnostics: &mut Vec<Diagnostic>,
) -> Checked {
    let mut walker = Walker {
        semantic,
        base,
        limits,
        diagnostics,
        depth: 0,
        depth_reported: false,
        fn_scopes: Vec::new(),
        fn_stack: Vec::new(),
        edges: Vec::new(),
        functions: BTreeMap::new(),
        checked: Checked::default(),
    };
    walker.module(program);
    walker.recursion();
    walker.checked
}

pub(super) fn span(base: u32, span: oxc_span::Span) -> Span {
    Span::new(
        span.start.saturating_add(base),
        span.end.saturating_add(base),
    )
}

/// The symbol an identifier reference resolves to, if any.
pub(super) fn resolve(
    semantic: &Semantic<'_>,
    ident: &IdentifierReference<'_>,
) -> Option<SymbolId> {
    let reference = ident.reference_id.get()?;
    semantic.scoping().get_reference(reference).symbol_id()
}

/// The nearest function scope enclosing `scope` (or the module scope).
pub(super) fn function_scope(semantic: &Semantic<'_>, scope: ScopeId) -> ScopeId {
    let scoping = semantic.scoping();
    let mut last = scope;
    for ancestor in scoping.scope_ancestors(scope) {
        let flags = scoping.scope_flags(ancestor);
        if flags.is_function() || flags.is_arrow() || flags.is_top() {
            return ancestor;
        }
        last = ancestor;
    }
    last
}

struct Walker<'w, 'a> {
    semantic: &'w Semantic<'a>,
    base: u32,
    limits: &'w TsLimits,
    diagnostics: &'w mut Vec<Diagnostic>,
    depth: u32,
    depth_reported: bool,
    /// Scopes of the enclosing functions, innermost last.
    fn_scopes: Vec<ScopeId>,
    /// Named author functions being walked, innermost last (`None` for anonymous callbacks).
    fn_stack: Vec<Option<SymbolId>>,
    /// Calls between named author functions: caller, callee, call span.
    edges: Vec<(SymbolId, SymbolId, Span)>,
    /// Named author functions: symbol to (name, span of the name).
    functions: BTreeMap<SymbolId, (String, Span)>,
    checked: Checked,
}

impl<'w, 'a> Walker<'w, 'a> {
    fn sp(&self, span: oxc_span::Span) -> Span {
        span_of(self.base, span)
    }

    fn error(
        &mut self,
        code: Code,
        span: oxc_span::Span,
        message: impl Into<String>,
    ) -> &mut Diagnostic {
        let span = self.sp(span);
        self.diagnostics
            .push(Diagnostic::error(code, span, message));
        self.diagnostics.last_mut().expect("just pushed")
    }

    fn reject(&mut self, code: Code, span: oxc_span::Span, message: &str, help: &str) {
        let diagnostic = self.error(code, span, message);
        if !help.is_empty() {
            diagnostic.help = Some(help.to_owned());
        }
    }

    /// Enters one nesting level; returns false (after reporting once) when the limit is hit.
    fn enter(&mut self, at: oxc_span::Span) -> bool {
        self.depth += 1;
        if self.depth > self.limits.max_ast_depth {
            if !self.depth_reported {
                self.depth_reported = true;
                let limit = self.limits.max_ast_depth;
                self.reject(
                    Code::Ts012,
                    at,
                    &format!("nesting is deeper than {limit} levels"),
                    "split deeply nested code into named `const` steps or helper functions",
                );
            }
            self.depth -= 1;
            return false;
        }
        true
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn check_identifier(&mut self, name: &str, at: oxc_span::Span) {
        if name.len() > self.limits.max_identifier_bytes {
            let limit = self.limits.max_identifier_bytes;
            self.reject(
                Code::Ts012,
                at,
                &format!("identifier is {} bytes; the limit is {limit}", name.len()),
                "use a shorter name",
            );
        } else if !name.is_ascii() {
            // Non-ASCII names invite confusable look-alikes in reviewed code (`a` and Cyrillic
            // `а`); ids, parameters and state fields are ASCII anyway.
            self.reject(
                Code::Ts013,
                at,
                "identifiers must be ASCII",
                "use ASCII letters, digits, `_` and `$`; non-ASCII text belongs in labels",
            );
        }
    }

    fn string_literal(&mut self, literal: &StringLiteral<'_>) {
        let len = literal.span.size() as usize;
        if len > self.limits.max_string_bytes {
            let limit = self.limits.max_string_bytes;
            self.reject(
                Code::Ts012,
                literal.span,
                &format!("string literal is {len} bytes; the limit is {limit}"),
                "strings are only labels, ids and colour or property names",
            );
        } else if literal.value.as_str().is_none() {
            self.reject_non_unicode(literal.span);
        }
    }

    fn reject_non_unicode(&mut self, at: oxc_span::Span) {
        self.reject(
            Code::Ts013,
            at,
            "strings cannot contain lone UTF-16 surrogates",
            "use a Unicode character or a valid surrogate pair",
        );
    }

    fn sdk_name(&self, ident: &IdentifierReference<'_>) -> Option<&str> {
        resolve(self.semantic, ident)
            .and_then(|symbol| self.checked.imports.get(&symbol).map(String::as_str))
    }

    // -----------------------------------------------------------------------------------------
    // Module structure.

    fn module(&mut self, program: &Program<'a>) {
        if let Some(hashbang) = &program.hashbang {
            self.reject(
                Code::Ts013,
                hashbang.span,
                "a hashbang line is not allowed",
                "remove the `#!` line",
            );
        }
        // Imports first, so SDK bindings are known wherever they are used.
        for statement in &program.body {
            if let Statement::ImportDeclaration(import) = statement {
                self.import(import);
            }
        }
        let mut default_exports = 0usize;
        for statement in &program.body {
            match statement {
                Statement::ImportDeclaration(_) => {}
                Statement::ExportDefaultDeclaration(export) => {
                    default_exports += 1;
                    if default_exports > 1 {
                        self.reject(
                            Code::Ts013,
                            export.span,
                            "only one `export default` is allowed",
                            "",
                        );
                    }
                    match &export.declaration {
                        ExportDefaultDeclarationKind::FunctionDeclaration(function) => {
                            self.reject(
                                Code::Ts013,
                                function.span,
                                "the default export must be `defineScene({ ... })`",
                                "write `export default defineScene({ ... })`",
                            );
                        }
                        ExportDefaultDeclarationKind::ClassDeclaration(class) => {
                            self.reject(
                                Code::Ts003,
                                class.span,
                                "classes are not allowed",
                                "use records and functions",
                            );
                        }
                        ExportDefaultDeclarationKind::TSInterfaceDeclaration(interface) => {
                            self.reject(
                                Code::Ts013,
                                interface.span,
                                "the default export must be `defineScene({ ... })`",
                                "",
                            );
                        }
                        other => {
                            if let Some(expression) = other.as_expression() {
                                self.expr(expression);
                            }
                        }
                    }
                }
                Statement::ExportNamedDeclaration(export) => {
                    self.reject(
                        Code::Ts013,
                        export.span,
                        "named exports are not allowed",
                        "the module exports only `export default defineScene(...)`",
                    );
                }
                Statement::ExportDeclaration(export) => {
                    self.reject(
                        Code::Ts013,
                        export.span,
                        "named exports are not allowed",
                        "remove `export`; the module exports only the default scene",
                    );
                }
                Statement::ExportAllDeclaration(export) => {
                    self.reject(
                        Code::Ts001,
                        export.span,
                        "re-exports load other modules",
                        "",
                    );
                }
                Statement::ExportFromDeclaration(export) => {
                    self.reject(
                        Code::Ts001,
                        export.span,
                        "re-exports load other modules",
                        "",
                    );
                }
                Statement::TSExportAssignment(export) => {
                    self.reject(
                        Code::Ts013,
                        export.span,
                        "`export =` is not allowed",
                        "write `export default defineScene(...)`",
                    );
                }
                Statement::VariableDeclaration(declaration) => {
                    if declaration.kind == VariableDeclarationKind::Let {
                        self.reject(
                            Code::Ts010,
                            declaration.span,
                            "module-level `let` is mutable shared state",
                            "use `const`; programs are pure functions",
                        );
                    }
                    self.variable_declaration(declaration);
                }
                Statement::FunctionDeclaration(function) => self.function(function, true),
                Statement::TSTypeAliasDeclaration(alias) => self.type_alias(alias),
                Statement::TSInterfaceDeclaration(interface) => self.interface(interface),
                Statement::EmptyStatement(_) => {}
                other => self.module_statement(other),
            }
        }
        if default_exports == 0 {
            self.diagnostics.push(
                Diagnostic::error(
                    Code::Ts013,
                    Span::new(self.base, self.base),
                    "the module has no `export default defineScene(...)`",
                )
                .with_help(
                    "end the module with `export default defineScene({ id, params, layers })`",
                ),
            );
        }
    }

    fn module_statement(&mut self, statement: &Statement<'a>) {
        match statement {
            Statement::ClassDeclaration(class) => {
                self.reject(
                    Code::Ts003,
                    class.span,
                    "classes are not allowed",
                    "use records and functions",
                );
            }
            Statement::TSEnumDeclaration(declaration) => {
                self.reject(
                    Code::Ts013,
                    declaration.span,
                    "enums are not allowed",
                    "use `const` values or a `param.choice`",
                );
            }
            Statement::TSNamespaceDeclaration(declaration) => {
                self.reject(
                    Code::Ts013,
                    declaration.span,
                    "namespaces are not allowed",
                    "",
                );
            }
            Statement::TSExternalModuleDeclaration(declaration) => {
                self.reject(
                    Code::Ts001,
                    declaration.span,
                    "module declarations are not allowed",
                    "import from \"@asciiwall/sdk\" only",
                );
            }
            Statement::TSGlobalDeclaration(declaration) => {
                self.reject(
                    Code::Ts002,
                    declaration.span,
                    "global declarations are not allowed",
                    "",
                );
            }
            Statement::TSImportEqualsDeclaration(declaration) => {
                self.reject(
                    Code::Ts001,
                    declaration.span,
                    "`import =` loads modules",
                    "import from \"@asciiwall/sdk\" only",
                );
            }
            Statement::TSNamespaceExportDeclaration(declaration) => {
                self.reject(
                    Code::Ts013,
                    declaration.span,
                    "namespace exports are not allowed",
                    "",
                );
            }
            other => {
                // Executable statements at module scope: walk them for precise errors, then
                // reject the statement itself.
                let at = statement_span(other);
                self.reject(
                    Code::Ts013,
                    at,
                    "module scope holds only imports, declarations and the default export",
                    "move the code into a function",
                );
            }
        }
    }

    fn import(&mut self, import: &ImportDeclaration<'a>) {
        if import.source.value.as_str() != Some(SDK_MODULE) {
            self.reject(
                Code::Ts001,
                import.source.span,
                &format!(
                    "imports from \"{}\" are not allowed",
                    import.source.value.display()
                ),
                "import only from \"@asciiwall/sdk\"; programs have no I/O or module loading",
            );
            return;
        }
        if import.phase.is_some() || import.with_clause.is_some() {
            self.reject(
                Code::Ts001,
                import.span,
                "import phases and attributes are not allowed",
                "",
            );
        }
        let Some(specifiers) = &import.specifiers else {
            return;
        };
        for specifier in specifiers {
            match specifier {
                ImportDeclarationSpecifier::ImportSpecifier(specifier) => {
                    let imported = specifier.imported.name();
                    let name = imported.as_str();
                    if !sdk_surface::is_export(name) {
                        let diagnostic = self.error(
                            Code::Ty004,
                            specifier.imported.span(),
                            format!("\"@asciiwall/sdk\" has no export `{name}`"),
                        );
                        diagnostic.help = suggest(name, sdk_exports())
                            .map(|best| format!("did you mean `{best}`?"));
                        continue;
                    }
                    if let Some(symbol) = specifier.local.symbol_id.get() {
                        self.checked.imports.insert(symbol, name.to_owned());
                    }
                }
                ImportDeclarationSpecifier::ImportDefaultSpecifier(specifier) => {
                    self.reject(
                        Code::Ts013,
                        specifier.span,
                        "the SDK has no default export",
                        "use named imports: `import { defineScene } from \"@asciiwall/sdk\"`",
                    );
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(specifier) => {
                    self.reject(
                        Code::Ts013,
                        specifier.span,
                        "namespace imports are not allowed",
                        "use named imports: `import { math, vec2 } from \"@asciiwall/sdk\"`",
                    );
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Declarations and functions.

    fn variable_declaration(&mut self, declaration: &VariableDeclaration<'a>) {
        match declaration.kind {
            VariableDeclarationKind::Const | VariableDeclarationKind::Let => {}
            VariableDeclarationKind::Var => {
                self.reject(
                    Code::Ts013,
                    declaration.span,
                    "`var` is not allowed",
                    "use `const` or `let`",
                );
                return;
            }
            _ => {
                self.reject(
                    Code::Ts013,
                    declaration.span,
                    "`using` declarations are not allowed",
                    "use `const`",
                );
                return;
            }
        }
        if declaration.declare {
            self.reject(
                Code::Ts002,
                declaration.span,
                "ambient `declare` introduces globals",
                "",
            );
        }
        for declarator in &declaration.declarations {
            let BindingPattern::BindingIdentifier(id) = &declarator.id else {
                self.reject(
                    Code::Ts013,
                    declarator.id.span(),
                    "destructuring is not allowed",
                    "declare each value with its own `const`",
                );
                continue;
            };
            self.check_identifier(id.name.as_str(), id.span);
            if let Some(annotation) = &declarator.type_annotation {
                self.ty(&annotation.type_annotation);
            }
            match &declarator.init {
                Some(Expression::ArrowFunctionExpression(arrow))
                    if declaration.kind == VariableDeclarationKind::Const =>
                {
                    self.arrow(arrow, id.symbol_id.get(), id.name.as_str(), id.span);
                }
                Some(Expression::FunctionExpression(function))
                    if declaration.kind == VariableDeclarationKind::Const =>
                {
                    if let Some(symbol) = id.symbol_id.get() {
                        self.functions
                            .insert(symbol, (id.name.to_string(), self.sp(id.span)));
                    }
                    self.function_body(function, id.symbol_id.get());
                }
                Some(init) => self.expr(init),
                None => {
                    if declaration.kind == VariableDeclarationKind::Const {
                        // oxc reports a missing initializer of `const`; nothing more to add.
                    } else {
                        self.reject(
                            Code::Ts013,
                            declarator.span,
                            "`let` needs an initial value",
                            "write `let x = 0;`",
                        );
                    }
                }
            }
        }
    }

    fn function(&mut self, function: &Function<'a>, named: bool) {
        let symbol = function.id.as_ref().and_then(|id| id.symbol_id.get());
        if named && let Some(id) = &function.id {
            self.check_identifier(id.name.as_str(), id.span);
            if let Some(symbol) = symbol {
                self.functions
                    .insert(symbol, (id.name.to_string(), self.sp(id.span)));
            }
        }
        self.function_body(function, symbol);
    }

    fn function_body(&mut self, function: &Function<'a>, symbol: Option<SymbolId>) {
        if function.r#async {
            self.reject(
                Code::Ts007,
                function.span,
                "async functions are not allowed",
                "programs run synchronously in one step",
            );
        }
        if function.generator {
            self.reject(
                Code::Ts007,
                function.span,
                "generators are not allowed",
                "use a bounded `for` loop",
            );
        }
        if function.declare {
            self.reject(
                Code::Ts002,
                function.span,
                "ambient function declarations introduce globals",
                "",
            );
        }
        if let Some(this_param) = &function.this_param {
            self.reject(
                Code::Ts003,
                this_param.span,
                "`this` parameters are not allowed",
                "",
            );
        }
        if let Some(parameters) = &function.type_parameters {
            self.reject(
                Code::Ts013,
                parameters.span,
                "generic functions are not allowed",
                "write the concrete types; helpers are specialised where they are called",
            );
        }
        self.functions_count();
        self.params(&function.params);
        if let Some(annotation) = &function.return_type {
            self.ty(&annotation.type_annotation);
        }
        let Some(body) = &function.body else {
            self.reject(Code::Ts013, function.span, "a function needs a body", "");
            return;
        };
        self.with_function(function.scope_id.get(), symbol, |walker| {
            walker.directives(&body.directives);
            for statement in &body.statements {
                walker.stmt(statement);
            }
        });
    }

    fn arrow(
        &mut self,
        arrow: &ArrowFunctionExpression<'a>,
        symbol: Option<SymbolId>,
        name: &str,
        name_span: oxc_span::Span,
    ) {
        if let Some(symbol) = symbol {
            self.functions
                .insert(symbol, (name.to_owned(), self.sp(name_span)));
        }
        self.arrow_body(arrow, symbol);
    }

    fn arrow_body(&mut self, arrow: &ArrowFunctionExpression<'a>, symbol: Option<SymbolId>) {
        if arrow.r#async {
            self.reject(
                Code::Ts007,
                arrow.span,
                "async functions are not allowed",
                "programs run synchronously in one step",
            );
        }
        if let Some(parameters) = &arrow.type_parameters {
            self.reject(
                Code::Ts013,
                parameters.span,
                "generic functions are not allowed",
                "write the concrete types",
            );
        }
        self.functions_count();
        self.params(&arrow.params);
        if let Some(annotation) = &arrow.return_type {
            self.ty(&annotation.type_annotation);
        }
        self.with_function(arrow.scope_id.get(), symbol, |walker| match &arrow.body {
            ArrowFunctionBody::FunctionBody(body) => {
                walker.directives(&body.directives);
                for statement in &body.statements {
                    walker.stmt(statement);
                }
            }
            other => {
                if let Some(expression) = other.as_expression() {
                    walker.expr(expression);
                }
            }
        });
    }

    fn functions_count(&mut self) {
        // Counted on entry; reported once.
        let count = self.functions.len();
        if count == self.limits.max_functions + 1 {
            let limit = self.limits.max_functions;
            self.diagnostics.push(Diagnostic::error(
                Code::Ts012,
                Span::new(self.base, self.base),
                format!("the module declares more than {limit} functions"),
            ));
        }
    }

    fn with_function(
        &mut self,
        scope: Option<ScopeId>,
        symbol: Option<SymbolId>,
        body: impl FnOnce(&mut Self),
    ) {
        if let Some(scope) = scope {
            self.fn_scopes.push(scope);
        }
        self.fn_stack.push(symbol);
        body(self);
        self.fn_stack.pop();
        if scope.is_some() {
            self.fn_scopes.pop();
        }
    }

    fn directives(&mut self, directives: &[Directive<'a>]) {
        for directive in directives {
            if directive.directive.as_str() != "use strict" {
                self.reject(
                    Code::Ts013,
                    directive.span,
                    "directives other than \"use strict\" are not allowed",
                    "",
                );
            }
        }
    }

    fn params(&mut self, params: &FormalParameters<'a>) {
        if let Some(rest) = &params.rest {
            self.reject(
                Code::Ts009,
                rest.span,
                "rest parameters have no fixed length",
                "list each parameter",
            );
        }
        for param in &params.items {
            if !param.decorators.is_empty() {
                self.reject(Code::Ts013, param.span, "decorators are not allowed", "");
            }
            if param.accessibility.is_some() || param.readonly {
                self.reject(
                    Code::Ts013,
                    param.span,
                    "parameter properties are not allowed",
                    "",
                );
            }
            if param.initializer.is_some() {
                self.reject(
                    Code::Ts013,
                    param.span,
                    "default parameter values are not allowed",
                    "pass every argument explicitly",
                );
            }
            if param.optional {
                self.reject(
                    Code::Ts013,
                    param.span,
                    "optional parameters are not allowed",
                    "pass every argument explicitly",
                );
            }
            match &param.pattern {
                BindingPattern::BindingIdentifier(id) => {
                    self.check_identifier(id.name.as_str(), id.span)
                }
                other => self.reject(
                    Code::Ts013,
                    other.span(),
                    "destructuring parameters are not allowed",
                    "take the record and read its fields",
                ),
            }
            if let Some(annotation) = &param.type_annotation {
                self.ty(&annotation.type_annotation);
            }
        }
    }

    fn type_alias(&mut self, alias: &TSTypeAliasDeclaration<'a>) {
        self.check_identifier(alias.id.name.as_str(), alias.id.span);
        if alias.declare {
            self.reject(
                Code::Ts002,
                alias.span,
                "ambient declarations are not allowed",
                "",
            );
        }
        if let Some(parameters) = &alias.type_parameters {
            self.reject(
                Code::Ts013,
                parameters.span,
                "generic type aliases are not allowed",
                "",
            );
        }
        self.ty(&alias.type_annotation);
    }

    fn interface(&mut self, interface: &TSInterfaceDeclaration<'a>) {
        self.check_identifier(interface.id.name.as_str(), interface.id.span);
        if interface.declare {
            self.reject(
                Code::Ts002,
                interface.span,
                "ambient declarations are not allowed",
                "",
            );
        }
        if let Some(parameters) = &interface.type_parameters {
            self.reject(
                Code::Ts013,
                parameters.span,
                "generic interfaces are not allowed",
                "",
            );
        }
        if let Some(heritage) = interface.extends.first() {
            self.reject(
                Code::Ts003,
                heritage.span,
                "interface inheritance is not allowed",
                "list the fields",
            );
        }
        for member in &interface.body.body {
            self.signature(member);
        }
    }

    fn signature(&mut self, member: &TSSignature<'a>) {
        match member {
            TSSignature::TSPropertySignature(property) => {
                if property.computed {
                    self.reject(
                        Code::Ts009,
                        property.span,
                        "computed field names are not allowed",
                        "",
                    );
                }
                if property.optional {
                    self.reject(
                        Code::Ts013,
                        property.span,
                        "optional fields are not allowed",
                        "records have a fixed shape",
                    );
                }
                if let Some(annotation) = &property.type_annotation {
                    self.ty(&annotation.type_annotation);
                }
            }
            TSSignature::TSMethodSignature(method) => {
                self.reject(
                    Code::Ts010,
                    method.span,
                    "methods are not allowed in records",
                    "records hold values only",
                );
            }
            TSSignature::TSIndexSignature(index) => {
                self.reject(
                    Code::Ts009,
                    index.span,
                    "index signatures have no fixed shape",
                    "list the fields",
                );
            }
            TSSignature::TSCallSignatureDeclaration(signature) => {
                self.reject(
                    Code::Ts010,
                    signature.span,
                    "call signatures are not allowed",
                    "",
                );
            }
            TSSignature::TSConstructSignatureDeclaration(signature) => {
                self.reject(
                    Code::Ts003,
                    signature.span,
                    "construct signatures are not allowed",
                    "",
                );
            }
        }
    }

    /// Types are walked for depth and size only; the lowering resolves them.
    fn ty(&mut self, ty: &TSType<'a>) {
        if !self.enter(ty.span()) {
            return;
        }
        match ty {
            TSType::TSUnionType(union) => {
                for member in &union.types {
                    self.ty(member);
                }
            }
            TSType::TSTupleType(tuple) => {
                for element in &tuple.element_types {
                    if let Some(element) = element.as_ts_type() {
                        self.ty(element);
                    } else {
                        self.reject(
                            Code::Ts009,
                            element.span(),
                            "optional and rest tuple elements have no fixed length",
                            "",
                        );
                    }
                }
            }
            TSType::TSArrayType(array) => {
                self.reject(
                    Code::Ts009,
                    array.span,
                    "arrays have no fixed length",
                    "use a fixed-length tuple such as `[number, number]`",
                );
            }
            TSType::TSTypeLiteral(literal) => {
                for member in &literal.members {
                    self.signature(member);
                }
            }
            TSType::TSParenthesizedType(inner) => self.ty(&inner.type_annotation),
            TSType::TSNamedTupleMember(member) => {
                if let Some(element) = member.element_type.as_ts_type() {
                    self.ty(element);
                }
            }
            TSType::TSTypeReference(reference) => {
                if let Some(arguments) = &reference.type_arguments {
                    for argument in &arguments.params {
                        self.ty(argument);
                    }
                }
            }
            TSType::TSFunctionType(function) => {
                self.reject(
                    Code::Ts010,
                    function.span,
                    "function types are not allowed",
                    "functions are not values",
                );
            }
            TSType::TSImportType(import) => {
                self.reject(
                    Code::Ts001,
                    import.span,
                    "`import()` types load other modules",
                    "",
                );
            }
            TSType::TSConstructorType(constructor) => {
                self.reject(
                    Code::Ts003,
                    constructor.span,
                    "constructor types are not allowed",
                    "",
                );
            }
            _ => {}
        }
        self.leave();
    }

    // -----------------------------------------------------------------------------------------
    // Statements.

    fn stmt(&mut self, statement: &Statement<'a>) {
        let at = statement_span(statement);
        if !self.enter(at) {
            return;
        }
        self.stmt_inner(statement);
        self.leave();
    }

    fn stmt_inner(&mut self, statement: &Statement<'a>) {
        match statement {
            Statement::BlockStatement(block) => {
                for statement in &block.body {
                    self.stmt(statement);
                }
            }
            Statement::EmptyStatement(_) => {}
            Statement::ExpressionStatement(statement) => self.effect(&statement.expression, true),
            Statement::VariableDeclaration(declaration) => self.variable_declaration(declaration),
            Statement::FunctionDeclaration(function) => self.function(function, true),
            Statement::IfStatement(statement) => {
                self.expr(&statement.test);
                self.stmt(&statement.consequent);
                if let Some(alternate) = &statement.alternate {
                    self.stmt(alternate);
                }
            }
            Statement::ForStatement(statement) => {
                match &statement.init {
                    Some(ForStatementInit::VariableDeclaration(declaration)) => {
                        self.variable_declaration(declaration)
                    }
                    Some(init) => {
                        if let Some(expression) = init.as_expression() {
                            self.effect(expression, false);
                        }
                    }
                    None => {}
                }
                if let Some(test) = &statement.test {
                    self.expr(test);
                }
                if let Some(update) = &statement.update {
                    self.effect(update, false);
                }
                self.stmt(&statement.body);
            }
            Statement::ForOfStatement(statement) => {
                if statement.r#await {
                    self.reject(
                        Code::Ts007,
                        statement.span,
                        "`for await` is not allowed",
                        "",
                    );
                }
                if !self.is_range_call(&statement.right) {
                    self.reject(
                        Code::Ts004,
                        statement.right.span(),
                        "`for...of` iterates only over `range(n)`",
                        "write `for (const i of range(n))` with a constant `n`",
                    );
                } else {
                    self.expr(&statement.right);
                }
                match &statement.left {
                    ForStatementLeft::VariableDeclaration(declaration) => {
                        self.variable_declaration(declaration)
                    }
                    other => self.reject(
                        Code::Ts013,
                        other.span(),
                        "declare the loop variable with `const`",
                        "",
                    ),
                }
                self.stmt(&statement.body);
            }
            Statement::ReturnStatement(statement) => {
                if let Some(argument) = &statement.argument {
                    self.expr(argument);
                }
            }
            Statement::BreakStatement(statement) => {
                if let Some(label) = &statement.label {
                    self.reject(
                        Code::Ts004,
                        label.span,
                        "labels are not allowed",
                        "break out of the innermost loop",
                    );
                }
            }
            Statement::ContinueStatement(statement) => {
                if let Some(label) = &statement.label {
                    self.reject(
                        Code::Ts004,
                        label.span,
                        "labels are not allowed",
                        "continue the innermost loop",
                    );
                }
            }
            Statement::WhileStatement(statement) => {
                self.reject(
                    Code::Ts004,
                    statement.span,
                    "`while` loops are unbounded",
                    "use `for (const i of range(n))` and `break`",
                );
            }
            Statement::DoWhileStatement(statement) => {
                self.reject(
                    Code::Ts004,
                    statement.span,
                    "`do...while` loops are unbounded",
                    "use `for (const i of range(n))` and `break`",
                );
            }
            Statement::ForInStatement(statement) => {
                self.reject(
                    Code::Ts004,
                    statement.span,
                    "`for...in` enumerates object keys",
                    "iterate with `for (const i of range(n))`",
                );
            }
            Statement::LabeledStatement(statement) => {
                self.reject(
                    Code::Ts004,
                    statement.label.span,
                    "labels are not allowed",
                    "",
                );
                self.stmt(&statement.body);
            }
            Statement::TryStatement(statement) => {
                self.reject(
                    Code::Ts008,
                    statement.span,
                    "`try` is not allowed",
                    "every operation is total; there are no exceptions",
                );
            }
            Statement::ThrowStatement(statement) => {
                self.reject(
                    Code::Ts008,
                    statement.span,
                    "`throw` is not allowed",
                    "every operation is total; there are no exceptions",
                );
            }
            Statement::SwitchStatement(statement) => {
                self.reject(
                    Code::Ts013,
                    statement.span,
                    "`switch` is not allowed",
                    "use `if`/`else`",
                );
            }
            Statement::WithStatement(statement) => {
                self.reject(Code::Ts013, statement.span, "`with` is not allowed", "");
            }
            Statement::DebuggerStatement(statement) => {
                self.reject(Code::Ts013, statement.span, "`debugger` is not allowed", "");
            }
            Statement::ClassDeclaration(class) => {
                self.reject(
                    Code::Ts003,
                    class.span,
                    "classes are not allowed",
                    "use records and functions",
                );
            }
            Statement::TSTypeAliasDeclaration(alias) => self.type_alias(alias),
            Statement::TSInterfaceDeclaration(interface) => self.interface(interface),
            Statement::ImportDeclaration(import) => {
                self.reject(
                    Code::Ts013,
                    import.span,
                    "imports must be at module scope",
                    "",
                );
            }
            other => {
                self.reject(
                    Code::Ts013,
                    statement_span(other),
                    "this statement is not part of the authoring subset",
                    "",
                );
            }
        }
    }

    /// An expression evaluated for its effect: an assignment, an update or nothing.
    fn effect(&mut self, expression: &Expression<'a>, statement: bool) {
        match expression.without_parentheses() {
            Expression::AssignmentExpression(assignment) => {
                if !self.enter(assignment.span) {
                    return;
                }
                self.assignment(assignment);
                self.leave();
            }
            Expression::UpdateExpression(update) => {
                if !self.enter(update.span) {
                    return;
                }
                self.update(update);
                self.leave();
            }
            other => {
                self.expr(other);
                if statement {
                    self.reject(
                        Code::Ts013,
                        other.span(),
                        "this expression statement has no effect",
                        "programs are pure: use the value in a declaration or a `return`",
                    );
                } else {
                    self.reject(
                        Code::Ts013,
                        other.span(),
                        "only an assignment or `i++` is allowed here",
                        "",
                    );
                }
            }
        }
    }

    fn assignment(&mut self, assignment: &AssignmentExpression<'a>) {
        use AssignmentOperator as Op;
        match assignment.operator {
            Op::Assign
            | Op::Addition
            | Op::Subtraction
            | Op::Multiplication
            | Op::Division
            | Op::Remainder => {}
            other => {
                self.reject(
                    Code::Ts013,
                    assignment.span,
                    &format!("the `{}` operator is not allowed", other.as_str()),
                    "use `=`, `+=`, `-=`, `*=`, `/=` or `%=`",
                );
            }
        }
        match &assignment.left {
            AssignmentTarget::AssignmentTargetIdentifier(ident) => {
                self.write_target(ident, assignment.span)
            }
            AssignmentTarget::StaticMemberExpression(member) => {
                self.member_target(&member.object, assignment.span);
                self.property_name(member.property.name.as_str(), member.property.span);
            }
            AssignmentTarget::ComputedMemberExpression(member) => {
                self.member_target(&member.object, assignment.span);
                self.computed_key(&member.expression);
            }
            other => {
                self.reject(
                    Code::Ts013,
                    other.span(),
                    "only variables and their fields can be assigned",
                    "",
                );
            }
        }
        self.expr(&assignment.right);
    }

    fn member_target(&mut self, object: &Expression<'a>, at: oxc_span::Span) {
        match object.without_parentheses() {
            Expression::Identifier(ident) => self.write_target(ident, at),
            Expression::StaticMemberExpression(member) => {
                self.member_target(&member.object, at);
                self.property_name(member.property.name.as_str(), member.property.span);
            }
            Expression::ComputedMemberExpression(member) => {
                self.member_target(&member.object, at);
                self.computed_key(&member.expression);
            }
            other => self.reject(
                Code::Ts013,
                other.span(),
                "only variables and their fields can be assigned",
                "",
            ),
        }
    }

    fn update(&mut self, update: &UpdateExpression<'a>) {
        match &update.argument {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(ident) => {
                self.write_target(ident, update.span)
            }
            other => self.reject(
                Code::Ts013,
                other.span(),
                "`++` and `--` apply only to local counters",
                "",
            ),
        }
    }

    /// Assignment to `ident`: it must be a local of the innermost function (SDK-TS010).
    fn write_target(&mut self, ident: &IdentifierReference<'a>, at: oxc_span::Span) {
        self.check_identifier(ident.name.as_str(), ident.span);
        let Some(symbol) = resolve(self.semantic, ident) else {
            self.global(ident);
            return;
        };
        let scoping = self.semantic.scoping();
        let declared = function_scope(self.semantic, scoping.symbol_scope_id(symbol));
        let current = self.fn_scopes.last().copied();
        if current != Some(declared) {
            let declared_at = self.sp(scoping.symbol_span(symbol));
            let name = ident.name.as_str();
            let diagnostic = self.error(
                Code::Ts010,
                at,
                format!("`{name}` belongs to an enclosing scope and cannot be changed here"),
            );
            diagnostic
                .secondary
                .push(crate::diagnostics::Label::new(declared_at, "declared here"));
            diagnostic.help = Some("functions are pure: return the new value instead".to_owned());
        }
    }

    // -----------------------------------------------------------------------------------------
    // Expressions.

    fn expr(&mut self, expression: &Expression<'a>) {
        if !self.enter(expression.span()) {
            return;
        }
        self.expr_inner(expression);
        self.leave();
    }

    /// An expression where a function value is allowed (a layer callback or a named helper).
    fn expr_fn_ok(&mut self, expression: &Expression<'a>) {
        match expression.without_parentheses() {
            Expression::ArrowFunctionExpression(arrow) => {
                if self.enter(arrow.span) {
                    self.arrow_body(arrow, None);
                    self.leave();
                }
            }
            Expression::FunctionExpression(function) => {
                if self.enter(function.span) {
                    self.function_body(function, None);
                    self.leave();
                }
            }
            other => self.expr(other),
        }
    }

    fn expr_inner(&mut self, expression: &Expression<'a>) {
        match expression {
            Expression::BooleanLiteral(_) | Expression::NullLiteral(_) => {}
            Expression::NumericLiteral(literal) => {
                let len = literal.span.size() as usize;
                if len > self.limits.max_numeric_bytes {
                    let limit = self.limits.max_numeric_bytes;
                    self.reject(
                        Code::Ts012,
                        literal.span,
                        &format!("numeric literal is {len} bytes; the limit is {limit}"),
                        "",
                    );
                }
            }
            Expression::StringLiteral(literal) => self.string_literal(literal),
            Expression::BigIntLiteral(literal) => {
                self.reject(
                    Code::Ts013,
                    literal.span,
                    "BigInt literals are not allowed",
                    "use `number` or `int`",
                );
            }
            Expression::RegExpLiteral(literal) => {
                self.reject(
                    Code::Ts011,
                    literal.span,
                    "regular expressions are not allowed",
                    "strings are not data in programs",
                );
            }
            Expression::TemplateLiteral(template) => {
                if template.expressions.is_empty() {
                    let len = template.span.size() as usize;
                    if len > self.limits.max_string_bytes {
                        self.reject(
                            Code::Ts012,
                            template.span,
                            "template literal is too long",
                            "",
                        );
                    } else if template.quasis.iter().any(|quasi| {
                        quasi
                            .value
                            .cooked
                            .is_some_and(|text| text.as_str().is_none())
                    }) {
                        self.reject_non_unicode(template.span);
                    }
                } else {
                    self.reject(
                        Code::Ts011,
                        template.span,
                        "template literals with `${}` build strings at runtime",
                        "strings are only literals in declarations",
                    );
                }
            }
            Expression::TaggedTemplateExpression(tagged) => {
                self.reject(
                    Code::Ts011,
                    tagged.span,
                    "tagged templates are not allowed",
                    "",
                );
            }
            Expression::Identifier(ident) => self.read(ident),
            Expression::Super(node) => {
                self.reject(Code::Ts003, node.span, "`super` is not allowed", "")
            }
            Expression::ThisExpression(node) => {
                self.reject(
                    Code::Ts003,
                    node.span,
                    "`this` is not allowed",
                    "pass values as parameters",
                );
            }
            Expression::ArrayExpression(array) => {
                for element in &array.elements {
                    match element {
                        ArrayExpressionElement::SpreadElement(spread) => {
                            self.reject(
                                Code::Ts009,
                                spread.span,
                                "array spread has no fixed length",
                                "list the elements",
                            );
                        }
                        ArrayExpressionElement::Elision(hole) => {
                            self.reject(Code::Ts013, hole.span, "array holes are not allowed", "");
                        }
                        other => {
                            if let Some(element) = other.as_expression() {
                                self.expr(element);
                            }
                        }
                    }
                }
            }
            Expression::ObjectExpression(object) => self.object(object, false),
            Expression::ArrowFunctionExpression(arrow) => {
                self.reject(
                    Code::Ts010,
                    arrow.span,
                    "functions are not values",
                    "declare a named helper with `const f = (...) => ...` and call it",
                );
                self.arrow_body(arrow, None);
            }
            Expression::FunctionExpression(function) => {
                self.reject(
                    Code::Ts010,
                    function.span,
                    "functions are not values",
                    "declare a named helper function and call it",
                );
                self.function_body(function, None);
            }
            Expression::AssignmentExpression(assignment) => {
                self.reject(
                    Code::Ts013,
                    assignment.span,
                    "an assignment cannot be used as a value",
                    "assign in its own statement",
                );
                self.assignment(assignment);
            }
            Expression::UpdateExpression(update) => {
                self.reject(
                    Code::Ts013,
                    update.span,
                    "`++` and `--` cannot be used as values",
                    "write `i += 1;` as a statement",
                );
            }
            Expression::AwaitExpression(node) => {
                self.reject(
                    Code::Ts007,
                    node.span,
                    "`await` is not allowed",
                    "programs run synchronously in one step",
                );
            }
            Expression::YieldExpression(node) => {
                self.reject(Code::Ts007, node.span, "`yield` is not allowed", "")
            }
            Expression::BinaryExpression(binary) => self.binary(binary),
            Expression::LogicalExpression(logical) => {
                if logical.operator == LogicalOperator::Coalesce {
                    self.reject(
                        Code::Ts013,
                        logical.span,
                        "`??` is not allowed",
                        "values are never null or undefined; use a ternary",
                    );
                }
                self.expr(&logical.left);
                self.expr(&logical.right);
            }
            Expression::ConditionalExpression(conditional) => {
                self.expr(&conditional.test);
                self.expr(&conditional.consequent);
                self.expr(&conditional.alternate);
            }
            Expression::UnaryExpression(unary) => self.unary(unary),
            Expression::CallExpression(call) => self.call(call),
            Expression::NewExpression(node) => {
                self.reject(
                    Code::Ts003,
                    node.span,
                    "`new` is not allowed",
                    "build values with SDK functions and object literals",
                );
            }
            Expression::ImportExpression(node) => {
                self.reject(Code::Ts001, node.span, "dynamic `import()` loads code", "");
            }
            Expression::ChainExpression(node) => {
                self.reject(
                    Code::Ts013,
                    node.span,
                    "optional chaining is not allowed",
                    "values always exist; use `.`",
                );
            }
            Expression::ClassExpression(class) => {
                self.reject(Code::Ts003, class.span, "classes are not allowed", "")
            }
            Expression::ParenthesizedExpression(inner) => self.expr(&inner.expression),
            Expression::SequenceExpression(node) => {
                self.reject(
                    Code::Ts013,
                    node.span,
                    "the comma operator is not allowed",
                    "use separate statements",
                );
            }
            Expression::StaticMemberExpression(member) => {
                self.property_name(member.property.name.as_str(), member.property.span);
                self.expr(&member.object);
            }
            Expression::ComputedMemberExpression(member) => {
                self.expr(&member.object);
                self.computed_key(&member.expression);
            }
            Expression::PrivateFieldExpression(node) => {
                self.reject(Code::Ts003, node.span, "private fields are not allowed", "")
            }
            Expression::PrivateInExpression(node) => {
                self.reject(Code::Ts008, node.span, "`in` checks are not allowed", "")
            }
            Expression::ImportMeta(node) => {
                self.reject(Code::Ts001, node.span, "`import.meta` is not allowed", "");
            }
            Expression::NewTarget(node) => {
                self.reject(Code::Ts003, node.span, "`new.target` is not allowed", "");
            }
            Expression::TSAsExpression(node) => {
                if is_const_assertion(&node.type_annotation) {
                    self.expr(&node.expression);
                } else {
                    self.reject(
                        Code::Ts013,
                        node.span,
                        "type assertions are not allowed",
                        "the checker infers types; use `int()` or `num()` to convert",
                    );
                }
            }
            Expression::TSSatisfiesExpression(node) => {
                self.expr(&node.expression);
                self.ty(&node.type_annotation);
            }
            Expression::TSTypeAssertion(node) => {
                self.reject(
                    Code::Ts013,
                    node.span,
                    "type assertions are not allowed",
                    "",
                );
            }
            Expression::TSNonNullExpression(node) => {
                self.reject(
                    Code::Ts013,
                    node.span,
                    "non-null assertions are not allowed",
                    "values are never null",
                );
            }
            Expression::TSInstantiationExpression(node) => {
                self.reject(
                    Code::Ts013,
                    node.span,
                    "explicit type arguments are only allowed on `particles<State>(...)`",
                    "",
                );
            }
            other => {
                self.reject(
                    Code::Ts013,
                    other.span(),
                    "this expression is not part of the authoring subset",
                    "",
                );
            }
        }
    }

    fn object(&mut self, object: &ObjectExpression<'a>, callbacks: bool) {
        for property in &object.properties {
            match property {
                ObjectPropertyKind::ObjectProperty(property) => {
                    match property.kind {
                        PropertyKind::Init => {}
                        PropertyKind::Get | PropertyKind::Set => {
                            self.reject(
                                Code::Ts008,
                                property.span,
                                "getters and setters are not allowed",
                                "records hold plain values",
                            );
                            continue;
                        }
                    }
                    if property.method {
                        self.reject(
                            Code::Ts010,
                            property.span,
                            "methods are not allowed in records",
                            "records hold values only",
                        );
                        continue;
                    }
                    if property.computed {
                        self.reject(
                            Code::Ts009,
                            property.key.span(),
                            "computed keys are not allowed",
                            "write the field name",
                        );
                    } else if let Some(name) = property.key.static_name() {
                        if let Some(name) = name.as_str() {
                            self.property_name(name, property.key.span());
                        } else {
                            self.reject_non_unicode(property.key.span());
                        }
                    }
                    if callbacks {
                        self.expr_fn_ok(&property.value);
                    } else {
                        self.expr(&property.value);
                    }
                }
                ObjectPropertyKind::SpreadProperty(spread) => self.expr(&spread.argument),
            }
        }
    }

    fn property_name(&mut self, name: &str, at: oxc_span::Span) {
        self.check_identifier(name, at);
        if PROTOTYPE_NAMES.contains(&name) {
            self.reject(
                Code::Ts003,
                at,
                &format!("`{name}` reaches prototypes or object identity"),
                "records have fixed fields only",
            );
        }
    }

    fn computed_key(&mut self, key: &Expression<'a>) {
        match key.without_parentheses() {
            Expression::NumericLiteral(_) => {}
            Expression::StringLiteral(literal) => self.string_literal(literal),
            Expression::Identifier(ident) => self.read(ident),
            other => {
                self.reject(
                    Code::Ts009,
                    other.span(),
                    "computed access needs a constant index or a loop counter",
                    "index fixed tuples with a literal or a loop counter; read record fields with `.name`",
                );
            }
        }
    }

    fn binary(&mut self, binary: &BinaryExpression<'a>) {
        use BinaryOperator as Op;
        match binary.operator {
            Op::In => self.reject(
                Code::Ts008,
                binary.span,
                "the `in` operator is reflection",
                "records have fixed fields",
            ),
            Op::Instanceof => {
                self.reject(Code::Ts008, binary.span, "`instanceof` is reflection", "")
            }
            Op::Exponential => self.reject(
                Code::Ts013,
                binary.span,
                "`**` is not allowed",
                "use `math.pow(x, y)`",
            ),
            Op::ShiftLeft
            | Op::ShiftRight
            | Op::ShiftRightZeroFill
            | Op::BitwiseOR
            | Op::BitwiseXOR
            | Op::BitwiseAnd => {
                self.reject(
                    Code::Ts013,
                    binary.span,
                    &format!(
                        "the bitwise operator `{}` is not allowed",
                        binary.operator.as_str()
                    ),
                    "use arithmetic on `int`",
                );
            }
            _ => {}
        }
        self.expr(&binary.left);
        self.expr(&binary.right);
    }

    fn unary(&mut self, unary: &UnaryExpression<'a>) {
        use UnaryOperator as Op;
        match unary.operator {
            Op::UnaryNegation | Op::LogicalNot => {}
            Op::Typeof => {
                self.reject(
                    Code::Ts008,
                    unary.span,
                    "runtime `typeof` is reflection",
                    "types are known at compile time",
                );
                return;
            }
            Op::Delete => {
                self.reject(
                    Code::Ts008,
                    unary.span,
                    "`delete` is not allowed",
                    "records have a fixed shape",
                );
                return;
            }
            Op::Void => self.reject(Code::Ts013, unary.span, "`void` is not allowed", ""),
            Op::UnaryPlus => self.reject(
                Code::Ts013,
                unary.span,
                "unary `+` is not allowed",
                "use `num()` to convert an `int`",
            ),
            Op::BitwiseNot => self.reject(Code::Ts013, unary.span, "`~` is not allowed", ""),
        }
        self.expr(&unary.argument);
    }

    fn call(&mut self, call: &CallExpression<'a>) {
        if call.optional {
            self.reject(Code::Ts013, call.span, "optional calls are not allowed", "");
        }
        let callbacks = self.is_callback_declaration(&call.callee);
        match call.callee.without_parentheses() {
            Expression::Identifier(ident) => {
                self.read(ident);
                if let (Some(callee), Some(Some(caller))) =
                    (resolve(self.semantic, ident), self.fn_stack.last().copied())
                {
                    let at = self.sp(call.span);
                    self.edges.push((caller, callee, at));
                }
            }
            Expression::StaticMemberExpression(member) => {
                self.property_name(member.property.name.as_str(), member.property.span);
                self.expr(&member.object);
            }
            other => {
                self.reject(
                    Code::Ts013,
                    other.span(),
                    "only named functions and SDK functions can be called",
                    "",
                );
            }
        }
        if let Some(arguments) = &call.type_arguments {
            for argument in &arguments.params {
                self.ty(argument);
            }
        }
        for argument in &call.arguments {
            match argument {
                Argument::SpreadElement(spread) => {
                    self.reject(
                        Code::Ts009,
                        spread.span,
                        "spread arguments have no fixed length",
                        "pass each argument",
                    );
                }
                other => {
                    let Some(argument) = other.as_expression() else {
                        continue;
                    };
                    if callbacks {
                        match argument.without_parentheses() {
                            Expression::ObjectExpression(object) => {
                                if self.enter(object.span) {
                                    self.object(object, true);
                                    self.leave();
                                }
                            }
                            other => self.expr_fn_ok(other),
                        }
                    } else {
                        self.expr(argument);
                    }
                }
            }
        }
    }

    fn is_callback_declaration(&self, callee: &Expression<'a>) -> bool {
        match callee.without_parentheses() {
            Expression::Identifier(ident) => self
                .sdk_name(ident)
                .is_some_and(|name| CALLBACK_DECLARATIONS.contains(&name)),
            _ => false,
        }
    }

    fn is_range_call(&self, expression: &Expression<'a>) -> bool {
        match expression.without_parentheses() {
            Expression::CallExpression(call) => match call.callee.without_parentheses() {
                Expression::Identifier(ident) => self.sdk_name(ident) == Some("range"),
                _ => false,
            },
            _ => false,
        }
    }

    fn read(&mut self, ident: &IdentifierReference<'a>) {
        self.check_identifier(ident.name.as_str(), ident.span);
        if resolve(self.semantic, ident).is_none() {
            self.global(ident);
        }
    }

    /// An unresolved name: a global.
    fn global(&mut self, ident: &IdentifierReference<'a>) {
        let name = ident.name.as_str();
        if let Some((_, help)) = FORBIDDEN_GLOBALS.iter().find(|(global, _)| *global == name) {
            self.reject(
                Code::Ts002,
                ident.span,
                &format!("the global `{name}` is not available"),
                help,
            );
        } else if CODE_GLOBALS.contains(&name) {
            self.reject(
                Code::Ts003,
                ident.span,
                &format!("`{name}` evaluates code"),
                "packages never contain executable code",
            );
        } else if name == "require" {
            self.reject(
                Code::Ts001,
                ident.span,
                "`require` loads modules",
                "import from \"@asciiwall/sdk\" only",
            );
        } else if sdk_surface::is_export(name) {
            let diagnostic =
                self.error(Code::Ty004, ident.span, format!("`{name}` is not imported"));
            diagnostic.help = Some(format!(
                "add `{name}` to the import from \"@asciiwall/sdk\""
            ));
        } else {
            self.reject(
                Code::Ty004,
                ident.span,
                &format!("cannot find `{name}`"),
                "",
            );
        }
    }

    // -----------------------------------------------------------------------------------------
    // Recursion (SDK-TS006).

    fn recursion(&mut self) {
        let nodes: Vec<SymbolId> = self.functions.keys().copied().collect();
        let index: HashMap<SymbolId, usize> =
            nodes.iter().enumerate().map(|(i, s)| (*s, i)).collect();
        let mut adjacency: Vec<Vec<(usize, Span)>> = vec![Vec::new(); nodes.len()];
        for (caller, callee, at) in &self.edges {
            if let (Some(&from), Some(&to)) = (index.get(caller), index.get(callee)) {
                adjacency[from].push((to, *at));
            }
        }
        for component in strongly_connected(&adjacency) {
            let members: HashSet<usize> = component.iter().copied().collect();
            let cyclic = component.len() > 1
                || adjacency[component[0]]
                    .iter()
                    .any(|(to, _)| *to == component[0]);
            if !cyclic {
                continue;
            }
            let mut calls: Vec<(Span, usize, usize)> = Vec::new();
            for &from in &component {
                for (to, at) in &adjacency[from] {
                    if members.contains(to) {
                        calls.push((*at, from, *to));
                    }
                }
            }
            calls.sort();
            let Some(&(primary, _, _)) = calls.first() else {
                continue;
            };
            let mut names: Vec<String> = component
                .iter()
                .map(|&i| self.functions[&nodes[i]].0.clone())
                .collect();
            names.sort();
            let chain = cycle_chain(&calls, &nodes, &self.functions);
            let mut diagnostic = Diagnostic::error(
                Code::Ts006,
                primary,
                if component.len() == 1 {
                    format!("`{}` calls itself", names[0])
                } else {
                    format!("{} call each other recursively", names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", "))
                },
            )
            .with_label("recursive call")
            .with_note(format!("call cycle: {chain}"))
            .with_help("helpers are inlined at compile time, so they cannot recurse; use a bounded `for` loop");
            for (at, _, _) in calls.iter().skip(1).take(8) {
                diagnostic = diagnostic.with_secondary(*at, "part of the cycle");
            }
            self.diagnostics.push(diagnostic);
        }
    }
}

fn cycle_chain(
    calls: &[(Span, usize, usize)],
    nodes: &[SymbolId],
    functions: &BTreeMap<SymbolId, (String, Span)>,
) -> String {
    // Follow the first call out of each function until a function repeats.
    let mut next: HashMap<usize, usize> = HashMap::new();
    for (_, from, to) in calls {
        next.entry(*from).or_insert(*to);
    }
    let Some(&(_, start, _)) = calls.first() else {
        return String::new();
    };
    let mut seen = HashSet::new();
    let mut order = vec![start];
    let mut current = start;
    while seen.insert(current) {
        match next.get(&current) {
            Some(&to) => {
                order.push(to);
                current = to;
            }
            None => break,
        }
    }
    order
        .iter()
        .map(|&i| functions[&nodes[i]].0.clone())
        .collect::<Vec<_>>()
        .join(" -> ")
}

/// Iterative Tarjan: strongly connected components, without recursion.
fn strongly_connected(adjacency: &[Vec<(usize, Span)>]) -> Vec<Vec<usize>> {
    let n = adjacency.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut components = Vec::new();
    let mut counter = 0usize;
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        let mut work: Vec<(usize, usize)> = vec![(root, 0)];
        while let Some(&mut (node, ref mut edge)) = work.last_mut() {
            if *edge == 0 && index[node] == usize::MAX {
                index[node] = counter;
                low[node] = counter;
                counter += 1;
                stack.push(node);
                on_stack[node] = true;
            }
            if let Some(&(to, _)) = adjacency[node].get(*edge) {
                *edge += 1;
                if index[to] == usize::MAX {
                    work.push((to, 0));
                } else if on_stack[to] {
                    low[node] = low[node].min(index[to]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[node]);
            }
            if low[node] == index[node] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                component.sort_unstable();
                components.push(component);
            }
        }
    }
    components
}

fn span_of(base: u32, at: oxc_span::Span) -> Span {
    span(base, at)
}

pub(super) fn statement_span(statement: &Statement<'_>) -> oxc_span::Span {
    use oxc_span::GetSpan;
    statement.span()
}

fn is_const_assertion(ty: &TSType<'_>) -> bool {
    matches!(ty, TSType::TSTypeReference(reference)
        if matches!(&reference.type_name, TSTypeName::IdentifierReference(ident) if ident.name.as_str() == "const"))
}

fn sdk_exports() -> impl Iterator<Item = &'static str> {
    sdk_surface::NAMESPACES
        .iter()
        .copied()
        .chain(
            sdk_surface::FUNCTIONS
                .iter()
                .map(|f| f.path)
                .filter(|p| !p.contains('.')),
        )
        .chain(
            sdk_surface::DECLARATIONS
                .iter()
                .map(|d| d.path)
                .filter(|p| !p.contains('.')),
        )
        .chain(sdk_surface::TYPES.iter().map(|t| t.name))
}

/// The closest candidate by edit distance, if it is close enough to be a likely typo.
pub(super) fn suggest<'c>(
    name: &str,
    candidates: impl Iterator<Item = &'c str>,
) -> Option<&'c str> {
    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        let distance = edit_distance(name, candidate);
        if distance <= 2.max(name.len() / 3) && best.is_none_or(|(d, _)| distance < d) {
            best = Some((distance, candidate));
        }
    }
    best.map(|(_, candidate)| candidate)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().take(64).collect();
    let b: Vec<char> = b.chars().take(64).collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut current = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(!ca.eq_ignore_ascii_case(cb));
            current[j + 1] = (previous[j] + cost)
                .min(previous[j + 1] + 1)
                .min(current[j] + 1);
        }
        previous = current;
    }
    previous[b.len()]
}
