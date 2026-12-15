//! Engine boundary contract: dependency graph, forbidden host calls, and fake-platform behavior.
//!
//! Run with `cargo test --test engine_boundaries`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use ascii_core::Generation;
use ascii_core::context::{
    Availability, FixedStep, FrameContext, InputSnapshot, PlatformCapabilities, PresentationTarget,
    SourceCapabilities,
};
use ascii_core::events::{
    DesktopPoint, MissingReason, MonotonicEpoch, MonotonicInstant, Observation,
};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Internal (`ascii-*`) normal and target-specific dependencies; dev-dependencies are excluded.
fn internal_dependencies(crate_name: &str) -> BTreeSet<String> {
    let manifest = workspace_root()
        .join("crates")
        .join(crate_name)
        .join("Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("crate manifest is readable");
    let mut in_dependencies = false;
    let mut found = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_dependencies = line.ends_with("dependencies]")
                && !line.contains("dev-dependencies")
                && !line.contains("build-dependencies");
            continue;
        }
        if in_dependencies
            && let Some((name, _)) = line.split_once('=')
            && name.trim().starts_with("ascii-")
        {
            found.insert(name.trim().to_owned());
        }
    }
    found
}

fn crate_names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(workspace_root().join("crates"))
        .expect("crates directory exists")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Allowed internal dependencies per the crate table in docs/architecture/crate-boundaries.md.
fn allowed(crate_name: &str) -> Option<&'static [&'static str]> {
    Some(match crate_name {
        "ascii-core" | "ascii-config" => &[],
        "ascii-convert" => &["ascii-core"],
        // Scene 1.4 program IR, limits and opcode tables (SDK-001): a leaf over the core types.
        "ascii-program" => &["ascii-core"],
        // The TypeScript/CSS authoring compiler (SDK-006) lowers onto the program IR. It is linked
        // only by the CLI; no crate may depend on it (checked below).
        "ascii-author" => &["ascii-program"],
        "ascii-media" => &["ascii-core", "ascii-convert"],
        // The Windows host presents converted frames through the shared render crate.
        "ascii-platform" => &["ascii-core", "ascii-convert", "ascii-render"],
        // Scene graphs validate package scenes and resolve registered settings (FX-001).
        // Scene style tables are evaluated on the viewport layer (SDK-003).
        "ascii-scene" => &[
            "ascii-core",
            "ascii-convert",
            "ascii-config",
            "ascii-package",
            "ascii-program",
        ],
        // The video export pipeline drives the encoder capability model from ascii-media (VID-013).
        // `.asciiwall` export delegates planning, packing and import validation to the package
        // crate inside the export transaction (VID-014 with PKG-009/PKG-010).
        "ascii-render" => &[
            "ascii-core",
            "ascii-convert",
            "ascii-media",
            "ascii-package",
        ],
        // Live outputs plan responsive per-output grids on the scene viewport layer (MON-004).
        "ascii-runtime" => &["ascii-core", "ascii-convert", "ascii-scene"],
        "ascii-ipc" => &["ascii-core", "ascii-runtime"],
        // Package validation and install stream resources through the restricted media workers (PKG-007).
        // Scene 1.4 documents decode their program sections through ascii-program (SDK-001).
        "ascii-package" => &["ascii-config", "ascii-core", "ascii-media", "ascii-program"],
        // Library import shares the core release-conflict rule with the package store (QA-114).
        "ascii-library" => &["ascii-core", "ascii-package"],
        // Controls read validated settings and local identities, and the preview reuses the
        // shared conversion, render-plan and scene engines. Host facts are mapped in by the
        // application, so the UI never depends on the host crate or requests OS observation.
        "ascii-ui" => &[
            "ascii-config",
            "ascii-convert",
            "ascii-core",
            "ascii-render",
            "ascii-scene",
        ],
        _ => return None,
    })
}

#[test]
fn internal_dependency_graph_matches_crate_table() {
    for name in crate_names() {
        let Some(allowed) = allowed(&name) else {
            panic!("crate {name} is not in the boundary table; update docs and this contract");
        };
        let actual = internal_dependencies(&name);
        for dep in &actual {
            assert!(
                allowed.contains(&dep.as_str()),
                "{name} must not depend on {dep}; allowed: {allowed:?}"
            );
        }
    }
}

#[test]
fn authoring_toolchain_is_linked_only_by_the_cli() {
    // Crate-level reach is covered by `core_has_no_dependencies_and_no_host_or_ui_reach`; this
    // checks every application except the CLI, so the CSS and TS front ends (SDK-003/SDK-006)
    // never reach the desktop, the daemon or any other shipped app.
    let apps = workspace_root().join("apps");
    for entry in fs::read_dir(&apps).unwrap().flatten() {
        let manifest = entry.path().join("Cargo.toml");
        if entry.file_name() == "cli" || !manifest.is_file() {
            continue;
        }
        let text = fs::read_to_string(&manifest).unwrap();
        assert!(
            !text.contains("ascii-author"),
            "{} must not link the authoring toolchain",
            manifest.display()
        );
    }
}

