//! Redacted, local-only diagnostic report for `doctor`. Nothing is uploaded or written; stdout
//! is the local preview and the user decides whether to save or attach it.

use std::collections::BTreeMap;

use ascii_runtime::diagnostics::{
    CapabilityState, CodecEntry, DiagnosticSnapshot, GpuInfo, HostInfo, RedactionPolicy,
    SensitiveData, Symptom, VersionInfo, diagnose, redact,
};
use ascii_runtime::recovery::{CrashHistory, decide_startup};
use serde_json::{Value, json};

use crate::arguments::DoctorArgs;
use crate::diagnostic::CliError;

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

fn snapshot(safe_mode: bool) -> DiagnosticSnapshot {
    let mut counters = BTreeMap::new();
    counters.insert("cli-diagnostic-runs".to_owned(), 1);
    DiagnosticSnapshot {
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
    }
}

/// Returns `(human text, json fields)` for the redacted report and optional symptom diagnosis.
pub(crate) fn build(request: &DoctorArgs) -> Result<(String, Value), CliError> {
    let symptom = match request.symptom.as_deref() {
        Some(id) => Some(
            Symptom::from_id(id)
                .ok_or_else(|| CliError::usage("unknown symptom; see doctor --help"))?,
        ),
        None => None,
    };
    let startup = decide_startup(request.safe_mode, &CrashHistory::default());
    let report = redact(
        &snapshot(startup.safe_mode.is_some()),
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
    Ok((text, json!({ "report": report, "diagnosis": diagnosis })))
}
