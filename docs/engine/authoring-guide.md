# Authoring scenes in TypeScript and CSS: creator guide

This guide is for people who write scenes. It covers the path from an empty directory to an installed package, the exact TypeScript and CSS subset the compiler accepts, what each rejection is called, the budgets a scene must fit, and a complete walkthrough that builds a starfield. The design rationale is in [TypeScript and CSS scene authoring](ts-css-authoring.md); reviewers should start with the [scene program review checklist](../security/scene-program-review-checklist.md).

Everything here describes what shipped, not what is planned. macOS and Linux hosts are out of scope: the commands below run on Windows, and `asciiwall dev` needs a Windows preview window.

## How this page is tested

Nothing on this page is unverified. `apps/cli/tests/authoring_docs.rs` runs it against the real `asciiwall` binary:

- Every block tagged `doctest:run` is a command line that the test executes in a private sandbox, in page order, and a `doctest:output` block must appear in the output of the command before it. The walkthrough files are written by `doctest:file` blocks, so the page's own text is what gets built.
- Every `ts` and `css` block tagged `doctest:ok` must compile and every block tagged `doctest:error=CODE` must fail with exactly that diagnostic code. Fragments tagged `doctest:stmt-...` are statements placed in the body of a field program; the code around them is a field layer named `shade`.
- The tables are compared with the compiler: every `SDK-` code of the compiler has a row, every SDK function in the cost table has the cost the compiler computes, and every limit has the value the engine enforces.
- Every repository path named in code spans exists, and `python scripts/check-repository.py` checks the links.

Two details of the sandbox are stated here so nothing is hidden. `asciiwall scene test` reads Consolas on Windows when no font is named; the test adds `--font` with the repository's synthetic test font so recorded goldens do not depend on the machine. And `asciiwall dev` is interactive, so no block runs it; the dev loop is covered by the unit tests in `apps/cli/src/dev.rs`.

## Getting started

A scene project is a directory with a project file, one TypeScript entry module, one stylesheet and optional golden tests. `asciiwall init` writes all of it, plus the type declarations for your editor, without touching the network.

```powershell doctest:run
asciiwall init ripple --id ripple
```

```text doctest:output
created scene project `ripple` in ripple (11 files)
```

```text
ripple/
  asciiwall.scene.json     project file: id, title, entry, stylesheet, output directory, tests, package directory
  tsconfig.json            extends sdk/tsconfig.base.json; for editors only, the build never reads it
  src/scene.ts             the entry module; default-exports defineScene(...)
  src/style.css            the stylesheet
  tests/scene.tests.json   golden cases for `scene test`
  sdk/                     the @asciiwall/sdk type declarations (generated, do not edit)
  out/                     build output (git-ignored)
```

`build` compiles the sources, verifies the generated programs with the same verifier the engine uses at import, and writes `out/scene.json` and `out/scene.map.json` atomically. A failed build writes nothing and never replaces a good `scene.json`.

```powershell doctest:run
asciiwall build ripple
```

```text doctest:output
built `ripple` into ripple\out/scene.json
```

`--check` compiles again, writes nothing and fails with exit 3 if the existing output differs from a clean build. That is the command CI and library reviewers use.

```powershell doctest:run
asciiwall build ripple --check
```

```text doctest:output
ripple\out matches a fresh build of `ripple`
```
 `scene test` renders the cases in `tests/scene.tests.json` with the same player the preview uses and compares every cell's glyph and colour exactly. The first run records the goldens with `--update`; later runs must match them.

```powershell doctest:run
asciiwall scene test ripple --update
```

```text doctest:output
ripple: 2 cases recorded
```

```powershell doctest:run
asciiwall scene test ripple
```

```text doctest:output
ripple: 2 cases passed
```

`--case NAME` runs one case, and `--png DIR` also writes each rendered frame as `DIR/<case>-<tick>.png` for visual review.

```powershell doctest:run
asciiwall scene test ripple --case landscape --png ripple-review
```

```text doctest:output
ripple: 1 case passed
```

 A golden recorded with another font or repertoire is reported as an environment problem (exit 4), never as a visual difference.

