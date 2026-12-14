# Signed manual update, rollback and data-safe removal (REL-007)

Status: partial. The replacement/rollback/removal policy is implemented and tested in
`xtask/src/update.rs` (`cargo test -p xtask --test update_rollback`, 13 tests, run on
Windows 11 x64 against temp directories). The per-user installer now exists (REL-003): uninstall
of an active or crashed app is applied by `asciiwall-setup.exe uninstall` and exercised end to end
(see [Windows install](windows-install.md)). Signature state for an update is derived
cryptographically by `xtask::signing::signature_state` (detached Ed25519 over the exact bytes).
No production signing key exists yet (#36, a release-owner decision), so the real-host rows below
are not-run. macOS/Linux deferred by user decision.

## Policy
- Updates are explicit manual downloads. Automatic self-update is out of scope.
- `apply_update` refuses unless the SHA-256 matches and the signature state is `Verified`.
  `xtask::signing::signature_state(bytes, signature, pinned_key)` is the only producer of
  `Verified`: it verifies a detached Ed25519 signature over the exact candidate bytes.
  Nothing is written to the install before both checks pass.
- Replacement stages `<exe>.new`, re-hashes it, preserves the old executable as
  `<exe>.prev` (temp file plus rename), journals `<exe>.update-journal`, then swaps with one
  atomic rename. `recover_interrupted` resolves any crash to a complete old or new binary
  and restores from a verified `.prev` if the executable is damaged; otherwise it reports
  `Unrecoverable` rather than guessing.
- `rollback_binary` restores `.prev` only after re-verifying its digest, and keeps the
  replaced binary as the new `.prev` (reversible).
- Config and package versions newer than the running binary yield `Access::ReadOnly`; they
  are never migrated or rewritten on downgrade. Package libraries are immutable and independent
  of binary trust: no update or rollback code path touches them (test asserts byte identity).
- Uninstall (`plan_uninstall`): stop owned workers/surfaces, remove only startup/association
  entries whose value is still the one we wrote, leave entries another app took over, restore
  the wallpaper only if it is still the one we applied (external change wins), prompt for
  settings, cache and library separately, never delete originals (`delete_owned_data` refuses
  paths outside the app data root or containing a referenced original).

## Automated results (Windows 11 x64)
| Scenario | Test | Outcome |
| --- | --- | --- |
| Invalid/missing signature, wrong digest | `invalid_signature_or_digest_never_touches_install` | pass |
| Disk full while writing | `disk_full_leaves_old_install_and_no_partial_stage` | pass |
| Crash at each step | `crash_at_every_step_recovers_to_whole_old_or_new` | pass |
| Torn executable | `damaged_install_is_restored_from_verified_previous` | pass |
| Rollback | `rollback_restores_verified_previous_and_is_reversible` | pass |
| Newer config/package | `newer_config_and_packages_are_read_only_never_rewritten` | pass |
| Data untouched by update | `executable_update_and_rollback_leave_config_and_library_byte_identical` | pass |
| Uninstall, external wallpaper change, crash | `uninstall_*` | pass |
| Originals protected | `data_deletion_never_removes_originals_or_outside_paths` | pass |
| Signature state from detached Ed25519 verification | `signing::tests::update_signature_state_comes_from_verification` | pass |
| Real uninstaller, app running (stopped, owned entries removed, previous handler restored, data prompts separate) | `setup_lifecycle::uninstall_while_the_app_is_running_stops_it_and_removes_only_owned_surfaces` | pass |
| Real uninstaller after a crash, foreign startup entry kept | `setup_lifecycle::uninstall_after_a_crash_with_a_foreign_startup_entry_leaves_that_entry` | pass |

The uninstaller rows run the real `asciiwall-setup.exe` against a private registry hive and
redirected profile folders; the "running app" is a process started from the install root.

Not run: power-loss on real hardware, Authenticode verification of a signed build, and an
uninstall on a named clean machine with a real wallpaper changed externally and reviewer sign-off.

## Manual verification (user, before replacing the app)
1. Download the binary, its release manifest and the detached signature from the release page.
2. Verify the signature using the documented tooling (`signtool verify /pa /v asciiwall.exe`
   once Authenticode signing exists; until then the build is unsigned and says so) and the
   detached manifest signature: `cargo run -p xtask -- verify-release manifest.json --signature
   manifest.json.sig --public-key <pinned release key> --root <dir>` (receipt shows
   `"signature_verified": true`).
3. Check the digest: `Get-FileHash -Algorithm SHA256 asciiwall.exe` (or `certutil -hashfile
   asciiwall.exe SHA256`) must equal the manifest entry; verify the manifest with
   `cargo run -p xtask -- verify-release manifest.json --root <dir>`.
4. Only then replace the app. Keep `asciiwall.exe.prev`.

## Recovery and affected versions
- Interrupted update: start the updater again; it runs recovery first. Or copy
  `asciiwall.exe.prev` over `asciiwall.exe` after checking its hash against the previous
  release manifest.
- Affected version: roll back with the preserved `.prev` or install the previous signed
  release; config newer than the older binary stays read-only, so nothing is lost.
- If hosting is down or a mirror is untrusted: wait or use another copy of the same signed
  release and verify it. Never skip the digest/signature check or use unsigned replacement
  binaries; an integrity failure is a stop, not a warning.
