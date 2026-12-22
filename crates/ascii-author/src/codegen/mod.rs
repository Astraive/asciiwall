//! Code generation (SDK-007): the typed HIR and the compiled stylesheet become one verified,
//! canonical scene 1.4 document plus a source map.
//!
//! The pipeline of [`build`]:
//!
//! 1. the TypeScript front end checks the entry module and lowers it to HIR (SDK-006);
//! 2. the layer tree of the HIR is matched by the stylesheet, which compiles to style tables
//!    (SDK-003 to SDK-005) with the scene parameters exposed as `--param-*`;
//! 3. every layer program is lowered ([`lower`]): `css.*` reads are linked to the declared
//!    custom properties ([`crate::link`]), constants are folded with the VM's own arithmetic,
//!    dead code is removed ([`opt`]) and registers are allocated by linear scan
//!    ([`regalloc`]). Its static cost is computed exactly like the verifier ([`cost`]); a
//!    program over 8,192 work units fails with `SDK-BG001` at the hottest source span;
//! 4. the layers become scene nodes, joined bottom to top by `composite` nodes (a `group` is
//!    the composite of its members), and the document is written canonically ([`emit`]);
//! 5. the written text is decoded again and checked with the engine's own decoder, binding
//!    validation, verifier and budget preflight, so the compiler never emits a document the
//!    engine would reject (`SDK-IR001` if it ever did, and nothing is written).
//!
//! The source map (`scene.map.json`) maps every op of every program to its source line,
//! column and byte range. `scene.json` never references it and packages never contain it.

pub mod cost;
pub mod emit;
pub mod lower;
pub mod opt;
pub mod regalloc;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use ascii_program::ir::{
    Authoring, Ident, Op, Operand, OverlayLayoutParams, ParamDecl, ParticleSystemParams, Program,
    ProgramFieldParams, SceneProgram, Widget,
};
use ascii_program::limits::{
    MAX_OPS_PER_PROGRAM, MAX_OPS_PER_SCENE, MAX_PROGRAMS, MAX_STATE_FIELDS, MAX_STATIC_COST,
    PREFLIGHT_CATCH_UP_STEPS,
};
use ascii_program::opcodes::{IR_VERSION, Opcode, Role};
use ascii_program::{NodeBinding, NodeRef, PreflightError, ProgramCost};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::css::{CompileFailure, ParamInfo, StyleInput};
use crate::diagnostics::{Code, Diagnostic, SourceFile, Span};
use crate::link::{Linker, layer_tree, widget_ids};
use crate::sdk_surface::Capability;
use crate::ts::hir::{HirLayer, HirLayerKind, HirModule, HirPreset, HirProgram, ProgramId};
use crate::ts::types::{RecordTy, Ty};
use crate::ts::{TsLimits, check_module_with};
use lower::{LowerContext, Lowerer, VOperand};

/// Compiler id recorded in the `authoring` block.
pub const COMPILER: &str = "ascii-author";
/// Compiler version recorded in the `authoring` block (the workspace version).
pub const COMPILER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Grid of the per-frame budget report: 240 x 68 cells, the large SDK-002 golden size.
pub const REFERENCE_CELLS: u64 = 240 * 68;
/// Scene node limit of the package validator (`ascii-package` `MAX_SCENE_NODES`).
const MAX_SCENE_NODES: usize = 128;

/// The sources of one build. Names are the project-relative names used in diagnostics and
/// the source map, never absolute paths (they would make builds machine-dependent).
#[derive(Clone, Copy, Debug)]
pub struct BuildInput<'a> {
    pub script: &'a [u8],
    pub script_name: &'a str,
    pub stylesheet: Option<&'a [u8]>,
    pub stylesheet_name: &'a str,
}

/// Which source a diagnostic's spans refer to.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SourceKind {
    Script,
    Stylesheet,
}

/// A diagnostic and the source its spans point into.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuildDiagnostic {
    pub source: SourceKind,
    pub diagnostic: Diagnostic,
}

/// Cost of one compiled program, as the verifier computes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProgramBudget {
    pub id: Ident,
    pub role: Role,
    /// Exact worst-case work units of one invocation.
    pub static_cost: u32,
    /// The per-invocation limit (8,192).
    pub limit: u32,
    pub ops: usize,
    pub registers: usize,
    pub constants: usize,
}

/// The budget report of a build.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BudgetReport {
    pub programs: Vec<ProgramBudget>,
    /// Scene cost as the import validator checks it (particle layers; field layers at 0 cells).
    pub import: ProgramCost,
    /// Scene cost per frame at [`REFERENCE_CELLS`] for every field layer, or the budget it
    /// exceeds there (a host steps quality down on large grids).
    pub reference: Result<ProgramCost, PreflightError>,
    pub reference_cells: u64,
}

