//! SEC-006 offline privacy and explicit network/deletion boundary checks.
//!
//! Automated part of the proposed firewall-denied procedure: static dependency and source audits
//! show the core workspace has no HTTP/TLS/telemetry/crash-upload stack and no socket use outside
//! the test-only worker boundary probe; policy tests cover offline source refusal, local-data and
//! uninstall boundaries, portable export and diagnostic redaction. Catalog controller tests run
//! with `--features catalog`. The live firewall-denied run is a manual procedure recorded in
//! `docs/security/privacy-and-network-policy.md`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use ascii_runtime::{
    local_data::{
        DataCategory, ImportPlacement, LocalDataError, ManagedCopyRequest, UNINSTALL_PROMPTS,
        UninstallChoices, UninstallPlan, check_persisted_field, check_scan_root,
    },
    privacy::{
        CoreOperation, DiagnosticEntry, DiagnosticValue, DiagnosticsReport, SensitiveKind,
        require_local_source,
    },
    storage::{ExportMode, PortableExport, StorageRoots},
};
use serde_json::json;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn product_manifests(root: &Path) -> Vec<PathBuf> {
    let mut manifests = Vec::new();
    for group in ["apps", "crates"] {
        for entry in fs::read_dir(root.join(group))
            .expect("member dir")
            .flatten()
        {
            let manifest = entry.path().join("Cargo.toml");
            if manifest.is_file() {
                manifests.push(manifest);
            }
        }
    }
    manifests
}

// --- Offline invariant -------------------------------------------------------------------------

#[test]
fn every_core_operation_refuses_network_sources_and_accepts_local_ones() {
    let network = [
        "https://example.com/a.mp4",
        "http://example.com/a.png",
        "rtsp://camera/stream",
        "ftp://host/file",
        "tcp://127.0.0.1:9000",
        "concat:https://example.com/a|b",
        "subfile:,,start,0,end,0,,:http://x",
        "\\\\server\\share\\clip.webm",
        "//server/share/clip.webm",
        "\\\\?\\UNC\\server\\share\\clip.webm",
    ];
    let local = [
        "C:\\Users\\someone\\Pictures\\a.png",
        "relative/clip.ivf",
        "file:///C:/media/a.png",
        "\\\\?\\C:\\media\\a.png",
    ];
    assert_eq!(CoreOperation::ALL.len(), 11);
    for operation in CoreOperation::ALL {
        for source in network {
            assert!(
                require_local_source(operation, source).is_err(),
                "{operation:?} accepted {source}"
            );
        }
        for source in local {
            assert!(
                require_local_source(operation, source).is_ok(),
                "{operation:?} refused {source}"
            );
        }
    }
}

/// Crates that would add HTTP, TLS, update, telemetry or crash-upload capability.
const FORBIDDEN_CRATES: [&str; 28] = [
    "reqwest",
    "hyper",
    "hyper-util",
    "h2",
    "h3",
    "ureq",
    "curl",
    "curl-sys",
    "isahc",
    "attohttpc",
    "surf",
    "minreq",
    "native-tls",
    "openssl",
    "openssl-sys",
    "rustls",
    "webpki-roots",
    "quinn",
    "tungstenite",
    "self_update",
    "self-replace",
    "sentry",
    "sentry-core",
    "opentelemetry",
    "crash-handler",
    "minidumper",
    "breakpad-sys",
    "posthog-rs",
];

#[test]
fn lockfile_contains_no_http_tls_update_telemetry_or_crash_upload_crates() {
    let lock = fs::read_to_string(workspace_root().join("Cargo.lock")).expect("Cargo.lock");
    let names: Vec<&str> = lock
        .lines()
        .filter_map(|line| line.strip_prefix("name = \""))
        .filter_map(|rest| rest.strip_suffix('"'))
        .collect();
    assert!(names.len() > 20, "lockfile parse found too few packages");
    for forbidden in FORBIDDEN_CRATES {
        assert!(
            !names.contains(&forbidden),
            "core lockfile pulls network/telemetry crate `{forbidden}`"
        );
    }
}