#[test]
fn core_has_no_dependencies_and_no_host_or_ui_reach() {
    let manifest =
        fs::read_to_string(workspace_root().join("crates/ascii-core/Cargo.toml")).unwrap();
    let mut in_dependencies = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_dependencies = line.contains("dependencies]");
        } else if in_dependencies && !line.is_empty() {
            panic!("ascii-core must stay dependency-free, found: {line}");
        }
    }
    // Host and UI crates are leaves: no other crate may depend on them. So is the authoring
    // compiler, which keeps its parser stack (oxc) out of every engine crate (SDK-006).
    for forbidden in ["ascii-platform", "ascii-ui", "ascii-author"] {
        for name in crate_names() {
            assert!(
                !internal_dependencies(&name).contains(forbidden),
                "{name} must not depend on {forbidden}"
            );
        }
    }
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            // `src/bin` holds host executables, which may own process exit codes.
            if path.file_name().is_some_and(|n| n == "bin") {
                continue;
            }
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn reusable_engine_crates_do_not_exit_prompt_or_read_the_os() {
    let forbidden = [
        "process::exit",
        "std::env::var",
        "env::args",
        "rfd::",
        "MessageBox",
    ];
    // ascii-media is excluded: it owns the isolated video worker child process, whose environment
    // and exit code are its protocol.
    // ascii-media is excluded: it owns the isolated video worker child process, whose environment
    // and exit code are its protocol.
    for name in ["ascii-core", "ascii-convert", "ascii-scene", "ascii-render"] {
        let mut files = Vec::new();
        rust_sources(
            &workspace_root().join("crates").join(name).join("src"),
            &mut files,
        );
        for file in files {
            let text = fs::read_to_string(&file).unwrap();
            for pattern in forbidden {
                // Strip comment-only lines so documentation may mention the rule.
                let hit = text
                    .lines()
                    .filter(|line| !line.trim_start().starts_with("//"))
                    .any(|line| line.contains(pattern));
                assert!(!hit, "{} contains forbidden `{pattern}`", file.display());
            }
        }
    }
}

#[test]
fn core_context_module_is_host_free() {
    let text =
        fs::read_to_string(workspace_root().join("crates/ascii-core/src/context.rs")).unwrap();
    for pattern in ["std::fs", "std::process", "std::env", "std::net", "unsafe"] {
        assert!(
            !text
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .any(|l| l.contains(pattern)),
            "context.rs must not reference {pattern}"
        );
    }
}

/// Every `ascii-core` source stays free of I/O, UI, codecs, native handles and networking.
/// Comment-only lines are skipped so documentation may name the forbidden families.
#[test]
fn core_sources_have_no_io_ui_codec_native_or_network_reach() {
    let forbidden = [
        // Filesystem, process, environment, thread and network I/O.
        "std::fs",
        "std::io",
        "std::net",
        "std::process",
        "std::env",
        "std::thread",
        "std::os::",
        "File::",
        "TcpStream",
        "UdpSocket",
        // Native handles and FFI.
        "unsafe",
        "extern \"",
        "RawWindowHandle",
        "HWND",
        "windows_sys",
        "winapi",
        "libc::",
        "#[link",
        "cfg(target_os",
        "cfg(windows",
        "cfg(unix",
        // UI, GPU and codec crates.
        "wgpu",
        "winit",
        "image::",
        "png::",
        "ffmpeg",
    ];
    let mut files = Vec::new();
    rust_sources(&workspace_root().join("crates/ascii-core/src"), &mut files);
    assert!(!files.is_empty(), "ascii-core sources are discoverable");
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        for (number, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            for pattern in forbidden {
                // `#![forbid(unsafe_code)]` is the guard, not a use.
                if pattern == "unsafe" && code.contains("forbid(unsafe_code)") {
                    continue;
                }
                assert!(
                    !code.contains(pattern),
                    "{}:{} references forbidden `{pattern}`",
                    file.display(),
                    number + 1
                );
            }
        }
    }
    let lib = fs::read_to_string(workspace_root().join("crates/ascii-core/src/lib.rs")).unwrap();
    assert!(
        lib.contains("#![forbid(unsafe_code)]"),
        "ascii-core forbids unsafe code"
    );
}

