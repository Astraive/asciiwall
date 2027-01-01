# Rights and third-party inventory (LEG-001)

Snapshot: 2026-12-13, taken from `main` at the time of writing (`Cargo.lock` committed). This is a provenance record, not legal advice or a clearance. Where a fact could not be established from the repository it is marked **unresolved**; unresolved rights block distribution of the affected component or asset and must not be filled in by assumption.

## 1. Application code licence

| Item | Evidence | Status |
| --- | --- | --- |
| Root `LICENSE` | MIT, copyright 2026 Astraive | The only licence text in the repository. It is the effective grant for application source today. |
| `LICENSE-APACHE` | Not present | **Unresolved.** No Apache-2.0 text has been reviewed or committed. |
| `ascii-config`, `ascii-convert`, `ascii-platform`, `ascii-render`, `ascii-scene` manifests | `license = "MIT OR Apache-2.0"` | **Inconsistent** with the repository: the Apache-2.0 option is declared but no Apache-2.0 file or owner decision backs it. |
| `ascii-media` manifest | `license = "MIT"` | Matches `LICENSE`. |
| `ascii-core`, `ascii-ipc`, `ascii-runtime` | `publish = false`, no `license` field | Not published; field should be set once the decision below is made. |

### Decision required from the repository owner

Choose exactly one before any binary or crate distribution:

1. **MIT only.** Keep `LICENSE`; change the five `MIT OR Apache-2.0` manifests to `MIT`; add `license = "MIT"` to the three unpublished crates.
2. **MIT OR Apache-2.0.** Add a reviewed, unmodified `LICENSE-APACHE` (Apache License 2.0 text from apache.org) and a `LICENSE-MIT` copy of `LICENSE` (or keep `LICENSE`), state the dual licence and the contribution clause in `README.md` and `CONTRIBUTING.md`, set `ascii-media` to `MIT OR Apache-2.0`, and add `license` to the three unpublished crates.

Until the owner records the choice here, the working assumption is MIT (the committed file) and the Apache-2.0 option in manifests must not be relied on by downstream users. Changing the licence of already-published history is an owner/legal decision and is not made by this inventory.

### Attribution policy

- Application source files carry no per-file licence headers; the root licence file governs.
- Every distributed artifact ships a third-party notices file and an SBOM generated for that artifact (see section 5), not a repository-wide list.
- Contribution-ownership terms are **unresolved** and belong with the licence decision above; `CONTRIBUTING.md` currently states none.

## 2. Engine code versus artwork rights

The engine repository (`Astraive/asciiwall`) distributes **code**. Community wallpaper artwork lives in `Astraive/asciiwall-library` and is licensed per asset (CC0 / CC BY / CC BY-SA ledgers, see `docs/library/licensing-and-attribution.md`). Consequences:

- The engine licence does not grant, and must not be read as granting, rights in any library artwork; creators retain ownership of their submissions.
- Asset licences are recorded independently of the engine licence. A share-alike (CC BY-SA) asset does not change the engine licence and is not bundled into it.
- Conversion output derived from an asset inherits that asset's attribution/share-alike obligations.

## 3. Bundled assets

| Class | Present in repository | Rule |
| --- | --- | --- |
| Third-party fonts | **None** | None may be added until the licence (for example SIL OFL reserved names and notice retention), embedding/export constraints and source are recorded in `assets/bundled-font-manifests/`. System fonts are user-local and never redistributed. |
| Icons and first-run images | AsciiWall brand assets only (section 4a) | First-party artwork owned by Astraive; any third-party icon or image needs provenance, licence, hash and redistribution conditions first. |
| Test fixtures | 3 synthetic TOML files; 1 source-generated font (see section 4) | Repository-authored only; see `tests/fixtures/README.md`. |

## 4. Fixture inventory

All fixtures are authored in this repository; no third-party media, fonts or captured content is committed.