/// `Cargo.lock` as (name, source-is-registry, direct dependency names). Dependency entries
/// carry a version only when several versions of a crate are locked; the name is kept.
fn locked_packages(lock: &str) -> Vec<(String, bool, Vec<String>)> {
    let mut packages = Vec::new();
    for block in lock.split("[[package]]").skip(1) {
        let mut name = None;
        let mut registry = false;
        let mut dependencies = Vec::new();
        let mut in_dependencies = false;
        for line in block.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("name = \"") {
                name = rest.strip_suffix('"').map(str::to_owned);
            } else if line.starts_with("source = ") {
                registry = true;
            } else if line.starts_with("dependencies = [") {
                in_dependencies = true;
            } else if in_dependencies && line == "]" {
                in_dependencies = false;
            } else if in_dependencies {
                let entry = line.trim_matches(|c| c == '"' || c == ',');
                if let Some(dependency) = entry.split_whitespace().next() {
                    dependencies.push(dependency.to_owned());
                }
            }
        }
        packages.push((name.expect("locked package name"), registry, dependencies));
    }
    packages
}

/// SDK-006: the TypeScript compiler stack (oxc) is confined to `ascii-author`, and only the CLI
/// links `ascii-author`. No engine crate, the wallpaper daemon (`asciiwall-daemon`) or any other
/// workspace member reaches either, so the parser never ships in the wallpaper runtime.
/// Lockfile edges include dev and build dependencies, which makes this stricter than
/// `cargo tree`.
#[test]
fn authoring_compiler_stack_is_confined_to_ascii_author_and_the_cli() {
    let lock = fs::read_to_string(workspace_root().join("Cargo.lock")).expect("Cargo.lock");
    let packages = locked_packages(&lock);
    assert!(packages.len() > 20, "lockfile parse found too few packages");
    let edges: std::collections::BTreeMap<&str, Vec<&str>> = packages
        .iter()
        .map(|(name, _, dependencies)| {
            (
                name.as_str(),
                dependencies.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    let is_oxc = |name: &str| name.starts_with("oxc_") || name == "oxc";
    assert!(
        edges.contains_key("oxc_parser"),
        "ascii-author's oxc_parser is locked"
    );
    // Direct oxc dependents: ascii-author and oxc's own crates only.
    for (name, registry, dependencies) in &packages {
        if dependencies.iter().any(|dependency| is_oxc(dependency)) {
            assert!(
                is_oxc(name) || (!registry && name == "ascii-author"),
                "`{name}` depends on oxc directly; only ascii-author may"
            );
        }
    }
    // Transitive reach from every workspace member.
    let reaches = |start: &str| {
        let mut seen = std::collections::BTreeSet::new();
        let mut stack = vec![start];
        while let Some(current) = stack.pop() {
            for &next in edges.get(current).into_iter().flatten() {
                if seen.insert(next) {
                    stack.push(next);
                }
            }
        }
        seen
    };
    let mut linkers = Vec::new();
    for (name, registry, _) in &packages {
        if *registry || name == "ascii-author" {
            continue;
        }
        let closure = reaches(name);
        if closure.contains("ascii-author") || closure.iter().any(|dependency| is_oxc(dependency)) {
            linkers.push(name.as_str());
        }
    }
    assert_eq!(
        linkers,
        ["asciiwall-cli"],
        "only the CLI may link the authoring compiler"
    );
    for runtime in [
        "asciiwall-daemon",
        "ascii-core",
        "ascii-program",
        "ascii-scene",
        "ascii-package",
        "ascii-runtime",
        "ascii-render",
    ] {
        assert!(
            edges.contains_key(runtime),
            "`{runtime}` is a locked workspace member"
        );
        assert!(
            !reaches(runtime).iter().any(|dependency| is_oxc(dependency)),
            "`{runtime}` reaches oxc"
        );
    }
}

/// Socket, HTTP and OS download APIs. Any match outside the allowlist is a hidden network path.
const FORBIDDEN_SOURCE_TOKENS: [&str; 14] = [
    "TcpStream",
    "TcpListener",
    "UdpSocket",
    "ToSocketAddrs",
    "WSAStartup",
    "WinHttp",
    "InternetOpen",
    "URLDownloadToFile",
    "HttpSendRequest",
    "Win32_Networking_WinHttp",
    "Win32_Networking_WinInet",
    "Win32_System_ErrorReporting",
    "WerReport",
    "Shell_NotifyIcon",
];

/// Test-only boundary probes that open loopback sockets to prove the worker cannot.
const SOCKET_PROBE_ALLOWLIST: [&str; 5] = [
    "crates/ascii-media/src/video/worker.rs",
    "crates/ascii-media/src/video/tests.rs",
    // PKG-007: the sandboxed probe tries a loopback connect that the AppContainer must deny,
    // against a listener the test owns.
    "crates/ascii-package/src/bin/ascii_resource_worker_probe.rs",
    "crates/ascii-package/tests/import_resources.rs",
    // Names the forbidden APIs as string literals to prove the library crate never uses them.
    "crates/ascii-library/tests/catalog_trust.rs",
];

/// UIX-001: the one reviewed notification-area binding. `Shell_NotifyIconW` is the local Windows
/// shell API (no network, no third-party tray helper); only this file may name it, and it is
/// still audited for every other forbidden token.
const TRAY_ALLOWLIST: [&str; 1] = ["apps/daemon/src/tray.rs"];

#[test]
fn product_sources_use_no_socket_http_crash_reporting_or_tray_apis() {
    let root = workspace_root();
    let mut files = Vec::new();
    for group in ["apps", "crates"] {
        rust_sources(&root.join(group), &mut files);
    }
    files.extend(product_manifests(&root));
    assert!(files.len() > 50, "source scan found too few files");
    let mut violations = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if SOCKET_PROBE_ALLOWLIST.contains(&relative.as_str()) {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap_or_default();
        for token in FORBIDDEN_SOURCE_TOKENS {
            if token == "Shell_NotifyIcon" && TRAY_ALLOWLIST.contains(&relative.as_str()) {
                continue;
            }
            if text.contains(token) {
                violations.push(format!("{relative}: {token}"));
            }
        }
    }
    assert!(violations.is_empty(), "network APIs found: {violations:#?}");
}

/// SDK-009: the TS+CSS authoring path (compiler, `init`, `build`, `dev`, `scene test`, the
/// whole-scene player and the dev preview window) may not start a process: no package manager,
/// no `tsc`, no browser, no shell. Process APIs and `std::process` itself are refused there.
const AUTHORING_SOURCES: [&str; 7] = [
    "crates/ascii-author/src",
    "crates/ascii-scene/src/player.rs",
    "apps/cli/src/author.rs",
    "apps/cli/src/author_template.rs",
    "apps/cli/src/dev.rs",
    "apps/cli/src/dev_window.rs",
    "apps/cli/src/scene_test.rs",
];

const PROCESS_TOKENS: [&str; 7] = [
    "std::process",
    "Command::new",
    "CreateProcess",
    "ShellExecute",
    "WinExec",
    "posix_spawn",
    "execvp",
];

#[test]
fn authoring_commands_spawn_no_process_and_open_no_socket() {
    let root = workspace_root();
    let mut files = Vec::new();
    for source in AUTHORING_SOURCES {
        let path = root.join(source);
        if path.is_dir() {
            rust_sources(&path, &mut files);
        } else {
            assert!(
                path.is_file(),
                "{source} is missing; update AUTHORING_SOURCES"
            );
            files.push(path);
        }
    }
    assert!(
        files.len() > AUTHORING_SOURCES.len(),
        "authoring scan found too few files"
    );
    let mut violations = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(&file).unwrap();
        for token in PROCESS_TOKENS.iter().chain(FORBIDDEN_SOURCE_TOKENS.iter()) {
            if text.contains(token) {
                violations.push(format!("{relative}: {token}"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "authoring code reaches a process or socket API: {violations:#?}"
    );
}

#[test]
fn the_reviewed_tray_binding_is_local_shell_only() {
    let tray = fs::read_to_string(workspace_root().join(TRAY_ALLOWLIST[0])).expect("tray source");
    assert!(
        tray.contains("Shell_NotifyIconW"),
        "the allowlist names a real binding"
    );
    // The icon, its menu and its notifications use only shell and window-manager calls.
    for module in ["Networking", "Internet", "System::Com", "Web"] {
        assert!(
            !tray.contains(&format!("Win32::{module}")),
            "unexpected Win32::{module} use in the tray binding"
        );
    }
}

#[test]
fn media_worker_socket_probe_is_feature_gated_and_ffmpeg_has_no_protocols() {
    let worker =
        fs::read_to_string(workspace_root().join("crates/ascii-media/src/video/worker.rs"))
            .expect("worker source");
    for line in worker.lines().filter(|line| line.contains("WSAStartup(")) {
        assert!(line.contains("unsafe"), "unexpected WinSock use: {line}");
    }
    let lines: Vec<&str> = worker.lines().collect();
    let imports: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("use windows_sys::Win32::Networking"))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(imports.len(), 1, "expected one WinSock import");
    assert!(
        imports[0] > 0
            && lines[imports[0] - 1].trim() == "#[cfg(feature = \"worker-boundary-probe\")]",
        "WinSock import must be gated by worker-boundary-probe"
    );
    for required in [
        "--disable-network",
        "--disable-protocols",
        "--disable-autodetect",
        "avio_enum_protocols",
    ] {
        assert!(worker.contains(required), "worker lacks `{required}` check");
    }
}

#[test]
fn catalog_controller_is_an_optional_feature_no_product_enables() {
    let root = workspace_root();
    let lib = fs::read_to_string(root.join("crates/ascii-runtime/src/lib.rs")).unwrap();
    assert!(lib.contains("#[cfg(feature = \"catalog\")]\npub mod catalog;"));
    let runtime = fs::read_to_string(root.join("crates/ascii-runtime/Cargo.toml")).unwrap();
    assert!(runtime.contains("catalog = []"));
    assert!(
        !runtime.contains("default = ["),
        "runtime must not default-enable catalog"
    );
    for manifest in product_manifests(&root) {
        // The CLI enables the feature only to type its offline `NoTransport` (see
        // `apps/cli/src/library.rs`), which refuses every request; no product ships a real transport.
        if manifest.ends_with("apps/cli/Cargo.toml") {
            continue;
        }
        let text = fs::read_to_string(&manifest).unwrap();
        for line in text.lines().filter(|line| line.contains("ascii-runtime")) {
            assert!(
                !line.contains("catalog"),
                "{} enables the catalog feature",
                manifest.display()
            );
        }
    }
    // Only the controller module models outbound requests.
    let mut files = Vec::new();
    rust_sources(&root.join("crates"), &mut files);
    rust_sources(&root.join("apps"), &mut files);
    for file in files {
        let normalized = file.to_string_lossy().replace('\\', "/");
        // The CLI crate only supplies and tests its refusing `NoTransport`.
        if file.ends_with("catalog.rs") || normalized.contains("/apps/cli/") {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap_or_default();
        assert!(
            !text.contains("CatalogTransport"),
            "{} references the catalog transport",
            file.display()
        );
    }
}

#[test]
fn package_manifest_schema_cannot_enable_networking() {
    let schema: serde_json::Value = serde_json::from_slice(
        &fs::read(workspace_root().join("crates/ascii-package/schemas/manifest-1.0.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(schema["additionalProperties"], json!(false));
    fn walk(value: &serde_json::Value, keys: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::Object(properties)) = map.get("properties") {
                    keys.extend(properties.keys().cloned());
                }
                map.values().for_each(|v| walk(v, keys));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| walk(v, keys)),
            _ => {}
        }
    }
    let mut keys = Vec::new();
    walk(&schema, &mut keys);
    assert!(!keys.is_empty());
    for key in keys {
        let lowered = key.to_ascii_lowercase();
        for forbidden in [
            "network",
            "catalog",
            "download",
            "fetch",
            "update",
            "telemetry",
            "analytics",
            "remote",
        ] {
            assert!(
                !lowered.contains(forbidden),
                "manifest property `{key}` could request networking"
            );
        }
    }
}

// --- Local data --------------------------------------------------------------------------------

#[test]
fn imports_reference_originals_unless_managed_copy_is_explicit() {
    assert_eq!(
        ImportPlacement::default().original_category(),
        DataCategory::ReferencedOriginal
    );
    assert!(!DataCategory::ReferencedOriginal.app_owned());
    let copy = ImportPlacement::ManagedCopy(ManagedCopyRequest::from_user_choice());
    assert_eq!(copy.original_category(), DataCategory::ManagedLibrary);
}

#[cfg(windows)]
const HOME: &str = "C:\\Users\\someone";
#[cfg(not(windows))]
const HOME: &str = "/home/someone";

fn abs(path: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(format!("C:\\{}", path.replace('/', "\\")))
    } else {
        PathBuf::from(format!("/{path}"))
    }
}

#[test]
fn library_scans_never_index_a_home_directory() {
    let home = Path::new(HOME);
    assert_eq!(
        check_scan_root(home, &[home]),
        Err(LocalDataError::ScanRootTooBroad)
    );
    assert_eq!(
        check_scan_root(home.parent().unwrap(), &[home]),
        Err(LocalDataError::ScanRootTooBroad)
    );
    let mut fs_root = PathBuf::from(HOME);
    while fs_root.pop() {}
    let fs_root = if fs_root.as_os_str().is_empty() {
        abs("")
    } else {
        fs_root
    };
    assert_eq!(
        check_scan_root(&fs_root, &[]),
        Err(LocalDataError::ScanRootTooBroad)
    );
    assert_eq!(
        check_scan_root(Path::new("relative"), &[home]),
        Err(LocalDataError::ScanRootNotAbsolute)
    );
    assert_eq!(
        check_scan_root(&home.join("Pictures").join("Wallpapers"), &[home]),
        Ok(())
    );
}

#[test]
fn cursor_trajectories_window_titles_and_home_indexes_are_never_persisted() {
    for field in [
        "cursor_trajectory",
        "cursor-history",
        "interaction.cursor_trajectory",
        "window_title",
        "foreground_window_title",
        "home_index",
    ] {
        assert!(check_persisted_field(field).is_err(), "{field} accepted");
    }
    for field in ["display.fps", "title", "package_title", "cursor_enabled"] {
        assert_eq!(check_persisted_field(field), Ok(()), "{field} refused");
    }
}

fn roots() -> StorageRoots {
    let base = abs("AppData/AsciiWall");
    StorageRoots {
        config: base.join("config"),
        data: base.join("data"),
        library: base.join("data/library"),
        projects: base.join("data/projects"),
        catalog: base.join("cache/catalog"),
        cache: base.join("cache"),
        staging: base.join("data/staging"),
        logs: base.join("logs"),
        runtime: base.join("runtime"),
    }
}

#[test]
fn uninstall_defaults_keep_everything_and_asks_separately() {
    let plan = UninstallPlan::build(&roots(), UninstallChoices::default(), &[]);
    assert!(plan.remove_executables_and_startup);
    assert!(plan.removals.is_empty());
    let categories: Vec<DataCategory> = UNINSTALL_PROMPTS.iter().map(|(_, c)| *c).collect();
    assert_eq!(
        categories,
        [
            DataCategory::Settings,
            DataCategory::ManagedLibrary,
            DataCategory::DerivedCache
        ]
    );

    let only_cache = UninstallPlan::build(
        &roots(),
        UninstallChoices {
            remove_cache: true,
            ..UninstallChoices::default()
        },
        &[],
    );
    assert!(only_cache.deletes(&roots().cache.join("thumbs/a.png")));
    assert!(!only_cache.deletes(&roots().config.join("settings.toml")));
    assert!(!only_cache.deletes(&roots().library));
}

#[test]
fn uninstall_never_deletes_referenced_originals() {
    let original_outside = Path::new(HOME).join("Videos").join("clip.webm");
    // A user who referenced a file stored inside the app data directory.
    let original_inside = roots().library.join("user-placed").join("photo.png");
    let all = UninstallChoices {
        remove_settings: true,
        remove_managed_library: true,
        remove_cache: true,
    };
    let plan = UninstallPlan::build(
        &roots(),
        all,
        &[original_outside.clone(), original_inside.clone()],
    );
    assert!(!plan.deletes(&original_outside));
    assert!(!plan.deletes(&original_inside));
    assert!(
        plan.protected
            .iter()
            .any(|p| p.path == roots().library && p.original == original_inside)
    );
    assert!(plan.deletes(&roots().config));
    assert!(plan.deletes(&roots().cache));
}

// --- Export and diagnostics --------------------------------------------------------------------

#[test]
fn portable_settings_export_omits_identifiers_and_permissions_by_default() {
    let settings = json!({
        "display": {"fps": 30},
        "conversion": {"columns": 120},
        "machine_id": "3f1c-machine",
        "device_id": "dev-42",
        "installation_uuid": "0000-1111",
        "client_id": "client-7",
        "permission_grants": ["screen-capture"],
        "cursor_history": [[1, 2]],
    });
    let export = PortableExport::from_value(&settings, ExportMode::Portable).unwrap();
    let text = String::from_utf8(export.to_json().unwrap()).unwrap();
    for leaked in [
        "machine",
        "dev-42",
        "0000-1111",
        "client-7",
        "permission",
        "screen-capture",
        "cursor",
    ] {
        assert!(
            !text.contains(leaked),
            "portable export leaked {leaked}: {text}"
        );
    }
    assert_eq!(export.content()["conversion"]["columns"], json!(120));
}

#[test]
fn diagnostic_export_preview_redacts_locally() {
    let mut report = DiagnosticsReport::new();
    report.record(
        DiagnosticEntry::new("media", "decode-failed")
            .with(
                "source",
                DiagnosticValue::Sensitive(
                    SensitiveKind::DocumentPath,
                    format!("{HOME}\\Videos\\private.webm"),
                ),
            )
            .with(
                "window",
                DiagnosticValue::Sensitive(SensitiveKind::WindowTitle, "Secret doc".into()),
            )
            .with("frames", DiagnosticValue::Count(3)),
    );
    let preview = report.preview();
    assert!(preview.contains("decode-failed"));
    assert!(!preview.contains("private.webm"));
    assert!(!preview.contains("Secret doc"));
}

// --- Optional catalog controller ----------------------------------------------------------------

#[cfg(feature = "catalog")]
mod catalog {
    use std::{collections::VecDeque, time::Duration};

    use ascii_runtime::catalog::{
        ApprovedOrigin, CancelFlag, CatalogClient, CatalogError, CatalogLimits, CatalogPolicy,
        CatalogRequest, CatalogTransport, CatalogUrl, CertificateValidation, MetadataLink,
        PackageId, TransportFailure, TransportRequest, TransportResponse, UserAction,
    };

    struct Scripted {
        validation: CertificateValidation,
        replies: VecDeque<Result<TransportResponse, TransportFailure>>,
        sent: Vec<TransportRequest>,
        waits: Vec<Duration>,
        cancel_after_sends: Option<(usize, CancelFlag)>,
    }

    impl Scripted {
        fn new(replies: Vec<Result<TransportResponse, TransportFailure>>) -> Self {
            Self {
                validation: CertificateValidation::PlatformRoots,
                replies: replies.into(),
                sent: Vec::new(),
                waits: Vec::new(),
                cancel_after_sends: None,
            }
        }
    }

    impl CatalogTransport for Scripted {
        fn certificate_validation(&self) -> CertificateValidation {
            self.validation
        }

        fn send(
            &mut self,
            request: &TransportRequest,
            _cancel: &CancelFlag,
        ) -> Result<TransportResponse, TransportFailure> {
            self.sent.push(request.clone());
            if let Some((after, flag)) = &self.cancel_after_sends
                && self.sent.len() >= *after
            {
                flag.cancel();
            }
            self.replies
                .pop_front()
                .unwrap_or(Err(TransportFailure::Connect))
        }

        fn wait(&mut self, delay: Duration, _cancel: &CancelFlag) {
            self.waits.push(delay);
        }
    }

    fn ok(bytes: &[u8]) -> Result<TransportResponse, TransportFailure> {
        Ok(TransportResponse::Body {
            status: 200,
            bytes: bytes.to_vec(),
        })
    }

    fn redirect(location: &str) -> Result<TransportResponse, TransportFailure> {
        Ok(TransportResponse::Redirect {
            location: location.into(),
        })
    }

    fn policy() -> CatalogPolicy {
        CatalogPolicy::new(
            vec![
                ApprovedOrigin::parse("https://catalog.example.org").unwrap(),
                ApprovedOrigin::parse("https://cdn.example.org").unwrap(),
            ],
            CatalogLimits {
                max_index_bytes: 64,
                max_cache_entries: 2,
                max_cache_bytes: 128,
                ..CatalogLimits::default()
            },
        )
        .unwrap()
    }

    fn client(transport: Scripted) -> CatalogClient<Scripted> {
        let policy = policy();
        let ack = policy.disclosure().acknowledge(UserAction::from_ui_input());
        CatalogClient::enable(policy, &ack, transport).unwrap()
    }

    #[test]
    fn disclosure_names_destinations_metadata_and_what_is_never_sent() {
        let text = policy().disclosure().render();
        assert!(text.contains("https://catalog.example.org"));
        assert!(text.contains("https://cdn.example.org"));
        assert!(text.contains("IP address"));
        for never in [
            "library inventory",
            "active wallpaper",
            "cursor",
            "local file paths",
        ] {
            assert!(text.contains(never), "disclosure lacks {never}");
        }
        assert!(text.contains("cannot"));
        assert!(text.contains("operating system"));
    }

    #[test]
    fn enabling_requires_ack_for_every_origin_and_certificate_validation() {
        let narrow = CatalogPolicy::new(
            vec![ApprovedOrigin::parse("https://catalog.example.org").unwrap()],
            CatalogLimits::default(),
        )
        .unwrap();
        let narrow_ack = narrow.disclosure().acknowledge(UserAction::from_ui_input());
        assert!(CatalogClient::enable(policy(), &narrow_ack, Scripted::new(vec![])).is_err());

        let mut insecure = Scripted::new(vec![]);
        insecure.validation = CertificateValidation::Disabled;
        let ack = policy()
            .disclosure()
            .acknowledge(UserAction::from_ui_input());
        assert_eq!(
            CatalogClient::enable(policy(), &ack, insecure).unwrap_err(),
            CatalogError::CertificateValidationRequired
        );
    }

    #[test]
    fn urls_must_be_https_public_names_without_credentials_or_queries() {
        for bad in [
            "http://catalog.example.org/",
            "https://user:pw@catalog.example.org/",
            "https://catalog.example.org/a?machine=1",
            "https://catalog.example.org/a#x",
            "https://127.0.0.1/",
            "https://localhost/",
            "https://catalog.example.org/../etc",
            "file:///C:/x",
            "https://catalog.example.org/C:\\Users\\x",
        ] {
            assert!(CatalogUrl::parse(bad).is_err(), "accepted {bad}");
        }
        assert!(CatalogUrl::parse("https://Catalog.Example.org:8443/v1/index.json").is_ok());
    }

    #[test]
    fn requests_carry_only_fixed_paths_and_headers() {
        let mut client = client(Scripted::new(vec![ok(b"{}"), ok(b"pkg")]));
        let cancel = CancelFlag::new();
        client
            .fetch(
                &CatalogRequest::RefreshIndex,
                UserAction::from_ui_input(),
                &cancel,
            )
            .unwrap();
        let id = PackageId::parse("aurora.waves-2").unwrap();
        client
            .fetch(
                &CatalogRequest::DownloadPackage(id),
                UserAction::from_ui_input(),
                &cancel,
            )
            .unwrap();
        let transport = client.into_transport();
        let paths: Vec<String> = transport.sent.iter().map(|r| r.url.as_string()).collect();
        assert_eq!(
            paths,
            [
                "https://catalog.example.org/v1/index.json",
                "https://catalog.example.org/v1/packages/aurora.waves-2.asciiwall"
            ]
        );
        let headers = transport.sent[0].headers();
        assert!(
            headers
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case("cookie")
                    && !name.eq_ignore_ascii_case("authorization"))
        );
        for bad in ["../x", "C:\\x", "a/b", "", "UPPER", "x..y"] {
            assert!(PackageId::parse(bad).is_err(), "accepted id {bad}");
        }
    }

    #[test]
    fn redirects_are_limited_to_approved_https_origins() {
        let mut ok_client = client(Scripted::new(vec![
            redirect("https://cdn.example.org/v1/index.json"),
            redirect("/mirror/index.json"),
            ok(b"[]"),
        ]));
        let cancel = CancelFlag::new();
        assert_eq!(
            ok_client
                .fetch(
                    &CatalogRequest::RefreshIndex,
                    UserAction::from_ui_input(),
                    &cancel
                )
                .unwrap(),
            b"[]"
        );
        for location in [
            "http://cdn.example.org/x",
            "https://evil.example.net/x",
            "//evil.example.net/x",
            "https://127.0.0.1/x",
        ] {
            let mut c = client(Scripted::new(vec![redirect(location)]));
            assert_eq!(
                c.fetch(
                    &CatalogRequest::RefreshIndex,
                    UserAction::from_ui_input(),
                    &cancel
                ),
                Err(CatalogError::RedirectRefused),
                "{location}"
            );
        }
        let mut looping = client(Scripted::new(vec![redirect("/a"); 5]));
        assert_eq!(
            looping.fetch(
                &CatalogRequest::RefreshIndex,
                UserAction::from_ui_input(),
                &cancel
            ),
            Err(CatalogError::TooManyRedirects)
        );
    }

    #[test]
    fn payload_retry_and_cancellation_are_bounded() {
        let cancel = CancelFlag::new();
        let mut big = client(Scripted::new(vec![ok(&[0u8; 65])]));
        assert_eq!(
            big.fetch(
                &CatalogRequest::RefreshIndex,
                UserAction::from_ui_input(),
                &cancel
            ),
            Err(CatalogError::PayloadTooLarge)
        );

        let mut flaky = client(Scripted::new(vec![
            Err(TransportFailure::Timeout),
            Ok(TransportResponse::Body {
                status: 503,
                bytes: vec![],
            }),
            Err(TransportFailure::Connect),
            ok(b"never reached"),
        ]));
        assert_eq!(
            flaky.fetch(
                &CatalogRequest::RefreshIndex,
                UserAction::from_ui_input(),
                &cancel
            ),
            Err(CatalogError::RetriesExhausted)
        );
        let transport = flaky.into_transport();
        assert_eq!(transport.sent.len(), 3);
        assert_eq!(
            transport.waits,
            [Duration::from_millis(500), Duration::from_millis(1000)]
        );

        let mut tls = client(Scripted::new(vec![Err(TransportFailure::Tls)]));
        assert_eq!(
            tls.fetch(
                &CatalogRequest::RefreshIndex,
                UserAction::from_ui_input(),
                &cancel
            ),
            Err(CatalogError::Transport(TransportFailure::Tls))
        );
        assert_eq!(tls.into_transport().sent.len(), 1);

        let cancel = CancelFlag::new();
        let mut scripted = Scripted::new(vec![Err(TransportFailure::Timeout); 5]);
        scripted.cancel_after_sends = Some((1, cancel.clone()));
        let mut cancelled = client(scripted);
        assert_eq!(
            cancelled.fetch(
                &CatalogRequest::RefreshIndex,
                UserAction::from_ui_input(),
                &cancel
            ),
            Err(CatalogError::Cancelled)
        );
        assert_eq!(cancelled.into_transport().sent.len(), 1);

        let limits = CatalogLimits {
            max_attempts: 0,
            ..CatalogLimits::default()
        };
        assert!(limits.validate().is_err());
        let limits = CatalogLimits {
            max_attempts: 9,
            ..CatalogLimits::default()
        };
        assert!(limits.validate().is_err());
    }

    #[test]
    fn index_cache_is_bounded() {
        let cancel = CancelFlag::new();
        let mut c = client(Scripted::new(vec![
            ok(&[1; 60]),
            ok(&[2; 60]),
            ok(&[3; 60]),
        ]));
        for _ in 0..3 {
            c.fetch(
                &CatalogRequest::RefreshIndex,
                UserAction::from_ui_input(),
                &cancel,
            )
            .unwrap();
        }
        assert_eq!(c.cache().len(), 1);
        assert!(c.cache().bytes() <= 128);
        c.clear_cache();
        assert!(c.cache().is_empty());
    }

    #[test]
    fn metadata_links_open_only_by_user_action() {
        assert!(MetadataLink::from_package_text("http://example.org").is_none());
        assert!(MetadataLink::from_package_text("javascript:alert(1)").is_none());
        let link = MetadataLink::from_package_text("https://example.org/license").unwrap();
        assert_eq!(link.display(), "https://example.org/license");
        assert_eq!(
            link.open(UserAction::from_ui_input()).url,
            "https://example.org/license"
        );
    }
}
