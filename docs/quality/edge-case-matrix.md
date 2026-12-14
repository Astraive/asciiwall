# Edge-case and failure-mode matrix

## Status

This matrix defines **120 proposed scenarios** and expected outcomes; those proposals are not themselves a record of tests already executed. The QA-101 scenario results and run records below apply only to their explicitly listed scenarios. P0 blocks a release claiming support for the affected capability/host; P1 requires a pass or an explicit accepted limitation. Unsupported capabilities are tested for safe fallback rather than fabricated parity.

## Input and conversion

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-001 | P0 | Zero dimensions or overflowed grid | Reject before allocation; checked products |
| EC-002 | P1 | Image smaller than requested grid | Resample consistently; do not read past source |
| EC-003 | P1 | Extreme portrait/wide image | Fit/crop without accidental aspect distortion |
| EC-004 | P1 | EXIF rotated image | Apply orientation once before grid derivation |
| EC-005 | P1 | Transparent colored edges | Composite correctly; no dark alpha halo |
| EC-006 | P1 | Unsupported HDR/profile | Explain conversion limitation; no silent wrong pixel format |
| EC-007 | P1 | All-black/all-white/flat image | Stable density mapping; no divide-by-zero normalization |
| EC-008 | P0 | Odd row stride and padded data | Honor stride and buffer extent |
| EC-009 | P0 | Malformed/truncated image | Worker failure with safe UI error |
| EC-010 | P0 | Small compressed image with huge dimensions | Reject against pixel/byte budget before full allocation |

### QA-101 scenario coverage (EC-001–EC-005)

`crates/ascii-convert/tests/qa_101_input_conversion.rs` defines deterministic consumer-boundary regressions using the rights-cleared generated synthetic font and in-memory pixel fixtures.

| ID | Scenario regression status |
|---|---|
| EC-001 | Zero-width and zero-height rasters are passed through the converter with a zero frame/raster/work budget and must return `EmptyDimensions` with zero observed thread-local allocation requests. An empty-backed `u32::MAX × u32::MAX` raster with `u32::MAX` columns must return `SizeOverflow`, ahead of the zero frame-byte budget and malformed backing extent, also with zero allocation requests. A fully backed 129-byte padded 1×2 view with a 64-byte raster budget must return `BudgetExceeded(RasterBytes)` during sampling preflight, with no normalized-raster or output-cell allocation request. |
| EC-002 | A source containing exactly two bytes (2×1, stride 2) is converted into four output cells through the bounded converter; the exact output glyph slots and four box-sampled luminances are asserted, and repeated conversion must match. |
| EC-003 | Extreme 1×16 and 16×1 rasters with center markers are converted through both `Contain` and `Cover`. Converted patch samples and selected glyphs are asserted before checking metadata: contain retains the tiny marker area, while the aspect-preserving crop samples its complete centered marker. |
| EC-004 | The public decoder→converter regression is present and passed at exact QA-101 head `22c3d0cd69b82d045d9541382c6d6bb67d6bdd72`: rights-cleared baseline JPEG (`90f84b4bf806830d877894c41bc6ab5b0688565237094060abeca4b2fdee4982`) and EXIF-6 JPEG (`5bc7485e75366ad9e771708914faa9f59a81a27865268d2f1c64fe9d6a997f08`) fixture hashes, oriented 3×4 decoder samples, and `convert_density_detailed` geometry/grid/patch-luminance assertions are verified. Portable repo-quality/Ubuntu/macOS/Windows CI (`44918439177`) and security CI (`44918439199`) passed. This is automated regression coverage only: the authenticated acceptance receipt and reviewer-linked/native/manual evidence are absent; required host/session/GPU/permission/result metadata remain incomplete, and hard prerequisite QA-004 #35 remains incomplete. No user-visible app feature or ticket acceptance is claimed. |
| EC-005 | Two 2×1 RGBA fixtures vary fully transparent hidden RGB between saturated blue and magenta beside the same opaque yellow pixel. Both actual converter outputs must match the same expected composited luminance, select the background glyph, and be identical. |

Fixtures are generated from test constants and rights-cleared synthetic-font/JPEG fixtures; no personal or proprietary media is used. The passing EC-004 path is automated decoder→converter coverage only, not a user-visible application feature, native/manual result, or QA-101 acceptance. The hosted QA-101 workflow runs this exact test target on Ubuntu, macOS, and Windows and uploads its test output, source-tree/test-binary/fixture hashes, CI environment and permission details, result, issue/date, and evidence path via the QA-004 recorder pinned at `27a81685878ca8b7fd47e13148384824bbfb7bea`. Each record is automated CI evidence, not authenticated acceptance or independent human review; native/product acceptance and independent review remain absent, and QA-004 #35 remains a hard prerequisite.

Raster fixture hashes use SHA-256 over the domain tag `QA-101 raster fixture v1\0`, UTF-8 format name plus NUL, little-endian `u32` width and height, little-endian `u64` row stride, and exact pixel bytes. The font fixture hash covers the generated SFNT bytes; its rights-cleared generator is `crates/ascii-convert/tests/support/synthetic_font.rs`.

`ascii-core::Budget` is an immutable ceiling, not a reservation ledger. EC-001 therefore observes the zero-budget error-precedence sentinel together with scoped allocation-request counts; no separate reservation counter is claimed.

### Initial QA-101 execution record (2026-11-16)

- QA worktree branch: `test/qa-101-input-scenarios`; the worktree was fast-forwarded from `2013e4781ee6023b0302c6f96dd3eb00582b981f` to exact CNV-001 source head `63e145e228b9ec335294e4ea7961ae04af9a0e57` (`origin/feat/cnv-001-density-matching`). Source tree SHA-1: `aae6fed9ac5d2e1b9c65209a9f2f60a3d7101c09`.
- QA test source SHA-256: `1b40a0fa11c534a1bef48945c36305e4898044500b319adfef3ce2ea9348fbf5`; generated test executable SHA-256: `63816cac18eb072a06fa7fc7a4154deff8e1cf8da73c39f55baf9a375c07cd58`; synthetic-font generator source SHA-256: `8a0b3b4e8ee150d6d16b084e51200525112ed6424855afa652a55ed3274176c8`.
- Host: Microsoft Windows 11 Home Single Language, version `10.0.26300`, build `26300`, x64; Rust host `x86_64-pc-windows-msvc`, `rustc 1.100.0 (0ef1bc386 2026-11-09)`, LLVM `23.1.5`, `cargo 1.100.0 (3acc79c0c 2026-11-05)`. The process was not elevated. Intel UHD Graphics driver `32.0.101.7026` and NVIDIA GeForce RTX 3050 6GB Laptop GPU driver `32.0.15.9597` were detected but not used; these CPU-only tests required no GPU, media permission, or network access.
- To isolate this worktree from QA-102, Cargo used external temporary directories `CARGO_HOME='../.qa101-cargo-home'` and `CARGO_TARGET_DIR='../.qa101-target'`; both were removed after validation.
- Final commands and results:
  - `CARGO_HOME='../.qa101-cargo-home' CARGO_TARGET_DIR='../.qa101-target' cargo test -p ascii-convert --test qa_101_input_conversion -- --nocapture` — PASS, 4 passed, 0 failed.
  - `CARGO_HOME='../.qa101-cargo-home' CARGO_TARGET_DIR='../.qa101-target' cargo test --workspace` — PASS, 89 passed across 9 test suites; 0 failed.
  - `CARGO_HOME='../.qa101-cargo-home' CARGO_TARGET_DIR='../.qa101-target' cargo fmt --all -- --check` — PASS. `cargo fmt --all` was applied to the QA test after the initial formatting check identified only that file.
  - `CARGO_HOME='../.qa101-cargo-home' CARGO_TARGET_DIR='../.qa101-target' cargo clippy --workspace --all-targets --all-features -- -D warnings` — PASS.
- Fixture SHA-256 values from the targeted run: generated SFNT font `c90ae34f722cdf8d9bc9ee9242fe6c54961bf1e123a999f59290e433666dbef3`; EC-001 zero-width `61d699a07234f8214a7b6fd1b33e9f352977c31e133d7ad26936474865c5b7ff`, zero-height `b37b98fe7572258ff576cb5fe52abf78a05eaea1abc3f8111c7ee55ff8788fd7`, overflow-grid `513dd1e971e3288a72cf580135a280a217787af71550779edc75fde992cd0a93`, and over-budget readable extent `390696c0cd30faad3bb1751ad6b06a3b6b7053af04d11b4c61f50c0f28845625`; EC-002 two-byte raster `f6ff3aa216383ebdb021c0c35f01b75ff36348b152f31ca3826409d2489ce15e`; EC-003 1×16 portrait `b564143e1c36569aa60a0b4e80fa42cb3e19b71e0cd20ff1d99b1ee88960e42e` and 16×1 wide `cca553452c99d51f03ea2d71ec5608e8ee2bb71f02c9250ff0c6ee08e2360e12`; EC-005 transparent-blue hidden RGB `5cccea941c6412ca123e6499ac0abd0f775b48f01cee6c781a9323ac96ad96b8` and transparent-magenta hidden RGB `e1f070235015d08caaa1066a205bb40466c90bef81432818de61efc7b5b87ac3`.
- During fixture development, the original 128×1 `Cover` candidate returned `Core(SizeOverflow)`; no converted output or pass is claimed for that geometry. The committed EC-003 fixture therefore uses 1×16 and 16×1 (16:1 source aspect ratios) and asserts actual `Contain`/`Cover` converted samples and glyphs for both.
- EC-004 remains not run: the checked-out workspace has only `ascii-core` and `ascii-convert` members and no `ascii-media` decoder-to-converter callsite. No EXIF fixture or decoder result is copied or fabricated.

### Historical post-sync validation (2026-11-16)

