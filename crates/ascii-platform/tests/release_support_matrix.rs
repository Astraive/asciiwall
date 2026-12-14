//! QA-003 / H08: only evidence-backed native support tuples are promoted.
//!
//! The evidence here is a synthetic fixture exercising the policy; it is not a native pass.

use ascii_platform::{
    BenchmarkRef, CapabilityEvidence, CapabilityFeature, CapabilityStatus, EvidenceKind,
    HostFamily, NativeEvidenceSet, OBSERVER_FEATURES, Outcome, Priority, PromotionError, Receipt,
    Regression, Signoff, SupportTier, SupportTuple, evaluate_matrix, promote_support,
    windows_alpha_verified,
};

const BIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn tuple(os: &str) -> SupportTuple {
    SupportTuple {
        os_build: os.into(),
        session: "console".into(),
        compositor: "dwm".into(),
        extension: None,
        gpu: "fixture-gpu".into(),
        driver: "1.0".into(),
        package: "portable-zip 0.1".into(),
    }
}

fn receipt(id: &str, kind: EvidenceKind) -> Receipt {
    Receipt {
        id: id.into(),
        kind,
        outcome: Outcome::Pass,
        priority: Priority::P0,
        critical: false,
        reviewer: "reviewer-a".into(),
        date: "2026-12-01".into(),
        source: format!("tests/evidence/{id}.json"),
        binary_sha256: BIN.into(),
    }
}

fn full(family: HostFamily, os: &str) -> NativeEvidenceSet {
    let kinds = [
        EvidenceKind::Lifecycle,
        EvidenceKind::Input,
        EvidenceKind::Lock,
        EvidenceKind::Hotplug,
        EvidenceKind::Recovery,
        EvidenceKind::Isolation,
        EvidenceKind::PerformanceControls,
        EvidenceKind::ReleaseComposition,
        EvidenceKind::Capability(CapabilityFeature::WallpaperSurface),
        EvidenceKind::Capability(CapabilityFeature::PointerPosition),
    ];
    let mut receipts: Vec<Receipt> = kinds
        .iter()
        .enumerate()
        .map(|(i, k)| receipt(&format!("r{i}"), *k))
        .collect();
    receipts.push(receipt("build", EvidenceKind::BuildOnly));
    let mut caps = vec![
        CapabilityEvidence {
            feature: CapabilityFeature::WallpaperSurface,
            status: CapabilityStatus::Verified,
            fallback_documented: false,
        },
        CapabilityEvidence {
            feature: CapabilityFeature::PointerPosition,
            status: CapabilityStatus::Verified,
            fallback_documented: false,
        },
    ];
    for f in OBSERVER_FEATURES.iter().skip(1) {
        caps.push(CapabilityEvidence {
            feature: *f,
            status: CapabilityStatus::Unavailable,
            fallback_documented: true,
        });
    }
    let t = tuple(os);
    NativeEvidenceSet {
        family,
        requested_tier: SupportTier::Supported,
        as_of: "2026-12-14".into(),
        max_receipt_age_days: 90,
        release_binary_sha256: BIN.into(),
        isolation_applicable: true,
        capabilities: caps,
        receipts,
        benchmarks: vec![BenchmarkRef {
            machine: "bench-box-1".into(),
            run_id: "run-42".into(),
            report_sha256: BIN.into(),
        }],
        rollback: "Disable autostart, run `asciiwall doctor --restore`.".into(),
        wph_record: "docs/platform/support-policy.md#wph".into(),
        h03_budget_evidence: "tests/evidence/h03.json".into(),
        h06_release_receipt_sha256: BIN.into(),
        h07_regressions: vec![Regression {
            id: "reg-1".into(),
            resolved: true,
        }],
        signoff: Some(Signoff {
            reviewer: "reviewer-b".into(),
            date: "2026-12-10".into(),
            supported_tuples: vec![t.label()],
            accepted_limitations: vec![],
            excluded_capabilities: OBSERVER_FEATURES[1..].to_vec(),
        }),
        tuple: t,
    }
}

