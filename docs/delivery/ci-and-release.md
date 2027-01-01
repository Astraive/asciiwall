# Continuous integration and release engineering

## CI layers

| Pipeline | Trust level | Checks |
|---|---|---|
| Pull request | Untrusted | Formatting, lints, portable tests, schema/fixture checks, license/advisory scan, bounded fuzz smoke |
| Native build matrix | Untrusted or isolated reviewed code | Windows/macOS/Linux compile, codec linkage, feature combinations |
| Integration CI | Read-only | Windows, Linux and macOS workspace tests; native GPU/media smoke tests require separately qualified hosts |
| Release preparation | Trusted protected commit | Reproducible builds, SBOM/notices, artifact inventory, clean-machine install tests |
| Signing/publication | Restricted trusted job | Verify artifact hashes/provenance, sign, publish, attest |
| Library release | Separate trusted workflow | Pinned packer, rights-approved assets, package validation, signed static catalog |

Untrusted PRs never receive signing keys or release-write credentials. Do not execute PR checkout with privileged `pull_request_target`. [S43](../research/source-register.md#s43) Separate caches/artifact channels by trust context and revalidate what enters signing.

## Workflow implementation map

| Layer | Workflow | Notes |
|---|---|---|
| Pull request | `repository-checks.yml`, `security-analysis.yml` | `contents: read`, no secrets, no caches shared with privileged jobs. `scripts/check-workflows.py` lints trust rules. The settings frontend job installs the pinned pnpm lockfile without lifecycle scripts or shared caches, checks the production npm licenses, and runs formatting, lint, types, tests and a frontend build. It does not build a native app or produce release artifacts. |
| Native build matrix | `native-build-matrix.yml` | Compile/link of the default feature set per target triple; caches disabled. |
| Integration CI | `integration.yml` | Push to `main` or manual dispatch; runs `cargo test --locked --workspace` on Windows, Linux and macOS. Results appear in Actions and Checks, without deployment records. |
| Release preparation | `release-prepare.yml` | Protected ref only; locked build, `--remap-path-prefix`, fixed `SOURCE_DATE_EPOCH`, `scripts/release_manifest.py generate`. |
| Signing/publication | `release-sign-publish.yml` | Manual, `release-signing` environment; re-verifies the manifest digest and every artifact hash (`release_manifest.py verify`) before attesting. Key operations are not implemented yet (REL-003 to REL-006). |
| Library release | `library-release.yml` | Separate workflow and environment; fails until the library tickets implement it. |

Feature jobs: only the default feature set is compiled per target. Backends such as `ascii-media/video-ffmpeg` need the pinned native worker package and get dedicated jobs when it exists; `--all-features` is rejected by the lint. The `wgpu` and `raw-window-handle` versions (the daemon graphics family; `egui` is superseded by ADR 0005) are exact-pinned in Cargo.toml and must be bumped together in one reviewed change; git/branch dependencies are not allowed.

The reproducibility figure is measured by diffing manifests from independent builds; the manifest records toolchain, `Cargo.lock` hash, features, targets and per-file SHA-256.

A maintainer must configure reviewer protection for the release environments (`release-preparation`, `release-signing`, `library-release`). The integration workflow uses no environment or release credentials. Not yet done: the sandbox fork-PR exercise.

Rust advisory and license gate (REL-001, REL-002, REL-009). The untrusted `security-analysis.yml` job `rust-advisories-and-licenses` installs exactly `cargo-deny 0.20.2` and `cargo-audit 0.22.2` (`cargo install --locked --version`). It then runs `scripts/advisory_receipt.py --fetch` and uploads `advisory-receipt.json`. The policy is in `deny.toml`:

- vulnerabilities and yanked versions fail;
- unmaintained notices fail for direct workspace dependencies, except the reviewed `ttf-parser` exception;
- licenses outside the ledger-reviewed allowlist fail;
- crates.io is the only source, with no git dependencies;
- wildcard versions fail.

The receipt records both tool versions, the revision and commit time of each advisory database, the `Cargo.lock` and `deny.toml` digests, and every finding id. A clean scan against a database older than 7 days is `stale`, not `pass`. Offline local run against the databases already on disk: `python scripts/advisory_receipt.py --allow-stale`. Policy and parser tests: `python scripts/test_advisory_receipt.py`. A clean receipt means no match in that database snapshot, not that no vulnerability exists.

## Suggested development commands

These are future-repository commands after the relevant crates/tests exist:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p ascii-package --test archive_import
cargo test -p ascii-media --test clip_codec
cargo test -p ascii-config --test settings_resolution
```

Add feature-matrix jobs rather than blindly assuming `--all-features` is meaningful when native backends are mutually exclusive. Advisory/license tools require their own pinned installation and policy. Known-advisory scanning is useful but not proof of absence of vulnerabilities. [S62](../research/source-register.md#s62)

## Build reproducibility

Pin Rust toolchain, Cargo.lock, native codec source/configuration, target triples, environment-sensitive build inputs, and packaging tools. Record hashes and features in a release manifest. Source timestamp/absolute-path normalization can matter for reproducibility; measure rather than promise byte-identical binaries across arbitrary systems.

Do not reference moving branch names as production dependencies. Review graphics family updates together so wgpu/egui/raw-window-handle types remain coherent (egui was dropped by ADR 0005; the settings-app Tauri/WebView2/Vite family is reviewed together under APP-002). [S25](../research/source-register.md#s25) [S34](../research/source-register.md#s34)

## Test artifacts

Retain machine-readable test/benchmark reports, sanitized native test evidence, golden diffs, schema versions, and failure logs with bounded retention. Never upload user media or personal window/input traces as CI artifacts. Use small rights-cleared fixtures.

Build attestations can establish provenance of produced artifacts, not that their code or artwork is harmless. [S61](../research/source-register.md#s61) Document how a user verifies the downloaded release and its checksum/signature.

## Release checklist

Version and changelog match; all in-scope P0 gates pass; support matrix names tested tuples; package/scene/clip/IPC/config versions agree; dependency and license inventory complete; app/helpers signed where required; offline clean-machine paths pass; downgrade behavior documented; recovery and uninstall tested; catalog keys protected.

A failed platform job may result in that platform remaining experimental or omitted, not an unqualified all-platform release. Security or destructive-data failures cannot be waived by relabelling a build 'beta'.

### Release manifest verification (REL-006)

`cargo run -p xtask -- verify-release <manifest.json> [--root <artifact dir>]` runs `xtask::release::verify_release`. It requires exact (non-range) source/toolchain/target/feature/native-build/helper/codec/contract/clip versions, a SHA-256 inventory containing controller, native host, restricted media worker, CLI, scenes, fonts and notices, reviewed codec pins, passing H02/H04/H05/P08 evidence, passing offline launch/import/play/export and startup/update/uninstall smoke evidence, a tested downgrade and read-only policy, and (release channel) a signature record whose signed digest equals the SHA-256 of the manifest bytes read. Package/signing/notarization receipts are required only for advertised platforms. Unsigned or development-channel manifests yield a receipt labelled `development`. The receipt is release input and never sets support promotion (H08). With `--signature <sig> --public-key <key>` it also runs `xtask::signing::verify_release_signed`: a detached Ed25519 signature over the exact manifest bytes must verify against the pinned public key (strict verification), and the receipt then reports `signature_verified: true`. `xtask sign-file <file> --key <protected secret key>` is the signing hook for manifests and Windows payload inventories (`xtask verify-file` checks one); which key is the production release key is a release-owner decision and no key is committed. Authenticode signing of Windows binaries is the `packaging/windows/stage-portable.py --sign` hook. The smoke and gate evidence is recorded by the native runs, not produced by this verifier.