The following checks ran after rebasing the QA branch onto CNV-001 head `3faa42f40d673bbc44b86f8a79e214252947f899`, at QA commit `02f3221aea53735f6e9df0c5adbbaa50c90002dd` (tested source tree SHA-1 `f83842a75c853ec453661fe9b6f802c27d84f0e2`). The QA scenario fixtures and test source remain those hashed above.

- `CARGO_HOME='../.qa101-cargo-home' CARGO_TARGET_DIR='../.qa101-target' cargo test --locked -p ascii-convert --test qa_101_input_conversion` — PASS, 4 tests.
- `CARGO_HOME='../.qa101-cargo-home' CARGO_TARGET_DIR='../.qa101-target' cargo test --locked --workspace` — PASS, 90 tests across 9 suites.
- `CARGO_HOME='../.qa101-cargo-home' CARGO_TARGET_DIR='../.qa101-target' cargo fmt --all -- --check` — PASS.
- `CARGO_HOME='../.qa101-cargo-home' CARGO_TARGET_DIR='../.qa101-target' cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` — PASS.

The initial targeted run with the default Cargo home stopped before test execution because Cargo could not create its registry-cache directory (Windows OS error 183); the isolated-cache run above passed. EC-004 remains not run because no decoder-to-converter callsite exists, QA-004 #35 remains a hard dependency, and no QA-101 acceptance or native result is claimed.

### Historical PR #317 exact-head validation (2026-11-16; base `8fffc12b174de4930dfeb00bffd47d5b865e5791`)

The replacement branch `test/qa-101-input-boundaries-linear-r2` was validated at commit `88ca0b1d492c186fff90d471ca784be9e4cbb838`, based on CNV-001 PR #314 head `8fffc12b174de4930dfeb00bffd47d5b865e5791`. Tested source tree SHA-1: `79969e2d1ae2abe77da73303d0dee15f24adf319`.

- QA test source SHA-256: `1b40a0fa11c534a1bef48945c36305e4898044500b319adfef3ce2ea9348fbf5`; generated test executable SHA-256: `bdb8c249b749adefff97cea0ada7631367ea4aa943cb159ce4a7bd72dca822bb`.
- Host: Microsoft Windows 11 Home Single Language, version `10.0.26300`, build `26300`, x64; Rust host `x86_64-pc-windows-msvc`, `rustc 1.100.0 (0ef1bc386 2026-11-09)`, LLVM `23.1.5`, `cargo 1.100.0 (3acc79c0c 2026-11-05)`. CPU-only tests; no GPU, media permission, or network access was required.
- Cargo used isolated external home and target directories to prevent cross-worktree artifact collisions.
- Exact-head commands and results:
  - `cargo test -p ascii-convert --test qa_101_input_conversion -- --nocapture` — PASS, 4 passed, 0 failed.
  - `cargo test --workspace` — PASS, 148 tests across 14 suites; 0 failed.
  - `cargo fmt --all -- --check` — PASS.
  - `cargo clippy --workspace --all-targets --all-features -- -D warnings` — PASS.
- The focused run printed the same deterministic synthetic-font and EC-001–003/005 fixture SHA-256 values recorded in the initial execution record above.
- EC-004 remains not run because no decoder-to-converter callsite exists. QA-004 #35 remains a hard dependency. Independent exact-head re-review and reviewer-linked scenario receipts are pending; no QA-101 acceptance or native result is claimed.

### Historical QA-101 execution record on superseded base (2026-11-20)

This record describes tests run on the superseded b78920f-based revision only. It is not verification of the current replacement based on `7bb0a7bebe39c214ce0b3e7b221c8d2152ce35bd`; replacement-head tests, CI, and review are pending.

Only the two QA-101 commits from PR #317 were replayed onto exact CNV-001 PR #314 base head `b78920f82ff496e2ee9bd9b5ea454d906a003fa0`; no old-base CNV-001 commits were replayed. The scenario source was tested at commit `5a45755a19810361ded3e6716edbca005e72fcda` (source tree SHA-1 `e254448f45484f158d79d2f5b184cf21179cddf2`).

- QA test source SHA-256: `9126bf0bff28e86b893bcba744ca333bd46f6d0bd1debfe70c3a921a5de465ea`; generated focused-test executable SHA-256: `2dbc80c72026af66625c31417fc6c69b4f4e9f4502682c708dae69553297ecb3`; synthetic-font generator source SHA-256: `8a0b3b4e8ee150d6d16b084e51200525112ed6424855afa652a55ed3274176c8`.
- Host: Microsoft Windows 11 Home Single Language, version `10.0.26300`, build `26300`, x64; process not elevated. Rust host `x86_64-pc-windows-msvc`, `rustc 1.100.0 (0ef1bc386 2026-11-09)`, LLVM `23.1.5`, `cargo 1.100.0 (3acc79c0c 2026-11-05)`. Intel UHD Graphics driver `32.0.101.7026` and NVIDIA GeForce RTX 3050 6GB Laptop GPU driver `32.0.16.2124` were detected but not used. The scenario tests were CPU-only and required no media, desktop, or GPU permissions; Cargo downloaded locked crates from crates.io for the initial build.
- Exact commands and results on the recorded scenario source:
  - `cargo test --locked -p ascii-convert --test qa_101_input_conversion -- --nocapture` — PASS, 4 passed, 0 failed; this is the actual EC-001–003/005 scenario smoke.
  - `cargo test --locked --workspace` — PASS, 153 tests across 14 suites; 0 failed.
  - `cargo fmt --all -- --check` — PASS.
  - `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` — PASS.
- `git diff --check` — PASS (worktree diff and rebased PR diff).
- Fixture SHA-256 values printed by the focused run: synthetic SFNT font `c90ae34f722cdf8d9bc9ee9242fe6c54961bf1e123a999f59290e433666dbef3`; EC-001 zero-width `61d699a07234f8214a7b6fd1b33e9f352977c31e133d7ad26936474865c5b7ff`, zero-height `b37b98fe7572258ff576cb5fe52abf78a05eaea1abc3f8111c7ee55ff8788fd7`, overflow-grid `513dd1e971e3288a72cf580135a280a217787af71550779edc75fde992cd0a93`, and over-budget readable extent `390696c0cd30faad3bb1751ad6b06a3b6b7053af04d11b4c61f50c0f28845625`; EC-002 two-byte raster `f6ff3aa216383ebdb021c0c35f01b75ff36348b152f31ca3826409d2489ce15e`; EC-003 1×16 portrait `b564143e1c36569aa60a0b4e80fa42cb3e19b71e0cd20ff1d99b1ee88960e42e` and 16×1 wide `cca553452c99d51f03ea2d71ec5608e8ee2bb71f02c9250ff0c6ee08e2360e12`; EC-005 transparent-blue `5cccea941c6412ca123e6499ac0abd0f775b48f01cee6c781a9323ac96ad96b8` and transparent-magenta `e1f070235015d08caaa1066a205bb40466c90bef81432818de61efc7b5b87ac3`.
- Conversion-settings SHA-256 values: EC-001 zero dimensions `fce8d274b8fc0073dfe52eda6f36ba0e86587278d64bf61bf303463e48554cb7`, overflow grid `f2bbd13ba9665eb27f60c3ef8dc365cbc4a9f35b175489db27b0bf97610e3598`, over-budget readable extent `938c68e4ed337fa83a9ec4eb3f1a2efa253953802dc0460590a99347b7c71dfb`; EC-002 tiny upsample `6297762a43c215fe5b701d9ad865a57649f7263a47f324a80abe2e2673511a3b`; EC-003 Contain `ff6dfafcfc11537143d57f18e1bd228792b120417021249f792d852afcca73e7` and Cover `e3fda346d03f3d66106f65bcb9c6eed94d7689e3d78ab13c50d3f48c62faea62`; EC-005 transparent edge `cf764344b66fce9eb0a1bf7dc2e5bebef7a25c3918e489241050b77b35636732`. The v1 digest covers the actual `ConversionSettings` sizing, glyph-table/frame metadata, foreground/background, and fit/filter/patch values in canonical tagged little-endian form; the transient cancellation token is excluded.
- EC-004 remains NOT RUN. This base includes `ascii-media` decoding and orientation tests, but `ascii-convert` has no decoder-to-converter callsite; no QA-101 EXIF fixture or chain result is claimed. QA-004 #35 remains a hard prerequisite, and the authenticated reviewer-linked QA-004/QA-101 acceptance receipts are still blockers. No native result or QA-101 acceptance is claimed.

### QA-102 portable regression coverage

The EC-006–EC-008 PASS rows below are historical portable CPU/API source/test evidence from revision `1d44523e9365a98bc4d301a53d71d5552eb99dfb`; that revision and its exact-revision run are recorded below. The exact final-head CI subject for that historical evidence update was PR #341's then-live docs-only tip `12ca2f03e4503c968beb1bc2229c2d876722cc3f`. PR #337 executions, including run `44917321240`, are historical and do not prove results for PR #341's verified tip. These results are limited to the named boundaries and are not a QA-004 #35 receipt or authenticated QA-102 acceptance receipt.

#### QA-102 hosted component evidence path

For PR #341, the `Portable core (ubuntu-latest)` job records EC-006, EC-007, EC-008, and EC-010 only after their focused Rust test commands succeed. It uses `scripts/record_qa_102_ci_evidence.py` with the QA-004 `scripts/evidence.py` checked out separately at exact commit `fb20e84ec196c421b954b90985dc2217a35767c6` from still-open PR #310; QA-004 is an explicit unmerged workflow dependency, not part of this branch's history or base. Each JSON record identifies the Actions run/attempt and PR head in `run.json`, source and compiled test-binary SHA-256, and the corresponding fixture hash. EC-006–EC-008 fixtures are inline in the hash-pinned test source; EC-010 hashes the persisted JPEG bytes.