fn rejected(set: &NativeEvidenceSet) -> PromotionError {
    promote_support(set).unwrap_err()
}

#[test]
fn fully_evidenced_tuple_is_promoted() {
    let claim = promote_support(&full(HostFamily::Windows, "Windows 11 26100")).unwrap();
    assert_eq!(claim.tier, SupportTier::Supported);
    assert!(
        claim
            .supported_features
            .contains(&CapabilityFeature::WallpaperSurface)
    );
    assert_eq!(claim.excluded_features.len(), 3);
    assert_eq!(claim.signed_by.as_deref(), Some("reviewer-b"));
    assert_eq!(claim.binary_sha256, BIN);
}

#[test]
fn build_or_preview_alone_cannot_promote() {
    let mut set = full(HostFamily::Windows, "w");
    set.receipts = vec![
        receipt("b", EvidenceKind::BuildOnly),
        receipt("p", EvidenceKind::PreviewOnly),
    ];
    assert_eq!(rejected(&set), PromotionError::BuildOrPreviewOnly);
    set.receipts.clear();
    assert_eq!(rejected(&set), PromotionError::BuildOrPreviewOnly);
}

#[test]
fn missing_gate_receipts_are_rejected() {
    for (i, kind) in [
        EvidenceKind::Lifecycle,
        EvidenceKind::Input,
        EvidenceKind::Lock,
        EvidenceKind::Hotplug,
        EvidenceKind::Recovery,
        EvidenceKind::Isolation,
        EvidenceKind::PerformanceControls,
        EvidenceKind::ReleaseComposition,
    ]
    .into_iter()
    .enumerate()
    {
        let mut set = full(HostFamily::Windows, "w");
        set.receipts.remove(i);
        assert_eq!(rejected(&set), PromotionError::MissingEvidence(kind));
    }
    // Isolation is only required where applicable.
    let mut set = full(HostFamily::Windows, "w");
    set.receipts.remove(5);
    set.isolation_applicable = false;
    assert!(promote_support(&set).is_ok());
}

#[test]
fn failing_not_run_stale_unsigned_and_mismatched_receipts_are_rejected() {
    let mut set = full(HostFamily::Windows, "w");
    set.receipts[0].outcome = Outcome::Fail;
    assert_eq!(rejected(&set), PromotionError::FailingReceipt("r0".into()));
    set.receipts[0].outcome = Outcome::NotRun;
    assert_eq!(rejected(&set), PromotionError::FailingReceipt("r0".into()));

    let mut set = full(HostFamily::Windows, "w");
    set.receipts[1].date = "2026-01-01".into();
    assert_eq!(rejected(&set), PromotionError::StaleReceipt("r1".into()));
    set.receipts[1].date = "2027-01-01".into();
    assert_eq!(rejected(&set), PromotionError::StaleReceipt("r1".into()));
    set.receipts[1].date = "2026-02-30".into();
    assert!(matches!(rejected(&set), PromotionError::InvalidDate(_)));

    let mut set = full(HostFamily::Windows, "w");
    set.receipts[2].reviewer = " ".into();
    assert_eq!(rejected(&set), PromotionError::UnsignedReceipt("r2".into()));
    let mut set = full(HostFamily::Windows, "w");
    set.receipts[2].source.clear();
    assert_eq!(rejected(&set), PromotionError::UnsignedReceipt("r2".into()));

    let mut set = full(HostFamily::Windows, "w");
    set.receipts[3].binary_sha256 = "b".repeat(64);
    assert_eq!(rejected(&set), PromotionError::BinaryMismatch("r3".into()));
    set.receipts[3].binary_sha256 = "XYZ".into();
    assert!(matches!(rejected(&set), PromotionError::InvalidHash(_)));
}

