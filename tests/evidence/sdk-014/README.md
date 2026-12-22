# SDK-014 evidence: TypeScript + CSS authoring, end to end (Windows)

Receipts written by `apps/cli/tests/sdk_e2e.rs` (release build, Windows 11 build 10.0.26300, rustc 1.100.0, synthetic
test-cell fonts only; the environment block of each receipt records the OS build, toolchain, binary SHA-256 and glyph
table fingerprint). Regenerate with:

```
$env:ASCIIWALL_EVIDENCE_DIR = "tests/evidence/sdk-014"
cargo test --release -p asciiwall-cli --test sdk_e2e
```

| Receipt | Content |
| --- | --- |
| `creator-flow.json` | Fresh temp dirs through the real binary: `init`, author edits, `build` twice (byte-identical, `--check`), `scene test` (`--update` then exact), `package pack`, `validate`, `import` (inactive, no `.ts`/`.css`/`.map.json` installed), headless play of the installed scene at 1920x1080 and 1080x1920 for 600 steps twice (identical frames), `package export`, re-import into a second data root, `library remove`. |
| `examples.json` | `starfield-ts`, `responsive-rings`, `clock-overlay`: determinism at both orientations, reduced motion stands still, pointer consent (activation refused without the capability, reacts with it), and the 3840x2160 (200% pixel ratio, 240x90 grid) activation, step and render cost inside the 512 MiB scene budget. |

Other SDK-014 checks live in the test suites and run on every `cargo test`:

- Malicious `scene.json` rejected at import with typed `import.scene` / `import.program` errors and an unchanged library:
  `cargo test -p ascii-package --test program_packages` (smuggled `script`/`js`/`wgsl`/`command`/source-text fields,
  type-confused and out-of-range documents, a hand-tampered program, an over-budget program, TypeScript/CSS/source-map
  entries, a program that hides its pointer dependency is refused by capability inference before activation).
- SEC-007 boundary and scene 1.4 negative vectors: `cargo test -p ascii-package` and `-p ascii-program`.
- Fuzz oracles as stable sweeps: `cargo test -p ascii-author|ascii-package|ascii-program --test fuzz_sweeps`.
- Examples' goldens and `build --check`: `cargo test -p asciiwall-cli --test author_cli`.

## Not run here (documented, not claimed)

- Activation of the three examples on the real desktop at 1920x1080 and 1080x1920 and a hot-reload run of `asciiwall dev`
  need a person at a Windows desktop (SDK-009, #627). The daemon (`apps/daemon`) is not on main yet, so headless play with
  the engine's `ScenePlayer` (the renderer the wallpaper host uses) stands in for daemon/IPC playback.
- The 30-minute libFuzzer campaigns of SDK-012 (#630) need a nightly newer than the installed 1.99.
