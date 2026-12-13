//! Capability evaluation contract: independent denial of pointer and geometry on a fake host,
//! then a failing tray bridge. Run with `cargo test --test capability_fallbacks`.

use ascii_runtime::capabilities::{
    AdapterHealth, CapabilityRecord, CapabilityReport, DeclaredFallback, Effective, Feature,
    Outcome, PlanOrReject, PointerMode, Policy, Presentation, Quality, Reason, ReportError,
    Requirement, Scope, Status, WindowAwareness, evaluate_feature, plan_activation,
};

const NOW: u64 = 10_000;

fn rec(feature: Feature, status: Status) -> CapabilityRecord {
    CapabilityRecord {
        feature,
        scope: Scope::Desktop,
        status,
        health: AdapterHealth::Healthy,
        quality: Quality::High,
        observed_at_ms: Some(NOW - 10),
        max_age_ms: 1_000,
    }
}

/// Fake host: every feature available.
fn healthy() -> Vec<CapabilityRecord> {
    Feature::ALL.map(|f| rec(f, Status::Available)).to_vec()
}

fn with(records: &mut Vec<CapabilityRecord>, feature: Feature, status: Status) {
    records.retain(|r| r.feature != feature);
    records.push(rec(feature, status));
}

fn report(records: Vec<CapabilityRecord>) -> CapabilityReport {
    CapabilityReport::new(1, 2, records).expect("valid report")
}

fn package() -> Vec<Requirement> {
    vec![
        Requirement::required(Feature::StaticWallpaper),
        Requirement::optional(Feature::PointerPosition, DeclaredFallback::IdleAnimation),
        Requirement::optional(Feature::WindowRectangles, DeclaredFallback::Disable),
        Requirement::optional(Feature::Tray, DeclaredFallback::Disable),
    ]
}

fn plan(
    records: Vec<CapabilityRecord>,
    policy: Policy,
) -> ascii_runtime::capabilities::CompatibilityPlan {
    plan_activation(&report(records), &package(), policy, NOW).expect("activates")
}

#[test]
fn healthy_host_enables_everything() {
    let p = plan(healthy(), Policy::default());
    assert!(p.decisions.iter().all(|d| d.outcome == Outcome::Enabled));
    assert_eq!(p.pointer, PointerMode::Passive);
    assert_eq!(p.windows, WindowAwareness::QualityGeometry);
    assert_eq!(p.presentation, Presentation::NativeSurface);
    assert!(p.quarantined.is_empty());
}

#[test]
fn pointer_and_geometry_deny_independently_then_tray_fails() {
    // Passive pointer denied only: host-forwarded local events remain available.
    let mut r = healthy();
    with(&mut r, Feature::PointerPosition, Status::Denied);
    assert_eq!(
        plan(r.clone(), Policy::default()).pointer,
        PointerMode::LocalForwarded
    );
    // Local events also unavailable: documented idle animation.
    with(&mut r, Feature::PointerLocal, Status::Unsupported);
    let p = plan(r, Policy::default());
    assert_eq!(p.pointer, PointerMode::Idle);
    assert_eq!(
        p.windows,
        WindowAwareness::QualityGeometry,
        "geometry unaffected"
    );
    assert_eq!(p.presentation, Presentation::NativeSurface);
    let d = p
        .decisions
        .iter()
        .find(|d| d.feature == Feature::PointerPosition)
        .unwrap();
    assert_eq!(
        (d.outcome, d.reason),
        (Outcome::FallbackIdle, Some(Reason::PermissionDenied))
    );

    // Geometry denied only.
    let mut r = healthy();
    with(&mut r, Feature::WindowRectangles, Status::Denied);
    let p = plan(r, Policy::default());
    assert_eq!(p.windows, WindowAwareness::FullscreenSignal);
    assert_eq!(p.pointer, PointerMode::Passive, "pointer unaffected");

    // Both denied, then the tray bridge faults: the wallpaper survives.
    let mut r = healthy();
    with(&mut r, Feature::PointerPosition, Status::Denied);
    with(&mut r, Feature::PointerLocal, Status::Unsupported);
    with(&mut r, Feature::WindowRectangles, Status::Denied);
    with(&mut r, Feature::Tray, Status::Faulted);
    let p = plan(r, Policy::default());
    assert_eq!(p.presentation, Presentation::NativeSurface);
    assert_eq!(p.pointer, PointerMode::Idle);
    assert_eq!(p.windows, WindowAwareness::FullscreenSignal);
    assert_eq!(p.quarantined, vec![Feature::Tray]);
    let tray = p
        .decisions
        .iter()
        .find(|d| d.feature == Feature::Tray)
        .unwrap();
    assert_eq!(
        (tray.outcome, tray.reason),
        (Outcome::Disabled, Some(Reason::AdapterFault))
    );
    assert!(
        !p.consent_requested,
        "no observer consent is ever triggered"
    );
}