#[test]
fn critical_and_p0_receipts_cannot_be_waived_but_p1_limitations_must_be_signed() {
    let mut set = full(HostFamily::Windows, "w");
    set.receipts[4].outcome = Outcome::Waived;
    assert_eq!(
        rejected(&set),
        PromotionError::WaivedCriticalReceipt("r4".into())
    );

    let mut set = full(HostFamily::Windows, "w");
    let mut p1 = receipt("p1", EvidenceKind::Scenario);
    p1.outcome = Outcome::Waived;
    p1.priority = Priority::P1;
    set.receipts.push(p1.clone());
    assert_eq!(
        rejected(&set),
        PromotionError::UnacceptedWaiver("p1".into())
    );
    set.signoff
        .as_mut()
        .unwrap()
        .accepted_limitations
        .push("p1".into());
    assert_eq!(
        promote_support(&set).unwrap().accepted_limitations,
        vec!["p1"]
    );

    // A beta label does not waive a critical security case, even at P1.
    p1.critical = true;
    set.receipts.pop();
    set.receipts.push(p1);
    assert_eq!(
        rejected(&set),
        PromotionError::WaivedCriticalReceipt("p1".into())
    );
}

#[test]
fn observer_claims_need_explicit_status_fallback_and_no_experimental_claim() {
    let mut set = full(HostFamily::Windows, "w");
    set.capabilities.pop();
    assert_eq!(
        rejected(&set),
        PromotionError::UndeclaredObserver(CapabilityFeature::WindowState)
    );

    let mut set = full(HostFamily::Windows, "w");
    set.capabilities[2].fallback_documented = false;
    assert_eq!(
        rejected(&set),
        PromotionError::MissingFallback(CapabilityFeature::PointerButtons)
    );
    set.capabilities[2].status = CapabilityStatus::Unknown;
    assert!(matches!(rejected(&set), PromotionError::MissingFallback(_)));

    let mut set = full(HostFamily::Windows, "w");
    set.capabilities[2].status = CapabilityStatus::Experimental;
    assert_eq!(
        rejected(&set),
        PromotionError::ExperimentalObserverClaim(CapabilityFeature::PointerButtons)
    );

    let mut set = full(HostFamily::Windows, "w");
    set.receipts.remove(9);
    assert_eq!(
        rejected(&set),
        PromotionError::UnprovenCapability(CapabilityFeature::PointerPosition)
    );

    let mut set = full(HostFamily::Windows, "w");
    set.capabilities[0].status = CapabilityStatus::Experimental;
    assert_eq!(rejected(&set), PromotionError::WallpaperNotVerified);
}

#[test]
fn benchmark_rollback_and_reconciliation_are_required() {
    let mut set = full(HostFamily::Windows, "w");
    set.benchmarks[0].machine.clear();
    assert_eq!(rejected(&set), PromotionError::MissingBenchmark);
    set.benchmarks.clear();
    assert_eq!(rejected(&set), PromotionError::MissingBenchmark);

    let mut set = full(HostFamily::Windows, "w");
    set.rollback = " ".into();
    assert_eq!(rejected(&set), PromotionError::MissingRollback);

    let mut set = full(HostFamily::Windows, "w");
    set.wph_record.clear();
    assert_eq!(
        rejected(&set),
        PromotionError::ReconciliationMissing("wph_record")
    );
    let mut set = full(HostFamily::Windows, "w");
    set.h03_budget_evidence.clear();
    assert_eq!(
        rejected(&set),
        PromotionError::ReconciliationMissing("h03_budget_evidence")
    );
    let mut set = full(HostFamily::Windows, "w");
    set.h06_release_receipt_sha256 = "c".repeat(64);
    assert_eq!(
        rejected(&set),
        PromotionError::ReconciliationMissing("h06_release_receipt")
    );
    let mut set = full(HostFamily::Windows, "w");
    set.h07_regressions[0].resolved = false;
    assert_eq!(
        rejected(&set),
        PromotionError::UnresolvedRegression("reg-1".into())
    );
}