`asciiwall dev <project>` watches `src/scene.ts` and `src/style.css`, rebuilds on every save and hot-reloads an ordinary preview window. A build with errors prints its diagnostics and the window keeps playing the last good scene under a one-line red banner. `--viewports 1920x1080,3440x1440,1080x1920` plus the V key cycles emulated screens so breakpoints can be checked without moving a window; `--no-window` only watches and rebuilds. It never touches the running wallpaper or the desktop host. The [command reference](../cli/command-reference.md#implemented-init-build-dev-and-scene-test-behavior-sdk-009) lists every flag and exit code.

Optional: with Node installed, TypeScript's `tsc --noEmit -p .` type-checks a project against `sdk/tsconfig.base.json` the way an editor does. The build does not need it. `crates/ascii-author/tests/examples.rs` runs that check on the three shipped examples when a compiler is available (`ASCIIWALL_REQUIRE_TSC=1` makes a missing one a failure).

### What a scene looks like

```ts doctest:ok
import { defineScene, param, field, math, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";

const params = {
  speed: param.number({ default: 1, min: 0, max: 4, step: 0.25, label: "Speed" }),
};

const pulse = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const wave = math.sin(math.length(c.pos) * 6 - t.cycle(4) * math.TAU * p.speed);
  return { intensity: wave * 0.5 + 0.5 };
};

export default defineScene({ id: "pulse", params, layers: [field("pulse", pulse)] });
```

A scene is the default export of `defineScene`. Layers draw bottom to top.

| Layer | What it is |
| --- | --- |
| `field(id, fn)` | A pure function run once per cell. |
| `particles<State>(id, spec)` | A fixed-capacity pool with `spawn`, `update` and `draw` functions. |
| `overlay(id, build)` | Text, clock and box widgets laid out with CSS flex and grid. |
| `builtin(id, kind, params)` | An existing engine node such as `noise-field`; its parameters are validated by that node's schema. |
| `group(id, layers)` | A composite of at least two layers; gives CSS a box and a cascade scope. |

Parameters (`param.number`, `param.int`, `param.bool`, `param.color`, `param.choice`) become the scene's settings, with bounds that are checked on load and on every edit, and are visible to CSS as `--param-<name>`.

## The TypeScript subset

The compiler accepts ordinary TypeScript syntax that editors understand, restricted so each program is a bounded, deterministic, pure computation. The build prints a stable code for every rejection, with the source excerpt, a note and, where one exists, a help line. This is what a rejection looks like:

```ts doctest:error=SDK-TS002
import { defineScene, field, type Cell, type CellOut } from "@asciiwall/sdk";

const noisy = (c: Cell): CellOut => {
  return { intensity: Math.random() };
};

export default defineScene({ id: "noisy", layers: [field("noisy", noisy)] });
```

Accepted:

- One entry module that imports only from `@asciiwall/sdk` and has one `export default defineScene(...)`.
- `const`, `let`, function declarations, arrow functions, `interface` and `type` aliases.
- The types `number`, `int`, `boolean`, `vec2`, `vec3`, `Color`, `Glyph`, records and fixed-length tuples of these, and string-literal unions for `param.choice`.
- Arithmetic, comparison, logical and ternary operators, object and array literals of fixed shape, spread of records, property access with static names, calls to the SDK and to your own functions (which are inlined).
- `for (let i = 0; i < N; i++)` and `for (const i of range(N))` where `N` folds to a constant, `if`/`else`, early `return`, and `break`/`continue` inside those loops.

A field program may use all of them:

```ts doctest:stmt-ok
let acc = 0;
for (const i of range(4)) {
  acc = acc + math.sin(c.pos.x * num(i + 1));
}
const edge = c.pos.x > 0.5 ? 1 : 0;
```

Rejected, each with its code. The fragments in this section are statements inside a field program unless the heading of the rule says otherwise.

### Modules and globals

`SDK-TS001`: an import from anything but `@asciiwall/sdk`, `require`, or a dynamic `import()`. Packages have no I/O or code loading.

```ts doctest:error=SDK-TS001
import { defineScene, field, type Cell, type CellOut } from "@asciiwall/sdk";
import { readFileSync } from "fs";

const a = (c: Cell): CellOut => ({ intensity: 0.5 });

export default defineScene({ id: "io", layers: [field("a", a)] });
```

`SDK-TS002`: ambient globals (`Math`, `Date`, `globalThis`, `window`, `process`, `console`, `JSON`, timers, `Array` and the other library objects). Use `math`, `noise` and `rand` from the SDK, which are deterministic.

```ts doctest:stmt-error=SDK-TS002
const now = Date.now();
```

### Dynamic code and objects

`SDK-TS003`: `eval`, `Function`, `new`, classes, `this`.

```ts doctest:stmt-error=SDK-TS003
class Counter {}
```

```ts doctest:stmt-error=SDK-TS003
const f = new Function("return 1");
```

### Loops and recursion

`SDK-TS004`: `while`, `do`, `for...in`, `for...of` over anything but `range(n)`, and labels.

```ts doctest:stmt-error=SDK-TS004
let i = 0;
while (i < 4) {
  i++;
}
```

```ts doctest:stmt-error=SDK-TS004
for (const k in c) {
}
```

`SDK-TS005`: a loop bound that does not fold to a constant, or that exceeds the limits (nesting at most 3, trip-count product at most 256). A parameter's declared `max` is a constant; the parameter itself is not.

```ts doctest:stmt-error=SDK-TS005
for (let i = 0; i < c.col; i++) {
}
```

```ts doctest:stmt-error=SDK-TS005
for (let i = 0; i < 1000; i++) {
}
```

`SDK-TS006`: recursion, direct or mutual.

```ts doctest:stmt-error=SDK-TS006
function down(n: int): int {
  return down(n);
}
```

### Asynchrony, exceptions and reflection

`SDK-TS007`: `async`, `await`, generators, `yield`, promises.

```ts doctest:stmt-error=SDK-TS007
async function later() {}
```

`SDK-TS008`: `try`, `throw`, getters and setters, `delete`, `in`, `instanceof` and a runtime `typeof`.

```ts doctest:stmt-error=SDK-TS008
try {
} catch (e) {
}
```

```ts doctest:stmt-error=SDK-TS008
const kind = typeof c;
```

### Data

`SDK-TS009`: computed access `a[k]` where `k` is not a constant or a loop counter, and arrays of non-constant length. Fixed tuples may be indexed by loop counters.

```ts doctest:stmt-error=SDK-TS009
const table = [c.pos.x, 2, 3];
const k = c.col;
const v = table[k];
```

`SDK-TS010`: changing a captured variable from an inner function, and closures stored as data. Functions are not values.

```ts doctest:stmt-error=SDK-TS010
let total = 0;
const bump = () => {
  total = total + 1;
};
```

`SDK-TS011`: runtime string operations, template literals with expressions, regular expressions. Strings are only literals in declarations (ids, labels, CSS variable names, colour literals).

```ts doctest:stmt-error=SDK-TS011
const label = `col ${c.col}`;
```

```ts doctest:stmt-error=SDK-TS011
const pattern = /a+/;
```

`SDK-TS013`: syntax outside the subset or a malformed module, including non-ASCII identifiers and expression statements that have no effect.

```ts doctest:stmt-error=SDK-TS013
const café = 1;
```

`SDK-TS000` is a syntax error from the parser, and `SDK-TS012` an input limit (a source over 512 KiB, nesting beyond the parser's bound, or an identifier, literal or function-count cap).

```ts doctest:stmt-error=SDK-TS000
let x = ;
```

### Types

The type rules keep numbers exact. `number` is Q16.16 fixed point and `int` is a separate 32-bit integer; converting is explicit with `int(x)` and `num(i)`.

`SDK-TY001`: mixing `int` and `number` without a conversion.

```ts doctest:stmt-error=SDK-TY001
const col: int = c.pos.x;
```

`SDK-TY002`: a numeric literal outside the Q16.16 range (about -32768 to 32767.99998).

```ts doctest:stmt-error=SDK-TY002
const big = 40000 + c.pos.x;
```

`SDK-TY003`: a type mismatch, `SDK-TY004`: an unknown name, property or SDK member, `SDK-TY005`: the wrong number of arguments.

```ts doctest:stmt-error=SDK-TY003
const v = math.sin(c.pos);
```

```ts doctest:stmt-error=SDK-TY004
const v = c.nothing;
```

```ts doctest:stmt-error=SDK-TY005
const v = math.sin(1, 2);
```

`SDK-TY006`: a type annotation outside the subset (`any`, unions of object types, generics of your own).

```ts doctest:stmt-error=SDK-TY006
const anything: any = 1;
```

`SDK-TY007`: a value that must be known at compile time is not, for example a built-in parameter that overflows to infinity.

```ts doctest:error=SDK-TY007
import { defineScene, builtin } from "@asciiwall/sdk";

export default defineScene({ id: "huge", layers: [builtin("sky", "noise-field", { scale: 1e309 })] });
```

`SDK-TY008`: a function whose result is used does not return on every path.

```ts doctest:stmt-error=SDK-TY008
function half(x: number): number {
  if (x > 1) {
    return 1;
  }
}
const v = half(c.pos.x);
```

Two features have no TypeScript typing, so an editor flags them although the build accepts them: arithmetic operators on `vec2` and `vec3` (`c.pos * 4`), and the spelling `typeof params.$values`. Write `Params<typeof params>` and use the vector operators only when you build with `asciiwall build`.

## SDK types and numbers

`asciiwall scene sdk-types --out <dir>` writes the type package that `init` embeds. It declares no runtime values: the package has no JavaScript, no dependencies and no install scripts. Every function's doc comment states its domain, its saturation and its cost.

| Name | Meaning |
| --- | --- |
| `Cell` (`c`) | Per-cell input of a field: `pos` (isotropic world units, origin at the centre, `[-1, 1]` spans the shorter side), `uv`, `col`, `row`, `cols`, `rows`, `px`. |
| `Time` (`t`) | Fixed-step scene time: `tick`, `dt`, `seconds`, and `cycle(period)`, an exact phase in `[0, 1)` that is the recommended way to animate. |
| `FieldCtx`, `StepCtx`, `DrawCtx` | Optional context of a field, the step of a particle `update`, and the `draw` of a particle. They carry the pointer. |
| `Pointer` | `x`, `y`, `active`, `down`. Zero and inactive unless the package declares the pointer capability and the user consented. |
| `Rng` | A per-slot stream for `spawn`: `range(lo, hi)`, `unit()`. Derived from the scene seed, the layer id and the slot. |
| `Params<typeof params>` | The typed parameter record. |
| `CellOut` | What a field returns: optional `glyph`, `intensity`, `fg`, `bg`, `alpha`. |
| `DrawOut` | What a particle draw returns: `pos`, `intensity`, optional `fg`. |
| `vec2`, `vec3`, `Color`, `Glyph`, `int` | Branded value types; build them with `vec2(x, y)`, `color.hex("#ffb547")`, `glyph.ramp(...)`, `int(x)`. |

`number` is Q16.16 fixed point in an `i32`, so it spans about -32768 to 32767.99998 in steps of 1/65536. Addition, subtraction and multiplication saturate rather than wrap, division by zero is 0, and `%` is Euclidean. The transcendental functions use pinned integer tables, so the same scene, seed and parameters produce the same frames on every machine. The build reads no wall clock.

### Cost classes

The verifier computes the exact worst-case cost of every program in work units, counting both branches of an `if` at their maximum and every loop at its full trip count. A program may cost at most 8,192 units per cell (field) or per particle (each of spawn, update, draw). Reading a context member (`c.pos`, `t.tick`, `ctx.pointer.x`) costs 1 unit per read. This table lists every SDK function by its cost, and the test compares it with the compiler's registry.

<!-- doctest:costs -->
| Work units | Functions |
| --- | --- |
| compile time | `range`, `color.hex`, `math.PI`, `math.TAU` |
| 1 | `vec2`, `vec3`, `int`, `num`, `math.abs`, `math.min`, `math.max`, `math.clamp`, `math.sign`, `math.floor`, `math.ceil`, `math.round`, `math.fract`, `math.step`, `css.number`, `css.int`, `css.length`, `css.angle`, `css.color` |
| 2 | `rand.hash`, `rand.unit`, `color.rgb`, `color.rgba`, `glyph.ramp` |
| 3 | `math.dot` |
| 4 | `math.sin`, `math.cos`, `math.atan2`, `math.sqrt`, `math.exp`, `math.log`, `math.smoothstep`, `math.length`, `color.mix` |
| 6 | `math.mix`, `math.normalize` |
| 8 | `math.pow`, `math.rotate2` |
| 16 | `noise.value2`, `color.mixOklab` |
| 16 per octave | `noise.fbm2` |
| 32 | `noise.simplex2` |
| 64 | `noise.simplex3` |

When a program is over budget the build points at the most expensive expression, weighted by the loops around it:

```ts doctest:error=SDK-BG001
import { defineScene, field, noise, range, vec3, num, type Cell, type CellOut } from "@asciiwall/sdk";

const heavy = (c: Cell): CellOut => {
  let acc = 0;
  for (const i of range(16)) {
    for (const j of range(16)) {
      acc = acc + noise.simplex3(vec3(c.pos.x * 2 + num(i), c.pos.y * 2 + num(j), 0.5));
    }
  }
  return { intensity: acc / 256 };
};

export default defineScene({ id: "heavy", layers: [field("heavy", heavy)] });
```

```text doctest:output
error[SDK-BG001]: program `heavy` costs 19227 work units per cell; the limit is 8192
```

### Budgets

The compiler checks these limits and the engine checks them again at import and at activation. A scene over budget is rejected before anything is allocated; it is never run and then stopped.

| Limit | Constant | Value |
| --- | --- | --- |
| Programs per scene | `limits::MAX_PROGRAMS` | 32 |
| Ops per program | `limits::MAX_OPS_PER_PROGRAM` | 4,096 |
| Ops per scene | `limits::MAX_OPS_PER_SCENE` | 16,384 |
| Registers per program | `limits::MAX_REGISTERS` | 256 |
| Constants per program | `limits::MAX_CONSTANTS` | 1,024 |
| Loop nesting | `limits::MAX_LOOP_NESTING` | 3 |
| Loop trip-count product | `limits::MAX_TRIP_PRODUCT` | 256 |
| Static cost per invocation (work units) | `limits::MAX_STATIC_COST` | 8,192 |
| Particle capacity per system | `limits::MAX_PARTICLE_CAPACITY` | 20,000 |
| Particle capacity per scene | `limits::MAX_TOTAL_PARTICLE_CAPACITY` | 20,000 |
| Particle state fields | `limits::MAX_STATE_FIELDS` | 16 |
| Program memory per scene (bytes) | `limits::MAX_PROGRAM_MEMORY_BYTES` | 4,194,304 |
| Worst-case work per frame (work units) | `limits::MAX_FRAME_WORK_UNITS` | 33,554,432 |
| Parameters | `limits::MAX_PARAMS` | 64 |
| Custom properties | `limits::MAX_CUSTOM_PROPERTIES` | 256 |
| Style rules | `limits::MAX_STYLE_RULES` | 512 |
| Keyframes blocks | `limits::MAX_KEYFRAMES` | 32 |
| Stops per keyframes block | `limits::MAX_KEYFRAME_STOPS` | 16 |
| Gradient stops | `limits::MAX_GRADIENT_STOPS` | 16 |
| Overlay widgets | `limits::MAX_WIDGETS` | 64 |

Work per frame is the sum of every field's cost times its cells, plus each particle pool's `update`, `spawn` and `draw` costs times its capacity and up to 8 catch-up steps. A particle pool at full capacity with a moderately expensive `update` can exhaust it on its own:

```ts doctest:error=SDK-BG002
import { defineScene, param, particles, noise, range, vec2, num, type Rng, type StepCtx, type DrawCtx } from "@asciiwall/sdk";

interface Dust { x: number; y: number }

function spawn(_slot: int, rng: Rng): Dust {
  return { x: rng.range(-1, 1), y: rng.range(-1, 1) };
}

function update(d: Dust, ctx: StepCtx): Dust | null {
  let drift = 0;
  for (const i of range(16)) {
    drift = drift + noise.simplex2(vec2(d.x + num(i), d.y));
  }
  return { x: d.x + drift * ctx.dt, y: d.y };
}

function draw(d: Dust, _ctx: DrawCtx) {
  return { pos: vec2(d.x, d.y), intensity: 1 };
}

export default defineScene({
  id: "dust",
  params: { count: param.int({ default: 100, min: 1, max: 20000 }) },
  layers: [particles<Dust>("dust", { capacity: 20000, active: (p) => p.count, emit: { perStepMax: 64 }, spawn, update, draw })],
});
```

Budgets are admission measures, not timings. The wallpaper host picks grids that fit the frame time and steps quality down when needed.

## The CSS subset

The stylesheet is parsed and cascaded by the compiler into tables that the engine evaluates when the viewport changes, never per frame. Selectors match the layer tree: `:root`, `#layer-id`, `.class`, the layer kinds (`field`, `particles`, `overlay`, `builtin`, `group`), the widget kinds (`box`, `text`, `clock`), compound selectors and descendant and child combinators.

In the showcase scene used for the snippets below, the layers are `#pulse` (field), `#stars` (particles), `#backdrop` (group) holding `#sky` (built-in) and `#glow` (field), and `#hud` (overlay) holding a `.card` box with a `.label` text and a `.time` clock.

### Supported properties

Every property named here is accepted by the compiler in the block that follows its table; the block is built in CI.

| Property | Applies to |
| --- | --- |
| `--*` custom properties, `@property` registered ones | everything |
| `color`, `background-color`, `background-image` (gradients only) | layers |
| `opacity`, `mix-blend-mode` (`normal`, `plus-lighter`, `multiply`) | layers |
| `transform`, `transform-origin` | layers and widgets |
| `z-index`, `display: none`, `visibility` | layers |
| `inset`, `top`, `right`, `bottom`, `left`, `width`, `height` | layers |
| `object-fit` (`contain`, `cover`), `object-position`, `overflow` | layers |
| `animation*`, `transition*` | layers and widgets |
| `display: flex` and `display: grid` with the flex and grid properties, `padding`, `margin`, `gap`, `font-size`, `text-align`, `letter-spacing`, `white-space` | overlay widgets |
| `--glyph-ramp`, `--glyph-set`, `--glyph-source`, `--intensity-gamma` | layers |

```css doctest:ok
@property --tilt { syntax: "<angle>"; inherits: true; initial-value: 0deg; }
@property --tone { syntax: "<color>"; inherits: true; initial-value: #ffffff; }

:root { --reach: 40vmin; --gap: calc(1rem + 2ch); }

#pulse {
  color: oklch(0.8 0.1 200);
  background-color: transparent;
  opacity: 0.8;
  mix-blend-mode: plus-lighter;
  z-index: 2;
  visibility: visible;
  transform: rotate(10deg) scale(1.2) translate(1ch, 2ch);
  transform-origin: 50% 50%;
}

#stars { inset: 0; object-fit: cover; object-position: 50% 50%; overflow: visible; }
#glow { top: 0; right: 0; bottom: 0; left: 0; width: 100%; height: 100%; display: none; }

#sky {
  background-image: radial-gradient(circle, red 0%, blue 100%);
  --glyph-ramp: " .:-=+*#%@";
  --glyph-set: blocks;
  --glyph-source: background;
  --intensity-gamma: 1.5;
}

.soft { background-image: conic-gradient(red, blue); }
#backdrop { background-image: linear-gradient(to right, #000, #fff); }

.card {
  display: flex;
  flex-direction: column;
  flex-wrap: wrap;
  justify-content: center;
  align-items: center;
  gap: 1ch;
  padding: 1ch;
  margin: 1ch;
  font-size: 2rem;
  text-align: center;
  letter-spacing: 1ch;
  white-space: pre;
}

.label { flex-grow: 1; flex-shrink: 0; flex-basis: 10ch; }
```

A grid container uses fixed tracks, `fr` and `repeat()` with constant counts:

```css doctest:ok
.card { display: grid; grid-template-columns: repeat(2, 1fr); gap: 1ch; }
```

### Responsive rules

Lengths resolve in physical pixels at re-layout and then snap to whole cells: positions round half to even and sizes floor, with a minimum of one cell for non-zero sizes. The units are `px`, `vw`, `vh`, `vmin`, `vmax`, `rem` (one cell height), `ch` and `lh` (one cell width and height), `em` (overlay widgets), `%`, `cqw`, `cqh`, `cqmin` and `cqmax` (a container), `deg`, `rad`, `turn`, `s`, `ms` and `dppx`. `calc()`, `min()`, `max()` and `clamp()` are checked for dimensions at compile time.

`@media` supports `width`, `height`, `aspect-ratio`, `orientation`, `resolution`, `prefers-reduced-motion` and `prefers-contrast`, with range syntax and `and`, `or` and `not`. `@container` queries overlay boxes and layer boxes. Conditions are evaluated when the viewport, scale, rotation or motion setting changes.

```css doctest:ok
@media (min-width: 600px) and (orientation: landscape) { :root { --reach: 30vmin; } }
@media (aspect-ratio > 2) { #pulse { opacity: 1; } }
@media (min-resolution: 1.5dppx) { #pulse { opacity: 0.9; } }
@media (prefers-contrast: more) { #pulse { opacity: 1; } }
@media (prefers-reduced-motion: reduce) { #pulse { animation: none; } }
@container (min-width: 20px) { .card { gap: 2ch; } }
```

Animations use the fixed-step scene clock, never the wall clock, so exports and goldens are exact. `@keyframes`, the `animation` longhands and shorthand, `transition` and the easing functions `linear`, `ease`, `ease-in`, `ease-out`, `ease-in-out`, `cubic-bezier()`, `steps()` and `linear()` are supported. Registering a custom property with `@property` makes it animatable and readable from TypeScript with a known type.

```css doctest:ok
@property --pulse { syntax: "<number>"; inherits: true; initial-value: 0; }

@keyframes drift {
  from { transform: translate(0ch, 0ch); }
  50%  { opacity: 0.5; }
  to   { transform: translate(4ch, 0ch); }
}

@keyframes beat { from { --pulse: 0; } to { --pulse: 1; } }

#pulse { animation: drift 4s ease-in-out infinite alternate; transition: opacity 200ms linear; }
#glow { animation: beat 2s steps(4) infinite; }
```

### Rejected CSS

Each of these is a compile error. The code is stable and never reused.

`SDK-CSS004`: an at-rule outside the subset (`@import`, `@font-face`, `@layer`, `@supports`, `@page`).

```css doctest:error=SDK-CSS004
@import "other.css";
```

```css doctest:error=SDK-CSS004
@supports (display: grid) { #pulse { opacity: 1; } }
```

`SDK-CSS005`: a selector outside the subset: pseudo-classes other than `:root`, attribute selectors, `*`, sibling combinators. Pointer effects go through a TypeScript program that has the pointer capability, never through `:hover`.

```css doctest:error=SDK-CSS005
#pulse:hover { opacity: 1; }
```

```css doctest:error=SDK-CSS005
* { opacity: 1; }
```

`SDK-CSS006`: a property outside the subset.

```css doctest:error=SDK-CSS006
#pulse { border: 1px solid red; }
```

`SDK-CSS007`: a unit outside the subset, or one invalid where it is used (container units are not valid in a condition).

```css doctest:error=SDK-CSS007
#pulse { width: 3furlongs; }
```

`SDK-CSS008`: a function outside the subset (`url()`, `env()`, `attr()`, `image()`). Packages never load resources from style values.

```css doctest:error=SDK-CSS008
#sky { background-image: url(sky.png); }
```

`SDK-CSS009`: `!important`.

```css doctest:error=SDK-CSS009
#pulse { opacity: 1 !important; }
```

`SDK-CSS010`: a value that does not fit its property, including `object-fit: fill` (the engine never stretches), blend modes other than the three above, and an `animation` that names a missing `@keyframes`.

```css doctest:error=SDK-CSS010
#pulse { object-fit: fill; }
```

```css doctest:error=SDK-CSS010
#pulse { mix-blend-mode: overlay; }
```

`SDK-CSS011`: a dimension error in `calc()` and friends.

```css doctest:error=SDK-CSS011
#pulse { width: calc(10px * 10px); }
```

`SDK-CSS012`: a `var()` cycle. `SDK-CSS013`: a reference to an undeclared custom property or parameter.

```css doctest:error=SDK-CSS012
:root { --a: var(--b); --b: var(--a); }
#pulse { width: var(--a); }
```

```css doctest:error=SDK-CSS013
#pulse { width: var(--missing); }
```

`SDK-CSS014`: a custom property whose name or type is invalid or inconsistent, including `--param-*`, which is reserved for parameters.

```css doctest:error=SDK-CSS014
:root { --x: 1; }
#pulse { --x: 2px; }
```

```css doctest:error=SDK-CSS014
:root { --param-speed: 2; }
```

`SDK-CSS015`: an invalid `@property`. `SDK-CSS016`: an invalid `@media` query. `SDK-CSS017`: an invalid `@container` query.

```css doctest:error=SDK-CSS015
@property --y { syntax: "<number>"; initial-value: 0; }
```

```css doctest:error=SDK-CSS016
@media (colour) { #pulse { opacity: 1; } }
```

```css doctest:error=SDK-CSS017
@container (nope: 1px) { #pulse { opacity: 1; } }
```

`SDK-CSS018`: an invalid colour. `SDK-CSS019`: an invalid gradient.

```css doctest:error=SDK-CSS018
#pulse { color: #12; }
```

```css doctest:error=SDK-CSS019
#pulse { background-image: linear-gradient(); }
```

`SDK-CSS022`: a property that does not apply to the elements its rule matches. Widgets do not take `opacity`; layers do not take flex item properties.

```css doctest:error=SDK-CSS022
.label { opacity: 0.5; }
```

`SDK-CSS003` is malformed syntax such as a block that is never closed.

```css doctest:error=SDK-CSS003
#pulse { width: 10px;
```

### Linking TypeScript to the stylesheet

A program reads computed custom properties with `css.number`, `css.int`, `css.length`, `css.angle` and `css.color`, which gives scenes responsive behaviour without per-cell work: the stylesheet is evaluated once per layer per step. The read is checked against the stylesheet at build time.

`SDK-LK001`: a read of a property the stylesheet never declares. `SDK-LK002`: a read whose kind does not match the property's type. `SDK-LK003`: a `--param-*` read that names no declared parameter.

```ts doctest:error=SDK-LK001
import { defineScene, field, css, type Cell, type CellOut } from "@asciiwall/sdk";

const a = (c: Cell): CellOut => ({ intensity: css.number("--gain") });

export default defineScene({ id: "lk1", layers: [field("pulse", a)] });
```

```ts doctest:error=SDK-LK002
import { defineScene, field, css, type Cell, type CellOut } from "@asciiwall/sdk";

const a = (c: Cell): CellOut => ({ intensity: 0.5, fg: css.color("--size") });

export default defineScene({ id: "lk2", layers: [field("pulse", a)] });
```

```css doctest:pair
:root { --size: 10px; }
```

```ts doctest:error=SDK-LK003
import { defineScene, field, css, type Cell, type CellOut } from "@asciiwall/sdk";

const a = (c: Cell): CellOut => ({ intensity: css.number("--param-nope") });

export default defineScene({ id: "lk3", layers: [field("pulse", a)] });
```

### Scene graph errors

`SDK-CG003`: a layer declaration that cannot be a scene graph: no layers, or a group with fewer than two. `SDK-CG004`: an engine node rejects a `builtin` layer, such as an unregistered kind or parameters the node does not accept.

```ts doctest:error=SDK-CG003
import { defineScene } from "@asciiwall/sdk";

export default defineScene({ id: "empty", layers: [] });
```

```ts doctest:error=SDK-CG003
import { defineScene, field, group, type Cell, type CellOut } from "@asciiwall/sdk";

const a = (c: Cell): CellOut => ({ intensity: 0.5 });

export default defineScene({ id: "one", layers: [group("solo", [field("a", a)])] });
```

```ts doctest:error=SDK-CG004
import { defineScene, builtin } from "@asciiwall/sdk";

export default defineScene({ id: "nokind", layers: [builtin("x", "no-such-node", {})] });
```

## Diagnostic reference

Every code the compiler can emit, with where it is demonstrated. Codes are never renumbered or reused. A row beginning `Example` has a block above that the test builds and expects to fail with that code. A row beginning `Tested in` names the test that provokes it, because its input is too large or too contrived to print.

| Code | Meaning | Evidence |
| --- | --- | --- |
| `SDK-TS000` | Syntax error from the parser | Example: The TypeScript subset, Types |
| `SDK-TS001` | Import from anything but `@asciiwall/sdk` | Example: Modules and globals |
| `SDK-TS002` | An ambient global | Example: Modules and globals |
| `SDK-TS003` | `eval`, `Function`, `new`, classes, `this` | Example: Dynamic code and objects |
| `SDK-TS004` | Unbounded loops and labels | Example: Loops and recursion |
| `SDK-TS005` | Loop bound not constant or over the limits | Example: Loops and recursion |
| `SDK-TS006` | Recursion | Example: Loops and recursion |
| `SDK-TS007` | `async`, `await`, generators, promises | Example: Asynchrony, exceptions and reflection |
| `SDK-TS008` | `try`, `throw`, `delete`, `in`, `instanceof`, `typeof` | Example: Asynchrony, exceptions and reflection |
| `SDK-TS009` | Non-constant computed access | Example: Data |
| `SDK-TS010` | Mutation of captured variables, closures as data | Example: Data |
| `SDK-TS011` | Runtime strings, template literals, regular expressions | Example: Data |
| `SDK-TS012` | An input limit (source size, nesting, literal and identifier caps) | Tested in `crates/ascii-author/tests/ts_subset.rs` |
| `SDK-TS013` | Syntax outside the subset, non-ASCII identifier | Example: Data |
| `SDK-TY001` | `int` and `number` mixed | Example: Types |
| `SDK-TY002` | Literal outside the Q16.16 range | Example: Types |
| `SDK-TY003` | Type mismatch | Example: Types |
| `SDK-TY004` | Unknown name, property or member | Example: Types |
| `SDK-TY005` | Wrong argument count | Example: Types |
| `SDK-TY006` | Unsupported type annotation | Example: Types |
| `SDK-TY007` | Value must be compile-time known | Example: Types |
| `SDK-TY008` | Missing return on some path | Example: Types |
| `SDK-CSS001` | Stylesheet over 256 KiB | Tested in `crates/ascii-author/tests/css_frontend.rs` |
| `SDK-CSS002` | Nesting deeper than 32 | Tested in `crates/ascii-author/tests/css_frontend.rs` |
| `SDK-CSS003` | Malformed syntax | Example: Rejected CSS |
| `SDK-CSS004` | At-rule outside the subset | Example: Rejected CSS |
| `SDK-CSS005` | Selector outside the subset | Example: Rejected CSS |
| `SDK-CSS006` | Property outside the subset | Example: Rejected CSS |
| `SDK-CSS007` | Unit outside the subset | Example: Rejected CSS |
| `SDK-CSS008` | Function outside the subset | Example: Rejected CSS |
| `SDK-CSS009` | `!important` | Example: Rejected CSS |
| `SDK-CSS010` | Value does not fit the property | Example: Rejected CSS |
| `SDK-CSS011` | Dimension error in `calc()` | Example: Rejected CSS |
| `SDK-CSS012` | `var()` cycle | Example: Rejected CSS |
| `SDK-CSS013` | Undeclared custom property or parameter | Example: Rejected CSS |
| `SDK-CSS014` | Invalid or inconsistent custom property | Example: Rejected CSS |
| `SDK-CSS015` | Invalid `@property` | Example: Rejected CSS |
| `SDK-CSS016` | Invalid `@media` query | Example: Rejected CSS |
| `SDK-CSS017` | Invalid `@container` query | Example: Rejected CSS |
| `SDK-CSS018` | Invalid colour | Example: Rejected CSS |
| `SDK-CSS019` | Invalid gradient | Example: Rejected CSS |
| `SDK-CSS020` | A static limit of the style tables is exceeded | Tested in `crates/ascii-author/tests/css_frontend.rs` |
| `SDK-CSS021` | Retired: it marked features that later stages now compile; never emitted and never reused | Tested in `crates/ascii-author/src/diagnostics.rs` |
| `SDK-CSS022` | Property does not apply to the matched elements | Example: Rejected CSS |
| `SDK-LK001` | Read of an undeclared custom property | Example: Linking TypeScript to the stylesheet |
| `SDK-LK002` | Read of the wrong kind | Example: Linking TypeScript to the stylesheet |
| `SDK-LK003` | Unknown or non-numeric parameter read | Example: Linking TypeScript to the stylesheet |
| `SDK-CG001` | A program needs more than 256 live registers | Tested in `crates/ascii-author/tests/codegen.rs` |
| `SDK-CG002` | A program or the scene exceeds an IR size limit | Tested in `crates/ascii-author/tests/codegen.rs` |
| `SDK-CG003` | Layer declaration is not a scene graph | Example: Scene graph errors |
| `SDK-CG004` | The engine rejects a `builtin` layer | Example: Scene graph errors |
| `SDK-BG001` | A program's worst-case cost is over 8,192 | Example: Cost classes |
| `SDK-BG002` | The scene is over the frame, activation or memory budget | Example: Budgets |
| `SDK-IR001` | The engine verifier rejected the compiler's output: a compiler bug, nothing is written | Tested in `crates/ascii-author/tests/fuzz_sweeps.rs` |

`SDK-IR001` is never a mistake in your scene. If you see it, the compiler produced something its own verifier refuses; the build stops before writing, and the scene and the diagnostic make a good bug report.

## Packaging

A package contains the compiled `scene.json` and the assets you name, never your sources. `asciiwall package pack <project> --output <archive>` builds the project, stages the project's package directory (named by the project's `package` key, `package` by default) with the compiled scene, completes the descriptor, and packs it with the same packer that every package uses. The package directory holds a `manifest.source.json` (never a finished `manifest.json`), the images and the licence files.

The pack step fills in what the build knows: `source` becomes `{"kind": "scene", "path": "scene.json"}`, `scene-program-v1` is added to `engine.features_required`, and a program that reads the pointer adds `pointer-position` to the optional capabilities. TypeScript, CSS and source maps are refused everywhere with `package.authoring-input` (exit 3), including a source map renamed to something else, and a program the verifier rejects is `package.program-rejected`. Older hosts that do not know `scene-program-v1` report `feature-unknown` and show the package's fallback image.

Reviewers do not read compiled programs. They read your sources and run `asciiwall build <project> --check --reproduce <archive>`, which rebuilds the project and compares the packed `scene.json` with the rebuild byte for byte. Keep your sources next to the manifest in the library repository for exactly that reason. See the [reviewer checklist](../security/scene-program-review-checklist.md).

## Walkthrough: a starfield from `init` to an imported package

The shipped example `examples/scenes/starfield-ts` is a full port of the built-in starfield with presets, pointer parallax and cost parity measurements. This walkthrough builds a smaller version of it from scratch and ends with an installed package. Every file below is written by the test and every command is run, in this order.

Start a project named `stars`.

```powershell doctest:run
asciiwall init stars --id stars
```

Replace the entry module. The scene is one particle layer. A star keeps a position in star space and a depth; `draw` projects it with a perspective divide in the layer's isotropic world units, so stars stay round on every aspect ratio. The visible half extents come from the stylesheet as `css.length`, which the engine converts into world units (`50vw` is the visible half width), so the field fills a portrait, ultrawide or 16:9 screen with the same density.

```ts doctest:file=stars/src/scene.ts
import { defineScene, param, particles, css, math, vec2, type Rng, type StepCtx, type DrawCtx, type Params } from "@asciiwall/sdk";

const params = {
  count: param.int({ default: 500, min: 1, max: 2000, label: "Stars" }),
  speed: param.number({ default: 0.5, min: 0, max: 4, step: 0.1, label: "Speed" }),
  depth: param.number({ default: 20, min: 1, max: 50, step: 1, label: "Depth" }),
  color: param.color({ default: "#d8e8ffff", label: "Star colour" }),
};

interface Star { x: number; y: number; z: number }

// Stars are recycled at the near plane.
const NEAR = 0.1;

function spawn(_slot: int, rng: Rng, p: Params<typeof params>): Star {
  const z = rng.range(NEAR, p.depth);
  return {
    x: rng.range(-1, 1) * css.length("--half-width") * z,
    y: rng.range(-1, 1) * css.length("--half-height") * z,
    z,
  };
}

function update(s: Star, ctx: StepCtx, p: Params<typeof params>): Star | null {
  const z = s.z - p.speed * css.number("--warp") * ctx.dt;
  // Returning null recycles the slot: at the near plane or once the star leaves the screen.
  if (z <= NEAR || math.abs(s.x) > css.length("--half-width") * z || math.abs(s.y) > css.length("--half-height") * z) {
    return null;
  }
  return { x: s.x, y: s.y, z };
}

function draw(s: Star, _ctx: DrawCtx, p: Params<typeof params>) {
  return {
    pos: vec2(s.x / s.z, s.y / s.z),
    // Nearer stars are brighter; the glyph ramp in the stylesheet turns intensity into glyphs.
    intensity: math.clamp((p.depth - s.z) / (p.depth - NEAR), 0, 1),
    fg: css.color("--star"),
  };
}

export default defineScene({
  id: "stars",
  params,
  layers: [particles<Star>("stars", { capacity: 2000, active: (p) => p.count, emit: { perStepMax: 64 }, spawn, update, draw })],
});
```

The stylesheet carries everything that depends on the screen: the visible extents, the warp factor that slowly breathes, a slower field on tall screens, and a frozen one under reduced motion. `@property` gives `--warp` and the extents a type, which makes `--warp` animatable and lets the program read it.

```css doctest:file=stars/src/style.css
@property --warp { syntax: "<number>"; inherits: true; initial-value: 1; }
@property --half-width { syntax: "<length>"; inherits: true; initial-value: 0px; }
@property --half-height { syntax: "<length>"; inherits: true; initial-value: 0px; }

:root {
  --star: var(--param-color);
  --half-width: 50vw;
  --half-height: 50vh;
}

#stars {
  --glyph-ramp: " .:-=+*#%@";
  animation: breathe 16s ease-in-out infinite alternate;
}

@keyframes breathe {
  from { --warp: 0.85; }
  to   { --warp: 1.25; }
}

@media (orientation: portrait) {
  #stars { --warp: 0.8; animation: none; }
}

@media (prefers-reduced-motion: reduce) {
  #stars { --warp: 0; animation: none; }
}
```

```powershell doctest:run
asciiwall build stars
```

```text doctest:output
built `stars` into stars\out/scene.json
```

```powershell doctest:run
asciiwall build stars --check
```

```text doctest:output
stars\out matches a fresh build of `stars`
```

Golden cases pin the frames. Each case names a viewport, the scene ticks to record (the clock runs at 60 ticks per second), and optional seed, parameters, pointer track and `reduced_motion`. A viewport maps to a grid of 8 x 12 pixel cells at 100 percent scale.

```json doctest:file=stars/tests/scene.tests.json
{
  "schema": 1,
  "cases": [
    { "name": "landscape", "viewport": { "width": 640, "height": 360, "dpr": 1 }, "ticks": [0, 60] },
    { "name": "portrait", "viewport": { "width": 360, "height": 640, "dpr": 1 }, "ticks": [60] },
    { "name": "reduced-motion", "viewport": { "width": 640, "height": 360, "dpr": 1 }, "ticks": [0, 60], "reduced_motion": true }
  ]
}
```

```powershell doctest:run
asciiwall scene test stars --update
asciiwall scene test stars
```

```text doctest:output
stars: 3 cases passed
```

Now the package directory. The two images are real engine renders of the shipped starfield example, which keeps the package valid without a graphics tool. Copy them and the licence text from a checkout of the repository.

```text doctest:copy
examples/scenes/starfield-ts/package/fallback.png => stars/package/fallback.png
examples/scenes/starfield-ts/package/previews/still.png => stars/package/previews/still.png
examples/scenes/starfield-ts/package/licenses/mit.txt => stars/package/licenses/mit.txt
```

```json doctest:file=stars/package/manifest.source.json
{
  "format": "asciiwall",
  "format_version": "1.0",
  "id": "org.example.stars",
  "version": "1.0.0",
  "name": "Stars",
  "summary": "A small starfield written in TypeScript and CSS.",
  "authors": [{ "name": "Example Author" }],
  "license": "MIT",
  "license_files": ["licenses/mit.txt"],
  "engine": { "min_version": "0.1.0", "features_required": ["scene-v1"] },
  "settings": {},
  "capabilities": { "required": [], "optional": [] },
  "tags": ["procedural", "starfield"],
  "preview": { "path": "previews/still.png" },
  "fallback": { "kind": "image", "path": "fallback.png" }
}
```

Pack, validate, and import into a private library directory. `--data-root` keeps the walkthrough away from your real library; without it the package is installed into your own library, inactive until you apply it.

```powershell doctest:run
asciiwall package pack stars --output stars.asciiwall
```

```text doctest:output
packed org.example.stars 1.0.0 (4 assets
```

```powershell doctest:run
asciiwall package validate stars.asciiwall
```

```text doctest:output
valid: org.example.stars 1.0.0 (4 assets)
```

```powershell doctest:run
asciiwall --data-root library package import stars.asciiwall
```

```text doctest:output
installed org.example.stars 1.0.0 (not applied)
```

```powershell doctest:run
asciiwall --data-root library library list
```

```text doctest:output
org.example.stars 1.0.0
```

The package holds the compiled scene, two images and a licence: four assets, and no source. A clean rebuild reproduces the packed scene byte for byte, which is the check a library reviewer runs:

```powershell doctest:run
asciiwall build stars --check --reproduce stars.asciiwall
```

```text doctest:output
reproduced: the scene.json packed in stars.asciiwall matches a clean build of `stars` byte for byte
```

Change one constant in the source and the same check fails with exit 3, naming the first difference:

```text doctest:edit=stars/src/scene.ts
from: const NEAR = 0.1;
to: const NEAR = 0.2;
```

```powershell doctest:run
asciiwall build stars --check --reproduce stars.asciiwall # exit=3
```

```text doctest:output
not reproducible: the scene.json packed in stars.asciiwall differs from a clean build of `stars`
```

With `--json` the failure is `build.reproduce-mismatch` and `result.first_difference` is the first differing JSON pointer.

## See also

- [TypeScript and CSS scene authoring](ts-css-authoring.md): the design, the instruction set, and the security analysis.
- [Scene schema, scene 1.4](../package/scene-schema.md#scene-14-compiled-program-sections-sdk-001): the compiled format.
- [Command reference](../cli/command-reference.md#implemented-init-build-dev-and-scene-test-behavior-sdk-009): every flag and exit code.
- [Plugin and shader policy](../security/plugin-and-shader-policy.md#verified-scene-programs-sdk-013): why compiled programs are data.
- The SDK package README in `sdk/asciiwall-sdk/README.md`, generated from the compiler's registry.