| Path | SHA-256 | Provenance | Shipped in artifacts |
| --- | --- | --- | --- |
| `crates/ascii-config/tests/fixtures/synthetic-v1-defaults-and-absent-consent.toml` | `30a28c33c4f85086e7ed4a8fab73204fe3c638ccabe9c1a4decdaf962860be87` | Synthetic, repository-authored | No (test only) |
| `crates/ascii-config/tests/fixtures/synthetic-v1-explicit-overrides.toml` | `54a9627b22429de8601a7a1c8e6be6bac7d58a74dfdd21fdb0014b2ddee6ee2e` | Synthetic, repository-authored | No |
| `crates/ascii-config/tests/fixtures/synthetic-v2-defaults-and-absent-consent.toml` | `ad913c8c00b9a418b20380b0bb794ca1293e2d5ecbc9cbb1e6061ab30e894434` | Synthetic, repository-authored | No |
| `crates/ascii-convert/tests/support/synthetic_font.rs` | `b77dc05dea837a4abcc03f20d6412290640d22a7885daf8a1783d7da5ab8476b` | Generates a tiny TrueType font from source constants (no third-party font data) | No |

Image and video decode tests generate their inputs in code (the dev-only `mozjpeg` encoder is used to produce JPEG test data at test time and is not linked into any distributed artifact). The restricted-fixture rule (section 6) applies to any future fixture.

## 4a. Brand assets (APP-001)

The AsciiWall logo files are first-party artwork of Astraive, copied unchanged from the project's
brand source folder. They are not third-party material. As with library artwork (section 2), the
code licence of section 1 is not read as granting rights in them; using the logo outside AsciiWall
needs the owner's permission. The ICO holds the
16 to 256 px sizes; `apps/daemon/build.rs` compiles it into the executables' resources, and a test
checks every size is present.

