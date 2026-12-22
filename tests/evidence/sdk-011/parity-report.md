# SDK-011 starfield parity report

The TypeScript + CSS port (`examples/scenes/starfield-ts`) against the built-in `starfield` scene (SCN-003), produced by `crates/ascii-author/tests/examples.rs`. The raw receipts are in [`parity-receipts.json`](parity-receipts.json).

## Environment

- Machine: 13th Gen Intel Core i7-13650HX, 20 logical processors, 15.7 GiB RAM.
- OS: Windows 11 Home Single Language 10.0.26300.10251 x64.
- Toolchain: rustc 1.100.0 (0ef1bc386 2026-11-09) x86_64-pc-windows-msvc, LLVM 23.1.5; cargo 1.100.0.
- Type check: TypeScript 7.0.2 on Node v24.16.0 (tsc --noEmit check).
- Command: `cargo test --release -p ascii-author --test examples -- --nocapture --test-threads=1`, run on 2026-12-21.
- Load: The machine was shared with other parallel builds during the run; port and built-in frames were measured alternately so both saw the same load.

## Method

- Both scenes play in `ascii_scene::ScenePlayer` with the repository's synthetic test font (`examples/scenes/test-cells.ttf`) and the default ramp `" .:-=+*#%@"`, at the same parameters: 2000 stars, speed 0.5, depth 20. The scene player caps built-in layers at 2,000 particles, so parity runs at that count.
- Each of 32 seeds renders frames at ticks 120 and 300 (2 s and 5 s of the 60 Hz scene clock). Seeds are fixed, so the comparison is deterministic.
- Density: the share of lit cells in each of the nine screen regions (3 x 3), summed over all frames. The worst relative difference must be at most 5 %.
- Brightness: the histogram of glyphs over lit cells. The total-variation distance (half the L1 distance between the normalised histograms) must be at most 0.03. Both scenes quantise brightness the same way (`floor(nearness * 9)` over the ten-glyph ramp), so the remaining distance is sampling noise plus the port's breathing warp (85 % to 125 % of the speed).
- Isotropy: the grid fills each viewport with equal horizontal and vertical pixel scales (asserted below 1 %), and the pixel-space second moments of lit cells inside the centred circle that fits the screen must balance: `|E[dx^2] / E[dy^2] - 1|` at most 5 %. `responsive-rings` passes the same check, so program layers are not stretched at any aspect ratio.
- Cost: step plus render of a 341 x 192 grid over a 3840 x 2160 viewport (65,472 cells, the engine's grid ceiling is 65,536), the median of 300 frames after 90 warm-up steps, port and built-in measured alternately frame by frame. The comparison runs at the ambient (500 stars) and warp (2,000 stars) presets; the port alone also runs its full 20,000-star pool.

## Parity results

| Viewport | Grid | Worst ninth difference | Histogram distance | Lit cells (port / built-in) | Port anisotropy | Built-in anisotropy |
| --- | --- | --- | --- | --- | --- | --- |
| 1920x1080 | 240x90 | 3.40 % | 0.0114 | 0.9962 | 0.80 % | 0.01 % |
| 3440x1440 | 430x120 | 3.14 % | 0.0112 | 0.9960 | 0.60 % | 1.22 % |
| 1080x1920 | 135x160 | 2.71 % | 0.0119 | 0.9901 | 0.80 % | 1.01 % |

All three viewports pass every threshold.

## Cost at 3840x2160

| Case | Stars | Speed | Depth | Port ms | Built-in ms | Ratio |
| --- | --- | --- | --- | --- | --- | --- |
| ambient | 500 | 0.5 | 20.0 | 0.54 | 0.35 | 1.55 |
| warp | 2000 | 3.0 | 50.0 | 1.08 | 0.37 | 2.94 |
| port-max | 20000 | 10.0 | 100.0 | 7.47 | not compared | not compared |

- Program budget: the verified per-frame bound of the port's programs is 6,165,056 work units against the 33,554,432 limit, and 1,066,972 bytes of program memory against 4,194,304. Both are checked at import, so the full 20,000-star pool fits the runtime budget at any grid.
- The port stays within 3x of the built-in at both compared presets. At the warp preset the margin is small (about 2.9x): the built-in is native code, while the port runs 72 verified interpreter ops per star per frame (41 update, 31 draw). The debug-build test only reports times; the 3x assertion runs in release builds.

## PNG review

`asciiwall scene test examples/scenes/starfield-ts --png DIR --font C:\Windows\Fonts\consola.ttf` wrote the 1920x1080, 3440x1440 and 1080x1920 cases at ticks 0 and 120. They were reviewed: the stars are single round glyphs and fill each screen evenly, with no stretch on the ultrawide or portrait viewports. The same review covered `responsive-rings` (circular rings at all three viewports) and `clock-overlay` (the card stays in the lower left on landscape and ultrawide and centres with a stacked layout on portrait).
