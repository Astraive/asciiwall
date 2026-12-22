//! `asciiwall doctor`: build-accurate image, animation and video decode capability report.

use std::io::Write;
use std::path::Path;

use ascii_core::CancellationToken;
use ascii_media::{
    ImageCapabilities, MAX_ANIMATION_DURATION, MAX_ANIMATION_FRAMES, MIN_FRAME_DURATION,
    image_capabilities, video_capabilities,
};
use ascii_runtime::privacy::scan_for_sensitive;
use ascii_runtime::storage::StorageRoots;
use serde_json::{Value, json};

pub use crate::arguments::DoctorArgs;
use crate::diagnostic::CliError;
use crate::output::{PublishError, publish_file};
use crate::package::Report;

/// Version of the diagnostic report schema; bump when a field is removed or changes meaning.
pub const REPORT_VERSION: u32 = 1;
const REDACTED: &str = "<redacted>";

/// Runs `doctor`, optionally writing a redacted local export. Nothing is ever uploaded.
pub fn run(
    args: &DoctorArgs,
    roots: Option<&StorageRoots>,
    cancellation: &CancellationToken,
) -> Result<Report, CliError> {
    let live = LiveHost {
        status: crate::control::live_status(crate::control::production_locator().as_ref()),
        recent_events: roots.map_or_else(Vec::new, |roots| {
            ascii_runtime::diagnostics::RotatingLogFile::new(
                &roots.logs,
                ascii_runtime::diagnostics::RotatingLogFile::DEFAULT_FILE_BYTES,
                ascii_runtime::diagnostics::RotatingLogFile::DEFAULT_ROTATIONS,
            )
            .read_recent(RECENT_EVENTS)
            .unwrap_or_default()
        }),
    };
    let mut report = report_with(args, &live)?;
    if let Some(destination) = &args.export {
        export(&mut report, destination, roots, cancellation)?;
    }
    Ok(report)
}

/// Most recent persisted desktop events included in a report.
pub const RECENT_EVENTS: usize = 20;

/// What doctor observed about the running desktop host, if any.
#[derive(Clone, Debug, Default)]
pub struct LiveHost {
    /// The controller's authoritative `wallpaper status` result.
    pub status: Option<Value>,
    /// Path-redacted lines from the desktop's rotating event log, oldest first.
    pub recent_events: Vec<String>,
}

/// Builds the capability report from the exact build and the observed adapters; reads no input.
pub fn report(request: &DoctorArgs) -> Result<Report, CliError> {
    report_with(request, &LiveHost::default())
}

