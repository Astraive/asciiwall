# TypeScript and CSS scene authoring

## Status

**Design, partly implemented.** This document is the design for epic [SDK-EPIC](https://github.com/Astraive/asciiwall/issues/618). These parts have shipped:

- SDK-001: the scene 1.4 compiled format and its validation ([scene schema reference](../package/scene-schema.md#scene-14-compiled-program-sections-sdk-001)).
- SDK-002: the program verifier, the fixed-point VM and the `program-field` / `particle-system` generators ([Verifier and VM](#verifier-and-vm), [scene schema status](../package/scene-schema.md#scene-14-program-execution-sdk-002)).
- SDK-006: the TypeScript front end in `crates/ascii-author` and the `asciiwall scene check` command that runs it ([Front end as implemented](#front-end-as-implemented-sdk-006)).
- SDK-003: the CSS front end in `crates/ascii-author/src/css` and the engine's style evaluator in `ascii-scene::style` on the MON-004 layout layer ([CSS front end and style evaluator as implemented](#css-front-end-and-style-evaluator-as-implemented-sdk-003)).
- SDK-007: code generation from the HIR and compiled CSS to verified, canonical scene 1.4 documents and source maps ([Code generation as implemented](#code-generation-as-implemented-sdk-007)).
- SDK-008: the generated `@asciiwall/sdk` type package in `sdk/asciiwall-sdk` with its drift check ([SDK package and types](#sdk-package-and-types)).
- SDK-009: `asciiwall init`, `build`, `dev` and `scene test`, and the whole-scene player `ascii_scene::ScenePlayer` they render with ([Dev loop as implemented](#dev-loop-as-implemented-sdk-009)).
- SDK-010: `asciiwall package pack <project>`, validation and library import of compiled scenes, and `asciiwall build --check --reproduce` ([Packaging as implemented](#packaging-as-implemented-sdk-010)).
- SDK-011: the `starfield-ts`, `responsive-rings` and `clock-overlay` examples under `examples/scenes/`, with goldens and the parity report against the built-in starfield ([Examples as implemented](#examples-as-implemented-sdk-011)).
- SDK-012: cargo-fuzz targets for the CSS and TypeScript front ends, scene validation and verification, the VM and the whole build, with stable deterministic sweeps of the same oracles in `cargo test` ([Fuzzing](#fuzzing)). The long libFuzzer campaign needs a nightly toolchain at or above the Rust floor.

- SDK-013: the [creator guide](authoring-guide.md), with every command and snippet executed in CI, and the [scene program review checklist](../security/scene-program-review-checklist.md).

The rest describes planned behaviour. Limits are proposed values that later tickets will confirm or tighten; the SDK-002 limits are confirmed. Delivery is tracked by the ordered tickets in [Delivery plan](#delivery-plan). Windows and portable crates are in scope; macOS and Linux items are deferred by user decision.

User decisions this design implements:

- Authors write scenes in TypeScript plus CSS.
- TypeScript compiles to safe data. `asciiwall build` turns TypeScript into a declarative scene (scene graph, parameters, bounded deterministic programs) that the engine runs in a small sandboxed VM.
- Packages contain no executable code. The compiled output is data the engine validates, so [SEC-007](../security/plugin-and-shader-policy.md#stable-v1-data-not-code) and the package trust model are unchanged.
- CSS is a visual subset mapped onto the character grid: custom properties and cascade over scene layers; calc/clamp/min/max; vw/vh/vmin/vmax/rem/px/% units; @media and @container; colours and gradients; @keyframes, transitions, transforms, opacity and blend modes; flex/grid only for overlay widgets.

The design builds on the responsive layout layer of [MON-004](https://github.com/Astraive/asciiwall/issues/615) (`SceneViewport`, `FitPolicy`, `ViewportMap`, units and breakpoints in `ascii-scene`). CSS units and @media compile onto that layer; this design adds no second layout model.

## Goals and non-goals

Goals:

1. A familiar authoring surface: typed TypeScript functions for procedural content, CSS for styling, responsiveness and motion.
2. Output that is data: a closed, versioned scene document the engine validates and verifies before it allocates anything.
3. Determinism: identical inputs give identical cells on every machine, in live wallpaper, preview, thumbnail and export.
4. Bounded cost known before activation: per-frame work and memory are computed statically and checked against the runtime budgets.
5. Offline, socket-free, single-binary tooling that fits the existing dependency policy.

Non-goals:

- Running general JavaScript or TypeScript. There is no JS engine anywhere in the product.
- Full TypeScript type checking in the build. The SDK type declarations give editor checking; the build enforces its own subset rules.
- Arbitrary CSS. Unsupported syntax is a compile error, never silently ignored.
- GPU shaders. Programs run on the CPU and produce character cells; the renderer is unchanged.
- Replacing built-in generators. Built-ins stay, and authored scenes can compose them.

## Decisions at a glance

| Question | Decision |
| --- | --- |
| Where does TypeScript run? | Nowhere at runtime. `asciiwall build` compiles it to scene 1.4 data. |
| What runs in the engine? | Verified programs in an enumerated, structured, fixed-point instruction set, interpreted by a total VM with static cost bounds. |
| Schema/version | Scene document version `1.4` (scene 1.3, which MON-004 took for responsive layout, plus new sections and node kinds); engine feature `scene-program-v1`; IR version 1. |
| Numbers | Q16.16 fixed point (`i32`), saturating, round-half-even; integer literals only in the new JSON sections. |
| Layout | MON-004's viewport, fit policies, units and breakpoints. CSS lengths, @media and @container compile onto it. |
| Compiler toolchain | Pure Rust in a new `ascii-author` crate linked only by the CLI: oxc for TypeScript, an in-house CSS Syntax Level 3 subset parser. No Node.js. |
| Engine-side crates | New leaf crate `ascii-program` (IR types, verifier, VM, fixed-point math), used by `ascii-package` (import) and `ascii-scene` (execution). |
| Packaging | Only compiled `scene.json` is packed. TypeScript, CSS and source maps are build inputs, like `manifest-source.json`. |
| Dev loop | `asciiwall dev` watches files and hot-reloads a native preview window. No local web server, no sockets. |

## Pipeline overview

```text
 author project                         asciiwall build (CLI, ascii-author)                package / engine
 ----------------                       -----------------------------------                -----------------
 src/scene.ts  --oxc parse--> subset checker --> typed HIR --+
                                                             +--> codegen --> scene.json (scene 1.4) --+--> package pack
 src/style.css --CSS tokenizer/parser--> cascade, values ----+        |            |                   |      (scene.json only)
                                                                      |            +--> scene.map.json |
                                                                      v                 (dev only)     v
                                                    ascii-program verifier (same code    import staging: schema 1.4,
                                                    the engine runs; must accept)        feature check, verifier,
                                                                                         budget preflight
                                                                                                   |
                                                                                                   v
                                                         ascii-scene: style evaluator on the MON-004 layout layer
                                                         (re-layout) + program-field / particle-system / overlay-layout
                                                         generators running VerifiedProgram in the fixed-point VM
```

The engine never trusts the compiler. A hand-written `scene.json` goes through exactly the same schema validation, verification and preflight as a compiled one.

## Authoring model

### Project layout

```text
my-scene/
  asciiwall.scene.json     # project file: id, title, entry, stylesheet, output dir (data only)
  tsconfig.json            # extends the SDK base config; editor use only
  src/scene.ts             # entry module; default-exports defineScene(...)
  src/style.css            # one stylesheet per scene
  tests/scene.tests.json   # golden cases for `asciiwall scene test`
  tests/goldens/           # recorded frames
  out/scene.json           # build output (packed)
  out/scene.map.json       # source map (never packed)
```

`asciiwall init` writes this layout and the SDK type declarations offline from data embedded in the CLI.

### Scene definition

A scene is the default export of `defineScene`. Layers are drawn bottom to top and become scene graph nodes joined by `composite` nodes; CSS `opacity` and `mix-blend-mode` select the composite mode and opacity.

```ts
import { defineScene, param, field, particles, overlay, builtin } from "@asciiwall/sdk";

export default defineScene({
  id: "aurora",
  params: {
    speed: param.number({ default: 1, min: 0, max: 4, step: 0.1, label: "Speed", group: "Motion" }),
    tint: param.color({ default: "#7fe0c0ff", label: "Tint" }),
  },
  layers: [
    builtin("sky", "noise-field", { scale: 0.4, speed: 0.2, color: "#10203aff" }),
    field("aurora", aurora, { class: ["glow"] }),
    overlay("hud", (o) => o.box({ class: ["corner"] }, [o.clock({ format: "HH:mm" })])),
  ],
});
```

Layer kinds:

| Layer | Compiles to | Notes |
| --- | --- | --- |
| `field(id, fn, opts)` | `program-field` node + one `field` program | Pure per-cell function. |
| `particles(id, spec)` | `particle-system` node + `spawn`/`update`/`draw` programs | Fixed-capacity pool. |
| `overlay(id, build)` | `overlay-layout` node | Text and clock widgets laid out by the CSS flex/grid subset. |
| `builtin(id, kind, params)` | An existing registry node (for example `starfield`, `noise-field`, `event-horizon-v2`) | Parameters validated by that node's schema; required features are implied as usual. |
| `group(id, layers)` | A composite subtree | Gives CSS a box and a cascade scope. |

### Field programs

A field program is a pure function evaluated once per cell:

```ts
const aurora = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const band = math.sin(c.pos.x * 3 + t.cycle(20) * math.TAU) * 0.15;
  const v = math.smoothstep(0.25, 0, math.abs(c.pos.y - band)) * css.number("--glow");
  return { intensity: v, fg: color.mix(css.color("--base"), p.tint, v) };
};
```

Inputs (all read-only):

| Input | Meaning |
| --- | --- |
| `c.pos` | `vec2` in MON-004 world units: isotropic, origin at the layer centre, y down. Under `contain`, `[-1, 1]` spans the shorter side. |
| `c.uv` | `vec2` in `[0, 1)` across the layer box. |
| `c.col`, `c.row`, `c.cols`, `c.rows` | Integer cell coordinates and grid size. |
| `c.px` | Cell centre in physical pixels of the viewport. |
| `t.tick`, `t.dt`, `t.seconds`, `t.cycle(period)` | Fixed-step scene time. `t.cycle(p)` returns an exact phase in `[0, 1)` and is the recommended way to animate. `t.seconds` wraps at 16,384 s. |
| `ctx.pointer` | Position, `active`, `down`. Zero and inactive unless the package declares the pointer capability and the user consented (INT-002). |
| `p` | Author parameters, typed from their declarations. |
| `css.*("--x")` | Computed CSS custom properties of the layer (see [TypeScript and CSS interaction](#typescript-and-css-interaction)). |
| `noise.*`, `rand.*` | Pinned value/simplex/fbm noise and seeded hash streams derived from the scene seed and layer id. |

Output `CellOut` fields are all optional: `glyph` (a glyph or ramp index), `intensity` (`0..1`, mapped through the layer's glyph ramp when `glyph` is absent), `fg`, `bg`, `alpha`. Unset fields keep the layer's CSS `color`/`background-color`.

### Particle systems

```ts
interface Star { x: number; y: number; z: number }

particles<Star>("stars", {
  capacity: 20000,                    // compile-time constant, the pool size
  active: (p) => p.count,             // parameter-driven live count, clamped to capacity
  emit: { perStepMax: 64 },           // respawns per fixed step are bounded
  spawn: (slot, rng, p) => ({ x: rng.range(-1, 1), y: rng.range(-1, 1), z: rng.range(0.1, p.depth) }),
  update: (s, ctx, p) => (s.z <= 0.1 ? null : { ...s, z: s.z - p.speed * ctx.dt }),   // null recycles the slot
  draw: (s, ctx, p) => ({ pos: vec2(s.x / s.z, s.y / s.z), intensity: 1 - s.z / p.depth }),
});
```

- State is a flat record of up to 16 numeric fields; the pool is allocated once at activation (`capacity x fields x 4` bytes).
- Update runs in slot order. `spawn` receives a per-slot stream derived from the scene seed, layer id and slot, so adding a layer never perturbs another (SCN-001 seed isolation).
- `draw` returns a position in world units, mapped to a cell through `ViewportMap`; off-layer positions are skipped; the last particle wins a cell, like the built-in starfield.

### Built-in layers and overlay widgets

Overlay widgets (`box`, `text`, `clock`) are the only place flex and grid layout apply. They render through the SCN-010 clock-typography safe text path: bounded Unicode, deterministic timestamps in export. See [Overlay layout](#overlay-layout).

### Parameters

`param.number/int/bool/color/choice` declare author parameters with type, default, bounds, step, label, group and description. They compile to the scene's `params` section, appear as editable controls through the UIX-008 allowlisted-parameter path, and are exposed to CSS as `--param-<name>`. Parameter values are validated on load and on every edit; a value outside its bounds is rejected, never clamped silently.

## Allowed TypeScript subset

The subset is ordinary TypeScript syntax that editors accept, restricted so every program is a bounded, deterministic, pure computation. The checker runs after parsing with oxc and scope analysis with `oxc_semantic`.

### Accepted constructs

| Construct | Rule |
| --- | --- |
| Modules | One entry module. `import` only from `@asciiwall/sdk` (value and type imports). One `export default defineScene(...)`. |
| Declarations | `const`, `let`, function declarations and arrow functions at module or function scope; `interface` and `type` aliases. |
| Types | `number` (Q16.16), `int` (branded i32), `boolean`, `vec2`, `vec3`, `Color`, `Glyph`, records and fixed-length tuples of these, string literal unions for `choice` params. |
| Expressions | Arithmetic, comparison, logical, ternary, object and array literals of fixed shape, spread of records, property access with static names, calls to SDK intrinsics and to author functions. |
| Loops | `for (let i = 0; i < N; i++)` and `for (const i of range(N))` where `N` folds to an integer constant (literals, `const`s, or a parameter's declared `max`). Nesting at most 3; product of trip counts at most 256. |
| Control flow | `if`/`else`, early `return`, `break`/`continue` inside bounded loops. |
| Strings | Only as literals in declarations (ids, labels, CSS variable names, colour literals). |

### Rejected constructs

Each rejection is a compile error with a stable code, the source span and a help line.

| Code | Rejected | Why |
| --- | --- | --- |
| SDK-TS001 | `import` from anything but `@asciiwall/sdk`, `require`, dynamic `import()` | No I/O or code loading. |
| SDK-TS002 | Globals: `Math`, `Date`, `globalThis`, `window`, `process`, `console`, `JSON`, timers | Non-deterministic or I/O. The SDK supplies `math`, `noise`, `rand`. |
| SDK-TS003 | `eval`, `Function`, `new`, classes, `this`, prototypes | No dynamic code or objects with identity. |
| SDK-TS004 | `while`, `do`, `for...in`, `for...of` over non-`range` values, labels | Unbounded iteration. |
| SDK-TS005 | Loop bound that does not fold to a constant, or over the trip limits | Static cost must be computable. |
| SDK-TS006 | Recursion, direct or mutual (from the call graph) | Bounded inlining. |
| SDK-TS007 | `async`, `await`, generators, `yield`, promises | No scheduling. |
| SDK-TS008 | `try`, `throw`, getters/setters, `delete`, `in`, `instanceof`, `typeof` at runtime | No exceptions or reflection. |
| SDK-TS009 | Computed property access `a[k]` with non-constant `k` on records; arrays of non-constant length | No dynamic memory. Fixed tuples may be indexed by loop counters. |
| SDK-TS010 | Mutation of captured variables from an inner function; closures stored in data | Pure functions only. |
| SDK-TS011 | String operations at runtime, template literals with expressions, regular expressions | Strings are not data in programs. |
| SDK-TY001 | Mixing `int` and `number` without an explicit `int()`/`num()` conversion | Exact integer semantics. |
| SDK-TY002 | Numeric literal outside Q16.16 range (about +/-32768) | Fixed-point range. |

### Front end as implemented (SDK-006)

`ascii_author::check_module` is the TypeScript front end. Its modules are `ts/parse.rs` (the only oxc parser and semantic-builder calls), `ts/scan.rs`, `ts/subset.rs`, `ts/types.rs`, `ts/hir.rs` and `ts/lower.rs`, plus `sdk_surface.rs` and `diagnostics.rs`. SDK-003 adds its CSS modules beside them under `src/css/`. The pipeline:

1. Input validation before anything is allocated. A source over 512 KiB, or one that is not UTF-8, is rejected with `SDK-TS012`. A leading byte order mark is skipped for parsing, but spans stay relative to the original bytes, so CRLF, a BOM and multi-byte text map to the right line and column.
2. A linear-time pre-parse scan computes an upper bound of the depth oxc's recursive parser can reach (bracket levels plus operator chains, unary keywords and nested statements, following both readings of `/`). A bound above 4,096 fails with `SDK-TS012` before oxc runs. Parsing, checking and lowering then run on one worker thread with a 256 MiB reserved stack (committed on demand). A panic in that thread becomes an internal `SDK-TS012` diagnostic, never a crash. 10,000-deep parentheses therefore fail cleanly.
3. The [pinned oxc parser](../tech-stack/dependency-selection-and-version-policy.md#current-executable-dependency-pins) parses (`SDK-TS000` for syntax errors) and `oxc_semantic` resolves scopes. The subset checker then applies the rejection table above. It builds the call graph to reject direct and mutual recursion (`SDK-TS006`), rejects non-ASCII identifiers (`SDK-TS013`), and enforces the AST depth (256), identifier (256 bytes), string literal (4,096 bytes), numeric literal (64 bytes) and function-count (256) caps with `SDK-TS012`.
4. Type inference and lowering to the typed HIR. Author helpers are inlined, so the only calls left are SDK intrinsics and builtins, and every node keeps its source span. Loop bounds fold literals, `const`s and parameters' declared `max`, with nesting at most 3 and a trip-count product of at most 256 (`SDK-TS005`). Each program is capped at 32,768 HIR nodes after inlining. Numeric literals become Q16.16 with round-half-even, and an out-of-range literal is `SDK-TY002`.
5. Diagnostics are sorted by position, deduplicated and capped at 64. A cancel flag is polled between stages.

Beyond the rejection table, the codes are: `SDK-TS000` for parser syntax errors, `SDK-TS012` for input limits, `SDK-TS013` for syntax outside the subset or a malformed module, and `SDK-TY003` to `SDK-TY008` for type errors. Those are, in order: type mismatch, unknown name or member, argument count, unsupported annotation, a value that must be compile-time known, and a missing return on some path. Codes are never renumbered or reused.

`crates/ascii-author/tests/ts_subset.rs` holds the fixture table. Each row of both subset tables has at least one accepting and one rejecting fixture, which assert the code and the exact primary-span text. It also covers the ticket's negative cases, BOM and CRLF positions, pathological inputs (10,000-deep nesting, oversized literals and identifiers, a 512 KiB + 1 source), cancellation, rendered diagnostics, and the starfield and aurora examples. `asciiwall scene check <entry.ts>` runs the front end from the CLI and prints rendered diagnostics or `--json` ([command reference](../cli/command-reference.md#scene-authoring)). Code generation to scene 1.4 is described under [Code generation as implemented](#code-generation-as-implemented-sdk-007).

### Code generation as implemented (SDK-007)

`ascii_author::build` (in `crates/ascii-author/src/codegen/` and `src/link.rs`) turns a checked module and its stylesheet into one canonical `scene.json` and a `scene.map.json` source map. The CLI command that writes them is SDK-009; the library API takes the script and stylesheet bytes plus their project-relative names and returns the two texts, a budget report, the features and capabilities the package must declare, and the presets for the manifest.

1. The front end checks and lowers the script (SDK-006). Structure the graph cannot express is `SDK-CG003`: an empty scene, a `group` with fewer than two layers (a composite takes exactly two inputs), or particle state fields that are not `number` or not valid state names.
2. The layer tree (layers in order, groups as parents, overlay widgets under their overlay with their author ids or generated `<kind>-<n>` ids) is matched by the stylesheet, which compiles to style tables with every parameter exposed as `--param-<name>`.
3. Each program is lowered from the HIR to IR v1:
   - `css.number/int/length/angle/color("--x")` link to the declared custom properties ([`link.rs`](#typescript-and-css-interaction)). An undeclared property is `SDK-LK001` and a type mismatch (for example `css.color` on a `<length>`) is `SDK-LK002`. Both point at the TypeScript call. `--param-x` reads become `ld.param`; an unknown or non-numeric parameter is `SDK-LK003`. A `var(--param-x)` in CSS that names no parameter is the stylesheet's `SDK-CSS013`. A property declared only inside an `@media` block links to its registered or initial value outside that condition.
   - Author helpers are already inlined. Early returns write the program's outputs to result registers and set a flag; the rest of the block runs under that flag (`break_if` inside loops), and one epilogue stores the outputs. A shape register selects the store set when return paths set different outputs. This keeps the verifier's "outputs on every path" rule.
   - Loop bounds become a static trip (the bound's declared maximum) with a `ge`/`break_if` on the live bound, and loop-invariant loads are hoisted before the outermost loop.
   - Constants fold with the VM's own arithmetic (`ascii_program::vm::fold_op` and `fold_intrinsic`), so a folded value is bit-identical to the runtime one.
   - Dead pure ops and empty blocks are removed (`rand.range` is kept: it advances the slot stream), then linear-scan allocation assigns typed registers with live ranges extended across loops. More than 256 registers is `SDK-CG001`. More than 4,096 ops in a program, 16,384 in the scene, 32 programs or 128 nodes is `SDK-CG002`.
4. The static cost is computed exactly as the verifier computes it: both branches at their maximum, loop bodies times their trips, intrinsics per call or per octave. A program over 8,192 work units fails with `SDK-BG001` at its hottest source span, weighted by the trips of the loops around it, with the loops as secondary labels.
5. Layers become nodes in order. `field` is one `program-field` node, `particles` one `particle-system` node with `<id>-spawn/update/draw` programs, `overlay` an `overlay-layout` node and `builtin` the registry node with its parameters. Layers join bottom to top through `composite` nodes (`mode: over`, `opacity: 1`, slot 0 below and slot 1 above). A group's last composite takes the group's id; other composites are `composite-<n>`. CSS `opacity` and `mix-blend-mode` are applied by the engine when it paints each layer, not by these composites. Parameters go to `params`. Presets are returned for the package manifest, since scene 1.4 has no place for them.
6. The document is written canonically: object keys sorted by byte, two-space indentation, scalar arrays on one line (so each op is one line), LF line endings and one trailing newline. The `authoring` block records the compiler id and version, IR version and the SHA-256 of the length-prefixed inputs, for provenance only. The written bytes are then decoded with the engine's decoder and checked with binding validation, the verifier and the import budget preflight, exactly as package validation will. A rejection there is `SDK-IR001` (a compiler bug) and nothing is returned. `SDK-BG002` reports a scene whose particle layers exceed the import budget. The budget report also gives the per-frame cost at a 240 x 68 reference grid.
7. `build_validated` then runs a caller-supplied engine validator over the written bytes. `ascii-author` depends on `ascii-program` alone, so it cannot see the registry node schemas that check a `builtin(id, kind, params)` layer's parameters; the CLI passes `ascii_package::validate_scene_document`, so `asciiwall build`, `dev` and `package pack` never write a document import would refuse. A rejection inside a `builtin` layer's node is `SDK-CG004` at that layer (an unregistered kind, or parameters the node's schema does not accept); any other rejection is `SDK-IR001`. A built-in parameter number that overflows to an infinity (`1e309`) is `SDK-TY007`, since JSON has no form for it.

`scene.map.json` (`format: "asciiwall-scene-map"`) lists, for each program, every op's `[line, column, start, end]` in the script. `scene.json` never names it, and packages never contain it.

`crates/ascii-author/tests/codegen.rs` compiles a corpus of six scenes under `tests/fixtures/codegen/` and checks each one:

- `ascii_package::validate_scene_document` and the verifier accept the output;
- rebuilds are byte-identical, scene and source map alike;
- the budget report equals `VerifiedProgram::static_cost` for every program;
- three small scenes (`pulse`, `sparks`, `hud`) are pinned as golden `scene.json` files. Regenerate them with `ASCIIWALL_REGENERATE_GOLDEN=1` and review the diff.

It also covers the linking fixtures, register pressure at and over the limit, helper inlining over the op limit, a parameter loop bound, unused parameters (kept as settings), a property declared only in `@media`, and an over-budget loop reported at its hot span.

Known gap: the engine's style tree (SDK-005) makes every node a top-level layer. Selectors match the authoring tree, so `#main .glow` targets the `glow` layer, but an inherited or custom property set on a group does not reach its layers at runtime. Set such properties on the layers, or on `:root`.

### Numeric model

`number` is Q16.16 fixed point stored in `i32`: range about +/-32,768 with a resolution of 1/65,536. This matches the engine's existing Q16 conventions (starfield, SCN-011's proposal). Rules:

- Literals convert with round-half-even; out-of-range literals are errors (SDK-TY002).
- Add, subtract and multiply saturate at the range limits; multiplication rounds half-even.
- Division by zero yields 0; `x % 0` yields 0; `%` and `math.fract` are Euclidean.
- `int` is a separate i32 type for ticks, indices and counters; conversions are explicit.
- Transcendentals (`sin`, `cos`, `atan2`, `exp`, `log`, `pow`, `sqrt`) use pinned tables plus integer interpolation. Out-of-domain inputs return a documented clamp value (`log(x <= 0)` is the minimum value, `sqrt(x < 0)` is 0).

Every operation is total, so a verified program has no runtime error path; the only runtime failure modes are fuel exhaustion (which verification makes unreachable) and cancellation.

### Diagnostics and source maps

Diagnostics carry a code (SDK-TS, SDK-TY, SDK-CSS, SDK-LK for TypeScript/CSS linking, SDK-CG for code generation limits, graph structure and engine-rejected built-in layers, SDK-IR for verifier rejections of compiler output, SDK-BG for budgets), a message, primary and secondary spans, notes and a help line. `ascii-author` renders them itself, in the `error[CODE]: message` / `--> file:line:column` layout shown under [Dev loop and error reporting](#dev-loop-and-error-reporting), and as JSON with `--json`. No extra rendering dependency is needed. `asciiwall scene check`, `asciiwall build` and `asciiwall dev` use this. Budget errors name the hot span: for example, a loop whose trip product pushes a field program over its per-cell cost.

The compiler writes `scene.map.json` beside `scene.json`: for each program, op index to source line, column and byte range. The engine never reads it. `asciiwall dev` uses it to point VM-side reports (cost per program, verifier rejections of hand-edited output) back to source.

## Compiled IR and scene 1.4

### Document shape

Scene 1.4 is scene 1.3 (the MON-004 responsive `layout`) plus four top-level sections and three node kinds. Everything that 1.0 to 1.3 accept keeps its exact meaning, and 1.0 to 1.3 keep rejecting everything new.

```json
{
  "scene_version": "1.4",
  "seed": 1,
  "authoring": { "compiler": "ascii-author", "compiler_version": "0.1.0", "ir_version": 1, "input_sha256": "..." },
  "params": [
    { "id": "speed", "type": "number", "default": 32768, "min": 0, "max": 655360, "step": 6554, "label": "Speed", "group": "Motion" }
  ],
  "style": { "properties": [], "conditions": [], "rules": [], "keyframes": [], "animations": [] },
  "programs": [
    { "id": "stars-update", "role": "particle-update", "ir_version": 1,
      "regs": ["fx", "fx", "fx", "bool"], "consts": [6554],
      "ops": [["ld.state", 0, "z"], ["ld.param", 1, "speed"], ["ld.time", 2, "dt"], ["mul.fx", 1, 1, 2],
              ["sub.fx", 0, 0, 1], ["ld.const", 2, 0], ["le.fx", 3, 0, 2],
              ["if", 3], ["recycle"], ["end"], ["st.state", "z", 0]] }
  ],
  "nodes": [
    { "id": "stars", "kind": "particle-system",
      "params": { "capacity": 20000, "state": ["x", "y", "z"], "spawn": "stars-spawn", "update": "stars-update",
                  "draw": "stars-draw", "emit_per_step_max": 64, "active_param": "count" } }
  ],
  "edges": [], "output": "stars", "controls": []
}
```

- `authoring` is provenance only. The engine ignores it for behaviour and never skips a check because of it.
- `params`, `style` and `programs` use JSON integers only: Q16.16 raw values, i32 or indices. No JSON floats, so encoding is exact and canonical.
- Identifiers (`id`, state field names, parameter ids, custom property names) follow the existing node id pattern; CSS custom property names keep their `--` prefix.
- No field in the new sections uses a name from the SEC-007 smuggled list (`wgsl`, `shader`, `source`, `entry_point`, `command`, `script`, `wasm`, `plugin`, `code`, `library`), and those names stay rejected everywhere.

New node kinds, all zero-input sources with a character-frame output:

| Kind | Parameters | Required feature |
| --- | --- | --- |
| `program-field` | `program` (a `field` program id) | `scene-program-v1` |
| `particle-system` | `capacity`, `state`, `spawn`, `update`, `draw`, `emit_per_step_max`, optional `active_param` | `scene-program-v1` |
| `overlay-layout` | `tree` (widget boxes with ids/classes, text and clock widgets) | `scene-program-v1` |

The layer box, fit policy, opacity, transform and blend mode of every node come from the style tables, so the same CSS machinery positions built-in nodes and authored ones.

### Program encoding

A program is a JSON object with a `role` (`field`, `particle-spawn`, `particle-update`, `particle-draw`), declared register types, a constant pool and an `ops` array. Each op is a tuple `[mnemonic, operands...]`; mnemonics come from a closed table per `ir_version`.

Control flow is structured, as in WebAssembly: `if r` / `else` / `end`, `loop n r` / `end` (constant trip count `n`, counter register `r`), `break_if r`, `continue_if r`. There are no jump targets, no indirect calls and no function table. Author functions are inlined by the compiler, so the IR has no calls other than SDK intrinsics.

Registers are zero-initialised per invocation, so no read is ever undefined; the verifier still checks types.

### Instruction set

| Group | Ops (IR version 1) |
| --- | --- |
| Loads | `ld.const`, `ld.param`, `ld.var` (computed CSS custom property of the layer), `ld.cell` (pos, uv, col, row, cols, rows, px), `ld.time` (tick, dt, seconds, cycle), `ld.pointer` (x, y, active, down; capability-gated), `ld.state` (particle field), `ld.slot` |
| Arithmetic | `add`, `sub`, `mul`, `div`, `mod`, `neg`, `abs`, `min`, `max`, `clamp`, `floor`, `ceil`, `round`, `fract`, `sign`, `mix`, `step`, `smoothstep` (each in `.fx` and `.i32` forms where meaningful) |
| Compare/logic | `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `and`, `or`, `not`, `select` |
| Conversions | `i2fx`, `fx2i` (round-half-even, saturating) |
| Vectors | `vec2`, `vec3`, `x`, `y`, `z`, `dot`, `length`, `normalize`, `rotate2` |
| Intrinsics | `call` with a closed name: `sin`, `cos`, `atan2`, `sqrt`, `exp`, `log`, `pow`, `noise.value2`, `noise.simplex2`, `noise.simplex3`, `noise.fbm2` (octaves constant <= 6), `rand.hash`, `rand.range`, `color.rgb`, `color.mix.srgb`, `color.mix.oklab`, `glyph.ramp` |
| Outputs | `st.out` (glyph, intensity, fg, bg, alpha), `st.state` (particle field), `st.pos`, `recycle` |
| Control | `if`, `else`, `end`, `loop`, `break_if`, `continue_if` |

Each op has a fixed cost in work units (most are 1; table intrinsics 4; noise 16 to 64 by variant), recorded in the opcode table so the verifier and the compiler compute identical costs.

### Versioning and feature flag

- `scene_version: "1.4"` selects the 1.4 validator. As with SCN-012/SCN-013, `PackageFacts::from_manifest` implies `scene-program-v1` from any new node kind or section, and `validate_scene_semantics` rejects a manifest that does not declare it (`UndeclaredExtensionFeature`). Hosts without the feature report `feature-unknown` and use the package fallback.
- `ir_version` is per program. A new opcode, intrinsic, table change or semantic change creates IR version 2 with a new feature `scene-program-v2`; an engine supporting v2 keeps v1 semantics byte-for-byte for v1 programs.
- Pinned tables (trig, exp/log, noise gradients, oklab) are part of IR version 1 and are hashed into the scene cache key, so a table change can never silently alter cached output.

## Verifier and VM

**Implemented (SDK-002).** Both live in the leaf crate `ascii-program`, which depends only on `ascii-core`:

- `verify` and `scene::verify_scene` are the verifier.
- `vm` is the interpreter.
- `preflight` holds the scene budgets.
- `fixed`, `tables`, `noise` and `intrinsics` are the math.

`ascii-package` runs `verify_scene` and the grid-independent preflight during import validation. `ascii-scene::activate_program_from_scene` runs both again with the granted capabilities and the activation grid (defence in depth), then builds the generators.

The evidence is in three test files:

- `crates/ascii-program/tests/verifier.rs` has one rejecting fixture per rule.
- `crates/ascii-program/tests/vm_determinism.rs` has the property tests over random verified programs: execution never panics, fuel never exceeds the static cost, and reruns are byte-identical.
- `crates/ascii-scene/tests/program_scenes.rs` covers goldens at 80x25 and 240x68, MON-004 aspect checks, the 4K budget, preflight rejection, cancellation, fuel and pools.

### Verification before execution

`VerifiedProgram` is a typestate: its only constructor is `verify`, and the VM's entry points accept nothing else. Verification steps:

1. Structural: schema 1.4, known `ir_version`, known mnemonics, operand counts, register and constant indices in range, limits below.
2. Types: register declarations and each op's operand and result types; vector arity; conversions explicit.
3. Control: balanced `if`/`else`/`end` and `loop`/`end`; loop counts are constants; nesting and trip-product limits; `break_if`/`continue_if` only inside loops.
4. Bindings: `ld.param` names a declared parameter of the right type; `ld.var` names a declared custom property whose computed type matches; `ld.state`/`st.state` name a declared state field; role-specific loads and outputs only (for example `recycle` only in `particle-update`).
5. Capabilities: `ld.pointer` requires the pointer capability. At import, capability inference adds `pointer-position` to the node's required capabilities, so the manifest must declare it. At activation, the verifier runs with the capability the host granted and rejects a pointer-reading program without it (`pointer-capability`), rather than silently zeroing the pointer. A package therefore cannot hide a pointer dependency. With the capability granted, the uniform still reads zero and inactive until the user consents (the INT-002 `ApprovedSnapshots` filter).
6. Outputs: on every path, a `field` program stores a cell output, a `particle-spawn` program stores a state field and a `particle-draw` program stores a position.
7. Cost: exact worst-case work units per invocation, at most 8,192. Both branches of an `if` count at their maximum, and a loop body counts times its trip count. Each op costs its opcode-table cost, and a `call` adds its intrinsic's cost (per octave for `noise.fbm2`).

The result is pre-decoded into a flat instruction array with resolved jump targets, uniform slots and state indices, so the interpreter does no lookups at run time.

Then a scene-level preflight, before any allocation:

```text
frame_work      = sum(field_cost * layer_cells)                                  (fields render once per frame)
                + sum(steps * (update_cost * capacity + spawn_cost * emit_per_step_max)
                      + draw_cost * capacity)                                    (pools draw once per frame)
activation_work = sum(field_cost * layer_cells) + sum((spawn_cost + draw_cost) * capacity)
memory          = sum(2 * 12 B * layer_cells)                                    (double-buffered field output)
                + sum(capacity * (4 B * state_fields + 9 B) + 2 * 16 B * capacity)  (pool, slot streams, drawn list)
                + per-layer VM register file and uniform block
```

Here `steps` is the runtime's catch-up limit (`max_catch_up_steps`; import uses the worst case, 8). `frame_work` and `activation_work` must each stay within 2^25 work units and `memory` within 4 MiB. Violations are reported as typed `PreflightError { kind: FrameWork | ActivationWork | Memory | Shape | Overflow, required, limit }` before anything is allocated. A scene over budget is rejected, never run and killed. The host may then offer a smaller grid or a cheaper preset through the existing quality step-down.

Import cannot know the grid, so it preflights with zero field cells. That still rejects any pool that cannot fit at any grid. Activation preflights the actual grid.

As defence in depth, each program generator raises its `SceneRuntime` ceilings only by the program budgets that preflight already enforced (the sealed `runtime_limits` hook). A verified layer handed to a larger grid than it was preflighted for is still refused with `BudgetExceeded` before allocation. Style animation cost is added by SDK-004.

### Budgets

SDK-001 enforces these limits in the schema and validator. SDK-002 enforces the cost and memory rows at import and activation, and confirms them with `a_4k_grid_at_the_frame_cap_stays_within_the_work_budget`. That test runs a 341x192 grid (65,472 cells, a 3840x2160 viewport) with the reference plasma field and a full 20,000-particle pool. It stays within 2^25 work units and 4 MiB, and the work measured each frame never exceeds the verified estimate. That scene budgets 9,415,872 work units per frame. On the development machine, a release build ran both layers single-threaded in about 57 ms per frame. Work units are a deterministic admission measure, not wall-clock time; the host's frame cap and quality step-down choose grids that fit the frame time.

| Limit | Value |
| --- | --- |
| Programs per scene | 32 |
| Ops per program / per scene | 4,096 / 16,384 |
| Registers per program | 256 |
| Constants per program | 1,024 |
| Loop nesting / trip-count product | 3 / 256 |
| Static cost per invocation | 8,192 work units |
| Particle capacity per system / total | 20,000 / 20,000 (matches `scene.max-particles`) |
| Particle state fields | 16 |
| Program memory per scene (pools, registers, uniforms) | 4 MiB, allocated at activation |
| Worst-case work per frame | 2^25 work units at the activation grid (grid cells are capped at 65,536 by `SceneDimensions`) |
| Params / custom properties / style rules / keyframes | 64 / 256 / 512 / 32 (16 stops each) |

### Execution and cancellation

- Register-file interpreter over a pre-decoded op array: 256 three-lane registers, the declared ones zeroed per invocation, no allocation after activation, no recursion and no host calls.
- Fuel is metered per op against the verified static cost even though verification already bounds it, so a verifier bug cannot become a hang. Running out of fuel is an `ExecError::Exhausted` frame drop reported as `ProgramFault`.
- Cancellation (`ascii-core` cancellation tokens) is polled at least every 256 cells or 128 particles. Field layers render into a back buffer and swap only on completion, and particle layers do the same with their drawn list. A cancelled or over-fuel frame therefore publishes nothing, and the last complete frame stays on screen.
- Fields render once per frame after the simulation steps (the sealed `refresh_output` hook), so catch-up steps never multiply per-frame output work.
- Particle pools are fixed-capacity. Update runs in slot order, and dead slots respawn up to `emit_per_step_max` per step. Each slot has its own SplitMix64 stream derived from the layer seed and the slot index. The last particle drawn into a cell wins, as in the built-in starfield.
- Field coordinates come from the MON-004 `ViewportMap`. The default placement is contain-centre, so `[-1, 1]` spans the shorter side of the safe area (`ld.cell pos`), alongside `uv`, `col`/`row` and physical pixels (`px`). Authored geometry is therefore aspect-correct on every display.
- Uniforms (parameters, computed CSS variables, time, pointer) are read once per layer per step into a small uniform block; `ld.var` and `ld.param` read that block.
- Field evaluation is independent per cell and may be split across worker threads; results are identical regardless of the split. Particle update is sequential in slot order.
- Generators plug into the SCN-001 `SceneGenerator` contract (`prepare`, `step`, `render`, `is_static`, `take_output_dirty`), so preview, thumbnail, wallpaper and export share one path.

### Deterministic math

Fixed point removes platform floating-point variation from the VM entirely. Values are Q16.16 in an `i32`. Every function is total and integer-only, and the formulas are part of IR version 1:

| Operation | Rule |
| --- | --- |
| `add`, `sub`, `mul` | Saturate at `i32::MIN`/`i32::MAX`. `mul` is `(a * b) >> 16` in `i64`, rounded half to even. |
| `div` | `(a << 16) / b` rounded half to even, saturating. `x / 0 = 0`, and `i32::MIN / -1` saturates. |
| `mod`, `fract` | Euclidean (`0 <= r < abs(b)`). `x mod 0 = 0`. |
| `sqrt` | `isqrt(x << 16)` rounded to nearest. `sqrt(x <= 0) = 0`. |
| `sin`, `cos` | Radians to a 32-bit binary angle (`x * 2^32 / tau`), then a 257-entry quarter-wave Q2.30 table with linear interpolation and quadrant symmetry. |
| `atan2` | 257-entry Q2.30 `atan` table on the octant ratio `min/max`, reflected into `(-pi, pi]`. `atan2(0, 0) = 0`. |
| `exp` | `2^(x * log2 e)`: integer part as a shift, fraction from a 257-entry Q2.30 `exp2` table. Saturates above about 10.4 and flushes to 0 below about -11.1. |
| `log` | `msb` plus a 257-entry Q2.30 `log2` mantissa table, times `ln 2`. `log(x <= 0) = i32::MIN`. |
| Colour | sRGBA8 `0xRRGGBBAA`. Channels are clamped to `[0, 1]` and rounded half to even. Oklab mixing uses the pinned sRGB transfer table and Ottosson's matrices in Q2.30. |

Noise reuses the documented `noise-field` algorithm for `noise.value2`. `noise.simplex2` and `noise.simplex3` use pinned skew factors and gradients, and `noise.fbm2` uses 1 to 6 octaves. Hashing uses the SCN-001 SplitMix64 streams, seeded from the layer seed that `ascii-scene` derives with `derive_effect_seed`, so seeds behave like the rest of the engine and adding a layer never perturbs another.

The tables are `const` data. They are hashed with the IR version into `ascii_program::fixed::TABLES_FINGERPRINT`, which a unit test pins. The scene graph's node identity hashes that fingerprint together with the compiled `params`, `style` and `programs` sections for every program node, so neither an edited program nor a table change can reuse a cached frame. The style evaluator (SDK-003) uses the same fixed-point helpers, so a colour folded at compile time equals one computed at runtime.

## CSS on the character grid

CSS is parsed and cascaded by the compiler into style tables; the engine evaluates those tables on the MON-004 layout layer.

### Selectors and cascade

- Selectors: `:root`, `#layer-id`, `.class`, layer-type selectors (`field`, `particles`, `overlay`, `builtin`, `group`, and widget types `box`, `text`, `clock` inside overlays), compound selectors, and descendant/child combinators inside the layer tree. No pseudo-classes other than `:root`, no attribute selectors, no `:hover` (pointer effects go through consent-gated programs instead).
- Cascade order: SDK defaults, then author rules by specificity and source order, then user parameter overrides from the UI. `!important` is rejected.
- Inherited properties (`color`, `font-size`, custom properties) inherit along the layer tree: `:root`, groups, layers, overlay boxes.
- `@property` registers typed custom properties (`<number>`, `<integer>`, `<length>`, `<percentage>`, `<length-percentage>`, `<color>`, `<angle>`, `<time>`), which makes them animatable and readable from TypeScript with a known type.

### Units and the responsive layout layer

Lengths resolve in physical pixels as Q16.16 at re-layout, through MON-004's `SceneViewport` (physical pixel rectangle of the grid) and `ViewportMap` (isotropic world, fit policy). They then snap to cells.

| Unit | Resolves to |
| --- | --- |
| `px` | Physical pixels of the viewport (DPI-scaled), not CSS reference pixels. |
| `vw`, `vh`, `vmin`, `vmax` | 1% of the viewport width, height, shorter or longer side. |
| `rem` | One cell height in physical pixels (the root font size is the cell). |
| `em` | Overlay widgets only: the parent's font size in cells. |
| `ch`, `lh` | One cell width or height. |
| `%` | Of the containing layer or box. |
| `cqw`, `cqh`, `cqmin`, `cqmax` | 1% of the queried container (overlay boxes and layer boxes). |
| `deg`, `rad`, `turn`, `s`, `ms`, `dppx`/`x` | Angles, times, resolution. |

Snapping: positions round half to even to whole cells; sizes floor to whole cells with a minimum of one cell for non-zero sizes. Remainders are not stretched: MON-004 already spreads the sub-cell remainder of the monitor evenly over the cell pitch.

Fit: `object-fit: contain` and `object-fit: cover` select the MON-004 `Contain` and `Cover` policies for a layer's world; `object-fit: contain` together with `overflow: visible` selects the subject-centred fill (`FillSubjectCentred`). `object-fit: fill` is rejected because the engine never stretches. `object-position` sets the anchor.

MON-004 shipped without a fixed-point breakpoint evaluator, so SDK-003 added one to `ascii-scene::viewport` itself (`ViewportMetrics`, below) rather than creating a parallel layout module.

### Values, colours and gradients

- `calc()`, `min()`, `max()`, `clamp()` with compile-time dimensional analysis: length plus length, length times number, angle times number; length times length is an error. Constant subtrees fold at compile time; the rest lowers to small bounded expression tables evaluated at re-layout.
- `var()` with fallbacks; reference cycles are detected at compile time (CSS's invalid-at-computed-value-time rule is applied statically).
- Colours: hex, named colours, `rgb()`, `hsl()`, `hwb()`, `oklab()`, `oklch()`, `color-mix(in srgb | oklab | oklch, ...)`, `transparent`, `currentColor`. Results are sRGBA8, matching the cell colour model.
- Gradients: `linear-gradient`, `radial-gradient`, `conic-gradient` with at most 16 stops, as `background-image` of a layer: they fill cell backgrounds, or the glyph intensity of a layer whose `--glyph-source` is `background`.

### Media and container queries

`@media` features: `width`, `height`, `aspect-ratio`, `orientation`, `resolution` (from the DPI scale), `prefers-reduced-motion` (from the motion policy and `scene.background-motion`), `prefers-contrast` (from the accessibility setting), with range syntax (`(600px <= width < 1200px)`) and `and`/`or`/`not`. Lengths in conditions use the units above. `@container [name] (<size feature>)` queries overlay boxes and layer boxes.

Conditions compile to condition trees and are evaluated by MON-004's breakpoint evaluation on every re-layout (resize, DPI change, rotation, hotplug, motion or contrast setting change), never per frame. A scene with no running animation does no per-frame style work.

### Animations, transitions and transforms

- `@keyframes` (percentages, `from`/`to`) with `animation-name`, `-duration`, `-delay`, `-iteration-count` (finite or `infinite`), `-direction`, `-fill-mode`, `-play-state`, `-timing-function` and the shorthand.
- Easing: `linear`, `ease`, `ease-in`, `ease-out`, `ease-in-out`, `cubic-bezier()` (fixed-iteration fixed-point solver), `steps()`, `linear()` point lists.
- `transition` on supported and registered properties, triggered by re-layout (a breakpoint flip) or a parameter change.
- Time is the fixed-step scene clock, never the wall clock, so export and goldens are exact.
- `transform` (`translate`, `scale`, `rotate`, with `transform-origin`) applies an inverse cell-sampling transform in world units: rotation stays isotropic, glyphs are never stretched.
- `opacity` and `mix-blend-mode` map onto the FX-007 composite: `normal` to `over`, `plus-lighter` to `add`, `multiply` to `multiply`. Other blend modes are rejected in v1.
- Reduced motion: animations hold their `animation-fill-mode` end state (or the `from` state for infinite animations) and transitions complete immediately. Authors can refine this with `@media (prefers-reduced-motion: reduce)`.
- A scene whose animations are all finite becomes static when they finish and reports it through `is_static`/`take_output_dirty`, so it stops redrawing.

### Overlay layout

Inside `overlay-layout` nodes only: `display: flex` (direction, wrap, `justify-content`, `align-items`, `gap`, `flex-grow`/`-shrink`/`-basis`) and `display: grid` (fixed tracks, `fr`, `repeat()` with constant counts, `gap`, line-number placement); `padding`, `margin`, `font-size` (text scale in cells), `text-align`, `letter-spacing` (cells), `white-space: pre`. Everything is computed in whole cells; remainders distribute left to right. Content clips at its box. Layout runs at re-layout and when text content changes (for example the clock minute tick).

### Supported properties

| Property | Applies to | Engine meaning |
| --- | --- | --- |
| `--*` custom properties | all | Values for `var()` and TypeScript reads. |
| `color`, `background-color` | layers, widgets | Default foreground/background colour of cells. |
| `background-image` | layers | Gradients only. |
| `opacity`, `mix-blend-mode` | layers | Composite opacity and mode. |
| `transform`, `transform-origin` | layers, widgets | Inverse cell-sampling transform. |
| `z-index`, `display: none`, `visibility` | layers | Layer order and presence. |
| `inset`, `top`, `right`, `bottom`, `left`, `width`, `height` | layers | Layer box within the scene (default: the full viewport). |
| `object-fit`, `object-position`, `overflow` | layers | MON-004 fit policy and anchor. |
| `animation*`, `transition*` | all | See above. |
| `display: flex | grid` and flex/grid properties, `padding`, `margin`, `font-size`, `text-align`, `letter-spacing`, `white-space` | overlay widgets | Overlay layout. |
| `--glyph-ramp`, `--glyph-set`, `--glyph-source`, `--intensity-gamma` (SDK-registered) | layers | Intensity-to-glyph mapping; repertoire (`ascii`, `blocks`, `braille`) from the measured glyph table. |

Any other property, at-rule (`@import`, `@font-face`, `@layer`, `@supports`, `@page`), function (`url()`, `env()`, `attr()`, `image()`) or selector is a compile error (SDK-CSS codes) with a suggestion when one exists.

### CSS front end and style evaluator as implemented (SDK-003)

The compiler half is `ascii_author::css::compile(source, &StyleInput { tree, params })`. It returns `StyleTables` (scene 1.4) or up to 64 diagnostics, and `compile_with_cancel` polls a cancel flag between rules. Everything is written in-house in `crates/ascii-author/src/css/`, so no MPL-licensed `cssparser` or `lightningcss` is involved and no dependency was added:

1. `tokenizer.rs`: the CSS Syntax Level 3 tokenizer for the accepted subset. It checks the size before allocating: a stylesheet over 256 KiB is `SDK-CSS001`, and the span starts at the first byte past the limit. Numbers parse to 48 fractional bits, far finer than Q16.16, with no floating point, and each folded constant is rounded half to even once at the end.
2. `parser.rs`: rules, at-rules and declarations, with a nesting cap of 32 for blocks, functions and parentheses together (`SDK-CSS002`). A 1,000-deep `calc()` fails fast with one diagnostic.
3. `selectors.rs`: `:root`, `#id`, `.class`, type selectors for the layer and widget kinds, compound selectors and descendant/child combinators, matched against the scene's `LayerTree`, with standard specificity.
4. `values.rs` and `color.rs`: typed values with dimensional analysis, `calc()`/`min()`/`max()`/`clamp()` folding, every colour function and the three gradients. Constant colours fold with `ascii_program::color`, the code the engine uses.
5. `media.rs`: `@media` and `@container` condition trees with range syntax, `and`/`or`/`not` and media types. For example, `not print and (...)` is always true on a screen, so it folds to an unconditional rule.
6. `cascade.rs`: `@property` registration, custom property typing, `var()` cycle detection over the whole dependency graph (`--a -> --b -> --a` in the message), and table assembly. Each source rule becomes one table rule per matched element, in specificity and then source order.

The engine half is `ascii_scene::style::StyleEngine`. `style/mod.rs` holds the engine and its public types, `style/eval.rs` value and property evaluation and the cell-snapped layer box, `style/media.rs` feature evaluation, and `style/gradient.rs` gradient sampling. `StyleEngine::new` binds the tables to a `StyleTree`. It rejects unknown targets, containers that are not ancestors of the rule's target, and custom property cycles with typed errors. `relayout(StyleEnv)` is the only evaluation entry point. It returns `false` and does no work when neither the environment (metrics and media preferences) nor a parameter changed since the last recompute. Calling it every frame is therefore free, and the counters in `StyleStats` prove that.

`ascii-scene::viewport::ViewportMetrics` is the fixed-point view of a grid on its output. Lengths resolve to Q16.16 physical pixels with round-half-even, and media comparisons (`width`, `height`, `aspect-ratio`, `resolution`, `orientation`) compare exact integers. Sizes floor at the top of their Q16.16 rounding interval. A Q16.16 length stands for every exact length within half a unit of its last place, so `10lh` at a 1080/67 px pitch stays 10 cells instead of losing one to rounding. In `@media`/`@container` width and height features, the IR's `cells` unit follows the feature's axis, as it does in lengths.

Colours share one numeric model with the VM. `ascii_program::color` computes `hsl()`, `hwb()`, OKLab/OKLCh and `color-mix()` at Q8.24. It uses the pinned sRGB transfer table and Ottosson's matrices from `ascii_program::tables`, and the same Oklab conversions as the VM's `color.mixOklab`. Hue angles use the pinned sine and arctangent tables of `ascii_program::fixed` through exact binary angles. All of them are covered by `TABLES_FINGERPRINT`, so a colour folded at compile time equals the same colour mixed at relayout, bit for bit. `color-mix()` premultiplies by alpha, takes the shorter OKLCh hue arc, and gives a powerless (achromatic) hue the other colour's hue.

The CSS diagnostic codes, never renumbered or reused:

| Code | Meaning |
| --- | --- |
| SDK-CSS001 | The stylesheet exceeds 256 KiB. |
| SDK-CSS002 | Blocks, functions or parentheses nest deeper than 32. |
| SDK-CSS003 | Malformed CSS syntax. |
| SDK-CSS004 | An at-rule outside the subset (`@import`, `@font-face`, `@layer`, `@supports`, `@page`, ...). |
| SDK-CSS005 | A selector outside the subset (pseudo-classes other than `:root`, attributes, `*`, sibling combinators). |
| SDK-CSS006 | A property outside the subset, with a suggestion when one exists. |
| SDK-CSS007 | A unit outside the subset, or one that is invalid where it is used. |
| SDK-CSS008 | A function outside the subset (`url()`, `env()`, `attr()`, `image()`, ...). |
| SDK-CSS009 | `!important`. |
| SDK-CSS010 | A value that does not fit the property, including `object-fit: fill`. |
| SDK-CSS011 | A dimension error in `calc()`/`min()`/`max()`/`clamp()` (`10px * 2vw`, `10px + 2`, `10px / 2px`). |
| SDK-CSS012 | A `var()` reference cycle. |
| SDK-CSS013 | A reference to an undeclared custom property or author parameter. |
| SDK-CSS014 | A custom property whose name or type is invalid or inconsistent. |
| SDK-CSS015 | An invalid `@property` rule. |
| SDK-CSS016 | An invalid `@media` query or unknown media feature. |
| SDK-CSS017 | An invalid `@container` query, or a container that is not an ancestor layer of every matched element. |
| SDK-CSS018 | An invalid colour: a malformed colour function or hex colour, or an identifier in a colour position that is not a colour. |
| SDK-CSS019 | An invalid gradient. |
| SDK-CSS020 | A static limit of the style tables is exceeded. |
| SDK-CSS021 | Retired by SDK-004: motion is compiled now. It used to mark `@keyframes`, `animation*`, `transition*` and `transform*`; it is never emitted and never reused. |
| SDK-CSS022 | A property that does not apply to any element its rule matches. |

`crates/ascii-author/tests/css_frontend.rs` compiles `tests/fixtures/every-feature.css`, which uses every accepted feature. It has one rejecting fixture per unsupported feature, each asserting the code and the exact primary-span text, and it covers the caps, specificity, inheritance and `var()` cycles. A colour-space table checks that folded colours equal the evaluator's runtime colours after the canonical scene 1.4 encode and decode. `crates/ascii-scene/tests/style_eval.rs` checks hand-computed cell boxes at 1366x768, 1920x1080, 3440x1440, 1080x1920 and 3840x2160, each at 100, 150 and 200% scale, plus 32:9, 500% and a one-cell grid. It also checks that crossing a breakpoint, a rotation, a DPI change or a preference change flips exactly the expected rules on the next relayout, and that 1,000 unchanged relayouts do no style work.

### Motion as implemented (SDK-004)

The compiler half is `crates/ascii-author/src/css/animation.rs` with the motion lists of `cascade.rs`. `@keyframes` blocks are interned only when an `animation` names them (an unknown name is `SDK-CSS010` at the name); stops are percentages or `from`/`to`, and a stop's `animation-timing-function` becomes its stop easing. `animation` and `transition` shorthands and every longhand compile to the `animations` and `transitions` tables; longhands under a condition layer over the same condition's list or, failing that, the unconditional one, and identical entries are deduplicated. `transition-property: all` expands at compile time to the animatable properties the stylesheet declares. Easing is `linear`, `ease`, `ease-in`, `ease-out`, `ease-in-out`, `step-start`, `step-end`, `cubic-bezier()`, `steps(n, jump-*)` and `linear()` point lists. `transform` is a list of at most 8 `translate`/`translateX`/`translateY`/`scale`/`scaleX`/`scaleY`/`rotate` calls; `skew`, 3D functions and matrices are `SDK-CSS010`. The limits (32 keyframes, 16 stops, 64 animations, 64 transitions, and 64 animated bindings over all of them) are `SDK-CSS020` at compile time and the same limits are re-checked by the canonical decoder at `/style`, so a hand-written scene cannot exceed them either.

The engine half is in `crates/ascii-scene/src/style/`:

- `easing.rs`: every easing in Q16.16. `cubic-bezier()` bisects the curve's `x` polynomial in Q2.30 for exactly 30 steps (no tolerance, no data-dependent loop, no floating point), then evaluates `y` and rounds half to even, so every machine gets the same bits. The CSS `ease` curve matches the reference samples.
- `timeline.rs`: `SceneTime` is the fixed simulation step and rate, never the wall clock. Sampling covers delay (negative too), finite and infinite iterations, all four directions, all four fill modes and `animation-play-state: paused`. Values interpolate per type: lengths, numbers, colours in premultiplied Oklab, and transform lists function by function when their kinds match. Keywords, glyphs, gradients and mismatched lists are discrete and flip at `t = 1/2`.
- `transform.rs`: transforms resolve in physical pixels around `transform-origin`, and `style::paint` draws a layer or widget by inverse cell sampling. Each destination cell centre maps back through the inverse transform into the source, so rotation is isotropic on non-square cells and glyphs are never stretched. `opacity` and `mix-blend-mode` go through the FX-007 `composite_cell`.
- `StyleEngine::advance(SceneTime)` re-evaluates only the animated properties and running transitions. A second pass resolves animated custom properties through `var()`. Transitions start when a re-layout or parameter change alters a transitioned property, and they retarget from the current value. Under `prefers-reduced-motion: reduce`, animations hold their fill end state (an infinite animation holds its first frame) and transitions complete at once. `is_static()` turns true once every animation has finished and no transition runs, and `take_output_dirty()` reports whether the last advance changed any output.

Tests: `cargo test -p ascii-scene --test style_animation` checks exact samples for every fill mode and direction, the `ease` reference curve, transitions and retargeting, reduced motion, static detection, the binding limit, and goldens for a rotated and scaled layer at 640x320 and 1280x640 with equal physical proportions. It also exports a 600-step animated overlay twice and gets the same bytes, which also match live playback at step 600. `cargo test -p ascii-author animation` covers the compiler.

### Overlay layout as implemented (SDK-005)

`crates/ascii-scene/src/overlay_layout.rs` is the `builtin.overlay-layout` generator. `activate_overlay_from_scene(scene, node_id)` builds the scene's style tree (every node a layer, plus the widgets of each overlay node) and binds the scene's style tables to it. `ActivatedOverlayNode::generator(glyph_table, OverlayClock)` then yields a `SceneGenerator`.

- Layout works in whole cells, and every distribution (`fr` tracks, `flex-grow`, `flex-shrink`, `space-*`) floors each share and hands the remaining cells to the weighted items one at a time, left to right. `display: flex` supports every direction, `wrap`/`wrap-reverse`, `justify-content`, `align-items`, `gap`, and `flex-grow`/`-shrink`/`-basis`. Shrinking is weighted by base size, and text and clock leaves in a row do not shrink below their longest unbreakable run. `display: grid` supports fixed, percentage, `auto` and `fr` tracks, `repeat()` with a constant count, gaps and line placement with negative lines. Auto tracks stretch when there is no `fr` track, and items without a placement fill free cells row by row. There are no implicit tracks: an item that finds no cell is not drawn. A box without `display` is a block (a stretching column).
- `padding`, `margin`, `width`/`height` (percentages of the parent's box), `font-size` (text scale `round(font-size / cell height)`, 1 to 4, with glyph rows corrected for the cell aspect), `text-align`, `letter-spacing` in cells and `white-space: normal | nowrap | pre`.
- Text goes through the clock-typography safe path. Combining marks are dropped, and any scalar the glyph table cannot draw becomes the fallback glyph (`U+FFFD`, then `?`, then a space), one cell each, in logical order with no bidi reordering. Clocks use `format_clock` with the clock-typography formats and locales, on the fixed-step clock from `OverlayClock` (a start timestamp and a fixed UTC offset). A clock at 23:59:59 therefore rolls over to the next day at exactly the same step in an export as in live playback.
- Every widget is clipped to its own box, to each ancestor's box and to the overlay box. Transformed widgets are drawn off-screen and painted through `style::paint`.
- `@container` queries can name an ancestor box widget, or use the nearest box. They read the box sizes of the previous layout pass. A pass whose container sizes change the matched rules is followed by exactly one more layout, so container queries cannot loop.
- Limits: at most 64 widgets and 8 levels of nesting. The TypeScript compiler (`SDK-TS012`), the canonical decoder (`limit-exceeded` at `/widgets` or `/widgets/N/parent`) and the package validator all reject trees over them. Frame memory is estimated from the tree's real depth and kept within the overlay's runtime ceiling.

Tests: `cargo test -p ascii-scene --test overlay_layout` covers:

- flex and grid fixtures against hand-computed rectangles at 80x20, 160x45 and 240x67 cells;
- a centred `HH:mm:ss` clock golden at 1920x1080 and 1080x1920;
- an oversized caption clipped both unwrapped and wrapped;
- `0fr` tracks, a gap wider than the box and zero-size boxes;
- RTL and combining text;
- the midnight rollover in an export;
- container queries;
- the widget limits, activation, and a 600-step animated overlay export.

`cargo test -p ascii-author --test css_frontend overlay_grid` sends compiled grid and container-query CSS through the package format and the layout.

## TypeScript and CSS interaction

The two languages meet only through typed custom properties, and data flows one way per frame: **parameters, then style, then programs**.

- **TypeScript parameters as CSS variables.** Every parameter `name` defines a read-only custom property `--param-name` on `:root` with the parameter's type, so CSS can write `color: color-mix(in oklab, var(--param-tint), white 20%)` or `@media` rules and keyframes can be expressed relative to parameters.
- **CSS variables readable by TypeScript.** `css.number("--x")`, `css.int`, `css.length("--x")` (in world units of the layer), `css.angle`, `css.color("--x")` and `css.ramp("--glyph-ramp")` read the layer's computed custom properties. The compiler checks the property is declared (in a rule or with `@property`) and that its type matches; the reads become `ld.var` uniform loads.
- **Animation drives programs.** A keyframed registered property (for example `--warp`) changes per step; programs read it as a uniform. This is the main way to add art-directed motion to procedural content without touching TypeScript.
- **No cycles.** Programs cannot write CSS variables or parameters; CSS can read parameters but not program outputs. The dependency graph is acyclic by construction, and `var()` cycles inside CSS are compile errors.
- **Cost.** CSS-derived uniforms are evaluated per layer at re-layout, or per step only while animated, never per cell.

Per step the engine: applies parameter values; if the layout changed, re-evaluates conditions, cascade results and lengths; advances animations and transitions; fills each layer's uniform block; runs the layer programs; composites layers.

## Toolchain and dependency choice

**Decision: a pure-Rust compiler in a new `crates/ascii-author` crate, linked only by the CLI (`apps/cli`). TypeScript is parsed with [oxc](https://oxc.rs) (`oxc_parser`, `oxc_semantic`, `oxc_ast`, `oxc_allocator`, `oxc_span`); CSS uses an in-house CSS Syntax Level 3 tokenizer and subset parser.**

Why oxc rather than a Node-based compiler using the official TypeScript compiler:

| Concern | Pure Rust (oxc) | Node + `typescript` |
| --- | --- | --- |
| Offline core (ADR 0004) and SEC-006 | Builds from `Cargo.lock` like the rest of the workspace; no network at build or run time; no sockets. | Needs a Node runtime and an npm install, which is a network fetch outside the Cargo graph. |
| Supply chain and SBOM | One reviewed Rust crate family in `Cargo.lock`, covered by the existing licence ledger and SBOM tooling. | A second ecosystem (npm) with its own lockfile, advisories and notices. |
| Reproducible builds | Compiler version = CLI version; byte-identical output is testable. | Output depends on Node and TypeScript versions on the author's machine. |
| Process model | In-process; no child processes from the CLI. | Spawns `node`; extra failure modes on Windows. |
| Distribution | Ships inside the existing CLI binary. | Users must install Node, or we bundle about 50 MB of runtime. |
| Type checking | oxc parses and resolves scopes but does not type-check; we implement checking for the small subset. | Full TypeScript type checking. |
| Library CI (untrusted contributor input) | Parser runs as data processing in-process with size and depth caps; fuzzable with cargo-fuzz. | Runs a large JS toolchain on contributor input. |

Evidence: on 2026-12-14 a scratch crate outside the repository requested `oxc_parser`, `oxc_semantic`, `oxc_allocator`, `oxc_ast` and `oxc_span` (resolved 0.146.0). `cargo metadata` resolved 83 normal-dependency crates: licences `MIT OR Apache-2.0` and its spelling variants (35, two of them combined with `Unicode-3.0`), `MIT` (27), `Unicode-3.0` (18, ICU segmenter data), `Unlicense OR MIT`, `Apache-2.0 WITH LLVM-exception OR BSL-1.0`, and `self_cell` (`Apache-2.0 OR GPL-2.0-only`, permissive option elected). None of the 28 SEC-006 forbidden crates appear and no MPL/GPL-only licence appears. That was a resolution probe. SDK-006 then added the exact pins: `oxc_parser`, `oxc_semantic`, `oxc_ast`, `oxc_allocator`, `oxc_span` and `oxc_diagnostics` `=0.146.0`, with default features off. Inside the workspace these resolve to 85 third-party crates under `ascii-author`, 42 of them new to the workspace. The licences are the same set, and the licence ledger gates pass. The compatibility record, `cargo tree` evidence and licence counts are in the [dependency policy](../tech-stack/dependency-selection-and-version-policy.md#sdk-006-oxc-typescript-parser-compatibility-record).

Why an in-house CSS parser: `cssparser` and `lightningcss` are MPL-2.0, which `scripts/license_ledger.py` classifies as `review-required` (copyleft, needs a recorded legal review). `swc_css` is Apache-2.0 but pulls the `swc_common` stack for a small subset. The accepted subset is small and every unsupported construct must be rejected anyway, so a few thousand lines of tokenizer and parser with size and depth caps, fuzzed by SDK-012, is the lower-risk choice.

Trade-offs accepted:

- No full TypeScript type checking in `asciiwall build`. Mitigation: the subset checker types everything it accepts, and the SDK `.d.ts` gives full editor checking; authors with Node can run `tsc --noEmit` optionally.
- oxc is pre-1.0 and its AST changes. Mitigation: exact `=` pins, oxc confined to `ascii-author/src/ts/parse.rs` and the HIR lowering, upgrades in dedicated dependency PRs with lockfile diffs.
- New TypeScript syntax lands in oxc with a delay. Acceptable: the subset uses long-stable syntax.
- oxc's parser recurses. Mitigation: a cheap pre-parse nesting check and a dedicated parse thread with a large stack, plus the 512 KiB source cap.

No engine crate (`ascii-core`, `ascii-program`, `ascii-scene`, `ascii-package`, `ascii-runtime`, `ascii-render`) and not the desktop app depend on `ascii-author` or oxc. Two tests enforce this. `tests/contracts/engine_boundaries.rs` keeps `ascii-author` a leaf no crate depends on. `tests/security/offline_privacy.rs` walks `Cargo.lock` and requires that only `ascii-author` depends on oxc directly and that only `asciiwall-cli` reaches either.

## SDK package and types

`sdk/asciiwall-sdk/` in the repository holds the type package:

- `index.d.ts`, generated by `cargo run -p xtask -- sdk-types` from the compiler's surface registry (`ascii-author/src/sdk_surface.rs`), with doc comments stating units, domains, saturation behaviour and cost class for every intrinsic. A drift test fails if the checked-in file differs from the registry.
- `package.json`: private, `types` only, no dependencies, no scripts, no runtime JavaScript.
- `tsconfig.base.json`: `strict`, `noEmit`, `lib: []` (so DOM and Node globals do not type-check, matching SDK-TS002) and a `paths` entry for `@asciiwall/sdk`.
- `README.md`: getting started.

The CLI embeds these files: `asciiwall scene sdk-types --out <dir>` writes them and `--check` compares a directory with them (exit 3 on drift), and `asciiwall init` (SDK-009) writes them into new projects under `sdk/`, so no package registry is needed. Publishing to npm for discoverability is an open question; it would not change the build, which never reads `node_modules`.

As implemented (SDK-008), `ascii_author::sdk_types::files()` renders the package from `sdk_surface.rs`. All SDK type names (`int`, `vec2`, `vec3`, `Color`, `Glyph`, `Cell`, `Time`, `FieldCtx`, `StepCtx`, `DrawCtx`, `Pointer`, `Rng`, `Params<P>`, `CellOut`, `DrawOut`) are declared globally, as the build resolves them without an import, and are re-exported. `index.d.ts` also declares the few core interfaces TypeScript needs under `lib: []` (`Array`, `Boolean`, `Function`, `Number`, `Object`, `String` and so on). They declare no values. `Color`, `Glyph`, `vec2` and `vec3` are branded object types, so a colour cannot be passed as a number or a vector. `int` is `number` with an optional brand: TypeScript cannot type integer literals, so editors accept plain numbers where `int` is expected and the build enforces the split (`SDK-TY001`). Generic functions are emitted as one overload per instantiation. `css.*` take a `` `--${string}` `` name, and `param.choice` infers its option union. Every function's comment states its domain, saturation, and cost in work units (per octave for `noise.fbm2`), and pointer members state their capability.

`crates/ascii-author/tests/sdk_types_drift.rs` regenerates the files in memory and fails on any difference with `sdk/asciiwall-sdk`, or on a stray file there. It also checks that a hand edit, an intrinsic renamed only in Rust, and a base config with `lib: ["dom"]` are each detected. `cargo run -p xtask -- sdk-types` regenerates the directory (`--check` to verify).

Type-checking evidence: TypeScript 7.0.2 (`tsc -p`, with a project `tsconfig.json` extending the base config) checks `pulse`, `sparks`, `hud` and `aurora` from the codegen corpus with no errors. Under `lib: []`, `Math`, `console`, `window` and `Date` are errors. Two subset features have no TypeScript typing, and editors flag them although the build accepts them:

- arithmetic operators on `vec2`/`vec3` (`c.pos * 4`, in `rings`);
- the `typeof params.$values` spelling (in `starfield`); `Params<typeof params>` is the equivalent that type-checks.

The SDK-011 examples (`starfield-ts`, `responsive-rings`, `clock-overlay`) use `Params<typeof params>` and type-check with no errors. `crates/ascii-author/tests/examples.rs` runs `tsc -p <example>/tsconfig.json --noEmit` on each of them, plus a control file with a type error that must fail. The test finds the compiler through `ASCIIWALL_TSC` (a `tsc`, `tsc.cmd` or `tsc.js` path) or `tsc` on `PATH`. Without one it prints a skip line, and `ASCIIWALL_REQUIRE_TSC=1` turns the missing compiler into a failure. The repository installs no Node packages; the recorded run used TypeScript 7.0.2.

## Dev loop and error reporting

| Command | Behaviour |
| --- | --- |
| `asciiwall init <dir>` | Scaffold the project layout and SDK types. |
| `asciiwall build [--out DIR] [--check] [--json]` | Compile, run the engine verifier on the output, write `scene.json` and `scene.map.json` atomically. `--check` compares with existing output and fails on difference (CI). A failed build never replaces a good `scene.json`. |
| `asciiwall dev [--size WxH] [--dpr N] [--viewports LIST]` | Watch sources; rebuild, verify and swap into a native preview window on change. |
| `asciiwall scene test [--update]` | Render golden cases and compare exactly. |
| `asciiwall package pack <project>` | Build, then pack only the compiled output (see [Packaging into the library format](#packaging-into-the-library-format)). |

`asciiwall dev`:

- Uses the existing preview window, which never starts or claims a desktop host. There is no HTTP server, so nothing opens a socket (the SEC-006 source-token test covers the new code).
- File watching follows `ascii-runtime::source_watch`: debounce with a quiet period, stable size/modification stamps, a size cap, at most one rebuild in flight plus one queued.
- On error, the last good scene keeps running, diagnostics print in the terminal and a one-line banner shows in the preview.
- Hot reload keeps parameter values by id and the scene clock; particle pools keep their state when the pool layout (capacity and state fields) is unchanged, otherwise they reset.
- `--viewports 1920x1080,3440x1440,1080x1920` plus a hotkey cycles emulated `SceneViewport`s, so breakpoints and fit can be checked without changing the monitor.

Diagnostics example:

```text
error[SDK-TS005]: loop bound is not a compile-time constant
  --> src/scene.ts:14:23
   |
14 |   for (let i = 0; i < p.count; i++) {
   |                       ^^^^^^^ `p.count` is a parameter
   |
   = help: declare a maximum (`param.int({ max: 64 })`) and loop to `range(64)` with `if (i >= p.count) break`
```

### Dev loop as implemented (SDK-009)

The four commands are implemented in `apps/cli` as specified above; the [command reference](../cli/command-reference.md#implemented-init-build-dev-and-scene-test-behavior-sdk-009) gives flags, output and exit codes. Differences from the design and current limits:

- `asciiwall dev` uses its own live window (`apps/cli/src/dev_window.rs`) built like the `preview` window: an ordinary top-level window with no parent or owner, painted with `StretchDIBits`. It needs no socket and no process, and it never contacts the daemon.
- Watching uses `ascii_runtime::source_watch::SourceWatcher` directly. The entry module and the stylesheet are its selected files, and a polling loop turns stamp changes into watcher hints. The dev-loop unit tests in `apps/cli/src/dev.rs` script good, broken and fixed edits, atomic-rename saves, deletes, oversized files and edit storms against a temporary project.
- Rendering uses `ascii_scene::ScenePlayer`, which activates every program, overlay and built-in node of a scene 1.4 document, steps them on the 60 Hz scene clock, evaluates the scene stylesheet against the viewport each step and writes computed custom properties the programs read (`css.number`, `css.color`, angles and times) into their `ld.var` slots, then executes the composite graph. `scene test` renders with the same player, so goldens show what `dev` shows.
- Hot reload keeps `--param` overrides by id but restarts the scene clock at tick 0, and particle pools start empty after a reload. Carrying the clock and pool state across reloads is a follow-up.
- CSS `opacity` and `mix-blend-mode` on layers are compiled and validated but not yet applied by the composite graph (code generation emits static `over` composites). CSS `object-fit` is not applied to program layers either: they always use contain-centre placement (`ascii_scene::PROGRAM_LAYER_LAYOUT`).
- Registered `<length>` and `<length-percentage>` custom properties reach programs in the layer's world units: the player converts the computed pixel length by the contain frame's unit (half the shorter side of the layer is 1.0), so `css.length("--half-width")` with `--half-width: 50vw` is the visible half width.
- `scene test` and `dev` grant the pointer capability a compiled scene declares. Steps without a pointer sample read the pointer as zero and inactive, as a host does when consent is withdrawn.
- `asciiwall scene test --png DIR` also writes every rendered frame as `<case>-<tick>.png`, drawn over the case's viewport the way the wallpaper presenter draws a frame, for visual review.
- `asciiwall package pack <project>` is implemented; see [Packaging as implemented](#packaging-as-implemented-sdk-010).

## Determinism and golden testing

- **Compiler determinism.** Identical sources and compiler version produce byte-identical `scene.json`: sorted keys, integers only in new sections, no timestamps, absolute paths, locale or hash-map order. `asciiwall build --check` and the library rebuild gate rely on this.
- **Engine determinism.** The VM and style evaluator are fixed point, the clock is the fixed-step scene clock, and randomness comes from seeded streams. Given seed, parameters, viewport, font fingerprint, tick and pointer track, frames are exact on every machine.
- **Authored scene goldens.** `tests/scene.tests.json` lists cases: viewport (width, height, DPR), font, seed, ticks, parameter overrides and an optional synthetic pointer track. `asciiwall scene test` renders each case and compares glyphs and colours exactly; `--update` rewrites goldens. A font-fingerprint mismatch is reported as an environment error, not a diff.
- **Engine goldens.** SDK-002 adds reference program goldens at 80x25 and 240x68; SDK-003/004/005 add style and layout goldens at the MON-004 resolution set.

## Packaging into the library format

- The packed scene is the compiled `scene.json` (scene 1.4). `src/`, `*.ts`, `*.css` and `*.map.json` are build inputs like `manifest-source.json`; `package pack` refuses to include them, and the manifest's media-type allowlist would reject them anyway.
- The manifest declares `scene-program-v1` in `engine.features_required`.
- `package validate` and import staging run schema 1.4 validation, the program verifier and the budget preflight. A package whose programs fail verification is rejected before activation and the current wallpaper is kept.
- Older hosts report `feature-unknown` and show the package's fallback image.
- Library layout: `wallpapers/<slug>/src/` holds the TypeScript and CSS sources next to `manifest-source.json`; `scene.json` is the build output. Curated intake rebuilds from `src/` with the pinned CLI (`asciiwall build --check`) and requires byte equality with the submitted `scene.json`, so reviewers review readable sources and the archive provably matches them. The `authoring` block records compiler version and input hash for that check.

### Packaging as implemented (SDK-010)

- **Project packs.** A scene project names its package directory with the project key `package` (default `package`). That directory holds `manifest.source.json` (never a final `manifest.json`), images and licence files. `asciiwall package pack <project> --output <archive>` builds the project in memory, stages the package directory plus the compiled `scene.json`, and completes the descriptor: `source` becomes `{"kind": "scene", "path": "scene.json"}` unless it already names another `.json` path, the build's features are merged into `engine.features_required`, and a program that reads the pointer adds `pointer-position` to `capabilities.optional` unless it is already required. The staged directory then goes through the same packer, export transaction and library import validation as any other `package pack`. A build error stops the pack with `build.failed`; a package-directory file at the scene path is `package.project-scene-conflict`; a missing package directory or descriptor is `package.project-package-missing`. `--json` adds `result.build` (project, compiler and version, scene path and SHA-256, features, capabilities, program count, warnings). Presets are not packaged, because the manifest has no presets field yet.
- **Authoring inputs are refused everywhere.** `ascii_package::authoring_input_reason` names `src/` at the top level and `.ts`, `.mts`, `.cts`, `.tsx`, `.css` and `.map.json` files (case-insensitive). `package pack` (for projects and plain directories) and `package validate` of a directory stop with `package.authoring-input` (exit 3) naming the file. Manifest validation rejects such an asset path, and import staging rejects any JSON or text asset whose first bytes are a scene source map (`"format": "asciiwall-scene-map"`), so a renamed map is caught by content.
- **Typed program rejections.** A program that fails the verifier, or a scene whose programs exceed the import budget, is `ErrorKind::ProgramRejected` in `ascii_package`. The message names the program (``program `stars-update` failed verification: ... (type-mismatch)``) and the location is the JSON pointer of the failing op. The CLI reports `package.program-rejected` (exit 3); the library import reports `import.program`, installs nothing and keeps the current wallpaper.
- **Reproducible rebuilds.** `asciiwall build <project> --check --reproduce <archive>` validates the archive, rebuilds the project and compares the packed `scene.json` with the rebuild byte for byte. A match exits 0. A mismatch exits 3 with `build.reproduce-mismatch` and reports both SHA-256 values, both compiler versions and input hashes from the `authoring` blocks, the first differing JSON pointer, and the first differing pointer outside `authoring` (for example `/programs/2/consts/3` after a one-byte edit of a constant).
- **Tests.** `crates/ascii-package/tests/program_packages.rs` packages the checked-in `starfield-ts` build and imports it through `ascii_library::Library::import_archive` with the restricted resource worker process. It also covers a hand-tampered program and an over-budget program (both `import.program`, with the library unchanged), `.ts`/`.css`/`.map.json`/`src/` entries, a renamed source map, an undeclared `scene-program-v1`, a missing parameter, and a host without `scene-program-v1` (`feature-unknown`, with the fallback image offered only after consent). `apps/cli/tests/author_cli.rs` runs pack, validate, import into a temporary data root, reproduce match and mismatch after a one-byte source edit, and the refusals with their messages.

## Security analysis

### Why compiled output stays declarative

SEC-007 forbids executable payloads in packages: native code, JavaScript, shell, WebAssembly, arbitrary WGSL and process commands. Scene 1.4 adds none of them:

- **No source text and no evaluated strings.** Packages contain no TypeScript, CSS or expression strings. Programs are JSON arrays of enumerated mnemonics and integer operands, validated by a closed schema.
- **A closed, engine-owned instruction set.** Every operation is implemented, reviewed and versioned in engine Rust, like a built-in node. A package selects and parameterises engine operations; it cannot introduce one.
- **No effects other than cell output.** No op performs I/O, reads the wall clock, queries the OS, allocates, calls back into the host or addresses memory. Inputs are parameters, scene time, computed style values, consent-gated pointer samples and seeded noise; outputs are cells and particle state.
- **Total and bounded by construction.** Structured control flow with constant trip counts, no recursion, no indirect control flow and total arithmetic make every program a terminating function whose worst-case cost is computed before activation. In expressive power a program is a fixed-size arithmetic circuit over built-in operations: the same class as a finite built-in scene graph, not a general-purpose language.
- **Verification is the boundary, not the compiler.** The engine verifies every program at import and at activation and executes only `VerifiedProgram`s, so a hand-crafted `scene.json` gains nothing over a compiled one.

This follows ADR 0003's "Revisit when" guidance (extend the declarative registry first) and the SCN-011 decision: scene 1.0 to 1.2 keep rejecting expression fields, and the new capability exists only behind an explicit schema version and engine feature. It is not the future WebAssembly extension ABI from the plugin policy, which remains a separate decision.

### Threats and mitigations

| Threat | Mitigation |
| --- | --- |
| Malicious `scene.json` (type confusion, out-of-range indices, unbalanced control flow) | Closed schema, verifier typestate, re-verification at activation, fuzzing (SDK-012). |
| Resource exhaustion (huge loops, pools, grids) | Static cost and memory preflight before allocation, fuel metering, cancellation, existing quality step-down. |
| Hidden pointer tracking | `ld.pointer` requires the declared capability and user consent; without consent the uniform is zero; programs have no output channel other than pixels on the user's own screen. |
| Smuggling code-like fields | SEC-007 smuggled-name tests extended to 1.4 and the new sections; no free-form string fields are interpreted. |
| Non-determinism as a side channel or bug source | No wall clock, no OS randomness, fixed point only. |
| Compiler as attack surface in library CI | Size and depth caps, no execution of input, fuzzed front ends, runs in the unprivileged CI job described by the library's privilege-separation rules. |
| Reviewer cannot read compiled IR | Library intake reviews `src/` and requires a byte-identical rebuild. |
| Pathological CSS (deep `calc`, `var` cycles) | Size, depth and rule limits; static cycle detection; bounded expression tables. |

### Fuzzing

SDK-012 adds five cargo-fuzz targets in `fuzz/` (an isolated Cargo workspace), run with `scripts/run-fuzz-isolated.ps1`. Their oracles live in `fuzz/harness/` and are shared with stable sweeps that `cargo test` runs on every build:

| Target | Oracle | Stable sweep |
| --- | --- | --- |
| `author_css` | No panic or stack overflow; diagnostics with an error (never an internal one), or style tables that pass the canonical scene 1.4 decoder and round-trip through it unchanged; two compilations are identical. | `cargo test -p ascii-author --test fuzz_sweeps` |
| `author_ts` | No panic (a worker-thread panic surfaces as the "failed unexpectedly" `SDK-TS012` and counts as one); a module exactly when there is no error; diagnostics capped; two checks are identical. | same |
| `author_pipeline` | TS + CSS (split at the first NUL byte) built exactly as `asciiwall build` builds them. No `SDK-IR001`; a build exactly when there is no error; anything built passes `ascii_package::validate_scene_document`, and its programs verify, pass the import preflight and run within their static cost; two builds are byte-identical. | same |
| `scene13_validate_verify` | Arbitrary bytes through scene validation (1.0 to 1.4, the 1.3 layout, the 1.4 program sections). An accepted document re-validates to itself, and its programs verify, pass the preflight and run within their static cost. | `cargo test -p ascii-package --test fuzz_sweeps` |
| `program_vm` | Structure-aware generation of typed programs (balanced blocks, role-legal operands, trip products and cost kept in budget most of the time, programs at the register, constant, op, nesting and state limits, and one hostile operand now and then). For every program the verifier accepts: fuel used is at most the static cost, a run on a VM dirtied by another input is identical, lowered fuel stops cleanly with `Exhausted`, and the canonical encoding round-trips. | `cargo test -p ascii-program --test fuzz_sweeps` |

The sweeps exist because libFuzzer needs a nightly toolchain with sanitizer support at or above the workspace Rust floor, which not every contributor machine or CI job has. Each sweep runs every committed seed, then a fixed budget of mutated inputs from a fixed SplitMix64 seed, so it is identical on every machine: bit flips, interesting bytes, truncation, range deletion, duplication and swaps, splices between seeds, numeric extremes, and grammar-aware insertion of tokens from a per-target dictionary (selectors, at-rules, `calc(`, `var(`, SDK calls, JSON keys), including deep repetition of openers. Scene documents also get structure-aware JSON edits (numeric extremes and perturbations, type swaps, deleted, duplicated and transplanted members, deep wrapping), so most mutations reach the verifier and VM. Only inputs that get past the first stage join the mutation pool. A sweep fails when no mutated input is accepted (it would only test rejection paths) and when one execution exceeds 10 seconds; it prints the slowest execution. On a failure the input is minimised and printed as a Rust byte-string literal.

- `ASCIIWALL_FUZZ_ITERATIONS=<n>` overrides every budget for a longer local run; `ASCIIWALL_FUZZ_SEED=<n>` starts a different deterministic campaign; `ASCIIWALL_FUZZ_SHOW_SLOWEST=1` prints each new slowest input. Use `--release` for long runs.
- Seed corpora are committed under `fuzz/corpus/<target>/`: the SDK-011 examples, the SDK-007 codegen fixtures, the SDK-003 `every-feature.css`, the SDK-001 full scene 1.4 fixture, a scene 1.3 layout document, hand-written edge cases and `program_vm` header variants. libFuzzer reads the same directories.
- A minimised failure is kept twice: as `fuzz/corpus/<target>/regress-<name>` and as a named test that asserts the fixed behaviour (`regress_*` in the sweep file). The sweeps found two compiler bugs, both fixed: a built-in parameter literal overflowing to an infinity produced neither a module nor a diagnostic (now `SDK-TY007`), and a `builtin` layer whose node schema rejects its kind or parameters compiled to a document import refused (now `SDK-CG004` through `build_validated`).

## Proof example: starfield port

The built-in starfield (SCN-003) is a depth-projected particle field: count 1 to 20,000, speed 0 to 10, depth 0.1 to 100, one colour, presets ambient, warp and still. The port keeps those parameters and adds CSS-driven warp and responsive tint. SDK-011 implements it under `examples/scenes/starfield-ts/`; read `src/scene.ts` and `src/style.css` there for the code.

Acceptance for the port (SDK-011): at equal parameters, star density per screen ninth within +/-5% of the built-in, a documented brightness-histogram threshold, isotropic sprites at 1920x1080, 3440x1440 and 1080x1920, exact self-goldens, and per-frame cost at 3840x2160 within the runtime budget and within 3x the built-in on the same machine. Exact cell equality with the built-in is not a goal, because the port derives randomness per slot through the SDK streams.

### Examples as implemented (SDK-011)

Three projects live under `examples/scenes/`, each with sources, `tsconfig.json`, goldens at 1920x1080, 3440x1440 and 1080x1920 plus extra cases, the built `out/` files and a `package/` directory with engine-rendered preview and fallback images. Their test files use the repository's synthetic font `examples/scenes/test-cells.ttf` (printable ASCII on two rectangle glyphs), so the goldens are the same on every machine.

- **`starfield-ts`.** A particle pool of capacity 20,000 whose active count is the `count` parameter. `spawn` places a star uniformly over the visible part of the layer at a uniform depth, using the bridged lengths `--half-width: 50vw` and `--half-height: 50vh` in world units. `update` moves it towards the viewer at `speed * --warp` (four times faster while the primary button is held, like the built-in) and recycles it at the near plane or off screen. `draw` projects it with pointer parallax and quantises brightness as `floor(nearness * 9)`. The stylesheet animates `--warp` between 0.85 and 1.25, slows portrait screens, tints large high-density displays with `color-mix()` and freezes motion under reduced motion. The `still` preset (speed 0) also freezes it. Presets are part of the build output but not of the package, because the manifest has no presets field yet.
- **`responsive-rings`.** A per-cell field program drawing concentric rings in world units. The outer radius (`--reach`) and ring density (`--density`) change at breakpoints (ultrawide aspect ratio, portrait, compact landscape), the crest colour is a `color-mix()` of the ink parameter (brighter at 1.5dppx and above), and `--pulse` is a keyframed registered property that moves the rings outwards. Reduced motion stops the animation.
- **`clock-overlay`.** A flex-laid-out card with a clock, the date and a label over the built-in `noise-field` layer, with no per-frame program. Portrait centres the card and stacks its contents; ultrawide insets it. Its test file adds digits and the label's letters to the repertoire. The live wallpaper's glyph repertoire (`ascii_scene::LIVE_REPERTOIRE`) has no digits, so overlay clock text shows fallback glyphs on the desktop until that repertoire grows; this is an engine limit, not a limit of the example.

`crates/ascii-author/tests/examples.rs` checks that every example builds to its `out/` files byte for byte and validates, plays at the three viewports without stretch, and that `starfield-ts` freezes under reduced motion and the `still` preset. It also runs the parity comparison and the 4K cost measurement against the built-in, and the SDK-008 `tsc --noEmit` check. `apps/cli/tests/author_cli.rs` runs `asciiwall scene test` and `build --check` on all three. The committed [parity report](../../tests/evidence/sdk-011/parity-report.md) records the results with machine, OS build and toolchain. In short: the worst ninth differs by 3.4 % (threshold 5 %), the brightness histogram distance is about 0.012 (threshold 0.03), anisotropy is under 1 % (threshold 5 %), and the port costs 1.55x the built-in at the ambient preset and about 2.9x at the warp preset at 3840x2160. The 20,000-star pool uses 6.2 million of the 33.5 million work units per frame.

Event Horizon is intentionally not ported: its precomputed geodesic table and per-cell supersampling exceed the program budgets. Authored scenes compose it with `builtin("hole", "event-horizon-v2", {...})` and style it with CSS (layer box, fit, opacity, blend, transforms).

## Delivery plan

Epic [SDK-EPIC #618](https://github.com/Astraive/asciiwall/issues/618), milestone M10 (Post-Launch). Tickets in dependency order:

| Ticket | Issue | Scope | Depends on |
| --- | --- | --- | --- |
| SDK-001 | [#619](https://github.com/Astraive/asciiwall/issues/619) | Scene 1.4 IR, style tables, `scene-program-v1`, `ascii-program` types | MON-004 |
| SDK-002 | [#620](https://github.com/Astraive/asciiwall/issues/620) | Verifier, fixed-point VM, program-field and particle-system generators | SDK-001 |
| SDK-003 | [#621](https://github.com/Astraive/asciiwall/issues/621) | CSS parser, cascade, values, @media/@container on the layout layer | SDK-001 |
| SDK-004 | [#622](https://github.com/Astraive/asciiwall/issues/622) | Keyframes, transitions, easing, transforms, opacity, blend modes | SDK-003 |
| SDK-005 | [#623](https://github.com/Astraive/asciiwall/issues/623) | Overlay flex/grid layout for clock and text | SDK-003 |
| SDK-006 | [#624](https://github.com/Astraive/asciiwall/issues/624) | oxc front end and subset checker | SDK-001 |
| SDK-007 | [#625](https://github.com/Astraive/asciiwall/issues/625) | Codegen, TS/CSS linking, canonical output, source maps | SDK-002, SDK-003, SDK-006 |
| SDK-008 | [#626](https://github.com/Astraive/asciiwall/issues/626) | `@asciiwall/sdk` .d.ts generated from the surface registry | SDK-006 |
| SDK-009 | [#627](https://github.com/Astraive/asciiwall/issues/627) | `asciiwall init`, `build`, `dev`, `scene test` | SDK-004, SDK-005, SDK-007, SDK-008 |
| SDK-010 | [#628](https://github.com/Astraive/asciiwall/issues/628) | Pack, validate, import, reproducible rebuild | SDK-009 |
| SDK-011 | [#629](https://github.com/Astraive/asciiwall/issues/629) | Starfield port and examples | SDK-010 |
| SDK-012 | [#630](https://github.com/Astraive/asciiwall/issues/630) | Fuzzing | SDK-009 |
| SDK-013 | [#631](https://github.com/Astraive/asciiwall/issues/631) | Creator and reviewer documentation | SDK-011, SDK-012 |
| SDK-014 | [#632](https://github.com/Astraive/asciiwall/issues/632) | End-to-end QA gate for the epic | SDK-013 |

MON-004 is a direct blocker of SDK-001 and reaches every other ticket transitively; the backlog validator rejects transitively redundant blocker edges, so it is not repeated on each ticket.

## Open questions

1. Multi-file author projects: relative imports inside `src/` (bundled by the compiler) would help larger scenes; v1 allows only `@asciiwall/sdk` imports.
2. Publishing `@asciiwall/sdk` to npm for discoverability, given that the build never needs it.
3. Applying a dev build to a live monitor from `asciiwall dev` (needs the controller's apply path and a clear "development scene" indicator).
4. Whether the editor (UIX) should show compiled scenes' CSS breakpoints as previewable presets.
5. Whether a later IR version should add small fixed-size per-layer scratch buffers (for example blur or feedback), which needs its own cost and memory review.
