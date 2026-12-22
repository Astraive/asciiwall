# Scene program review checklist

For reviewers of scenes written in TypeScript and CSS: library curators, release reviewers and security reviewers. It explains why a compiled scene is data rather than code, which tests and fuzz runs back that claim, and what a human still has to check. Authors should read the [creator guide](../engine/authoring-guide.md); the design is in [TypeScript and CSS scene authoring](../engine/ts-css-authoring.md), and the policy paragraph is in the [plugin and shader policy](plugin-and-shader-policy.md#verified-scene-programs-sdk-013).

The commands on this page run in CI against a copy of the shipped `starfield-ts` example (`apps/cli/tests/authoring_docs.rs`), the same way the creator guide does.

## Why a compiled scene is data

A package never contains TypeScript, CSS, JavaScript, WebAssembly, native code or WGSL (SEC-007). A scene 1.4 package contains a JSON document of the same closed kind as every earlier scene, with three more sections:

1. **`style`**: tables of typed values, selectors resolved to node ids, conditions and keyframes. There is no CSS text and no expression string; every value is a tagged number, keyword, colour or reference.
2. **`params`**: the declared parameters with bounds.
3. **`programs`**: arrays of operations. Each operation is a mnemonic from a closed list defined in engine Rust, with integer operands: register and constant indices, and names that must match a declared parameter, custom property or state field.

The argument that such a program cannot do more than draw:

- **The instruction set is closed and owned by the engine.** A package selects and parameterises operations; it cannot add one. No operation does I/O, reads a clock, asks the operating system anything, allocates, calls out to the host, or addresses memory.
- **Every program is total and bounded.** Control flow is structured, with constant trip counts and no recursion or indirect jumps. Arithmetic is fixed point, saturating and defined for every input, so a verified program has no error path. The worst-case cost is computed exactly before activation and must be at most 8,192 work units per invocation, and the whole scene must fit the frame, activation and memory budgets before anything is allocated.
- **Inputs and outputs are narrow.** Inputs are the cell, the scene time, the declared parameters, computed style values and, only with a declared capability and the user's consent, the pointer. Outputs are cells and particle state on the user's own screen.
- **The verifier is the boundary, not the compiler.** The engine verifies every program at import and again at activation and executes only a verified program, so a hand-written `scene.json` gains nothing over a compiled one, and a compiler bug cannot widen what a program may do.
- **Nothing is interpreted from strings.** No field is evaluated as code, and the SEC-007 smuggled-name tests cover the new sections.

In expressive power a program is a fixed-size arithmetic circuit over engine operations, the same class as a finite built-in scene graph. It is not the future WebAssembly extension ABI, which remains a separate, undecided design.

## Evidence

| Claim | Evidence |
| --- | --- |
| Each verifier rule rejects its fixture | `crates/ascii-program/tests/verifier.rs` |
| The canonical decoder rejects malformed and out-of-range documents | `crates/ascii-program/tests/decode.rs` |
| Verified programs never panic, never exceed their static cost and replay byte for byte | `crates/ascii-program/tests/vm_determinism.rs` |
| The 1.4 schema differs from 1.3 only by the new sections and kinds | `crates/ascii-package/tests/scene_extensions_v3.rs` |
| Packages carry no executable payloads, including the new node kinds | `crates/ascii-package/tests/security_boundary.rs`, `crates/ascii-package/tests/executable_policy.rs` |
| A tampered program, an over-budget program and shipped sources are all rejected at import and the library is unchanged | `crates/ascii-package/tests/program_packages.rs` |
| Scenes activate, render within budget, and cancel cleanly | `crates/ascii-scene/tests/program_scenes.rs` |
| The compiler front ends do not panic or hang, and everything they build verifies | `crates/ascii-author/tests/fuzz_sweeps.rs`, `crates/ascii-author/tests/ts_subset.rs`, `crates/ascii-author/tests/css_frontend.rs`, `crates/ascii-author/tests/codegen.rs` |
| Arbitrary bytes through scene validation, the verifier and the VM | `crates/ascii-package/tests/fuzz_sweeps.rs`, `crates/ascii-program/tests/fuzz_sweeps.rs`, and the cargo-fuzz targets in `fuzz/` |
| The CLI end to end: build, goldens, pack, import, reproduce | `apps/cli/tests/author_cli.rs` |
| The shipped examples build to their committed output and match the built-in starfield | `crates/ascii-author/tests/examples.rs`, `tests/evidence/sdk-011/parity-report.md` |

The fuzz targets run as stable sweeps on every `cargo test` and as libFuzzer targets where a nightly toolchain is available; the [design document](../engine/ts-css-authoring.md#fuzzing) lists the oracles. The libFuzzer runs are not part of the Windows test run, so treat the sweeps as the standing evidence and say so when citing it.

## The review

Work through these in order. Each command runs from the directory that holds the submission. The example below is the starfield; the sandbox copy has a project file, the two source files and the package directory.

```text doctest:copy
examples/scenes/starfield-ts/asciiwall.scene.json => star/asciiwall.scene.json
examples/scenes/starfield-ts/src/scene.ts => star/src/scene.ts
examples/scenes/starfield-ts/src/style.css => star/src/style.css
examples/scenes/starfield-ts/package/manifest.source.json => star/package/manifest.source.json
examples/scenes/starfield-ts/package/fallback.png => star/package/fallback.png
examples/scenes/starfield-ts/package/previews/still.png => star/package/previews/still.png
examples/scenes/starfield-ts/package/licenses/mit.txt => star/package/licenses/mit.txt
```

### 1. The submission is sources plus a manifest

- [ ] The submission directory holds `src/scene.ts`, `src/style.css`, the project file `asciiwall.scene.json`, and a package directory with `manifest.source.json`, the licence files, the preview and the fallback image.
- [ ] It does not hold a finished `manifest.json`, any other script, or any binary that is not an image or a font you can name a licence for.
- [ ] `src/` is small enough to read. A scene that needs thousands of lines of TypeScript for a wallpaper deserves a question.

### 2. The sources build with the pinned compiler

The compiler rejects everything outside the subset, so a build that succeeds is the proof that the sources contain no globals, I/O, dynamic code, unbounded loops or recursion. Reading the TypeScript is for judging the art, not for hunting escapes.

```powershell doctest:run
asciiwall build star
```

```text doctest:output
built `starfield-ts` into star\out/scene.json
```

- [ ] The build succeeds with no warnings, using the CLI version the library pins.
- [ ] Look at the program budget: every `static_cost` must be well under its `limit` of 8,192, and `reference_fits` must be true.

```powershell doctest:run
asciiwall --json build star --check
```

```text doctest:output
"capabilities":["pointer"]
```

```text doctest:output
"limit":8192
```

### 3. The capabilities match the story

- [ ] `capabilities` lists `pointer` only if the wallpaper's description says it reacts to the pointer. The packer copies the declaration into the manifest as an optional capability, and without user consent the pointer reads as zero. A scene that reads the pointer without a reason is a privacy finding.
- [ ] `features` is `["scene-program-v1"]` and nothing else unexpected.

### 4. The archive is what the sources produce

Pack the submission, then reproduce it: a clean rebuild of the sources must equal the submitted `scene.json` byte for byte. This is what lets a reviewer read `src/` instead of compiled operations.

```powershell doctest:run
asciiwall package pack star --output star.asciiwall
asciiwall package validate star.asciiwall
asciiwall build star --check --reproduce star.asciiwall
```

```text doctest:output
reproduced: the scene.json packed in star.asciiwall matches a clean build of `starfield-ts` byte for byte
```

- [ ] `package validate` passes. It runs the schema, the verifier and the import budget preflight, so a program the engine would reject is rejected here too.
- [ ] `--reproduce` reports `reproduced`. A mismatch (exit 3, `build.reproduce-mismatch` in `--json`) names the first differing JSON pointer, and the first one outside the `authoring` provenance block. Do not merge a submission that does not reproduce.

A source edit of one byte changes the result, so the check cannot pass by accident:

```text doctest:edit=star/src/scene.ts
from: const NEAR = 0.1;
to: const NEAR = 0.2;
```

```powershell doctest:run
asciiwall build star --check --reproduce star.asciiwall # exit=3
```

```text doctest:output
not reproducible: the scene.json packed in star.asciiwall differs from a clean build of `starfield-ts`
```

With `--json` the failure is `build.reproduce-mismatch`, with the first differing JSON pointer as `result.first_difference`.

### 5. No source ships

The package must never carry TypeScript, CSS or a source map, under any name. Packing refuses them, and import refuses an archive that has them. To see the refusal, add a script to the package directory:

```text doctest:file=star/package/helper.ts
export const x = 1;
```

```powershell doctest:run
asciiwall package pack star --output star-with-source.asciiwall # exit=3
```

```text doctest:output
helper.ts: a TypeScript source is a build input and is never packaged
```

- [ ] The archive you are about to publish is the one `package pack` wrote from the clean directory, and `asciiwall package inspect <archive>` lists no `.ts`, `.css`, `.map.json` or `src/` entry.

### 6. Content and rights, which no tool can decide

- [ ] The wallpaper is original, or its licence allows redistribution, and the manifest says so.
- [ ] The preview and fallback images are engine renders of this scene, not borrowed art.
- [ ] The name and summary describe what the scene does.
- [ ] The project's golden frames are included and `asciiwall scene test` passes with the same CLI.

## Red flags

Stop the review and ask the author, or escalate, if you see:

- an `SDK-IR001` anywhere in the author's logs (a compiler bug, not their mistake: report it);
- a package whose `scene.json` does not reproduce from its sources;
- an archive entry ending `.ts`, `.css` or `.map.json`, or an entry that is JSON with `"format": "asciiwall-scene-map"`;
- a `scene.json` that was edited after the build (`package validate` of an archive does not tell you; `--reproduce` does);
- a scene whose programs sit at the budget limits with no reason, since the wallpaper host will step quality down on low-end machines;
- a pointer capability with no stated use.