| Path | SHA-256 | Use | Shipped |
| --- | --- | --- | --- |
| `assets/branding/asciiwall-logo-16.png` | `8eac3c9faf9939500352359e3cb2dcfc8d9607364f073eac0ea661604fe7f562` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-logo-24.png` | `fa7d577d64ac6cca0032b5c3ee5389243cd31b831e588833436d07360b5e7e4d` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-logo-32.png` | `45f5168ed59053de612c250d429456bf2e89316f87dd400712bb2a1ade0ab6e9` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-logo-48.png` | `6dc32a3b73e65c063585830f0323e68016a9f7f2007098fe35000b1d7e9abce7` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-logo-64.png` | `77bbd4c50aec01f7882a41c609138e90218c85762035e280960ca4ccf2b58054` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-logo-128.png` | `0cb072ee56fa34c518408b4a35f8708ccd859ca415c0cd567ca03e8dd107c806` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-logo-256.png` | `935ba7a5e153c8251c3379a807cfc3dabbd7ea4a4b72bf95cc321148fcc4087f` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-logo-512.png` | `4d7778cdd00b45094fa7fb87e0f98bb90e576b31b26d8af991c84135ddf857aa` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-logo-1024.png` | `0469236d1a5c96e2d95e1fa2e76582075285e7542fae2b6b1ec56d22d3d5862e` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall-mark.png` | `715281cb3aff832e858c90d9638298adfbdfa062ce3bcd8133a3b8685321c235` | Brand source for the settings app (APP-002) | Not yet |
| `assets/branding/asciiwall.ico` | `6a6cf1fb403645585ed2ffd21349b9f6e4945ace5e80ded29ac29de5f0999047` | Embedded as the icon of `asciiwall-daemon.exe` and `asciiwall-setup.exe`; tray icon | Yes (inside the executables) |

## 5. Dependency and native-library inventory

### Rust crates (from `cargo metadata --locked`, third-party packages only)

Declared SPDX expressions in `Cargo.lock` resolve to these licence families:

| Declared licence | Packages (count) |
| --- | --- |
| `MIT OR Apache-2.0` / `Apache-2.0 OR MIT` / `MIT/Apache-2.0` and variants adding `Zlib`, `0BSD`, `BSD-2-Clause`, `Unlicense`, `LLVM-exception` | remainder (roughly 190) |
| `MIT` | 19 |
| `Apache-2.0` only | 6 (`codespan-reporting`, `gl_generator`, `glutin_wgl_sys`, `khronos_api`, `spirv`, `unicode-general-category`) |
| `Unicode-3.0` (ICU4X data and code) | 20 |
| `Zlib` | 3 (`foldhash`, `slotmap`, `zlib-rs`) |
| `ISC` | 2 (`libloading`) |
| `BSD-3-Clause OR Apache-2.0` | 2 (`moxcms`, `pxfm`) |
| `CC0-1.0` | `hexf-parse`; `dunce` is `CC0-1.0 OR MIT-0 OR Apache-2.0` |
| `IJG` / `IJG AND Zlib AND BSD-3-Clause` | `mozjpeg`, `mozjpeg-sys` (dev-dependency of `ascii-media` only; not distributed) |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | `r-efi` (offered under MIT or Apache-2.0; LGPL option not elected) |

No third-party package in the lock file declares a GPL, AGPL, SSPL or missing licence. The per-release inventory must be regenerated for the exact feature set of each artifact (for example with `cargo metadata` or `cargo about`) and reviewed, because optional and target-specific packages differ per build. Apache-2.0-only and Unicode-3.0 packages require their notices to be carried in the third-party notices file.

### Native: FFmpeg (optional `video-ffmpeg` feature, Windows x64 MSVC only)

- Rust binding: `ffmpeg-sys-next = 9.1.1`, default features off, `avformat` only; no higher-level wrapper is shipped.
- Native build: FFmpeg 9.1 from the signed upstream release archive, dynamic LGPL-only x64 build; libraries `libavutil`, `libavcodec`, `libavformat`; IVF demuxer, VP8 and VP9 decoders, VP9 parser and `vp9_superframe_split`; GPL and nonfree options disabled; `build.ps1` contains no patch step; no encoders, muxers, protocols, hardware accelerators, `swscale`/`swresample` or assembly.
- Exact configure flags, toolchain identities and the SHA-256 of headers, import libraries and DLLs are written by `tools/ffmpeg/build.ps1` to `ffmpeg-provenance.json` and must travel with the worker package together with `COPYING.LGPLv2.1`.
- Licence implications recorded: LGPL-2.1-or-later with dynamic linking; the redistributor must provide the notice, corresponding source (or a written offer) for the exact redistributed FFmpeg version and its configure options, and a way for users to replace the DLLs. Any change to the configure flags (enabling GPL or `--enable-nonfree` components, static linking, extra codecs or patches) changes these obligations and requires a new review before that build is distributed.
- Patent and codec-royalty clearance is **not** established by this record. **Unresolved** for any codec beyond VP8/VP9, and for VP8/VP9 until counsel confirms.
- MOV and other containers are unsupported and therefore not covered.

### Other native components

`wgpu`/graphics drivers, Windows system libraries and platform SDK headers are used through system or crates.io interfaces and are not redistributed by this repository. macOS and Linux native dependencies are **unresolved**: no macOS or Linux artifact exists and no inventory has been produced for them.

## 6. Distribution gates (feeds REL-002)

For every release artifact, `REL-002` must reconcile this document against the artifact contents and fail the release if any of the following holds:

1. A distributed component or asset has no recorded source, licence and notice.
2. A fixture or asset marked restricted, or whose provenance or redistribution permission is unresolved, appears in the artifact. Restricted or unresolved items stay in the repository only if they are not shipped, or are removed.
3. The FFmpeg build configuration differs from the reviewed profile above without a recorded licence review.
4. The artifact lacks its own SBOM and third-party notices file.
5. A font or image is bundled without a manifest in `assets/bundled-font-manifests/` (fonts) or a provenance ledger entry (images/icons) containing source URL, licence identifier, licence text copy, copyright holder, SHA-256, and export/embedding constraints.

Unresolved items from this document at the snapshot date:

- Application licence choice (section 1) and the manifest/licence-file mismatch.
- Patent/codec clearance (section 5).
- macOS and Linux native dependency inventory (section 5).
- Per-artifact SBOM and notices: ledger, generator and verifier landed (`docs/delivery/license-review.md`); built-candidate comparison and counsel review pending.