/// A successful build.
#[derive(Clone, Debug)]
pub struct Build {
    /// The canonical scene 1.4 document.
    pub scene_json: String,
    /// The source map: op index to source position, per program. Never packed.
    pub source_map_json: String,
    pub report: BudgetReport,
    /// Engine features the scene needs (`scene-program-v1`).
    pub features: Vec<&'static str>,
    /// Capabilities the package must declare (`pointer` when a program reads the pointer).
    pub capabilities: Vec<&'static str>,
    /// Parameter presets for the package manifest; scene 1.4 has no place for them.
    pub presets: Vec<HirPreset>,
}

/// The result of [`build`].
#[derive(Clone, Debug, Default)]
pub struct BuildOutput {
    pub build: Option<Build>,
    pub diagnostics: Vec<BuildDiagnostic>,
    pub cancelled: bool,
}

impl BuildOutput {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.is_error())
    }

    /// Diagnostics rendered against their sources, in order.
    #[must_use]
    pub fn render_diagnostics(&self, input: &BuildInput<'_>) -> String {
        let script = String::from_utf8_lossy(input.script);
        let stylesheet = input.stylesheet.map(String::from_utf8_lossy);
        let script_file = SourceFile::new(input.script_name, &script);
        let style_file =
            SourceFile::new(input.stylesheet_name, stylesheet.as_deref().unwrap_or(""));
        let mut out = String::new();
        for diagnostic in &self.diagnostics {
            let file = match diagnostic.source {
                SourceKind::Script => &script_file,
                SourceKind::Stylesheet => &style_file,
            };
            out.push_str(&diagnostic.diagnostic.render(file));
            out.push('\n');
        }
        out
    }
}

/// Compiles a scene with the default limits.
#[must_use]
pub fn build(input: &BuildInput<'_>) -> BuildOutput {
    build_with(input, &TsLimits::DEFAULT, &AtomicBool::new(false))
}

fn script(diagnostic: Diagnostic) -> BuildDiagnostic {
    BuildDiagnostic {
        source: SourceKind::Script,
        diagnostic,
    }
}

/// SHA-256 of the build inputs: a domain tag, then each source with its length (the
/// stylesheet with a presence byte), so no two input sets hash alike.
#[must_use]
pub fn input_sha256(input: &BuildInput<'_>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"asciiwall-author-input-v1\0");
    hasher.update((input.script.len() as u64).to_le_bytes());
    hasher.update(input.script);
    match input.stylesheet {
        Some(stylesheet) => {
            hasher.update([1]);
            hasher.update((stylesheet.len() as u64).to_le_bytes());
            hasher.update(stylesheet);
        }
        None => hasher.update([0]),
    }
    hasher.finalize().into()
}

/// A rejection reported by an [`EngineValidator`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EngineRejection {
    /// JSON pointer of the rejected value in the scene document, for example `/nodes/2/params`.
    pub location: String,
    pub message: String,
}

/// The engine's complete scene validation, supplied by the caller.
///
/// The built-in self-check decodes the document and runs binding validation, the verifier and
/// the import preflight, which covers everything the compiler generates. The parameters of a
/// `builtin(id, kind, params)` layer are the author's data, checked only by that registry
/// node's schema, which lives in `ascii-package`; `ascii-author` depends on `ascii-program`
/// alone, so the CLI passes `ascii_package::validate_scene_document` here (see
/// [`build_validated`]).
pub type EngineValidator<'a> = &'a dyn Fn(&[u8]) -> Result<(), EngineRejection>;

/// [`build`] with explicit front-end limits and a cancel flag polled between stages.
#[must_use]
pub fn build_with(input: &BuildInput<'_>, limits: &TsLimits, cancel: &AtomicBool) -> BuildOutput {
    build_inner(input, limits, cancel, None)
}

/// [`build_with`], then the caller's full engine validation of the written document.
///
/// A rejection inside a `builtin` layer's node is the author's error, `SDK-CG004`, reported
/// at that layer; any other rejection is `SDK-IR001` (a compiler bug). Either way no build is
/// returned, so nothing the engine would refuse is ever written.
#[must_use]
pub fn build_validated(
    input: &BuildInput<'_>,
    limits: &TsLimits,
    cancel: &AtomicBool,
    validator: EngineValidator<'_>,
) -> BuildOutput {
    build_inner(input, limits, cancel, Some(validator))
}

