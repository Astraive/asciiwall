# License review and redistribution ledger (REL-002)

Status: tooling and ledger landed; legal review and built-artifact comparison are **not run**. This is a provenance record, not legal advice. Source of truth for rights facts remains [rights-and-third-party-inventory.md](../tech-stack/rights-and-third-party-inventory.md); this document adds the machine-checked ledger and the release procedure.

## What exists

| Item | Location |
| --- | --- |
| Versioned ledger (Rust packages for every feature on `x86_64-pc-windows-msvc`, FFmpeg profile, fonts, fixtures, packaging inputs, distribution inventories) | `docs/delivery/license-ledger.json` |
| Generator, staleness/policy gate, notice renderer, shipped-bytes verifier | `scripts/license_ledger.py`, tests in `scripts/test_license_ledger.py` |
| Notice and source-offer inputs | `packaging/third-party-notices/` |

Commands: `generate` rewrites the ledger from `cargo metadata --locked --all-features`; `check` fails if the committed ledger is stale (Cargo.lock hash, any package, licence, scope, enabled feature, fixture or packaging-input hash) or a policy gate trips (undeclared licence, unreviewed copyleft, bundled font without manifest, GPL/nonfree FFmpeg, a patent review marked complete without a named reviewer); `notices` renders `THIRD-PARTY-NOTICES.txt`; `verify-artifact <dir>` hashes every file of an unpacked distribution and rejects files absent from the ledger, fonts, missing notices, unfilled source offers, FFmpeg flags/components differing from the reviewed profile, and DLL hashes that differ from `ffmpeg-provenance.json`. Cargo metadata alone is never accepted as the shipped inventory.

## FFmpeg review (Windows x64)

- Reviewed profile: FFmpeg 9.1 from the signed upstream archive, unpatched, dynamic, LGPL-2.1-or-later only (no `--enable-gpl`, `--enable-version3`, `--enable-nonfree`); IVF demuxer, VP8/VP9 decoders, VP9 parser and `vp9_superframe_split`; no encoders, muxers, protocols, hardware accelerators, platform-native codecs or third-party codec libraries. The exact flags are pinned in the ledger and mirrored from `tools/ffmpeg/build.ps1`; any difference fails `verify-artifact`.
- Obligations recorded: ship the LGPL text and notice, provide corresponding source or a written offer including configure options, keep DLLs replaceable beside the worker.
- Patent and target-jurisdiction position: **pending review**. No clearance is claimed. A named independent compliance reviewer must record the outcome (`patent_review.reviewer` / `reviewed_on`) before any public release.

## Fonts, artwork and fixtures

- No font, icon, scene or artwork is bundled; `assets/bundled-font-manifests/` has no manifests. Adding one requires its manifest in the same change, and `check`/`verify-artifact` reject a font without one. Reserved names, attribution and change indications live in that manifest.
- Fixtures are repository-generated or CC0-generated and are never shipped; each carries a SHA-256 in the ledger. Fuzz-corpus seeds are recorded as "origin not independently audited", not as cleared.

## Acceptance status

| Criterion | Status |
| --- | --- |
| Versioned SBOM/ledger with revision, architecture, features | Met for Windows x64 and portable crates |
| FFmpeg GPL/non-GPL feature review, no blanket legal claims | Feature review met; patent/jurisdiction review **pending counsel** |
| Font rules and exclusion of unclear rights | Met (no fonts bundled; gate enforced) |
| Notices/source offers/build config in distributions; shipped inventory matches ledger | Tooling and templates met; comparison against a real built candidate **not run** (no candidate package exists) |
| Reviewer-linked evidence for the release-acceptance procedure | **Not run**: needs a built artifact and an independent reviewer |

macOS and Linux distributions are deferred by user decision and have no inventory.
