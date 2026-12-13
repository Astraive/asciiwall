use std::process::Command;

fn doctor(args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .arg("--json")
        .arg("doctor")
        .args(args)
        .output()
        .expect("run asciiwall");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
fn doctor_json_reports_versions_and_redactions_without_paths() {
    let (ok, stdout) = doctor(&[]);
    assert!(ok, "{stdout}");
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(value["command"], "doctor");
    assert_eq!(value["status"], "ok");
    let result = &value["result"];
    assert_eq!(result["image"]["gif"]["animated"], true);
    let report = &result["report"];
    assert!(report["versions"]["app"].is_string());
    assert!(report["versions"]["ipc"].is_number());
    assert!(report["versions"]["format"].is_string());
    assert!(
        report["redactions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "full-paths")
    );
    assert!(report["pause_reasons"].is_array());
    assert!(report["codecs"].is_array() && report["workers"].is_array());
    let exe = env!("CARGO_BIN_EXE_asciiwall");
    assert!(!stdout.contains(exe));
    assert!(!stdout.contains("C:\\Users"));
}

#[test]
fn doctor_symptom_and_safe_mode() {
    let (ok, stdout) = doctor(&[
        "--json",
        "--symptom",
        "tray-missing",
        "--safe-mode",
        "--redact-driver",
    ]);
    assert!(ok, "{stdout}");
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(value["result"]["diagnosis"]["symptom"], "tray-missing");
    assert_eq!(value["result"]["diagnosis"]["bypasses_checks"], false);
    assert_eq!(value["result"]["report"]["safe_mode"], true);
    if let Some(gpu) = value["result"]["report"]["gpu"].as_object() {
        assert_eq!(gpu["driver"], "<redacted>");
    }
}

#[test]
fn doctor_rejects_unknown_symptom() {
    let (ok, stdout) = doctor(&["--symptom", "nonsense"]);
    assert!(!ok);
    assert!(stdout.contains("\"status\":\"error\""));
}