fn build_inner(
    input: &BuildInput<'_>,
    limits: &TsLimits,
    cancel: &AtomicBool,
    validator: Option<EngineValidator<'_>>,
) -> BuildOutput {
    let mut output = BuildOutput::default();
    let checked = check_module_with(input.script, limits, cancel);
    output
        .diagnostics
        .extend(checked.diagnostics.into_iter().map(script));
    if checked.cancelled || cancel.load(Ordering::Relaxed) {
        output.cancelled = true;
        return output;
    }
    let Some(module) = checked.module else {
        return output;
    };
    if output.has_errors() {
        return output;
    }

    let params: Vec<ParamDecl> = module
        .scene
        .params
        .iter()
        .map(|param| param.decl.clone())
        .collect();
    let structural = check_structure(&module);
    if !structural.is_empty() {
        output
            .diagnostics
            .extend(structural.into_iter().map(script));
        return output;
    }
    let tree = match layer_tree(&module.scene) {
        Ok(tree) => tree,
        Err(diagnostic) => {
            output.diagnostics.push(script(*diagnostic));
            return output;
        }
    };

    let style = match input.stylesheet {
        None => None,
        Some(bytes) => {
            let Ok(text) = std::str::from_utf8(bytes) else {
                output.diagnostics.push(BuildDiagnostic {
                    source: SourceKind::Stylesheet,
                    diagnostic: Diagnostic::error(
                        Code::Css003,
                        Span::new(0, 0),
                        "the stylesheet is not valid UTF-8",
                    ),
                });
                return output;
            };
            let infos: Vec<ParamInfo> = params.iter().map(ParamInfo::from).collect();
            let style_input = StyleInput {
                tree: &tree,
                params: &infos,
            };
            match crate::css::compile_with_cancel(text, &style_input, &|| {
                cancel.load(Ordering::Relaxed)
            }) {
                Ok(compiled) => Some(compiled.tables),
                Err(CompileFailure::Cancelled) => {
                    output.cancelled = true;
                    return output;
                }
                Err(CompileFailure::Diagnostics(diagnostics)) => {
                    output
                        .diagnostics
                        .extend(diagnostics.into_iter().map(|diagnostic| BuildDiagnostic {
                            source: SourceKind::Stylesheet,
                            diagnostic,
                        }));
                    return output;
                }
            }
        }
    };
    if cancel.load(Ordering::Relaxed) {
        output.cancelled = true;
        return output;
    }

    let graph = Graph::of(&module);
    let properties = style
        .as_ref()
        .map_or(&[][..], |tables| &tables.properties[..]);
    let linker = Linker {
        params: &params,
        properties,
    };

    let mut programs: Vec<Program> = Vec::with_capacity(graph.jobs.len());
    let mut spans: Vec<Vec<Span>> = Vec::with_capacity(graph.jobs.len());
    let mut budgets = Vec::with_capacity(graph.jobs.len());
    let mut errors: Vec<Diagnostic> = Vec::new();
    for job in &graph.jobs {
        if cancel.load(Ordering::Relaxed) {
            output.cancelled = true;
            return output;
        }
        let Some(hir) = module.program(job.hir) else {
            errors.push(Diagnostic::error(
                Code::Ir001,
                module.scene.span,
                "internal code generation error: a layer names a missing program",
            ));
            continue;
        };
        match compile_program(&linker, job, hir) {
            Ok((program, op_spans, cost)) => {
                budgets.push(ProgramBudget {
                    id: program.id.clone(),
                    role: program.role,
                    static_cost: cost,
                    limit: MAX_STATIC_COST,
                    ops: program.ops.len(),
                    registers: program.regs.len(),
                    constants: program.consts.len(),
                });
                programs.push(program);
                spans.push(op_spans);
            }
            Err(diagnostics) => errors.extend(diagnostics),
        }
    }
    if errors.is_empty() {
        errors.extend(check_scene_limits(&module, &programs, &graph));
    }
    if !errors.is_empty() {
        errors.sort_by_key(|diagnostic| (diagnostic.primary.span.start, diagnostic.code));
        errors.dedup();
        output.diagnostics.extend(errors.into_iter().map(script));
        return output;
    }

    let Some(compiler) = Ident::new(COMPILER) else {
        output.diagnostics.push(script(Diagnostic::error(
            Code::Ir001,
            module.scene.span,
            "internal code generation error: invalid compiler id",
        )));
        return output;
    };
    let scene_program = SceneProgram {
        authoring: Some(Authoring {
            compiler,
            compiler_version: COMPILER_VERSION.into(),
            ir_version: IR_VERSION,
            input_sha256: input_sha256(input),
        }),
        params: (!params.is_empty()).then(|| params.clone()),
        style,
        programs: (!programs.is_empty()).then_some(programs),
    };
    let document = graph.document(&module, &scene_program);
    let scene_json = emit::canonical(&document);
    let pointer = module
        .programs
        .iter()
        .any(|program| program.capabilities.contains(&Capability::Pointer));
    let report = match self_check(&scene_json, &scene_program, &graph, pointer, &spans) {
        Ok(report) => BudgetReport {
            programs: budgets,
            ..report
        },
        Err(diagnostic) => {
            output.diagnostics.push(script(*diagnostic));
            return output;
        }
    };
    if let Some(validator) = validator
        && let Err(rejection) = validator(scene_json.as_bytes())
    {
        output
            .diagnostics
            .push(script(engine_rejection(&graph, &module, &rejection)));
        return output;
    }
    let source_map_json = source_map(input, &graph, &spans);
    output.build = Some(Build {
        scene_json,
        source_map_json,
        report,
        features: vec![ascii_program::SCENE_PROGRAM_FEATURE],
        capabilities: if pointer { vec!["pointer"] } else { Vec::new() },
        presets: module.scene.presets.clone(),
    });
    output
}