#[test]
fn required_missing_rejects_before_activation() {
    let mut r = healthy();
    with(&mut r, Feature::StaticWallpaper, Status::Unsupported);
    let err = plan_activation(&report(r), &package(), Policy::default(), NOW).unwrap_err();
    let PlanOrReject::Rejected(rejected) = err else {
        panic!("expected rejection")
    };
    assert_eq!(
        rejected.missing,
        vec![(Feature::StaticWallpaper, Reason::UnsupportedByHost)]
    );
    let doc = rejected.doctor_json();
    assert_eq!(doc["activation"], "rejected");
    assert_eq!(doc["consent_requested"], false);
}

#[test]
fn missing_report_is_unobserved_not_available() {
    let p = plan_activation(
        &CapabilityReport::empty(),
        &[Requirement::optional(
            Feature::WindowRectangles,
            DeclaredFallback::Disable,
        )],
        Policy::default(),
        NOW,
    )
    .unwrap();
    assert_eq!(
        p.windows,
        WindowAwareness::Conservative,
        "no empty-list assumption"
    );
    assert_eq!(p.presentation, Presentation::PreviewOnly);
    assert_eq!(p.pointer, PointerMode::Disabled);
    assert_eq!(p.decisions[0].reason, Some(Reason::NotObserved));
}

#[test]
fn geometry_fallback_order() {
    let mut r = healthy();
    // Low-quality geometry is not trusted; the fullscreen signal is preferred.
    r.iter_mut()
        .find(|x| x.feature == Feature::WindowRectangles)
        .unwrap()
        .quality = Quality::Low;
    assert_eq!(
        plan(r.clone(), Policy::default()).windows,
        WindowAwareness::FullscreenSignal
    );
    // No signal either: explicit user policy, else conservative.
    with(&mut r, Feature::WindowState, Status::Unavailable);
    assert_eq!(
        plan(
            r.clone(),
            Policy {
                user_window_policy: true
            }
        )
        .windows,
        WindowAwareness::UserPolicy
    );
    assert_eq!(
        plan(r, Policy::default()).windows,
        WindowAwareness::Conservative
    );
}

#[test]
fn pointer_permission_required_is_opt_in_never_prompted() {
    let mut r = healthy();
    with(&mut r, Feature::PointerPosition, Status::PermissionRequired);
    with(&mut r, Feature::PointerLocal, Status::Unsupported);
    let p = plan(r, Policy::default());
    assert_eq!(p.pointer, PointerMode::Idle);
    let d = p
        .decisions
        .iter()
        .find(|d| d.feature == Feature::PointerPosition)
        .unwrap();
    assert!(d.opt_in_available);
    assert!(
        p.summary().contains("available after explicit opt-in"),
        "{}",
        p.summary()
    );
    assert!(!p.consent_requested);
}

#[test]
fn local_forwarded_pointer_then_disabled_without_idle_declaration() {
    let mut r = healthy();
    with(&mut r, Feature::PointerPosition, Status::Denied);
    with(&mut r, Feature::PointerLocal, Status::Unsupported);
    let p = plan(r.clone(), Policy::default());
    assert_eq!(p.pointer, PointerMode::Idle);
    let req = [Requirement::optional(
        Feature::PointerPosition,
        DeclaredFallback::Disable,
    )];
    let p = plan_activation(&report(r.clone()), &req, Policy::default(), NOW).unwrap();
    assert_eq!(p.pointer, PointerMode::Disabled);
    let mut r2 = healthy();
    with(&mut r2, Feature::PointerPosition, Status::Denied);
    let p = plan_activation(&report(r2), &req, Policy::default(), NOW).unwrap();
    assert_eq!(p.pointer, PointerMode::LocalForwarded);
}