#[test]
fn signoff_must_list_the_actual_tuple_and_exclusions() {
    let mut set = full(HostFamily::Windows, "w");
    set.signoff = None;
    assert_eq!(rejected(&set), PromotionError::SignoffInvalid("missing"));
    let mut set = full(HostFamily::Windows, "w");
    set.signoff.as_mut().unwrap().supported_tuples = vec!["other".into()];
    assert_eq!(
        rejected(&set),
        PromotionError::SignoffInvalid("tuple not listed")
    );
    let mut set = full(HostFamily::Windows, "w");
    set.signoff.as_mut().unwrap().excluded_capabilities.clear();
    assert!(matches!(rejected(&set), PromotionError::SignoffInvalid(_)));
    let mut set = full(HostFamily::Windows, "w");
    set.signoff.as_mut().unwrap().reviewer.clear();
    assert_eq!(rejected(&set), PromotionError::SignoffInvalid("reviewer"));
    let mut set = full(HostFamily::Windows, "w");
    set.signoff.as_mut().unwrap().date = "2025-01-01".into();
    assert_eq!(rejected(&set), PromotionError::SignoffInvalid("date"));
}

#[test]
fn incomplete_tuple_and_oversized_evidence_are_rejected() {
    let mut set = full(HostFamily::Windows, "w");
    set.tuple.driver.clear();
    assert_eq!(rejected(&set), PromotionError::IncompleteTuple("driver"));
    let mut set = full(HostFamily::Windows, "w");
    set.receipts = (0..300)
        .map(|i| receipt(&i.to_string(), EvidenceKind::Scenario))
        .collect();
    assert_eq!(rejected(&set), PromotionError::TooManyEntries);
    let mut set = full(HostFamily::Windows, "w");
    set.receipts.push(receipt("r0", EvidenceKind::Scenario));
    assert_eq!(
        rejected(&set),
        PromotionError::DuplicateReceipt("r0".into())
    );
}

#[test]
fn experimental_and_omitted_tiers_never_claim_support() {
    let mut set = full(HostFamily::MacOs, "macOS");
    set.requested_tier = SupportTier::Experimental;
    set.receipts.clear();
    let claim = promote_support(&set).unwrap();
    assert_eq!(claim.tier, SupportTier::Experimental);
    assert!(claim.supported_features.is_empty() && claim.signed_by.is_none());
    set.rollback.clear();
    assert_eq!(rejected(&set), PromotionError::MissingRollback);
    set.requested_tier = SupportTier::Omitted;
    let claim = promote_support(&set).unwrap();
    assert_eq!(claim.tier, SupportTier::Omitted);
}

#[test]
fn failed_optional_adapter_does_not_block_verified_windows_alpha() {
    let windows = full(HostFamily::Windows, "Windows 11 26100");
    let mut linux = full(HostFamily::LinuxGnome, "Ubuntu 26.04");
    linux.receipts.clear();
    let mut x11 = full(HostFamily::LinuxX11, "Debian");
    x11.requested_tier = SupportTier::Experimental;
    let matrix = evaluate_matrix(&[windows, linux, x11]);
    assert!(matrix[0].result.is_ok());
    assert!(matrix[1].result.is_err());
    assert_eq!(
        matrix[2].result.as_ref().unwrap().tier,
        SupportTier::Experimental
    );
    assert!(windows_alpha_verified(&matrix));

    // Without a promoted Windows tuple the alpha is not verified, whatever else passes.
    let mut win_bad = full(HostFamily::Windows, "w");
    win_bad.receipts[0].outcome = Outcome::Fail;
    let matrix = evaluate_matrix(&[win_bad, full(HostFamily::MacOs, "macOS")]);
    assert!(!windows_alpha_verified(&matrix));
}