/// The diagnostic of an [`EngineValidator`] rejection: `SDK-CG004` at the `builtin` layer whose
/// node was rejected, otherwise `SDK-IR001`.
fn engine_rejection(graph: &Graph, module: &HirModule, rejection: &EngineRejection) -> Diagnostic {
    let node = rejection
        .location
        .strip_prefix("/nodes/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|index| index.parse::<usize>().ok())
        .and_then(|index| graph.nodes.get(index));
    if let Some(Node {
        id,
        kind: NodeKind::Builtin { kind, .. },
        span,
    }) = node
    {
        return Diagnostic::error(
            Code::Cg004,
            span.unwrap_or(module.scene.span),
            format!(
                "built-in layer `{id}` (`{kind}`) is rejected by the engine: {}",
                rejection.message
            ),
        )
        .with_help(
            "use a registered node kind and only the parameters its schema allows, within range",
        );
    }
    Diagnostic::error(
        Code::Ir001,
        node.and_then(|node| node.span).unwrap_or(module.scene.span),
        format!(
            "the engine would reject the compiled scene: {}: {}",
            rejection.location, rejection.message
        ),
    )
    .with_note("this is a compiler bug; nothing was written")
}

/// Scene shapes the graph cannot express.
fn check_structure(module: &HirModule) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    if module.scene.layers.is_empty() {
        errors.push(
            Diagnostic::error(Code::Cg003, module.scene.span, "the scene has no layers")
                .with_help("add at least one layer to `layers: [...]`"),
        );
    }
    fn walk(layers: &[HirLayer], errors: &mut Vec<Diagnostic>) {
        for layer in layers {
            match &layer.kind {
                HirLayerKind::Group { layers } => {
                    if layers.len() < 2 {
                        errors.push(
                            Diagnostic::error(
                                Code::Cg003,
                                layer.span,
                                format!(
                                    "group `{}` has {} layer{}; a group composites at least two",
                                    layer.id,
                                    layers.len(),
                                    if layers.len() == 1 { "" } else { "s" }
                                ),
                            )
                            .with_help("add a layer to the group, or use the layer on its own"),
                        );
                    }
                    walk(layers, errors);
                }
                HirLayerKind::Particles(particles) => {
                    if particles.state.fields.len() > MAX_STATE_FIELDS {
                        errors.push(Diagnostic::error(
                            Code::Cg003,
                            layer.span,
                            format!(
                                "particle state has {} fields; the limit is {MAX_STATE_FIELDS}",
                                particles.state.fields.len()
                            ),
                        ));
                    }
                    for (name, ty) in &particles.state.fields {
                        if Ident::new(name).is_none() {
                            errors.push(
                                Diagnostic::error(
                                    Code::Cg003,
                                    layer.span,
                                    format!("particle state field `{name}` is not a valid state name"),
                                )
                                .with_help("state fields are lower-case letters, digits and `-`, starting with a letter (for example `vx`)"),
                            );
                        }
                        if *ty != Ty::Number {
                            errors.push(Diagnostic::error(
                                Code::Cg003,
                                layer.span,
                                format!("particle state field `{name}` is `{ty}`; state fields are `number`"),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    walk(&module.scene.layers, &mut errors);
    errors
}

/// One program to compile: its HIR, emitted id and the state of the node that runs it.
struct Job {
    hir: ProgramId,
    id: Ident,
    state: Vec<Ident>,
    state_ty: Option<RecordTy>,
}

enum NodeKind {
    Field(ProgramFieldParams),
    Particles(ParticleSystemParams),
    Overlay(OverlayLayoutParams),
    Builtin {
        kind: Ident,
        params: Vec<(String, Value)>,
    },
    Composite,
}

struct Node {
    id: Ident,
    kind: NodeKind,
    /// The layer that declares the node; `None` for the composites that join layers.
    span: Option<Span>,
}

/// The scene graph of the layers, and the programs to compile in node order.
struct Graph {
    nodes: Vec<Node>,
    edges: Vec<(Ident, Ident, u8)>,
    output: Option<Ident>,
    jobs: Vec<Job>,
    taken: BTreeSet<String>,
    program_ids: BTreeSet<String>,
    next_composite: usize,
}

/// `base` if it is a valid identifier not yet taken, otherwise `fallback-<n>`.
fn unique(base: &str, fallback: &str, taken: &mut BTreeSet<String>) -> Ident {
    if let Some(ident) = Ident::new(base)
        && !taken.contains(base)
    {
        taken.insert(base.to_owned());
        return ident;
    }
    let mut n = 1usize;
    loop {
        let candidate = format!("{fallback}-{n}");
        if !taken.contains(&candidate)
            && let Some(ident) = Ident::new(&candidate)
        {
            taken.insert(candidate);
            return ident;
        }
        n += 1;
    }
}

impl Graph {
    fn of(module: &HirModule) -> Self {
        let mut taken = BTreeSet::new();
        fn collect(layers: &[HirLayer], taken: &mut BTreeSet<String>) {
            for layer in layers {
                taken.insert(layer.id.as_str().to_owned());
                if let HirLayerKind::Group { layers } = &layer.kind {
                    collect(layers, taken);
                }
            }
        }
        collect(&module.scene.layers, &mut taken);
        let mut graph = Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            output: None,
            jobs: Vec::new(),
            taken,
            program_ids: BTreeSet::new(),
            next_composite: 0,
        };
        graph.output = graph.chain(&module.scene.layers, None);
        graph
    }

    fn composite_id(&mut self) -> Ident {
        loop {
            self.next_composite += 1;
            let candidate = format!("composite-{}", self.next_composite);
            if !self.taken.contains(&candidate)
                && let Some(ident) = Ident::new(&candidate)
            {
                self.taken.insert(candidate);
                return ident;
            }
        }
    }

    fn program_id(&mut self, base: &str) -> Ident {
        unique(base, "program", &mut self.program_ids)
    }

    /// Emits `layers` bottom to top and returns the id of the node that composites them.
    fn chain(&mut self, layers: &[HirLayer], top: Option<&Ident>) -> Option<Ident> {
        let ids: Vec<Ident> = layers
            .iter()
            .filter_map(|layer| self.layer(layer))
            .collect();
        let mut iter = ids.into_iter();
        let mut acc = iter.next()?;
        let rest: Vec<Ident> = iter.collect();
        let count = rest.len();
        for (index, id) in rest.into_iter().enumerate() {
            let name = match top {
                Some(top) if index + 1 == count => top.clone(),
                _ => self.composite_id(),
            };
            self.nodes.push(Node {
                id: name.clone(),
                kind: NodeKind::Composite,
                span: None,
            });
            self.edges.push((acc, name.clone(), 0));
            self.edges.push((id, name.clone(), 1));
            acc = name;
        }
        Some(acc)
    }

    fn layer(&mut self, layer: &HirLayer) -> Option<Ident> {
        let id = layer.id.clone();
        let kind = match &layer.kind {
            HirLayerKind::Field { program } => {
                let program_id = self.program_id(id.as_str());
                self.jobs.push(Job {
                    hir: *program,
                    id: program_id.clone(),
                    state: Vec::new(),
                    state_ty: None,
                });
                NodeKind::Field(ProgramFieldParams {
                    program: program_id,
                })
            }
            HirLayerKind::Particles(particles) => {
                let state: Vec<Ident> = particles
                    .state
                    .fields
                    .iter()
                    .filter_map(|(name, _)| Ident::new(name))
                    .collect();
                let mut ids = Vec::with_capacity(3);
                for (suffix, hir) in [
                    ("spawn", particles.spawn),
                    ("update", particles.update),
                    ("draw", particles.draw),
                ] {
                    let program_id = self.program_id(&format!("{id}-{suffix}"));
                    self.jobs.push(Job {
                        hir,
                        id: program_id.clone(),
                        state: state.clone(),
                        state_ty: Some(particles.state.clone()),
                    });
                    ids.push(program_id);
                }
                let [spawn, update, draw] = <[Ident; 3]>::try_from(ids).ok()?;
                NodeKind::Particles(ParticleSystemParams {
                    capacity: particles.capacity,
                    state,
                    spawn,
                    update,
                    draw,
                    emit_per_step_max: particles.emit_per_step_max,
                    active_param: particles.active_param.clone(),
                })
            }
            HirLayerKind::Overlay { widgets } => {
                let ids = widget_ids(layer);
                NodeKind::Overlay(OverlayLayoutParams {
                    widgets: widgets
                        .iter()
                        .zip(ids)
                        .map(|(widget, id)| Widget {
                            id,
                            kind: widget.kind,
                            parent: widget.parent,
                            text: widget.text.clone(),
                            format: widget.format,
                        })
                        .collect(),
                })
            }
            HirLayerKind::Builtin { kind, params } => NodeKind::Builtin {
                kind: kind.clone(),
                params: params.clone(),
            },
            HirLayerKind::Group { layers } => return self.chain(layers, Some(&id)),
        };
        self.nodes.push(Node {
            id: id.clone(),
            kind,
            span: Some(layer.span),
        });
        Some(id)
    }

    fn node_refs(&self) -> Vec<NodeRef<'_>> {
        self.nodes
            .iter()
            .map(|node| NodeRef {
                id: node.id.as_str(),
                binding: match &node.kind {
                    NodeKind::Field(params) => NodeBinding::ProgramField(params),
                    NodeKind::Particles(params) => NodeBinding::ParticleSystem(params),
                    NodeKind::Overlay(params) => NodeBinding::OverlayLayout(params),
                    NodeKind::Builtin { .. } | NodeKind::Composite => NodeBinding::Builtin,
                },
            })
            .collect()
    }

    fn document(&self, module: &HirModule, program: &SceneProgram) -> Value {
        let mut document = Map::new();
        document.insert("scene_version".into(), "1.4".into());
        document.insert("seed".into(), module.scene.seed.unwrap_or(0).into());
        let nodes: Vec<Value> = self
            .nodes
            .iter()
            .map(|node| {
                let (kind, params) = match &node.kind {
                    NodeKind::Field(params) => (
                        "program-field".to_owned(),
                        ascii_program::encode::encode_program_field(params),
                    ),
                    NodeKind::Particles(params) => (
                        "particle-system".to_owned(),
                        ascii_program::encode::encode_particle_system(params),
                    ),
                    NodeKind::Overlay(params) => (
                        "overlay-layout".to_owned(),
                        ascii_program::encode::encode_overlay_layout(params),
                    ),
                    NodeKind::Builtin { kind, params } => (
                        kind.as_str().to_owned(),
                        Value::Object(params.iter().cloned().collect()),
                    ),
                    NodeKind::Composite => (
                        "composite".to_owned(),
                        json!({ "mode": "over", "opacity": 1 }),
                    ),
                };
                json!({ "id": node.id.as_str(), "kind": kind, "params": params })
            })
            .collect();
        document.insert("nodes".into(), Value::Array(nodes));
        let edges: Vec<Value> = self
            .edges
            .iter()
            .map(|(from, to, slot)| json!({ "from": from.as_str(), "to": to.as_str(), "slot": slot }))
            .collect();
        document.insert("edges".into(), Value::Array(edges));
        document.insert(
            "output".into(),
            self.output
                .as_ref()
                .map_or(Value::Null, |output| output.as_str().into()),
        );
        document.insert("controls".into(), Value::Array(Vec::new()));
        ascii_program::encode::encode_sections(program, &mut document);
        Value::Object(document)
    }
}

/// Lowers, optimises and allocates one program, and checks its size and cost.
fn compile_program(
    linker: &Linker<'_>,
    job: &Job,
    hir: &HirProgram,
) -> Result<(Program, Vec<Span>, u32), Vec<Diagnostic>> {
    let context = LowerContext {
        linker,
        state: &job.state,
        state_ty: job.state_ty.as_ref(),
    };
    let mut virtual_program = Lowerer::new(&context, hir).lower()?;
    opt::remove_dead_code(&mut virtual_program);
    let allocation =
        regalloc::allocate(&virtual_program).map_err(|diagnostic| vec![*diagnostic])?;

    // Rewrite to physical registers, dropping self-moves and compacting the constant pool.
    let mut used_consts: Vec<u16> = Vec::new();
    let mut ops = Vec::with_capacity(virtual_program.ops.len());
    let mut spans = Vec::with_capacity(virtual_program.ops.len());
    for op in &virtual_program.ops {
        let mut operands = Vec::with_capacity(op.operands.len());
        for operand in &op.operands {
            operands.push(match operand {
                VOperand::Reg(reg) => match allocation.map.get(*reg as usize).copied().flatten() {
                    Some(physical) => Operand::Reg(physical),
                    None => {
                        return Err(vec![Diagnostic::error(
                            Code::Ir001,
                            op.span,
                            "internal code generation error: an unallocated register",
                        )]);
                    }
                },
                VOperand::Const(slot) => {
                    let position = match used_consts.iter().position(|used| used == slot) {
                        Some(position) => position,
                        None => {
                            used_consts.push(*slot);
                            used_consts.len() - 1
                        }
                    };
                    Operand::Const(position as u16)
                }
                VOperand::Trip(trip) => Operand::Trip(*trip),
                VOperand::Octaves(octaves) => Operand::Octaves(*octaves),
                VOperand::Param(id) => Operand::Param(id.clone()),
                VOperand::Var(name) => Operand::Var(name.clone()),
                VOperand::State(name) => Operand::State(name.clone()),
                VOperand::Cell(field) => Operand::Cell(*field),
                VOperand::Time(field) => Operand::Time(*field),
                VOperand::Pointer(field) => Operand::Pointer(*field),
                VOperand::Out(field) => Operand::Out(*field),
                VOperand::Intrinsic(f) => Operand::Intrinsic(*f),
            });
        }
        if op.opcode == Opcode::Mov && operands.first() == operands.get(1) {
            continue;
        }
        ops.push(Op {
            opcode: op.opcode,
            operands,
        });
        spans.push(op.span);
    }
    let consts: Vec<i32> = used_consts
        .iter()
        .map(|slot| virtual_program.consts[usize::from(*slot)])
        .collect();
    let program = Program {
        id: job.id.clone(),
        role: hir.role,
        ir_version: IR_VERSION,
        regs: allocation.regs,
        consts,
        ops,
    };
    if program.ops.len() > MAX_OPS_PER_PROGRAM {
        return Err(vec![
            Diagnostic::error(
                Code::Cg002,
                hir.span,
                format!(
                    "program `{}` compiles to {} ops; the limit is {MAX_OPS_PER_PROGRAM}",
                    program.id,
                    program.ops.len()
                ),
            )
            .with_help(
                "inlined helpers and unrolled work add up; call fewer helpers or split the layer",
            ),
        ]);
    }
    let cost = cost::static_cost(&program);
    if cost > u64::from(MAX_STATIC_COST) {
        let mut diagnostic = Diagnostic::error(
            Code::Bg001,
            hir.span,
            format!(
                "program `{}` costs {cost} work units per {}; the limit is {MAX_STATIC_COST}",
                program.id,
                if hir.role == Role::Field {
                    "cell"
                } else {
                    "particle"
                }
            ),
        );
        if let Some((hot, work)) = cost::hot_spot(&program, &spans) {
            diagnostic.primary.span = hot;
            diagnostic.primary.message = format!("{work} work units come from here");
            for (loop_span, trip) in enclosing_loops(&program, &spans, hot) {
                diagnostic = diagnostic.with_secondary(loop_span, format!("runs {trip} times"));
            }
            diagnostic = diagnostic.with_secondary(hir.span, "in this program");
        }
        diagnostic = diagnostic
            .with_note("cost is the worst case of one invocation: both sides of every `if`, every loop at its full trip count")
            .with_help("lower loop bounds, use fewer noise octaves, or move work into CSS (custom properties are evaluated once per layer, not per cell)");
        return Err(vec![diagnostic]);
    }
    Ok((program, spans, cost as u32))
}

/// Loops around the first op with span `hot`, outermost first.
fn enclosing_loops(program: &Program, spans: &[Span], hot: Span) -> Vec<(Span, u16)> {
    let mut stack: Vec<Option<(Span, u16)>> = Vec::new();
    for (op, span) in program.ops.iter().zip(spans) {
        if *span == hot {
            return stack
                .into_iter()
                .flatten()
                .filter(|(s, _)| *s != hot)
                .collect();
        }
        match op.opcode {
            Opcode::If => stack.push(None),
            Opcode::Loop => {
                let trip = match op.operands.first() {
                    Some(Operand::Trip(trip)) => *trip,
                    _ => 0,
                };
                stack.push(Some((*span, trip)));
            }
            Opcode::End => {
                stack.pop();
            }
            _ => {}
        }
    }
    Vec::new()
}

fn check_scene_limits(module: &HirModule, programs: &[Program], graph: &Graph) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    if programs.len() > MAX_PROGRAMS {
        errors.push(
            Diagnostic::error(
                Code::Cg002,
                module.scene.span,
                format!(
                    "the scene compiles to {} programs; the limit is {MAX_PROGRAMS}",
                    programs.len()
                ),
            )
            .with_note("a field layer is one program and a particle layer three"),
        );
    }
    let total: usize = programs.iter().map(|program| program.ops.len()).sum();
    if total > MAX_OPS_PER_SCENE {
        errors.push(Diagnostic::error(
            Code::Cg002,
            module.scene.span,
            format!("the scene compiles to {total} ops; the limit is {MAX_OPS_PER_SCENE}"),
        ));
    }
    if graph.nodes.len() > MAX_SCENE_NODES {
        errors.push(Diagnostic::error(
            Code::Cg002,
            module.scene.span,
            format!(
                "the scene graph has {} nodes; the limit is {MAX_SCENE_NODES}",
                graph.nodes.len()
            ),
        ));
    }
    errors
}

/// Decodes the written document with the engine's own decoder and checks it with the binding
/// validator, the verifier and the import budget, exactly as package validation will.
fn self_check(
    text: &str,
    built: &SceneProgram,
    graph: &Graph,
    pointer: bool,
    spans: &[Vec<Span>],
) -> Result<BudgetReport, Box<Diagnostic>> {
    let rejected = |span: Span, what: String| {
        Box::new(
            Diagnostic::error(
                Code::Ir001,
                span,
                format!("the engine would reject the compiled scene: {what}"),
            )
            .with_note("this is a compiler bug; nothing was written"),
        )
    };
    let document: Value = serde_json::from_str(text)
        .map_err(|error| rejected(Span::default(), format!("output is not JSON ({error})")))?;
    let decoded = ascii_program::decode_sections(&document)
        .map_err(|error| rejected(Span::default(), error.to_string()))?;
    debug_assert_eq!(decoded.as_ref(), Some(built), "canonical text round-trips");
    let Some(decoded) = decoded else {
        return Err(rejected(Span::default(), "no scene 1.4 sections".into()));
    };
    let nodes = graph.node_refs();
    ascii_program::validate_bindings(Some(&decoded), &nodes)
        .map_err(|error| rejected(Span::default(), error.to_string()))?;
    let verified = ascii_program::verify_scene(&decoded, &nodes, pointer).map_err(|error| {
        let span = error
            .error
            .op
            .and_then(|op| spans.get(error.program).and_then(|spans| spans.get(op)))
            .copied()
            .unwrap_or_default();
        rejected(span, error.to_string())
    })?;
    let import = verified
        .preflight(|_| 0, PREFLIGHT_CATCH_UP_STEPS)
        .map_err(|error| {
            Box::new(Diagnostic::error(
                Code::Bg002,
                Span::default(),
                format!("the scene is over budget: {error}"),
            )
            .with_help(
                "lower particle capacities or per-step emission, or simplify the particle programs",
            ))
        })?;
    let reference = verified.preflight(|_| REFERENCE_CELLS, PREFLIGHT_CATCH_UP_STEPS);
    Ok(BudgetReport {
        programs: Vec::new(),
        import,
        reference,
        reference_cells: REFERENCE_CELLS,
    })
}

/// `scene.map.json`: for each program, every op's `[line, column, start, end]` in the script.
fn source_map(input: &BuildInput<'_>, graph: &Graph, spans: &[Vec<Span>]) -> String {
    let text = String::from_utf8_lossy(input.script);
    let file = SourceFile::new(input.script_name, &text);
    let mut sources = vec![Value::from(input.script_name)];
    if input.stylesheet.is_some() {
        sources.push(Value::from(input.stylesheet_name));
    }
    let programs: Vec<Value> = graph
        .jobs
        .iter()
        .zip(spans)
        .map(|(job, spans)| {
            let ops: Vec<Value> = spans
                .iter()
                .map(|span| {
                    let position = file.position(span.start);
                    json!([position.line, position.column, span.start, span.end])
                })
                .collect();
            json!({ "id": job.id.as_str(), "source": 0, "ops": ops })
        })
        .collect();
    emit::canonical(&json!({
        "format": "asciiwall-scene-map",
        "version": 1,
        "scene": "scene.json",
        "sources": sources,
        "programs": programs,
    }))
}