/// Builds the report, taking display, worker, pause and permission state from the live host.
pub fn report_with(request: &DoctorArgs, live: &LiveHost) -> Result<Report, CliError> {
    let capabilities = image_capabilities();
    let adapters = observe_adapters();
    let mut human = String::from("asciiwall doctor: image decode capabilities\n");
    for line in capabilities.doctor_lines() {
        human.push_str(&line);
        human.push('\n');
    }
    let video = video_capabilities();
    human.push_str("video decode capabilities\n");
    let video_lines = video.doctor_lines();
    for line in &video_lines {
        human.push_str(line);
        human.push('\n');
    }
    human.push_str("bake export capabilities\n");
    for line in crate::bake::capability_lines() {
        human.push_str(&line);
        human.push('\n');
    }
    let mut json = capabilities_json(&capabilities);
    if let Some(target) = json.as_object_mut() {
        target.insert("bake".to_owned(), crate::bake::capability_report());
        target.insert(
            "video".to_owned(),
            json!({
                "decoder_built": video.build.decoder_built,
                "encoders": video.encoders.len(),
                // Names `bake --encoder` accepts, from the same shipped inventory.
                "encoder_names": crate::bake::video_encoders(),
                "zero_copy_interop": video.zero_copy_interop,
                "lines": video_lines,
            }),
        );
    }
    let diagnostics = diagnostics_json(&capabilities, &adapters);
    human.push_str(&format!(
        "graphics adapters observed: {}\n",
        adapters.candidates.len()
    ));
    if let Some(reason) = &adapters.reason {
        human.push_str(&format!("graphics adapter note: {reason}\n"));
    }
    for step in diagnostics["remediation"].as_array().into_iter().flatten() {
        if let Some(step) = step.as_str() {
            human.push_str(&format!("remediation: {step}\n"));
        }
    }
    let (extra_human, extra_json) = crate::diagnostic_report::build(request, live)?;
    human.push_str(&extra_human);
    if let Some(target) = json.as_object_mut() {
        for extra in [&diagnostics, &extra_json] {
            if let Some(extra) = extra.as_object() {
                for (key, value) in extra {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
    }
    Ok(Report {
        command: "doctor",
        human,
        json,
    })
}

struct Adapters {
    candidates: Vec<Adapter>,
    reason: Option<String>,
}

struct Adapter {
    backend: String,
    device_type: String,
    name: String,
}

fn observe_adapters() -> Adapters {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::default());
    let candidates: Vec<Adapter> = instance
        .enumerate_adapters(wgpu::Backends::all())
        .into_iter()
        .map(|adapter| {
            let info = adapter.get_info();
            Adapter {
                backend: format!("{:?}", info.backend).to_lowercase(),
                device_type: format!("{:?}", info.device_type).to_lowercase(),
                name: info.name,
            }
        })
        .collect();
    let reason = candidates
        .is_empty()
        .then(|| "no graphics adapter was observed by any backend probe".to_owned());
    Adapters { candidates, reason }
}

fn diagnostics_json(capabilities: &ImageCapabilities, adapters: &Adapters) -> Value {
    let mut remediation = Vec::new();
    if adapters.candidates.is_empty() {
        remediation.push(
            "Update or reinstall the graphics driver; headless text and ANSI conversion do not need a graphics adapter.",
        );
    }
    if !capabilities.webp.animated {
        remediation.push(
            "Animated WebP is not supported by this build; convert the source to GIF or APNG.",
        );
    }
    json!({
        "report_version": REPORT_VERSION,
        "environment": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "cli_version": env!("CARGO_PKG_VERSION"),
        },
        "adapters": {
            "probe": if adapters.candidates.is_empty() { "none-observed" } else { "observed" },
            "reason": adapters.reason,
            "candidates": adapters.candidates.iter().map(|adapter| json!({
                "backend": adapter.backend,
                "device_type": adapter.device_type,
                "name": adapter.name,
            })).collect::<Vec<Value>>(),
        },
        "permissions": [
            {
                "id": "screen-capture",
                "status": "not-required",
                "reason": "AsciiWall renders local files and never captures the screen or other windows.",
            },
            {
                "id": "network",
                "status": "not-required",
                "reason": "Conversion, diagnostics and export are local; network use is an explicit opt-in.",
            },
        ],
        "capabilities": [
            {
                "id": "source-locate",
                "status": "manual",
                "reason": "A missing source is reported with the Locate procedure: supply the file's current path. AsciiWall never searches the filesystem for it.",
            },
        ],
        "codecs": capabilities.doctor_lines(),
        "remediation": remediation,
    })
}

/// Writes the privacy-reviewed export beside nothing else: a new local file, never overwritten.
fn export(
    report: &mut Report,
    destination: &Path,
    roots: Option<&StorageRoots>,
    cancellation: &CancellationToken,
) -> Result<(), CliError> {
    let mut document = report.json.clone();
    redact_hardware(&mut document);
    document["export"] = json!({"redacted": true, "includes_paths": false, "uploaded": false});
    let mut text = serde_json::to_string_pretty(&document)
        .map_err(|_| CliError::io("cannot encode the diagnostic report"))?;
    text = scrub(&text, &private_tokens(destination, roots));
    if !scan_for_sensitive(&text).is_empty() {
        return Err(CliError::validation(
            "the diagnostic report still contained sensitive-looking content; nothing was written",
        ));
    }
    text.push('\n');
    publish_file(destination, false, cancellation, |file| {
        file.write_all(text.as_bytes())
    })
    .map_err(|error| match error {
        PublishError::DestinationExists => CliError::conflict(
            "doctor.export-exists",
            "the export destination already exists and was not replaced",
        ),
        PublishError::Cancelled => CliError::cancelled("diagnostic export was cancelled"),
        _ => CliError::io("cannot write the diagnostic export"),
    })?;
    report
        .human
        .push_str("redacted diagnostic report written locally; it was not uploaded\n");
    report.json["export"] = json!({"written": true, "redacted": true, "uploaded": false});
    Ok(())
}

fn redact_hardware(document: &mut Value) {
    if let Some(candidates) = document["adapters"]["candidates"].as_array_mut() {
        for candidate in candidates {
            candidate["name"] = json!(REDACTED);
        }
    }
}

/// Strings that identify the user or machine and so must never reach an export.
fn private_tokens(destination: &Path, roots: Option<&StorageRoots>) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for variable in [
        "USERNAME",
        "USER",
        "LOGNAME",
        "USERPROFILE",
        "HOME",
        "COMPUTERNAME",
        "HOSTNAME",
    ] {
        if let Some(value) = std::env::var_os(variable) {
            tokens.push(value.to_string_lossy().into_owned());
        }
    }
    if let Ok(directory) = std::env::current_dir() {
        tokens.push(directory.to_string_lossy().into_owned());
    }
    tokens.push(destination.to_string_lossy().into_owned());
    if let Some(roots) = roots {
        for root in [
            &roots.config,
            &roots.data,
            &roots.library,
            &roots.projects,
            &roots.catalog,
            &roots.cache,
            &roots.staging,
            &roots.logs,
            &roots.runtime,
        ] {
            tokens.push(root.to_string_lossy().into_owned());
        }
    }
    for argument in std::env::args_os().skip(1) {
        tokens.push(argument.to_string_lossy().into_owned());
    }
    tokens
}