The workflow copies the completed evidence tree into its artifact directory and invokes the pinned recorder's `validate --evidence-root` only after that copy is complete and quiescent, then uploads the artifact. `ci-runner` is an automation identifier required by the record schema, not a human reviewer. These are automated component receipts only: they do not authenticate execution, establish QA-102 acceptance, or claim native/product behavior. EC-009 is explicitly recorded `NOT RUN`; decoder tests do not exercise the missing restricted-worker/UI path. No hosted result is claimed here until an exact-head Actions run has produced and validated the artifact.

| ID | Exercised real interface | Remaining boundary |
|---|---|---|
| EC-006 | **HISTORICAL PASS (portable detailed conversion; source/test revision `1d44523e9365a98bc4d301a53d71d5552eb99dfb`).** PQ HDR-transfer and Rec.2020 wide-gamut metadata return their corresponding typed normalization causes and exact actionable `Display` limitations: `HDR transfer Pq is unsupported; provide SDR input or use an explicitly supported tone-mapping path`; `wide-gamut primaries Rec2020 are unsupported; convert to sRGB with tested color-managed tooling`. No frame is returned. | This does not exercise decoder-extracted metadata or CLI/UI messaging. The convenience `convert_density` API intentionally maps unsupported color to a generic core error. |
| EC-007 | **HISTORICAL PASS (portable density conversion; source/test revision `1d44523e9365a98bc4d301a53d71d5552eb99dfb`).** All-black, all-white, and flat mid-gray Gray8 inputs convert repeatably with exact repeated cells; black selects blank space, white selects ink glyph `A`, descriptors/samples remain finite, gradients are zero, and endpoint luminance is exactly 0/1. | This covers the CPU conversion path only, not native preview/rendering. |
| EC-008 | **HISTORICAL PASS (padded-raster converter and decoder-to-converter smoke; source/test revision `1d44523e9365a98bc4d301a53d71d5552eb99dfb`).** The exact-minimum 3×2 Gray8 view with stride 5 ignores poison padding and converts black/white rows deterministically; a separate odd-width 3×2 synthetic PNG was decoded with `ascii-media::decode_image`, borrowed via `DecodedFrame::view()`, and passed directly to `convert_density_detailed` (decoded RGB stride 9; output 3×2). | Portable CPU/API boundaries only: the still-image decoders return tightly packed output, so decoder-added padding is covered separately by `ascii-media` `decoded_frame::tests::decoder_added_row_padding_is_ignored_by_normalization` (QA-102): a `DecodedFrame` with stride 12 over 3x2 RGB, including padding after the final row, normalizes identically to the tight equivalent for two different poison paddings, and `decoder_stride_shorter_than_a_visible_row_is_rejected` pins the typed refusal. Device-specific stride and the native video worker's real linesize padding remain untested outside the Windows worker suite. |
| EC-009 | **NOT RUN.** The separately named raw-raster backing validation regression verifies that the converter preserves `RasterBackingTooShort`; it is not EC-009 because it does not use malformed encoded input, a restricted worker, or a UI. | The current three-member workspace has no SEC-005 restricted media worker or UIX-001 application UI/safe-error surface. The required malformed/truncated encoded-input → worker failure → safe UI error path is unavailable; no worker/UI pass is claimed. |
| EC-010 | **PASS (source/test revision `1d44523e9365a98bc4d301a53d71d5552eb99dfb`, [Actions run 44921683188](https://github.com/Astraive/asciiwall/actions/runs/44921683188); the then-live docs-only tip `12ca2f03e4503c968beb1bc2229c2d876722cc3f` also passed both decoder tests per OS in [run 44939088264](https://github.com/Astraive/asciiwall/actions/runs/44939088264)).** | Persisted-fixture decoder-budget coverage only; QA-004 #35 receipt integration/archive remains missing, as do EC-009 worker/UI and native/manual evidence. No authenticated QA-102 acceptance is claimed. |

#### EC-010 persisted fixture and replacement-head regression

`crates/ascii-media/tests/fixtures/ec010-oversized-budget.jpg` is 29,300 bytes (SHA-256 `7ea9607205ef59dd2be26c992ced846f679e58501f0462b86abe62c50b59a320`). It is a rights-cleared synthetic image generated in-repository with Pillow 12.2.0: a uniform RGB `(72, 116, 168)` raster from `Image.new("RGB", (1024, 1024), ...)`, encoded as JPEG with quality 75, subsampling 0, `optimize=False`, and `progressive=False`; no external image source was used. The valid JPEG's 1024×1024 RGB output is 3,145,728 bytes, exceeding the test's 1,048,576-byte raster budget, while the compressed fixture remains below 32 KiB.

The public-API regression verifies that exact SHA-256 and requires `ascii_media::decode_image` to return `Error::BudgetExceeded(BudgetKind::RasterBytes)`, not a generic malformed/decode error. On source/test revision `1d44523e9365a98bc4d301a53d71d5552eb99dfb` (the parent of the then-live PR #341 docs-only tip `12ca2f03e4503c968beb1bc2229c2d876722cc3f`), [Actions run 44921683188](https://github.com/Astraive/asciiwall/actions/runs/44921683188) passed `cargo test --locked --package ascii-media` on `ubuntu-latest`, `macos-latest`, and `windows-latest`, including `oversized_jpeg_is_rejected_before_output_allocation` and `oversized_jpeg_fixture_is_rejected_by_public_decoder_with_raster_budget_error`. The earlier exact PR #337 head `6bb7c004adc2180436053d75d7896cc136ed3907` and [Actions run 44917321240](https://github.com/Astraive/asciiwall/actions/runs/44917321240) are historical evidence only, not proof for PR #341's verified tip. This is decoder-budget coverage only; QA-004 #35 receipt integration/archive, EC-009 worker/UI, native/manual evidence, and full QA-102 acceptance remain outstanding.

#### EC-010 local portable execution (PR #341 exact head `e283576e17b87769d21982bf4b07cbc6c15b9b32`)

On `2026-11-22T04:25:16.2584749+05:30`, two focused portable CPU/API tests ran locally at exact PR #341 head `e283576e17b87769d21982bf4b07cbc6c15b9b32` (base `main` `7552713a9c8b4515904d3e562c8b1c188a9d8676`). See [PR #341](https://github.com/Astraive/asciiwall/pull/341), the [public-decoder regression](../../crates/ascii-media/tests/image_decode_jpeg_controls.rs), and the [allocation-guard unit test](../../crates/ascii-media/src/image.rs):

- `cargo test --locked --package ascii-media --test image_decode_jpeg_controls oversized_jpeg_fixture_is_rejected_by_public_decoder_with_raster_budget_error -- --exact` — **PASS**, 1 passed, 20 filtered; `decode_image` returned `BudgetExceeded(RasterBytes)` for the persisted fixture.
- `cargo test --locked --package ascii-media --lib image::codec_cancellation_tests::oversized_jpeg_is_rejected_before_output_allocation -- --exact` — **PASS**, 1 passed, 11 filtered; asserted the budget error and that the output-allocation seam was not reached. Only these two successful focused runs count; the earlier shared-cache setup failure and zero-test short filter are not passes.

The 29,300-byte baseline JPEG fixture has SHA-256 `7ea9607205ef59dd2be26c992ced846f679e58501f0462b86abe62c50b59a320`; it encodes a 1024×1024, three-component image with a 3,145,728-byte RGB output against a 1,048,576-byte raster budget. `reserve_plan` checks the raster budget before full decoded-output allocation; small encoded-input snapshot/header processing may allocate, so this is not a claim of rejection before any allocation.

- **SHA-256 at tested head:** `crates/ascii-media/src/image.rs` `ebc68d7cb8d8a06602fee1468e75a806b2590660edee2e56d706810f67a77e99`; `crates/ascii-media/tests/image_decode_jpeg_controls.rs` `2f9bdac858bce36066ece90247fcbca6d634dda1d85702b7f920e03f72211c3f`; `crates/ascii-media/Cargo.toml` `a41cfb18a650c428398d40f6a44e0205b25d1f2b0823c6591a6528ec53bd0cca`; `Cargo.lock` `a1af433632c3d70a159a748480cec7eaae4018dbc66dfa13deb14b48108e6939`; fixture as above.
- **Test harnesses, not application binaries:** `CARGO_HOME=D:/qa102-ec010-cargo-home-20261122-0419-RunEc010Receipt`; `CARGO_TARGET_DIR=D:/worktrees/asciiwall-qa102-ec010-receipt-e283576-20261122/.cargo-target`. The integration harness `debug/build/ascii-media/f10f71b2767415d5/out/image_decode_jpeg_controls-f10f71b2767415d5.exe` is 2,733,056 bytes (SHA-256 `d2cf51aa9443134dbfff1aa1c77fb8c471acc3a289300a3f6c7db747721c3bd8`); the unit harness `debug/build/ascii-media/594045a41a600b57/out/ascii_media-594045a41a600b57.exe` is 3,084,800 bytes (SHA-256 `3c3b4c5eca4d3c6652ef0d4c5882abeac5d1519d01e41621bc394dea26f4e1f3`).
- **Host and reviewer:** Windows 11 Home Single Language x64, build `10.0.26300`; Rust/Cargo `1.100.0`, target `x86_64-pc-windows-msvc`; non-admin. Inventory listed Intel UHD and NVIDIA RTX 3050 6GB Laptop GPU; neither test used a GPU, compositor, or device. Session/compositor/driver were not exercised or reported. A fresh independent Luna max read-only review (`ReviewEc010Receipt`) approved only a narrow portable EC-010 PASS and confirmed the head, fixture/source/test/Cargo/harness hashes, commands/counts, allocation caveat, and host fields with no mismatch; it is not QA-102 or M1 sign-off.

This documents a local portable execution, not CI or app/UI, restricted-worker, EC-009, QA-004 #35 archived-receipt, native/manual, GPU/device, or full QA-102 evidence. EC-009 remains NOT RUN; QA-004 #35 archived receipt and full QA-102/M1 sign-off remain incomplete, and issue #78 remains OPEN. This documentation-only update follows tested head `e283576e17b87769d21982bf4b07cbc6c15b9b32` and changes no source/test behavior.

#### Historical QA-102 portable execution evidence

The following checks were run on replacement source/test revision `fb8ddb206df60a7083083e46754c32fe14f3ddd8`. They remain historical evidence for that revision and do not establish results for later source/test snapshots:

- `cargo test --locked -p ascii-convert --test qa_102_input_conversion` — **PASS**, 6 passed.
- `ascii-convert` package test suites — **PASS**, 80 passed across 6 suites.
- `ascii-media --lib` — **PASS**, 12 passed; `image_decode` — **PASS**, 20 passed.
- `cargo fmt --all -- --check` — **PASS**.
- Strict workspace Clippy (`cargo clippy --locked --workspace --all-targets -- -D warnings`) — **PASS**.

At that time, PR commits `4f2c01fdf9e12bbce2b831b3f5fdc2978f5c782c` and `27c8bc179436a1851a865f489d92c009e7ba2247` were docs-only and the QA-102 conversion suite was not rerun at either head. Those results are historical, not proof for PR #341; its separate source/test revision and final-head CI evidence are recorded below.

#### Replacement PR #341 source/test revision portable execution evidence

The portable conversion run used source/test revision `1d44523e9365a98bc4d301a53d71d5552eb99dfb` (the parent of the then-live final docs-only CI subject `12ca2f03e4503c968beb1bc2229c2d876722cc3f`) on base `7552713a9c8b4515904d3e562c8b1c188a9d8676`. In [Actions run 44921683188](https://github.com/Astraive/asciiwall/actions/runs/44921683188), `cargo test --locked --package ascii-convert --test qa_102_input_conversion` — **PASS**, 6 tests passed on each of `ubuntu-latest`, `macos-latest`, and `windows-latest`. This is exact-source/test-revision portable evidence for EC-006–EC-008; separate evidence for the final-head CI subject `12ca2f03e4503c968beb1bc2229c2d876722cc3f` follows. It does not close the QA-004 receipt, EC-009 worker/UI, native/manual, or authenticated full-acceptance gaps.

#### Historical PR #341 exact final-head CI evidence

At pre-update verification, PR #341 was OPEN/DRAFT at exact head `12ca2f03e4503c968beb1bc2229c2d876722cc3f` against base `main` `7552713a9c8b4515904d3e562c8b1c188a9d8676`; that head is the subject of [Portable CI run 44939088264](https://github.com/Astraive/asciiwall/actions/runs/44939088264). The `12ca...` docs-only tip has source/test parent `1d44523e9365a98bc4d301a53d71d5552eb99dfb` (the revision detailed above). Portable CI succeeded: repository quality passed, and on each of `ubuntu-latest`, `macos-latest`, and `windows-latest`, the QA-102 integration suite passed (6 tests) and both EC-010 decoder tests—`oversized_jpeg_is_rejected_before_output_allocation` and `oversized_jpeg_fixture_is_rejected_by_public_decoder_with_raster_budget_error`—passed. [Security run 44939088317](https://github.com/Astraive/asciiwall/actions/runs/44939088317) also succeeded for exact head `12ca2f03e4503c968beb1bc2229c2d876722cc3f`. This matrix update is a docs-only commit after the run; it changes no source/test code, and the update itself was not covered by those runs. The evidence does not close the QA-004 #35 receipt integration/archive gap, EC-009 worker/UI gap, or native/manual evidence gaps; it is not authenticated full QA-102 acceptance or ticket sign-off.

#### Current-head component-CI evidence (PR #341 head `2f6fd69a102139add62679b9b49c59afd3adf9e1`)

At exact PR #341 head `2f6fd69a102139add62679b9b49c59afd3adf9e1` against base `main` `7552713a9c8b4515904d3e562c8b1c188a9d8676`, [Portable CI run 45155875670](https://github.com/Astraive/asciiwall/actions/runs/45155875670) passed repository quality; its Ubuntu, macOS, and Windows portable jobs executed the QA-102 tests and decoder tests. [Python security run 45083660578](https://github.com/Astraive/asciiwall/actions/runs/45083660578) also passed. This is automated component-CI evidence, not a per-scenario receipt; it does not establish EC-009, full QA-102 acceptance, authenticated sign-off, or M1 acceptance. QA-004 #35 receipt integration/archive, EC-009 worker/UI, and native/manual acceptance remain blockers.

#### Historical PR #337 exact-head portable execution evidence (EC-006–EC-008)

The historical PR #337 run exercised EC-006–EC-008 at exact head `6bb7c004adc2180436053d75d7896cc136ed3907` with tested source/test revision `37f12f1afeefdab509f3315a47c90fc1a7e84d25`; it is not proof for replacement PR #341's current head:

- `cargo test --locked -p ascii-convert` — **PASS**, 85 passed across 8 suites.
- **Host/environment:** Windows x64; isolated `CARGO_HOME` and `CARGO_TARGET_DIR`; portable CPU test run.

This tested snapshot includes the updated normalization/conversion/sampling code and QA-102 tests using `NormalizedRasterResources`. The explicit owner bounds concurrently retained owned normalized-output bytes; each operation's `Budget` remains separate for input extent and per-operation limits. This evidence is limited to the portable normalization/conversion API and resource-owner boundary. It does not claim QA-004 receipt integration, restricted-worker/UI behavior, native/manual evidence, or full QA-102 acceptance; existing NOT RUN limitations remain.

#### Historical EC-010 source revision and exact-head evidence

The original run below was on historical predecessor head `dd699e480f31c77e50f51f5831c81f5e240febaa`; `44688a862052f2e597ba7a61df80f3928d33158c` and `0e447854ec0e986e45678fdbfa31c889da2e5d41` were docs-only, with `0e447854ec0e986e45678fdbfa31c889da2e5d41` serving as prior-head evidence. The old in-memory-generated-JPEG test was verified on tested source/test revision `fb8ddb206df60a7083083e46754c32fe14f3ddd8` and rerun on exact PR #337 head `27c8bc179436a1851a865f489d92c009e7ba2247`; it did not persist or hash the JPEG. These historical runs do not execute the persisted-fixture public-API regression added above. PR commits `4f2c01fdf9e12bbce2b831b3f5fdc2978f5c782c` and `27c8bc179436a1851a865f489d92c009e7ba2247` were docs-only; later documentation-only edits do not alter the tested source/test code.

- `cargo test --locked -p ascii-media --lib oversized_jpeg_is_rejected_before_output_allocation -- --nocapture` — **PASS**, 1 passed, 11 filtered. The runner reports `image::codec_cancellation_tests::oversized_jpeg_is_rejected_before_output_allocation`.

The same exact command was run on prior PR head `0e447854ec0e986e45678fdbfa31c889da2e5d41`:

- `cargo test --locked -p ascii-media --lib oversized_jpeg_is_rejected_before_output_allocation -- --nocapture` — **PASS**, 1 passed.

The exact command below was run on tested source/test revision `fb8ddb206df60a7083083e46754c32fe14f3ddd8` and on PR #337 head `4f2c01fdf9e12bbce2b831b3f5fdc2978f5c782c` at that time:

- `cargo test --locked -p ascii-media --lib oversized_jpeg_is_rejected_before_output_allocation -- --nocapture` — **PASS**, 1 passed, 11 filtered, on `fb8ddb206df60a7083083e46754c32fe14f3ddd8`.
- `cargo test --locked -p ascii-media --lib oversized_jpeg_is_rejected_before_output_allocation -- --nocapture` — **PASS**, 1 passed, 11 filtered, on PR #337 head `4f2c01fdf9e12bbce2b831b3f5fdc2978f5c782c`.

The same command was rerun on exact PR #337 head `27c8bc179436a1851a865f489d92c009e7ba2247`:

- `cargo test --locked -p ascii-media --lib oversized_jpeg_is_rejected_before_output_allocation -- --nocapture` — **PASS**, 1 passed, 11 filtered.

This confirms decoder budget-guard coverage only; it is not a QA-004 receipt and does not establish EC-009, native/manual, worker/UI, or full QA-102 acceptance. QA-004 #35 remains a hard dependency; no archived QA-004 receipt or full QA-102 acceptance is claimed.

#### Historical local execution evidence (portable CPU snapshot; superseded base)

The following recorded run used exact CNV-001 #314 base head `b78920f82ff496e2ee9bd9b5ea454d906a003fa0` (`feat/cnv-001-density-matching-linear`). All commands, counts, hashes, and outcomes in this subsection are historical evidence for that superseded snapshot only; they are not replacement-head verification for PR #337. The run records portable CPU/API behavior only; no application binary, UI, restricted worker, native/GPU, or manual-host scenario was run.

- **Date:** 2026-11-20. **Host:** Microsoft Windows `[Version 10.0.26300.9974]`, x64. **Session/compositor/GPU/permissions:** N/A (headless CPU-only test process; no desktop or worker boundary used). **Reviewer:** this run did not produce a reviewer-linked QA-102 scenario receipt.
- **Environment:** commands used `CARGO_HOME=D:/target/qa102-cargo-home` and `CARGO_TARGET_DIR=D:/target/qa102-target`.
- **Focused QA-102 run:** `cargo test --locked -p ascii-convert --test qa_102_input_conversion -- --nocapture` — **PASS**, 6 passed, 0 failed. This covers EC-006, EC-007, direct padded-raster EC-008, and decoder-to-converter EC-008. The smoke reports `decoded=3x2 stride=9 converted=3x2`; PNG fixture SHA-256: `1d2a30b93e806b147de7b09d809331d041f520fcf39b2842e59ce4ae05b88012`.
- **Workspace:** `cargo test --locked --workspace` — **PASS**, 155 passed, 0 failed.
- **Formatting and lint:** `cargo fmt --all` and `cargo fmt --all -- --check` — **PASS**; `cargo clippy --locked --workspace --all-targets -- -D warnings` — **PASS**.
- **Diff hygiene:** `git diff --check` — **PASS**.
- **SHA-256, QA/conversion sources and binaries:** `crates/ascii-convert/tests/qa_102_input_conversion.rs` `0f1294da433520a1b7e6d459cbd8e59ca38fbc823fbb5f0535ba1a381add61b7`; focused test executable `qa_102_input_conversion-26e74f95670d2e50.exe` `7bccfb40855a914e0d9ff11b14569fdd2ec1a1a068a30be4f352b8039fed9c7e`.
- `crates/ascii-media/tests/image_decode.rs` `ce6a699b7b3765e18d95c061d9e22c7462cf6c5030125b02aa7d438e400c0108`; decoder `crates/ascii-media/src/image.rs` `cf90f3bb1c6f503c823062589e33e07fc1a05ea6d596a9c1fdd24d8c529487c4`; existing decoder-test executable `image_decode-7773c6b353196bb5.exe` `a3379248a4fd57080ed78f1d41fcb6870daf6761c4b034dd630caa22607850f6`.
- `ascii-convert/src/color.rs` `12b503c767b009d4c469fba7224f8fe7256fe6fe53d1f6a7bcad888d31c37afa`; `density.rs` `5ebd619fa34632bfdcf867b3122d6f976eaee36b0045684b714f01bd7c78278c`; `sampling.rs` `0b42905098eaf712ebe9bb71456a3b3d5834add4b64862009df265dc146970ea`; raster contract `ascii-core/src/frame.rs` `3d5d1a5832c2430de20ad81ff57134e05d0d42b9d2059e277f667fd03566bde2`; synthetic-font generator `ascii-convert/tests/support/synthetic_font.rs` `8a0b3b4e8ee150d6d16b084e51200525112ed6424855afa652a55ed3274176c8`; `Cargo.lock` `a1af433632c3d70a159a748480cec7eaae4018dbc66dfa13deb14b48108e6939`.
- **Rights-cleared input hashes:** EC-006 RGB bytes `[40, 96, 180]` `9912b1bfd9248345293ccdccc67e378fde14311cf29e84897a556bec27aac5ea`; EC-007 black/gray-128/white buffers `2ea9ab9198d1638007400cd2c3bef1cc745b864b76011a0e1bc52180ac6452d4` / `1b34669db94decae583e183ee2ffeb07cf504b9f52fae0056c5cf343325157e4` / `ce65609cc564ce3d8cb72d46bc44cd5495afbad7bc61b5edfa0799baa5063191`.
- EC-008 direct padded-raster buffers at stride 5 hash to `c19ddecee2e30d70144a5a3c78cae2896812fe7e4e8b9f49d48aca03bb9f20c0` and `177c9e1875457c6e32e1385bdebd2d919cae8f4c294e431aada3d1bd5945d324`; the separate encoded PNG hash is listed above. No external media was used.

QA-004 issue [#35](https://github.com/Astraive/asciiwall/issues/35) remains an open hard dependency. These portable tests are not a QA-004 evidence-recorder receipt; no native/manual or restricted-worker/UI scenario, archived QA-004 receipt, or full QA-102 acceptance is claimed.

### EC-009 automated scenario (2026-12-15)

EC-009 now runs unattended through the real restricted worker. `tests/quality/qa_automatable_scenarios.rs` (`ec_009_malformed_images_fail_in_the_restricted_worker_with_a_safe_import_error`) imports packages through `ascii_library::Library::import_archive` with the PKG-007 `ProcessResourceWorker` (the shipped `ascii-resource-worker` process) as the validator, in both launch modes (Windows AppContainer inside a Job Object, and a plain child process). Six malformed or truncated PNG and JPEG encodings (truncated, signature or header only, corrupt IDAT, header followed by noise) must each be rejected by the worker process as a typed malformed-image result, surface as the fixed `import.resources` error (`image-malformed` plus the fixed next-step text, no path, bounded length), install nothing, leave the baseline package, its assignment and the library tree byte-identical, and leave the controller able to import a valid package afterwards. A worker that dies without replying maps to `worker-crashed` the same way. Command: `cargo test -p ascii-package --test qa_automatable_scenarios ec_009 -- --nocapture`. Receipt: `tests/evidence/qa-102/ec-009.json` (automated, integration, Windows 11 x64 headless harness). This is the restricted-worker and safe-error path. It is not a reviewer-linked native receipt: the QA-004 #35 integration, the independent reviewer sign-off and a native desktop import run remain outstanding.

## Glyphs and rendering

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-011 | P1 | Missing glyph in selected font | Explicit fallback or reject, never arbitrary atlas memory |
| EC-012 | P0 | Custom charset contains control/bidi characters | Reject unsupported entries |
| EC-013 | P1 | Combining/emoji/multi-cell sequence | Reject or explain unsupported repertoire in v1 |
| EC-014 | P1 | Duplicate glyphs or identical coverage | Normalize repertoire and keep stable tie-break |
| EC-015 | P1 | Font file changed at same path | Invalidate font fingerprint and glyph-dependent caches |
| EC-016 | P0 | Corrupt or oversized font | Restricted parser rejects under budget |
| EC-017 | P0 | Atlas allocation exceeds device limit | Reduce/fallback or error before GPU allocation |
| EC-018 | P0 | GPU lost or surface outdated | Bounded recreate, generation invalidation, safe fallback |
| EC-019 | P1 | Zero-size/minimized preview | Suspend redraw rather than busy-loop |
| EC-020 | P0 | Different font during transition | Keep both atlases alive until last contribution |

## Video and clocks

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-021 | P1 | Variable frame rate | Schedule by timestamps, not frame index divided by nominal FPS |
| EC-022 | P0 | B-frame reordering and decoder EAGAIN | Correct packet/frame state machine and drain |
| EC-023 | P1 | Missing or nonmonotonic timestamps | Apply documented repair or reject, never negative sleep |
| EC-024 | P0 | Seek during conversion | Discard old-generation frames |
| EC-025 | P1 | Loop at non-keyframe boundary | Seek/decode dependencies then trim to requested interval |
| EC-026 | P1 | Invalid loop start/end | Reject before playback |
| EC-027 | P0 | Long suspend or clock jump | Rebase monotonic playback; bounded catch-up |
| EC-028 | P0 | Decoder slower than presentation | Drop late work; queues remain bounded |
| EC-029 | P1 | Animated GIF disposal/partial frames | Composite frames correctly with individual durations |
| EC-030 | P0 | Playlist/nested media references URL or outside file | Deny through approved-I/O and OS restrictions |

## Pointer and windows

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-031 | P0 | Wallpaper is click-through but no observer feed | Disable reactions; do not claim native delivery |
| EC-032 | P1 | 1000 Hz pointer device | Coalesce movement; no 1000 Hz physics loop |
| EC-033 | P0 | Click over icon/context menu | Preserve desktop action; apply desktop-only scope policy |
| EC-034 | P0 | Double click or drag-select | No consumed/replayed events and no altered timing |
| EC-035 | P1 | Lost button release after focus/session change | Clear held state on feed invalidation |
| EC-036 | P1 | Pointer crosses negative-origin monitor | Correct scene coordinate transform |
| EC-037 | P1 | Overlapping application rectangles | Use union coverage, not sum |
| EC-038 | P0 | Window handle destroyed then reused | Generation prevents stale object mutation |
| EC-039 | P1 | Translucent window and unknown shape | Treat coverage as estimate, no exact-occlusion claim |
| EC-040 | P0 | Wayland toplevel list without rectangles | State-only features may work; geometry effects disabled |

### QA-108 scenario status (EC-036 to EC-040)

Manual procedures are in [`tests/platform/pointer_windows.md`](../../tests/platform/pointer_windows.md). EC-036 through EC-040 are all NOT RUN: each needs a named reviewer on a Windows host with a visible wallpaper and window/pointer observer feed, and no native result, reviewer receipt or acceptance is claimed. The Wayland run of EC-040 is deferred by user decision (macOS/Linux).

## Desktop lifecycle

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-041 | P0 | Explorer or shell restarts | Rediscover adapter references; no stale parent reuse |
| EC-042 | P0 | Win+D, overview, Mission Control or Task View | No topmost wallpaper/focus steal |
| EC-043 | P0 | Desktop icons hidden/shown | Layering and interactions remain correct or fallback |
| EC-044 | P0 | Permission revoked while running | Unsubscribe and clear sensitive transient history |
| EC-045 | P0 | Lock/UAC/secure desktop | No observation/rendering attempt into protected session |
| EC-046 | P0 | Fast user switch or remote disconnect | Per-session isolation and bounded pause |
| EC-047 | P0 | App killed during exit transition | No promise of animation; resources disappear safely |
| EC-048 | P0 | GNOME/Plasma extension disabled repeatedly | No leaked actor/timer/signal/IPC connection |
| EC-049 | P1 | Unsupported shell/compositor version | Explain unsupported adapter; preview/export still usable |
| EC-050 | P0 | Tray unavailable | Relaunch/CLI can open controls and stop wallpapers |

### QA-109 scenario status (EC-041 to EC-045)

Manual procedures are in [`tests/platform/desktop_lifecycle.md`](../../tests/platform/desktop_lifecycle.md). EC-041, EC-042, EC-043, EC-044 and EC-045 are all NOT RUN: each needs a named reviewer on a Windows host with a visible wallpaper, and no native result, reviewer receipt or acceptance is claimed. Supporting automated coverage only (not scenario evidence): `cargo test -p ascii-platform --lib` at source tree `ca0b222a609d60aac71fc6f275762b63e95791de` passed 101 tests with 3 Explorer/GPU-dependent lock and lease tests ignored. macOS/Linux variants are deferred by user decision.

## Displays and resources

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-051 | P0 | Monitor unplugged during Apply | Cancel candidate for removed surface and park assignment |
| EC-052 | P1 | Mixed 100/125/200 percent scaling | No double scaling, clipped input, or wrong bounds |
| EC-053 | P1 | Portrait rotation and fractional scale | Recompute transforms and grid |
| EC-054 | P1 | Duplicate EDID/display identity | Ask local remap instead of silently selecting wrong screen |
| EC-055 | P0 | Different GPU per output | Separate compatible devices; no invalid shared resources |
| EC-056 | P1 | Mirrored outputs | Avoid duplicate audio/decoder work where semantics allow |
| EC-057 | P1 | 4K span with missing monitor gap | Explicit virtual-scene fitting, no unbounded texture |
| EC-058 | P1 | Low battery threshold oscillation | Hysteresis preserves stable power profile |
| EC-059 | P0 | Manual pause plus fullscreen then fullscreen ends | Manual pause remains active |
| EC-060 | P0 | Global memory budget across many sources | Enforce aggregate cap, not only per-worker cap |

### QA-111 scenario status (EC-051 to EC-055)

Manual procedures are in [`tests/platform/displays_resources.md`](../../tests/platform/displays_resources.md). EC-051 through EC-055 are all NOT RUN: each needs a named reviewer and specific multi-display or multi-GPU Windows hardware, and no native result, reviewer receipt or acceptance is claimed. `not-run` receipts are in `tests/evidence/qa-111/`. macOS/Linux variants are deferred by user decision.

### QA-112 scenario status (EC-056 to EC-060)

Manual procedures are in [`tests/platform/displays_resources.md`](../../tests/platform/displays_resources.md). EC-056 through EC-060 are all NOT RUN: each needs a named reviewer and specific Windows hardware (mirrored outputs, a 4K span with a missing monitor, a battery host, a fullscreen workflow, many-source memory pressure), and no native result, reviewer receipt or acceptance is claimed. `not-run` receipts are in `tests/evidence/qa-112/`. macOS/Linux variants are deferred by user decision.

### QA-121 scenario status (EC-101 to EC-105)

Procedures and receipt index are in [`tests/platform/cli_diagnostics.md`](../../tests/platform/cli_diagnostics.md); automated cases are in `tests/quality/cli_security.rs`. EC-101, EC-102, EC-104 and EC-105 (same-user, headless Windows 11 x64) PASS with receipts in `tests/evidence/qa-121/`. EC-103 (wrong user/session IPC peer) is NOT RUN: it needs a second Windows principal and a named reviewer, and no native result or acceptance is claimed. macOS/Linux variants are deferred by user decision.

## Archives and packages

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-061 | P0 | Traversal/absolute/drive/UNC entry | Reject before extraction |
| EC-062 | P0 | Symlink/junction/hardlink/special entry | Reject or prevent safe-root escape |
| EC-063 | P0 | Case-equivalent duplicate or reserved Windows name | Reject portable path ambiguity |
| EC-064 | P0 | Encrypted/multipart/unsupported ZIP method | Reject with clear format error |
| EC-065 | P0 | Duplicate root manifest or duplicate JSON keys | Reject ambiguity |
| EC-066 | P0 | Undeclared asset or hash mismatch | Reject and delete private staging |
| EC-067 | P0 | ZIP bomb or lying size headers | Count actual output and stop at cap |
| EC-068 | P1 | Missing license/font/source asset | Reject invalid portable package |
| EC-069 | P0 | Same ID/version different hash | Conflict, never silent replace |
| EC-070 | P0 | Cancel/crash/disk full during import | Existing packages/assignments unchanged |

### QA-114 scenario status (EC-066 to EC-070)

Automated on Windows 11 x64 (headless, CPU-only) via `cargo test -p ascii-package --test archive_packages -- --nocapture` ([`tests/quality/archive_packages.rs`](../../tests/quality/archive_packages.rs)); each run prints a `QA-114 receipt` line and records are in `tests/evidence/qa-114/`. Every scenario drives the real end-to-end import (`ascii_library::Library::import_archive`: shared importer with private staging, streamed extraction, validation and atomic commit, then the index handoff) against an isolated library that already holds an installed baseline package and an assignment pinned to it.

| ID | Result | What was observed |
| --- | --- | --- |
| EC-066 | PASS | An undeclared file, a hash mismatch, a size mismatch and an absent declared asset are rejected (`import.manifest`). Private staging is observed during each import and is gone afterwards; package trees, index, overlay and the assignment are byte-identical. |
| EC-067 | PASS | The extractor counts actual inflated output: a lying size header stops at its declared size and a ZIP bomb at the role cap (`bytes_counted` reported); over-cap declared totals are refused before output. The full library import rejects both (`import.archive`), deletes staging and changes nothing. |
| EC-068 | PASS | Seven invalid portable packages (license file, `LicenseRef` text or license field missing; font, source declaration or bytes absent; license bytes absent) are rejected by the importer; nothing is installed. |
| EC-069 | PASS | Same ID and version with a different archive hash returns `LibraryImportError::Conflict` carrying `ascii_core::ReleaseConflict::ContentDigestChanged` (stored and proposed digests), from the committed tree and from the index identity guard alike; nothing is replaced, identical re-imports deduplicate and other versions coexist. |
| EC-070 | PASS | Cancel, disk-full and I/O faults at every pre-commit phase, a real mid-stream cancel, a staging-quota disk-full, a real process abort (no unwinding) at stage, validate, before-commit and commit followed by `Library::recover`, and an index write failure after the commit (`IndexPending`) all leave existing packages, index entries and assignments unchanged. |

Blocked on the importer/extractor/store work (PKG-006, PKG-008). No native desktop, GPU or assistive-technology result is claimed. macOS/Linux variants are deferred by user decision.

## Scenes and clips

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-071 | P0 | Graph cycle or missing node | Reject semantic graph |
| EC-072 | P0 | Duplicate destination slot/wrong arity | Reject ambiguous execution |
| EC-073 | P0 | Unreachable hidden expensive nodes | Reject graph before execution |
| EC-074 | P0 | Many small nodes exceed aggregate budget | Reject or require cheaper preset before allocation |
| EC-075 | P1 | Observer node missing capability declaration | Reject package semantics |

### QA-115 scenario status (EC-071 to EC-075)

EC-071 through EC-075 are automated and PASS on Windows 11 x64 (headless, CPU-only) via `cargo test -p ascii-package --test scenes_clips -- --nocapture` ([`tests/quality/scenes_clips.rs`](../../tests/quality/scenes_clips.rs)). Each run prints a `QA-115 receipt` line; records are in `tests/evidence/qa-115/`. They exercise the PKG-003 graph validator, capability declaration check and pre-execution resource estimate; no native desktop, GPU, clip-decoder or assistive-technology result is claimed. macOS/Linux variants are deferred by user decision.
| EC-076 | P0 | Unknown node/shader/script payload | Reject closed stable-v1 format |
| EC-077 | P0 | Clip magic/version/reserved flags invalid | Reject before reading payload |
| EC-078 | P0 | Clip offset/length arithmetic overflow | Checked validation rejects |
| EC-079 | P0 | Clip glyph ID out of range | Reject frame; never index atlas unchecked |
| EC-080 | P0 | Compressed clip expands past declared cap | Stop decompression, reject frame |

### QA-116 scenario status (EC-076 to EC-080)

`tests/quality/scenes_clips_ec076_080.rs` (registered as the `scenes_clips_ec076_080` test of `ascii-package`; run `cargo test -p ascii-package --test scenes_clips_ec076_080 -- --nocapture`) exercises the scenarios on a Windows 11 x64 headless CPU harness with source-generated fixtures only. Receipts are in `tests/evidence/qa-116/`; each carries the source, test-binary and fixture SHA-256 values. They are automated regression evidence from `claude-agent`, not independent human review.

| ID | Status | Scope of the evidence |
|---|---|---|
| EC-076 | PASS (automated) | `validate_scene` rejects unknown, shader and script node kinds and unknown top-level shader/script/plugin members as `Structural`, and an unsupported `scene_version` as `UnsupportedSceneVersion`; a registered node is accepted as the control. |
| EC-077 | PASS (automated) | Bad magic, version 0/2, unknown flag bits and a non-zero reserved header word are rejected by both `parse_ascii_clip_with_limits` and `ClipReader::open` with header-level errors while every byte after the header is corrupt; truncated headers are refused. |
| EC-078 | PASS (automated) | Eleven mutations (glyph/index offsets and frame/glyph counts at the top of their ranges, payload offset plus length wrap, stored/raw length and dimensions at `u32::MAX`) are all rejected by checked validation. This scenario found a debug-build overflow panic in `ClipReader::open` when building the `DecodedLimitExceeded` error for `u32::MAX` x `u32::MAX` dimensions; it is fixed with `saturating_mul`, matching the eager parser. |
| EC-079 | PASS (automated) | Glyph indexes 3, 4096 and `u32::MAX` against a three-glyph table reject the frame (`GlyphIndexOutOfBounds`, core `GlyphIndexOutOfRange`) without indexing; neighbouring frames still decode; the eager parser refuses the clip; index 2 is accepted. |
| EC-080 | PASS (automated) | A 3 MiB zero-run zstd bomb stored in a frame declaring 48 raw bytes stops at the cap (`DecompressionOverrun`), publishes nothing, leaves the memory ledger unchanged and the next compressed frame reads. The eager parser has no decompressor and refuses zstd-declaring clips. |

macOS and Linux runs are deferred by user decision. No native, GPU, assistive-technology or independent-review evidence is claimed.

## Settings and transactions

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-081 | P0 | NaN/Infinity or inverted thresholds | Reject finite/cross-field invalid state |
| EC-082 | P1 | Unknown setting typo | Reject or suggest correction without silent reinterpretation |
| EC-083 | P0 | Package attempts to grant permission/network | Reject nonportable key |
| EC-084 | P1 | Rapid slider changes and delayed jobs | Newest generation wins |
| EC-085 | P0 | Apply new source fails to decode | Old wallpaper remains valid |
| EC-086 | P0 | Many Apply requests mid-transition | At most bounded states retained, cancel obsolete jobs |
| EC-087 | P1 | CLI/UI stale revision | Conflict rather than lost update |
| EC-088 | P1 | Preset inheritance cycle/depth overflow | Reject before settings resolution |
| EC-089 | P0 | Config migration interrupted or disk full | Atomic old config and backup survive |
| EC-090 | P0 | Factory reset/cache clear | Never delete referenced user originals |

### QA-117 scenario status (EC-081 to EC-085)

EC-081 through EC-085 are automated and PASS on Windows 11 x64 (headless, CPU-only) via `cargo test -p ascii-package --test settings_transactions -- --nocapture` ([`tests/quality/settings_transactions.rs`](../../tests/quality/settings_transactions.rs)). Each run prints a `QA-117 receipt` line; records are in `tests/evidence/qa-117/`. They exercise the settings controller, the package manifest validator and the runtime assignment controller; no native desktop, GPU or assistive-technology result is claimed. macOS/Linux variants are deferred by user decision.
### QA-118 scenario status (EC-086 to EC-090)

`tests/quality/settings_transactions_ec086_090.rs` (registered as the `settings_transactions_ec086_090` test of `ascii-runtime`; run `cargo test -p ascii-runtime --test settings_transactions_ec086_090 -- --nocapture`) exercises the scenarios on a Windows 11 x64 headless CPU harness with source-generated or temporary-directory fixtures only. Receipts are in `tests/evidence/qa-118/`; each carries the source, test-binary and fixture SHA-256 values. They are automated regression evidence from `claude-agent`, not independent human review.

| ID | Status | Scope of the evidence |
|---|---|---|
| EC-086 | PASS (automated) | 200 Apply requests during a running 1000 ms transition: at most two scenes retained, obsolete preparing jobs cancelled (`Cancelled` events, `Stale` rejections), committed assignment never moves to an unpresented candidate, retained resources return to one scene. |
| EC-087 | PASS (automated) | Two `SettingsController` instances on one file (UI-like and CLI-like): the stale writer gets `Conflict`, the file keeps the first write, and a reopen shows no lost update. No CLI binary or UI is exercised. |
| EC-088 | PASS (automated) | The persisted preset store (`PresetStore`, `decode_presets`) and `PresetLibrary` reject a fifth inheritance level, a two-preset cycle and a self-cycle with typed codes (`preset.inheritance_too_deep`, `preset.inheritance_cycle`) before any value validation or settings resolution (each bad file also carries an unknown key, and the graph error wins); the rejected file is left byte-identical, incremental cycle/depth edits are refused with the library unchanged, and a depth-4 chain resolves through the shared resolver. |
| EC-089 | PASS (automated) | Disk-full injection at every `AtomicWriteStage` of `Storage::save_config_with_hook`: main is exactly the old or new document, the `.last-good` backup survives intact, no temporary file remains. A legacy v1 config whose backup slot is blocked fails to migrate and keeps its bytes, then migrates once unblocked. The parent-directory-sync stage is not reached on Windows. Real disk exhaustion was not produced. |
| EC-090 | PASS (automated) | The real reset executor (`UninstallPlan::execute`, also behind `asciiwall reset cache|factory --confirm`) runs cache-clear and factory-reset on a temporary tree: three referenced originals (outside, inside the cache root, inside the library root) stay byte-identical, protected roots are cleared around them, a junction inside a cleared root is removed as a link without following it, and a stale plan is refused before anything is deleted. `apps/cli/tests/reset_command.rs` drives the CLI with a library-indexed referenced original. |

macOS and Linux runs are deferred by user decision. No native, assistive-technology or independent-review evidence is claimed.

## Catalog and distribution

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-091 | P0 | Network entirely denied | All core local features continue working |
| EC-092 | P0 | Bad signature or untrusted signing key | Do not install remote package |
| EC-093 | P0 | Older sequence or expired catalog | Warn/block fresh remote install per policy; local art stays |
| EC-094 | P0 | Redirect to unapproved/private origin | Reject or require explicit approved origin policy |
| EC-095 | P0 | Captive portal returns HTML for archive | Reject content/hash; never execute |
| EC-096 | P0 | Partial download/resume with changed bytes | Restart or fail; final whole-file hash required |
| EC-097 | P0 | Catalog claims incompatible feature set | Actual package revalidation decides activation |
| EC-098 | P0 | Untrusted PR alters workflow/build script | No production secrets or release privileges |
| EC-099 | P1 | Large asset added to normal Git history | Contribution policy redirects to pinned artifact storage |
| EC-100 | P1 | License attribution unclear or missing | Block curated publication pending review |

### QA-120 scenario status (EC-096 to EC-100)

Automated on Windows 11 x64 (headless, CPU-only) via `cargo test -p ascii-library --test catalog_distribution -- --nocapture` ([`tests/quality/catalog_distribution.rs`](../../tests/quality/catalog_distribution.rs)); each run prints a `QA-120 receipt` line and records are in `tests/evidence/qa-120/`. Only throwaway test keys and synthetic fixtures are used.

| ID | Result | What was observed |
| --- | --- | --- |
| EC-096 | PASS (core layer) | A resumed transfer whose tail bytes changed fails `RemoteFile::verify_bytes` with `hash_mismatch`; changed length, appended bytes and the bare partial prefix fail with `size_mismatch`; restarting from byte zero with the original verifies. No HTTP downloader or range-resume exists yet (LIBAPP-005), so restart-versus-fail behaviour of a real transfer is not exercised. |
| EC-097 | PASS (core layer) | A signed catalog claiming a feature set or engine minimum that differs from the real manifest is blocked by `check_manifest_agreement` (`manifest_mismatch`); `evaluate_compatibility` reads only the real package facts and the host, so a false claim neither blocks a compatible package nor unblocks one needing an unknown feature or newer engine. Install-time wiring awaits the downloader. |
| EC-098 | PASS (static lint) | `scripts/check-workflows.py` rejects synthetic workflows using `pull_request_target`, non-default secrets or write permissions on pull requests, a privileged release workflow triggered by pull requests, and unpinned actions; every real workflow passes. No hosted fork-PR run was performed. |
| EC-099 | PASS (policy and schema) | The library repository policy and `CONTRIBUTING.md` redirect large media to digest-pinned release artifacts outside Git history; the catalog schema rejects artifacts without a lowercase 64-hex digest, with zero or over-limit size, or on non-HTTPS/userinfo URLs. No automated pull-request size gate exists in this repository. |
| EC-100 | PASS (core layer) | Export planning blocks unknown redistribution rights, missing license text and `LicenseRef` without text; a catalog entry with an empty license does not verify. No curated-publication CI or human review queue exists in this repository, so "pending review" is enforced only as a block, not a queue. |

No native desktop, GPU or assistive-technology result is claimed. macOS/Linux variants are deferred by user decision.

### QA-119 scenario status (EC-091 to EC-095)

`tests/quality/catalog_distribution_ec091_095.rs` (registered as the `catalog_distribution_ec091_095` test of `ascii-runtime`, which requires the optional `catalog` feature; run `cargo test -p ascii-runtime --features catalog --test catalog_distribution_ec091_095 -- --nocapture`) exercises the scenarios on a Windows 11 x64 headless CPU harness. Fixtures are throwaway Ed25519 keys in a nonproduction trust namespace, synthetic package bytes and reserved `.test` URLs; the network is a scripted `CatalogTransport` or byte buffers, never a real socket. Receipts are in `tests/evidence/qa-119/`; each carries the source, test-binary and fixture SHA-256 values. They are automated regression evidence from `claude-agent`, not independent human review.

| ID | Status | Scope of the evidence |
|---|---|---|
| EC-091 | PASS (automated, simulated denial) | Every request fails closed after the bounded attempts (`Connect`, `Timeout`; `Tls` is not retried; cancel stops the loop) with no cache entry. Trust state, installed library and the earlier verified catalog are unchanged, and every `CoreOperation` still accepts local sources. A real firewall-denied run of the desktop app is NOT run (no wallpaper host exists on `main`). |
| EC-092 | PASS (automated) | 11 bad-signature or untrusted-key cases (attacker key under a trusted id, unknown id, root key as catalog signer, flipped/truncated/garbage signature, replay over other or padded bytes, wrong domain, wrong scheme, untrusted catalog id) are rejected before any install; trust state and library are unchanged; the genuine pair installs and a tampered artifact is still refused. |
| EC-093 | PASS (automated) | Older sequence gives `Rollback`, reused sequence `SequenceReuse`. An expired or forward-dated catalog reports `Expired`/`NotYetPublished`, `authorize_install` returns `MetadataNotFresh`, entries stay browsable and installed art is byte-identical; a newer catalog restores installs. The "warn" half is the `Freshness` value only; no UI is exercised. |
| EC-094 | PASS (automated) | 22 hostile redirect targets (unapproved, private/loopback/link-local IPs, `localhost`, other port, look-alike host, credentials, `http`/`ftp`/`file`, protocol-relative, traversal, query) give `RedirectRefused` after exactly one request; the hop limit holds; an approved origin and same-origin path are followed; signed entries naming unapproved or private origins are rejected at verification. |
| EC-095 | PASS (automated) | Portal HTML in place of the catalog fails the signature gate, in place of a package fails size (and, when padded to the same size, SHA-256) before archive parsing, and is `NotZip` for the archive inspector; 4xx portal statuses, retried 511 and redirects to portal pages are refused; oversized bodies are refused; the library is unchanged. Nothing in the harness executes package content. |

The runtime `CatalogClient` performs no content-type check by design: HTTP 200 portal bytes are handed back and rejected by the signature, size and hash gates. macOS and Linux runs, independent review and any real-network or firewall evidence are deferred or not claimed.

## CLI and diagnostics

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-101 | P1 | Binary stdout combined with JSON | Usage error rather than corrupt output |
| EC-102 | P0 | ANSI escapes inside metadata/name | Sanitize terminal output |
| EC-103 | P0 | Wrong user/session IPC peer | Reject before command processing |
| EC-104 | P0 | Message length/nesting flood | Bound and disconnect safely |
| EC-105 | P0 | Stale endpoint or multiple instances | Validate ownership; one controller |
| EC-106 | P1 | Ctrl+C during export | Cancel cleanly; keep previous target intact |
| EC-107 | P1 | Batch contains good and bad files | Per-item outcomes and nonzero aggregate status |
| EC-108 | P0 | Diagnostics includes sensitive local path | Redact by default; preview explicit export |
| EC-109 | P0 | Controller dies while host continues | Host notices owner loss and exits/falls back |
| EC-110 | P0 | Media worker sends invalid shared buffer | Consumer validates dimensions/extent/generation |

## UX and accessibility

| ID | Priority | Condition | Required outcome |
|---|---|---|---|
| EC-111 | P1 | Keyboard-only first run and stop | All essential flows work without pointer |
| EC-112 | P1 | Screen reader on advanced control | Name/role/value/bounds announced |
| EC-113 | P1 | Reduced motion enabled mid-animation | Switch to safe reduced behavior immediately |
| EC-114 | P1 | Long translated labels/RTL UI | No clipped mandatory controls or wrong order |
| EC-115 | P1 | UI scale large on small monitor | Scrollable usable layout, visible focus |
| EC-116 | P1 | Many animated gallery entries | Static thumbnails by default, bounded preview work |
| EC-117 | P1 | Unsupported optional reaction | Clear requested/effective distinction |
| EC-118 | P1 | Unsaved draft then switch output | Prompt save/discard, never apply to wrong output |
| EC-119 | P0 | Delete managed entry referencing original media | Original remains untouched |
| EC-120 | P0 | Uninstall with active wallpaper/autostart | Clean owned surfaces/startup, explicit data retention choice |

### QA-124 scenario status (EC-116 to EC-120)

Procedures and receipt index are in [`tests/platform/ux_accessibility.md`](../../tests/platform/ux_accessibility.md). EC-119 (P0) and EC-120 (P0) now have automated receipts that run the real code; the native receipts still need a named Windows host and a reviewer.

- EC-119: `tests/quality/qa_automatable_scenarios.rs` (`ec_119_...`, `cargo test -p ascii-package --test qa_automatable_scenarios ec_119 -- --nocapture`) deletes a managed entry that references original media with `Library::remove_entry` on a real library. The managed tree and index entry go; the referenced original (outside the library, and inside the library folder) is byte-identical with the same modification time, its neighbour and a second managed entry are untouched, and the result survives a reopen. Receipt: `tests/evidence/qa-124/ec-119.json`. The earlier plan-level test stays as supporting coverage.
- EC-120: `apps/asciiwall/tests/setup_lifecycle.rs` (`owned_data::ec_120_*`, `cargo test -p asciiwall-windows --test setup_lifecycle owned_data -- --nocapture`) installs and uninstalls with the real `asciiwall-setup` install engine against a private registry hive and a temporary profile, with the app running and seeded settings, cache, a managed library holding a referenced original, another application's folders and startup entry, and a user file in the install root. With default choices only the owned surfaces and files go and settings, library and cache are kept; with every choice made only those owned folders go; an original inside the library folder keeps its folder. The referenced original, the foreign data, the foreign startup entry and the restored association handler are never touched. Receipt: `tests/evidence/qa-124/ec-120-automated.json`. The native EC-120 receipt (`ec-120.json`) stays NOT RUN: it needs a real active wallpaper changed externally on a named host and a reviewer.
- EC-116, EC-117 and EC-118 keep their earlier automated results; their native receipts also need a named host and reviewer. Receipts are in `tests/evidence/qa-124/`. macOS/Linux variants are deferred by user decision.

## Execution record fields

For each run record case ID, engine commit/binary hash, fixture hash, OS/session/compositor/GPU, permission state, observed outcome, pass/fail, evidence location, issue, reviewer, and date. Automatable tests belong in CI; native-shell and accessibility tests retain a manual script and reproducible setup.

Use the [acceptance criteria](acceptance-criteria.md) to decide release readiness. A documented limitation cannot waive archive escape, unauthorized observation, destructive file loss, or a desktop that cannot be recovered.

## Execution record: glyphs and rendering EC-016 to EC-020 (QA-104)

Recorded 2026-12-14 against `main` at `ab8415bc` plus the QA-104 test file `crates/ascii-render/tests/qa_104_glyph_rendering.rs`. Host: Windows 11 x64 (build 26300), standard user, no elevation; GPUs reported by the OS: Intel UHD Graphics 32.0.101.7026 and NVIDIA GeForce RTX 3050 6GB Laptop 32.0.16.2124. Adapter-gated tests ran offscreen on a real wgpu adapter (the harness does not record which of the two adapters was selected), so they are not native-surface evidence. Reviewer: none yet; every row is "automated component evidence, awaiting independent review", not a final pass. macOS and Linux are deferred by user decision.

Pinned fixture: synthetic font from `crates/ascii-convert/tests/support/synthetic_font.rs`, SHA-256 `c90ae34f722cdf8d9bc9ee9242fe6c54961bf1e123a999f59290e433666dbef3`. QA-104 test file SHA-256 `4aa14540b4d07e455599c1bb17923c11417b0fadca0e36ebd38587899ab0514a`.

Reproduce (from the repository root, with `CARGO_TARGET_DIR` set to a private directory):

```
cargo test -p ascii-render --test qa_104_glyph_rendering
cargo test -p ascii-render --lib
cargo test -p ascii-render --test surface_recovery
cargo test -p ascii-render --test surface_recovery -- --ignored      # real adapter, offscreen
cargo test -p ascii-render --test glyph_render -- --ignored --exact <name>   # real adapter
cargo test -p ascii-convert --test glyph_table
```

| ID | Owning tests | Observed on this host | Automated result | Native-manual receipt |
|---|---|---|---|---|
| EC-016 (P0) | `qa_104_glyph_rendering`: corrupt, truncated, bit-flipped and out-of-range-directory fonts; oversize byte budget; work-budget rejection. `glyph_table::resource_limits_and_cancellation_fail_before_publishing_a_table` | Typed `Error` for every structural corruption; 16 MiB + 1 and 32 MiB inputs return `BudgetExceeded(EncodedBytes)` before parsing; zero/one/sixteen work units reject before a table is published; no panic | Pass | Not performed: needs a named claimed-support host walkthrough with a reviewer |
| EC-017 (P0) | `renderer::tests::limits_and_budget_fail_before_allocation`, `padded_atlas_staging_is_preflighted_at_exact_budget_and_device_limits`; `surface_recovery::device_limits_are_checked_against_the_downlevel_baseline`; adapter-gated `glyph_render::narrow_atlas_budget_boundary_and_gpu_copy` | Device-limit and budget violations return `DeviceLimit`/`BudgetExceeded` from the plan step, before any GPU buffer or texture is created; exact-budget boundary accepted | Pass (adapter test ran offscreen) | Not required by the test plan (integration) |
| EC-018 (P0) | `surface_recovery`: `injected_lost_and_outdated_surfaces_recover_on_the_next_valid_generation`, `device_loss_and_migration_reject_stale_frames_and_rebuild_resources`, `device_recreation_failures_are_bounded_then_fall_back`, `no_adapter_exposes_explicit_fallback_and_leaves_host_stoppable`; adapter-gated `offscreen_device_replacement_rebuilds_atlas_and_rejects_retired_generation` | Scripted lost/outdated/timeout/suboptimal outcomes recover on a new generation; stale frames rejected; recreation attempts bounded, then explicit fallback; offscreen device replacement rebuilt the atlas on a real adapter | Pass (scripted host plus offscreen device) | Not performed: a native surface lost/outdated trigger on a named host with a reviewer has not been run |
| EC-019 (P1) | `surface_recovery::zero_size_target_idles_for_sixty_simulated_seconds_then_resumes_on_new_generation`, `device_loss_while_minimized_defers_replacement_until_restore`; `presenter_contract::twenty_fps_scene_on_144_hz_output_redraws_on_deadlines_not_refreshes` | 3600 consecutive steps at zero size return `Wait` with no new devices, surfaces or configurations; resume produces a new generation | Pass | Not required by the test plan (integration) |
| EC-020 (P0) | adapter-gated `glyph_render`: `same_device_font_rotation_reuses_idle_atlases`, `two_device_font_switch_rejects_stale_frames_and_reclaims_retired_atlases`, `queued_atlas_work_pins_cache_entry_after_renderer_drop_until_poll`, `same_device_cache_reuses_fingerprints_and_rejects_generation_without_replacement` | Old atlas stays alive while queued work references it and is reclaimed only after the last contribution; stale-generation frames are rejected | Pass (offscreen, real adapter) | Not required by the test plan (integration) |

Remaining before QA-104 can close: independent reviewer and date for each row, and the native-manual receipts for EC-016 and EC-018 on a named claimed-support Windows host (real surface loss/outdated trigger, sanitized trace via `scripts/evidence.py record`). These are not fabricated here.
