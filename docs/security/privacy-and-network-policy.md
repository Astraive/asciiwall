# Offline operation and network policy

## Offline invariant

Import, convert, preview, apply, play, edit, bake, export, inspect, and local search must work with all network access denied. No account, cloud storage, server database, API key, telemetry, analytics identifier, crash upload, or online license activation is required.

Optional online features are manual catalog refresh and approved package/preview download. They live in a separate controller module/feature, not inside media decoders or scene execution. A portable package cannot enable them.

## Explicit network boundaries

Before enabling online library access, explain the destination origin and what requests reveal to that host, such as ordinary connection metadata. Do not claim external hosting learns nothing. The app sends no installed-library inventory, active wallpaper details, cursor events, or local file paths.

Use HTTPS with certificate validation, strict redirects/origin policy, bounded payloads and timeouts, safe caching, and a clear Cancel action. No automatic retries forever. Metadata URLs are displayed as links only; opening one is a user action, not background fetching.

## Dependency audit

Offline tests include FFmpeg protocol handlers, image/font libraries, update checks, tray helpers, and error-reporting code. [S32](../research/source-register.md#s32) A network-disabled core build should compile without the optional downloader stack where feasible. A firewall-denied integration test confirms no hidden network dependency.

Build-time dependency downloads are separate from runtime behavior. Contributors may need network access to fetch Cargo/native dependencies; release binaries should not download a runtime/model/codec on first playback without explicit user consent.

## Local data

Store settings, immutable packages, user variants, derived caches, and redacted logs in appropriate per-user locations. Imported source files remain in place by default; optional managed copies are explicit. No recursive home-directory indexing.

Do not persist cursor trajectories or window titles. Metrics are coarse local performance counters and optional. Diagnostic export has a preview/redaction step and is saved locally; attaching it to an issue is the user's decision.

## Deletion and portability

Uninstall removes app-owned executables/startup entries and offers separate choices for settings, managed library, and cache. It never deletes referenced originals. A portable settings export omits machine identifiers and permissions by default.

The app can promise no built-in telemetry in the specified build; it cannot promise the operating system, GPU driver, or external download host performs no independent telemetry. Keep that distinction in privacy documentation.

## Implementation status (SEC-006)

Evidence below is what the repository implements and tests today. Anything not listed as automated is **NOT RUN**.

| Area | Implementation | Automated evidence |
| --- | --- | --- |
| Offline core operations | `ascii_runtime::privacy::CoreOperation::ALL` (import, convert, preview, apply, play, edit, bake, export, inspect, local search, settings) refuses every network scheme, UNC share and FFmpeg protocol prefix via `require_local_source`. | `every_core_operation_refuses_network_sources_and_accepts_local_ones` |
| Dependency audit | `Cargo.lock` contains no HTTP, TLS, update, telemetry or crash-upload crate. Product sources and manifests use no socket, WinHTTP/WinINet, Windows Error Reporting or tray (`Shell_NotifyIcon`) API, except the one reviewed notification-area binding `apps/asciiwall/src/tray.rs` (UIX-001), which calls only the local shell (`Shell_NotifyIconW`, popup menus) and is audited for every other token. The only WinSock use is the `worker-boundary-probe` test feature that proves the media worker cannot connect. The FFmpeg worker refuses builds without `--disable-network`, `--disable-protocols` and `--disable-autodetect` and with any registered protocol. Fonts are parsed from caller-supplied local bytes (`fontdue`/`ttf-parser`), never fetched; there is no update checker, account, activation or runtime download. | `lockfile_contains_no_http_tls_update_telemetry_or_crash_upload_crates`, `product_sources_use_no_socket_http_crash_reporting_or_tray_apis`, `the_reviewed_tray_binding_is_local_shell_only`, `media_worker_socket_probe_is_feature_gated_and_ffmpeg_has_no_protocols` |
| Optional catalog | `ascii_runtime::catalog`, compiled only with the off-by-default `catalog` cargo feature that no product enables. Policy only: an HTTPS transport is supplied by the host. Activation needs a `DisclosureAck` from the rendered disclosure (destinations, connection metadata the host sees, what is never sent, telemetry limits) plus a `UserAction`. Requests are fixed (`RefreshIndex`, `DownloadPackage`, `DownloadPreview` by validated id) with constant headers and no query, cookie or identifier. | `catalog_controller_is_an_optional_feature_no_product_enables`; with `--features catalog`: `catalog::*` |
| Network bounds | HTTPS only on approved public DNS origins; transports reporting `CertificateValidation::Disabled` are refused; at most 3 redirects, each to an approved `https` origin; bounded index/download size, connect and request timeouts, 1 to 5 attempts with capped exponential backoff, a `CancelFlag` checked before every attempt, hop and wait, and a bounded index cache. | `catalog::redirects_are_limited_to_approved_https_origins`, `catalog::payload_retry_and_cancellation_are_bounded`, `catalog::index_cache_is_bounded` |
| Package data and links | The package manifest schema rejects unknown fields and has no network, catalog, download, fetch, update, telemetry or remote property. `MetadataLink` is display-only and produces an open request only from a `UserAction`. | `package_manifest_schema_cannot_enable_networking`, `catalog::metadata_links_open_only_by_user_action` |
| Local data | `ascii_runtime::local_data`: imports reference originals by default (`ImportPlacement::Reference`); managed copies need `ManagedCopyRequest`. `check_scan_root` refuses filesystem roots, home directories and their ancestors. `check_persisted_field` refuses cursor trajectories, window titles and home indexes. | `imports_reference_originals_unless_managed_copy_is_explicit`, `library_scans_never_index_a_home_directory`, `cursor_trajectories_window_titles_and_home_indexes_are_never_persisted` |
| Export and uninstall | Portable settings export drops paths, permissions and machine, device, installation, client, account and analytics identifiers. Diagnostic preview redacts paths, titles, coordinates and media locally. `UninstallPlan` always removes executables and startup entries, asks separately about settings, managed library and cache (default keep), and never deletes a root that contains a referenced original. | `portable_settings_export_omits_identifiers_and_permissions_by_default`, `diagnostic_export_preview_redacts_locally`, `uninstall_defaults_keep_everything_and_asks_separately`, `uninstall_never_deletes_referenced_originals` |

Run: `cargo test -p ascii-runtime --test offline_privacy` and `cargo test -p ascii-runtime --features catalog --test offline_privacy` ([tests/security/offline_privacy.rs](../../tests/security/offline_privacy.rs)).

### Not run

- **Firewall-denied integration run: NOT RUN.** Procedure: deny all outbound traffic for the built binaries (Windows Defender Firewall outbound block rule, needs an elevated shell), run each local workflow, inspect sockets (`Get-NetTCPConnection -OwningProcess`), logs and exports, then allow one approved catalog origin and perform one manual download. No result is recorded.
- **Library downloader (LIBAPP-005).** `ascii-library` has an off-by-default `online-catalog` feature with a consent-gated, bounded downloader behind a `Transport` port (see [catalog and index schema](../library/catalog-and-index-schema.md#implemented-downloader-libapp-005)); tests use an in-memory fixture origin. Still no shipped HTTPS client, so no real-network or firewall-denied evidence.
- **Catalog transport: not implemented.** No HTTPS client is shipped; a certificate-validating transport, catalog UI and download installer remain future work. The controller cannot be exercised against a real host yet.
- **Uninstaller: implemented (REL-003/REL-007), native clean-machine run NOT RUN.** `asciiwall-setup.exe uninstall` applies `UninstallPlan`: separate settings/library/cache choices (default keep), referenced originals from the library index protected, only exact-match registry values removed. Tested end to end against a private registry hive ([Windows install](../../tests/platform/windows-install.md)).
- macOS and Linux runs are deferred by user decision.
