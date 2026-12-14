//! Redacted, local-only diagnostic report for `doctor`. Nothing is uploaded or written; stdout
//! is the local preview and the user decides whether to save or attach it.

use std::collections::BTreeMap;

use ascii_runtime::diagnostics::{
    CapabilityState, CodecEntry, DiagnosticSnapshot, DisplayInfo, GpuInfo, HostInfo,
    RedactionPolicy, SensitiveData, Symptom, VersionInfo, WorkerHealth, diagnose, redact,
};
use ascii_runtime::power::PauseReason;
use ascii_runtime::recovery::{CrashHistory, decide_startup};
use serde_json::{Value, json};

use crate::arguments::DoctorArgs;
use crate::diagnostic::CliError;
use crate::doctor::LiveHost;

fn gpu_info() -> Option<GpuInfo> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::default());
    let adapter = instance
        .enumerate_adapters(wgpu::Backends::all())
        .into_iter()
        .next()?;
    let info = adapter.get_info();
    let limits = adapter.limits();
    let mut map = BTreeMap::new();
    map.insert(
        "max_texture_dimension_2d".to_owned(),
        u64::from(limits.max_texture_dimension_2d),
    );
    map.insert(
        "max_bind_groups".to_owned(),
        u64::from(limits.max_bind_groups),
    );
    map.insert("max_buffer_size".to_owned(), limits.max_buffer_size);
    map.insert(
        "max_storage_buffer_binding_size".to_owned(),
        u64::from(limits.max_storage_buffer_binding_size),
    );
    Some(GpuInfo {
        backend: format!("{:?}", info.backend).to_lowercase(),
        device_name: info.name,
        driver: format!("{} {}", info.driver, info.driver_info)
            .trim()
            .to_owned(),
        limits: map,
    })
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("unknown")
}

/// Controller pause names mapped onto the report's pause vocabulary.
fn pause_reason(name: &str) -> Option<PauseReason> {
    match name {
        "user" => Some(PauseReason::UserPause),
        "session_locked" => Some(PauseReason::SessionLocked),
        "power" => Some(PauseReason::PowerSaver),
        _ => None,
    }
}

/// Fills host, display, worker, pause and permission state from the live controller status.
fn apply_live(snapshot: &mut DiagnosticSnapshot, status: &Value) {
    let host = &status["host_report"];
    if host.is_object() {
        snapshot.host.adapter = text(host, "adapter").to_owned();
        snapshot.host.support_tier = text(host, "support_tier").to_owned();
        snapshot.displays = host["displays"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|display| DisplayInfo {
                name: text(display, "display_id").to_owned(),
                width_px: display["width_px"].as_u64().map_or(0, |v| v as u32),
                height_px: display["height_px"].as_u64().map_or(0, |v| v as u32),
                // Not reported by the controller; 0 means unknown, never a guess.
                scale_percent: 0,
                rotation_degrees: 0,
            })
            .collect();
        snapshot.workers = host["workers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|worker| WorkerHealth {
                name: text(worker, "name").to_owned(),
                state: text(worker, "state").to_owned(),
                restarts: 0,
            })
            .collect();
        snapshot.capabilities = std::iter::once(CapabilityState {
            name: "desktop-host".to_owned(),
            state: text(host, "health").to_owned(),
        })
        .chain(
            host["permissions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|permission| CapabilityState {
                    name: text(permission, "name").to_owned(),
                    state: text(permission, "state").to_owned(),
                }),
        )
        .chain(snapshot.capabilities.iter().skip(1).cloned())
        .collect();
    } else {
        snapshot.host.adapter = "controller (no host report)".to_owned();
        snapshot.capabilities[0].state = "controller-only".to_owned();
    }
    let mut reasons: Vec<PauseReason> = Vec::new();
    for assignment in status["assignments"].as_array().into_iter().flatten() {
        for name in assignment["pause_reasons"].as_array().into_iter().flatten() {
            if let Some(reason) = name.as_str().and_then(pause_reason)
                && !reasons.contains(&reason)
            {
                reasons.push(reason);
            }
        }
    }
    snapshot.pause_reasons = reasons;
    snapshot.counters.insert(
        "assigned-displays".to_owned(),
        status["assignments"].as_array().map_or(0, Vec::len) as u64,
    );
}

fn snapshot(safe_mode: bool, live: &LiveHost) -> DiagnosticSnapshot {
    let mut counters = BTreeMap::new();
    counters.insert("cli-diagnostic-runs".to_owned(), 1);
    counters.insert(
        "recent-host-events".to_owned(),
        live.recent_events.len() as u64,
    );
    let mut snapshot = DiagnosticSnapshot {
        versions: VersionInfo {
            app: env!("CARGO_PKG_VERSION").to_owned(),
            format: ascii_package::SCENE_REGISTRY_VERSION.to_owned(),
            ipc: u32::from(ascii_ipc::PROTOCOL_VERSION),
        },
        host: HostInfo {
            adapter: "none (cli; no desktop host started)".to_owned(),
            support_tier: "not-applicable".to_owned(),
            os: std::env::consts::OS.to_owned(),
        },
        gpu: gpu_info(),
        displays: Vec::new(),
        capabilities: vec![
            CapabilityState {
                name: "desktop-host".to_owned(),
                state: "unavailable".to_owned(),
            },
            CapabilityState {
                name: "online-catalog".to_owned(),
                state: if safe_mode {
                    "disabled-by-safe-mode"
                } else {
                    "unprobed"
                }
                .to_owned(),
            },
        ],
        pause_reasons: Vec::new(),
        codecs: vec![CodecEntry {
            name: "still-image decoders".to_owned(),
            decode: true,
            encode: false,
        }],
        workers: Vec::new(),
        counters,
        safe_mode,
        sensitive: SensitiveData::default(),
    };
    if let Some(status) = &live.status {
        apply_live(&mut snapshot, status);
    }
    snapshot
}

/// Returns `(human text, json fields)` for the redacted report and optional symptom diagnosis.
pub(crate) fn build(request: &DoctorArgs, live: &LiveHost) -> Result<(String, Value), CliError> {
    let symptom = match request.symptom.as_deref() {
        Some(id) => Some(
            Symptom::from_id(id)
                .ok_or_else(|| CliError::usage("unknown symptom; see doctor --help"))?,
        ),
        None => None,
    };
    let startup = decide_startup(request.safe_mode, &CrashHistory::default());
    let report = redact(
        &snapshot(startup.safe_mode.is_some(), live),
        &RedactionPolicy {
            redact_display_names: request.redact_display,
            redact_driver_details: request.redact_driver,
        },
    );
    let diagnosis = symptom.map(|symptom| diagnose(symptom, &report));
    let mut text = format!(
        "\nredacted diagnostic report (local preview)\n{}\n",
        report.preview().text()
    );
    if let Some(diagnosis) = &diagnosis {
        text.push_str(&format!(
            "\nsymptom {}\n  check first: {}\n  safe action: {}\n",
            diagnosis.symptom, diagnosis.check_first, diagnosis.safe_action
        ));
        for line in &diagnosis.evidence {
            text.push_str(&format!("  evidence: {line}\n"));
        }
    }
    if !live.recent_events.is_empty() {
        text.push_str("\nrecent desktop events (path-redacted)\n");
        for line in &live.recent_events {
            text.push_str(&format!("  {line}\n"));
        }
    }
    Ok((
        text,
        json!({
            "report": report,
            "diagnosis": diagnosis,
            "live_host": live.status.is_some(),
            "recent_events": live.recent_events,
        }),
    ))
}