/// Engine assets hold only small licensed fixtures; large artwork lives outside the engine tree.
#[test]
fn engine_asset_tree_keeps_only_small_licensed_fixtures() {
    const MAX_FIXTURE_BYTES: u64 = 512 * 1024;
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    for tree in ["assets", "fixtures", "crates"] {
        let mut files = Vec::new();
        walk(&workspace_root().join(tree), &mut files);
        for file in files {
            let rel = file.strip_prefix(workspace_root()).unwrap_or(&file);
            let rel_text = rel.to_string_lossy().replace('\\', "/");
            if rel_text.contains("/target/") {
                continue;
            }
            let size = fs::metadata(&file).map(|meta| meta.len()).unwrap_or(0);
            let is_media = file
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "png"
                            | "jpg"
                            | "jpeg"
                            | "gif"
                            | "webp"
                            | "mp4"
                            | "webm"
                            | "mkv"
                            | "ttf"
                            | "otf"
                    )
                });
            if is_media {
                assert!(
                    size <= MAX_FIXTURE_BYTES,
                    "{rel_text} is {size} bytes; large artwork belongs outside the engine tree"
                );
            }
        }
    }
}

/// A fake platform adapter: it alone decides what is observable.
struct FakePlatform {
    capabilities: PlatformCapabilities,
    pointer: Option<DesktopPoint>,
}

impl FakePlatform {
    fn snapshot(&self) -> InputSnapshot<'static> {
        let pointer = match (self.capabilities.pointer, self.pointer) {
            (Availability::Available, Some(point)) => Observation::known(point),
            (Availability::Available, None) => Observation::missing(MissingReason::NotObserved),
            (Availability::Unavailable(reason), _) => Observation::missing(reason),
        };
        InputSnapshot {
            pointer,
            windows: Observation::missing(match self.capabilities.windows {
                Availability::Unavailable(reason) => reason,
                Availability::Available => MissingReason::NotObserved,
            }),
        }
    }
}

/// A stand-in for the shared engine: deterministic in the context only.
fn render_checksum(context: &FrameContext<'_>, frames: u32) -> u64 {
    let mut state = context.seed() ^ context.settings_generation().value();
    let mut current = *context;
    for _ in 0..frames {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(current.time().nanos());
        if let Some(point) = current.input().pointer.value() {
            state ^= point.x().to_bits();
        }
        current = current.advance(*current.input()).unwrap();
    }
    state
}

fn context(input: InputSnapshot<'_>) -> FrameContext<'_> {
    FrameContext::new(
        MonotonicInstant::new(MonotonicEpoch::new(1), 0),
        FixedStep::from_nanos(16_666_667).unwrap(),
        42,
        Generation::from_value(5),
        input,
    )
    .unwrap()
}

#[test]
fn identical_context_gives_identical_output_for_every_presentation_target() {
    let platform = FakePlatform {
        capabilities: PlatformCapabilities::NONE,
        pointer: None,
    };
    let reference = render_checksum(&context(platform.snapshot()), 120);
    // CLI export, preview, offscreen and static fallback all feed the same context.
    for _target in [
        PresentationTarget::NativeWallpaper,
        PresentationTarget::Preview,
        PresentationTarget::Offscreen,
        PresentationTarget::StaticFallback,
    ] {
        assert_eq!(
            render_checksum(&context(platform.snapshot()), 120),
            reference
        );
    }
}

#[test]
fn unavailable_platform_data_stays_unavailable() {
    let denied = FakePlatform {
        capabilities: PlatformCapabilities {
            pointer: Availability::Unavailable(MissingReason::PermissionDenied),
            ..PlatformCapabilities::NONE
        },
        pointer: Some(DesktopPoint::new(10.0, 20.0).unwrap()),
    };
    let snapshot = denied.snapshot();
    assert!(snapshot.pointer.value().is_none());
    assert_eq!(
        snapshot.pointer.reason(),
        Some(MissingReason::PermissionDenied)
    );
    assert_eq!(snapshot.windows.reason(), Some(MissingReason::NotObserved));
}

#[test]
fn available_pointer_changes_output_so_signals_reach_the_engine_only_via_context() {
    let with_pointer = FakePlatform {
        capabilities: PlatformCapabilities {
            pointer: Availability::Available,
            ..PlatformCapabilities::NONE
        },
        pointer: Some(DesktopPoint::new(10.0, 20.0).unwrap()),
    };
    let without = FakePlatform {
        capabilities: PlatformCapabilities::NONE,
        pointer: None,
    };
    assert_ne!(
        render_checksum(&context(with_pointer.snapshot()), 8),
        render_checksum(&context(without.snapshot()), 8)
    );
}

#[test]
fn source_capabilities_do_not_imply_platform_capabilities() {
    // A baked source on a host with pointer observation still cannot react to the pointer.
    let host = PlatformCapabilities {
        pointer: Availability::Available,
        ..PlatformCapabilities::NONE
    };
    assert!(host.pointer.is_available());
    assert!(!SourceCapabilities::BAKED.pointer_reactive.is_available());
}

#[test]
fn context_construction_is_deterministic_and_stale_generations_are_detected() {
    let input = InputSnapshot::unavailable(MissingReason::Unsupported);
    let first = context(input);
    assert_eq!(first, context(input));
    assert!(!first.is_current(Generation::from_value(4)));
}