/// Replaces every ASCII-case-insensitive occurrence of each token of length 3 or more.
fn scrub(text: &str, tokens: &[String]) -> String {
    let mut output = text.to_owned();
    for token in tokens.iter().filter(|token| token.len() >= 3) {
        // Tokens that already are report vocabulary (flags, command names) are not private.
        if matches!(
            token.as_str(),
            "doctor" | "--json" | "--quiet" | "--verbose"
        ) || token.starts_with("--export")
        {
            continue;
        }
        let needle = token.to_ascii_lowercase();
        loop {
            let haystack = output.to_ascii_lowercase();
            let Some(at) = haystack.find(&needle) else {
                break;
            };
            output.replace_range(at..at + needle.len(), REDACTED);
        }
    }
    output
}

fn capabilities_json(capabilities: &ImageCapabilities) -> Value {
    json!({
        "image": {
            "png": {
                "still": capabilities.png.still,
                "animated": capabilities.png.animated,
                "apng_8bit": capabilities.png.apng_8bit,
                "apng_16bit": capabilities.png.apng_16bit,
                "apng_separate_default_image": capabilities.png.apng_separate_default_image,
            },
            "jpeg": {
                "baseline": capabilities.jpeg.baseline,
                "progressive": capabilities.jpeg.progressive,
            },
            "gif": {
                "still": capabilities.gif.still,
                "animated": capabilities.gif.animated,
            },
            "webp": {
                "lossy": capabilities.webp.lossy,
                "lossless": capabilities.webp.lossless,
                "alpha": capabilities.webp.alpha,
                "animated": capabilities.webp.animated,
            },
        },
        "animation": {
            "min_frame_duration_ms": MIN_FRAME_DURATION.as_millis(),
            "max_frames": MAX_ANIMATION_FRAMES,
            "max_loop_duration_s": MAX_ANIMATION_DURATION.as_secs(),
        },
        "lines": capabilities.doctor_lines(),
    })
}

#[cfg(test)]
mod tests {
    use super::report;
    use crate::arguments::DoctorArgs;

    fn args() -> DoctorArgs {
        DoctorArgs {
            symptom: None,
            redact_display: false,
            export: None,
            redact_driver: false,
            safe_mode: false,
        }
    }

    #[test]
    fn report_gates_unsupported_animation_variants() {
        let report = report(&args()).unwrap();
        assert_eq!(report.command, "doctor");
        assert_eq!(report.json["image"]["webp"]["animated"], false);
        assert_eq!(report.json["image"]["gif"]["animated"], true);
        assert_eq!(report.json["image"]["png"]["apng_16bit"], true);
        assert_eq!(report.json["animation"]["min_frame_duration_ms"], 10);
        assert!(report.human.contains("webp animated: unsupported"));
        assert!(report.human.contains("webp animated gate:"));
    }

    #[test]
    fn report_marks_ascii_clip_bake_conformant_with_the_builtin_font() {
        let report = report(&args()).unwrap();
        let clip = &report.json["bake"]["ascii_clip"];
        assert_eq!(clip["status"], "conformant");
        assert_eq!(clip["deterministic"], true);
        assert_eq!(clip["default_font"]["face"], "builtin-mono");
        assert_eq!(clip["default_font"]["license"], "MIT");
        assert_eq!(report.json["bake"]["video"]["status"], "implemented");
        assert!(report.human.contains("bake ascii-clip: conformant"));
    }
}