#[test]
fn presentation_never_uses_topmost_window() {
    let mut r = healthy();
    with(&mut r, Feature::WallpaperSurface, Status::Unsupported);
    assert_eq!(
        plan(r.clone(), Policy::default()).presentation,
        Presentation::ShellPresenter
    );
    with(
        &mut r,
        Feature::ShellFrameGlyphPresenter,
        Status::Unsupported,
    );
    assert_eq!(
        plan(r.clone(), Policy::default()).presentation,
        Presentation::StaticImage
    );
    with(&mut r, Feature::StaticWallpaper, Status::Unsupported);
    let req = [Requirement::optional(
        Feature::Tray,
        DeclaredFallback::Disable,
    )];
    let p = plan_activation(&report(r), &req, Policy::default(), NOW).unwrap();
    assert_eq!(p.presentation, Presentation::PreviewOnly);
}

#[test]
fn freshness_health_and_scope_are_enforced() {
    let mut r = healthy();
    r.iter_mut()
        .find(|x| x.feature == Feature::PointerPosition)
        .unwrap()
        .observed_at_ms = Some(1);
    assert_eq!(
        evaluate_feature(&report(r.clone()), Feature::PointerPosition, NOW),
        Effective::Unusable(Reason::StaleData)
    );
    r.iter_mut()
        .find(|x| x.feature == Feature::PointerPosition)
        .unwrap()
        .observed_at_ms = Some(NOW + 5);
    assert_eq!(
        evaluate_feature(&report(r.clone()), Feature::PointerPosition, NOW),
        Effective::Unusable(Reason::ClockSkew)
    );
    r.iter_mut()
        .find(|x| x.feature == Feature::PointerPosition)
        .unwrap()
        .observed_at_ms = None;
    assert_eq!(
        evaluate_feature(&report(r.clone()), Feature::PointerPosition, NOW),
        Effective::Unusable(Reason::NotObserved)
    );
    // A failed adapter quarantines the feature even when status says available.
    let mut f = healthy();
    f.iter_mut()
        .find(|x| x.feature == Feature::WindowState)
        .unwrap()
        .health = AdapterHealth::Failed;
    assert_eq!(
        evaluate_feature(&report(f), Feature::WindowState, NOW),
        Effective::Unusable(Reason::AdapterFault)
    );
    // One refusing output makes a multi-output feature unusable (conservative).
    let mut o = vec![rec(Feature::WindowRectangles, Status::Available)];
    o[0].scope = Scope::Output(1);
    let mut second = rec(Feature::WindowRectangles, Status::Denied);
    second.scope = Scope::Output(2);
    o.push(second);
    assert_eq!(
        evaluate_feature(&report(o), Feature::WindowRectangles, NOW),
        Effective::Unusable(Reason::PermissionDenied)
    );
}

#[test]
fn report_is_versioned_and_bounded() {
    assert_eq!(
        CapabilityReport::new(2, 0, vec![]).unwrap_err(),
        ReportError::UnsupportedContract { major: 2 }
    );
    let dup = vec![
        rec(Feature::Tray, Status::Available),
        rec(Feature::Tray, Status::Denied),
    ];
    assert_eq!(
        CapabilityReport::new(1, 2, dup).unwrap_err(),
        ReportError::DuplicateRecord(Feature::Tray)
    );
    let many = (0..65u64)
        .map(|i| CapabilityRecord {
            scope: Scope::Output(i),
            ..rec(Feature::Tray, Status::Available)
        })
        .collect();
    assert_eq!(
        CapabilityReport::new(1, 2, many).unwrap_err(),
        ReportError::TooManyRecords
    );
}

#[test]
fn doctor_json_reports_probe_failure_and_remediation_without_sensitive_data() {
    let mut r = healthy();
    with(&mut r, Feature::Tray, Status::Faulted);
    with(&mut r, Feature::WindowRectangles, Status::Denied);
    let doc = plan(r, Policy::default()).doctor_json();
    let tray = doc["features"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["feature"] == "shell.tray")
        .unwrap();
    assert_eq!(tray["probe_failed"], true);
    assert_eq!(tray["reason"], "adapter-fault");
    assert!(tray["remediation"].as_str().unwrap().contains("Restart"));
    assert_eq!(doc["quarantined"][0], "shell.tray");
    assert!(doc["summary"].as_str().unwrap().contains("disabled"));
}

#[test]
fn evaluator_never_branches_on_os_name() {
    let src = include_str!("../../crates/ascii-runtime/src/capabilities.rs");
    for needle in [
        concat!("target", "_os"),
        concat!("cfg!(", "windows"),
        "std::env::consts",
    ] {
        assert!(
            !src.contains(needle),
            "capabilities.rs must not reference `{needle}`"
        );
    }
}
