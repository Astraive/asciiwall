# Windows distribution lifecycle (REL-003, REL-007, QA-124 EC-120)

Status: the per-user installer, uninstaller, consent-gated association and autostart, portable
data root and storage-limit display are implemented and tested on Windows 11 x64 against
temporary folders and a private registry hive. Production signing (key and certificate are a
release-owner decision, #36), the reviewed rights inventory (#69) and the clean-account/manual
runs below are not done. macOS/Linux deferred by user decision.

## Layout

One staged folder is both the portable distribution and the installer payload:

```text
asciiwall.exe                 CLI
asciiwall-daemon.exe          always-on wallpaper daemon (tray, wallpaper hosts, package inspection)
asciiwall-setup.exe           per-user installer and uninstaller (asInvoker manifest)
ascii-media-video-worker.exe  restricted media worker (when built with video)
notices/                      third-party notices and source offer
portable.marker               "data-root = data" (portable copies only; never installed)
inventory.json                schema 1: architecture, signed, downloads_at_first_run=false,
                              app_version, every file with SHA-256 and size
inventory.json.sig            optional detached Ed25519 signature over inventory.json
```

Built with `packaging/windows/stage-portable.py --bin-dir <release dir> --out <dir> --arch
x86_64 --app-version <x.y.z> [--sign]` (tests: `python scripts/test_stage_portable.py`).

## Per-user installer

`asciiwall-setup.exe [install] [--payload <dir>] [--root <dir>] [--associate] [--autostart]
[--quiet] [--report <file>] [--registry-hive <file>]`

- Installs to `%LOCALAPPDATA%\Programs\AsciiWall` for the current user. The executable embeds
  `requestedExecutionLevel level='asInvoker'` (`apps/daemon/build.rs`), so Windows never
  prompts for elevation; every registry key is under `HKCU\Software` (the
  `ascii_runtime::install::registry` port cannot name any other hive).
- Before anything is written the payload is verified (`ascii_runtime::install::payload`): schema,
  `downloads_at_first_run == false`, architecture, safe relative paths, no duplicates, required
  `asciiwall.exe`/`asciiwall-daemon.exe`/`asciiwall-setup.exe`/`notices/`, every file's size and
  SHA-256, and the PE machine type of every `.exe`/`.dll`. A release build compiled with
  `ASCIIWALL_RELEASE_PUBLIC_KEY` additionally requires a valid `inventory.json.sig`; without a key
  the payload is labelled "unsigned development build" in the prompt and the record.
- Files are copied to a sibling staging folder, re-hashed, and swapped in with one rename. The
  install record (`install-record.json`: files, consent, and every registry value with the value
  it replaced) is written before any registry change. A failed registry write rolls back every
  earlier write and the folder; an upgrade stops running AsciiWall processes first and keeps the
  old tree until the new one is in place. A non-empty folder that is not an AsciiWall install is
  refused.
- Always writes the per-user Apps & Features entry
  (`HKCU\...\Uninstall\AsciiWall`, `UninstallString = "<root>\asciiwall-setup.exe" uninstall`).
- Consent: interactive installs ask separately (default **No**) for the `.asciiwall`
  association and for sign-in startup; `--quiet` grants neither unless `--associate` /
  `--autostart` is passed. Withdrawing consent on an upgrade removes the surface.
- The association opens `asciiwall-daemon.exe --inspect-package "%1"`: the package runs every
  import safety check in preview mode, its display-safe metadata is shown, and it is imported
  only after an explicit Yes. It is never applied or activated and no hook or executable content
  runs (`apps/daemon/src/package_open.rs`). The previous `.asciiwall` handler is recorded and
  restored on uninstall.
- The sign-in entry is the same `"<root>\asciiwall-daemon.exe" --autostart` value the desktop's
  own `--enable-autostart` writes; both go through the same registry port.
- Upgrade from a release whose daemon was still `asciiwall-desktop.exe` (APP-001): the install
  record's sign-in and association values are replaced by ones naming `asciiwall-daemon.exe`, the
  old executable goes with the retired tree, and the running old process is stopped like any owned
  process. A sign-in entry the old desktop app registered itself is rewritten by the daemon on its
  next start, only when it is exactly this installation's old command. Uninstall of a damaged
  record still matches values naming either executable. Verified by
  `upgrade_from_asciiwall_desktop_migrates_autostart_and_association_to_the_daemon`,
  `uninstall_of_a_damaged_legacy_install_removes_values_naming_asciiwall_desktop`
  (`cargo test -p ascii-runtime --test install_lifecycle`) and
  `autostart_entry_naming_asciiwall_desktop_migrates_to_the_daemon_and_nothing_else_does`
  (`--test startup_recovery`), all on the in-memory registry; the daemon's own path is covered on
  a private registry hive by `hkcu_entry_enable_disable_remove_with_corrupt_guard_and_scene`.

## Uninstall (active or crashed app)

`asciiwall-setup.exe uninstall [--root <dir>] [--remove-settings] [--remove-library]
[--remove-cache] [--quiet] [--report <file>] [--registry-hive <file>] [--stop-timeout-ms <n>]`

1. Running processes whose image lies in the install root are sent `WM_CLOSE` (the desktop app
   then runs its own teardown: detach surfaces, restore the static wallpaper only with consent and
   only if it is still the one captured) and terminated after the timeout. If one survives,
   nothing is removed. A crashed app simply has no process left.
2. Registry values are removed only when they still hold exactly what was installed; a value
   another program took over is left and reported; a replaced association is restored. Empty keys
   are deleted, keys holding other programs' data are kept.
3. Startup state (`startup-guard.json`) goes with the startup entry. Settings, managed library and
   cache are separate prompts (default keep); a folder containing a referenced original (read from
   the library index; an unreadable index protects the whole library) is never deleted.
4. Only files listed in the record are deleted; files the user added to the root are kept. The
   running uninstaller moves itself to `%TEMP%` so the root can be removed.
5. The uninstaller never sets a wallpaper (`wallpaper_modified: false` in the report).

A missing or torn record falls back to a conservative reconstruction (well-known binaries and
the exact surface values this root would have written), so cleanup after a crash during install
still removes only exact matches.

## Portable mode

`portable.marker` next to the executables (or `--data-root <folder>`) selects portable mode.
The data root must be explicit (a marker without `data-root` is refused) and writable (probe
file); every storage class lives under it (`StorageRoots::portable`), including the crash-loop
guard. A portable copy refuses `--enable-autostart`/`--disable-autostart`/`--remove-autostart`
and writes no registry, association or profile data merely by being started (for example from a
USB drive). The control window shows the data root, media/cache/log usage against the
`storage.cache-budget-mib` and `storage.log-budget-mib` defaults, the free space of the data
volume, and a warning when the remaining limit exceeds the free space.

## Automated results (Windows 11 x64, temp folders, private hive)

| Scenario | Test | Outcome |
| --- | --- | --- |
| Payload tamper, wrong arch, first-run download, unsafe path, missing helper | `install_lifecycle::payload_verification_rejects_tampering_architecture_and_unsigned_release` | pass |
| Release key requires valid detached signature | `install_lifecycle::release_key_requires_a_valid_detached_inventory_signature` | pass |
| No consent writes only the uninstall entry | `install_lifecycle::install_without_consent_writes_only_the_uninstall_entry`, `setup_lifecycle::quiet_install_without_flags_grants_no_association_or_autostart` | pass |
| Consented association/autostart, previous handler restored | `install_lifecycle::consented_association_and_autostart_record_and_restore_what_they_replaced`, `setup_lifecycle::per_user_install_writes_consented_surfaces_into_the_users_hive_only` | pass |
| Foreign folder refused; registry fault rolled back | `install_lifecycle::install_refuses_a_foreign_folder_and_rolls_back_a_failed_registry_write` | pass |
| Upgrade with running app, consent withdrawn | `install_lifecycle::upgrade_stops_the_running_app_keeps_ownership_and_drops_withdrawn_consent` | pass |
| Uninstall active app (hung GUI terminated, worker closed), foreign entries/originals kept | `install_lifecycle::uninstall_of_an_active_app_stops_it_and_keeps_foreign_entries_and_originals`, `setup_lifecycle::uninstall_while_the_app_is_running_stops_it_and_removes_only_owned_surfaces` | pass |
| Unstoppable process aborts without changes | `install_lifecycle::uninstall_aborts_without_changes_when_an_owned_process_survives` | pass |
| Uninstall after crash, torn record, foreign startup entry | `install_lifecycle::uninstall_after_a_crash_with_a_damaged_record_removes_only_exact_matches`, `setup_lifecycle::uninstall_after_a_crash_with_a_foreign_startup_entry_leaves_that_entry` | pass |
| Tampered payload refused by the real setup | `setup_lifecycle::tampered_payload_is_refused_before_anything_is_written` | pass |
| HKCU adapter on a private hive; process port find/stop | `install_windows_tests::*` (in `asciiwall-setup` and `asciiwall-daemon` unit tests) | pass |
| Portable root, marker rules, storage report, autostart refused | `install_lifecycle::portable_mode_uses_an_explicit_writable_root_and_reports_limits`, `startup_tests::portable_copy_keeps_state_in_its_root_and_refuses_startup_changes` | pass |
| Association opens inspection only; executable content refused | `package_open_tests::*` | pass |
| Staging script, signing hook | `python scripts/test_stage_portable.py` | pass |

Run: `cargo test -p ascii-runtime --test install_lifecycle`, `cargo test -p asciiwall-daemon`,
`python scripts/test_stage_portable.py`. A Python-staged payload of the debug build was also
installed and uninstalled with the real `asciiwall-setup.exe` against a private hive (exit 0,
6 files, 16 values, root removed).

## Not run (blocks REL-003 closure)

- Production signing: no certificate or release Ed25519 key exists (#36; user decision). Hooks:
  `stage-portable.py --sign` (signtool sign + verify /pa), `xtask sign-file inventory.json --key
  <protected key>`, and building `asciiwall-setup` with `ASCIIWALL_RELEASE_PUBLIC_KEY`.
- Clean Windows account without developer runtimes, network denied: install, launch every
  helper, `asciiwall doctor` codec inventory, association/autostart consent, uninstall while active
  and after a crash, on a named machine with reviewer sign-off.
- Reviewed file/rights inventory (#69), bundled scenes/fonts/native DLL inventory, safe native DLL
  loading and helper discovery on a clean machine, and an ARM64 build.
- Elevation behaviour under a standard (non-admin) account with UAC (the manifest is embedded;
  observed behaviour on such an account is not recorded).

## Manual lifecycle checklist (named clean machine)

1. Verify `signtool verify /pa /v` for every binary and `xtask verify-file inventory.json
   --signature inventory.json.sig --public-key <pinned key>`.
2. Run `asciiwall-setup.exe` as a standard user: no UAC prompt; decline then accept
   association/autostart on two runs.
3. Launch with network denied; run `asciiwall doctor` and compare the codec inventory.
4. Double-click a package: inspection only, import only after Yes, nothing applied.
5. Change the wallpaper externally, uninstall while running, then reinstall, crash the app (Task
   Manager) and uninstall again: owned entries gone, foreign entries and originals intact, data
   prompts separate.
6. Copy the portable folder to a USB drive, start it: no registry/startup/association change
   (compare `reg export HKCU` before/after), storage line shows the USB data root and free space.
