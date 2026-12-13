use ascii_runtime::budget_manager::{
    AdmissionLimits, BudgetManager, CostEstimate, DenialReason, OwnerId, Resource, ResourceCost,
};

fn manager() -> BudgetManager {
    let ceilings = ResourceCost {
        cells: 1000,
        texture_bytes: 1000,
        outputs: 4,
        ..ResourceCost::default()
    };
    BudgetManager::new(AdmissionLimits::new(ceilings, 4096, 50, 2048).unwrap())
}

fn cost(cells: u64) -> ResourceCost {
    ResourceCost {
        cells,
        texture_dim: 64,
        texture_bytes: cells,
        outputs: 1,
        ..ResourceCost::default()
    }
}

#[test]
fn admission_reports_requested_admitted_effective_without_mutation() {
    let m = manager();
    let (r, adm) = m
        .admit(OwnerId(1), CostEstimate::Known(cost(300)), &[])
        .unwrap();
    assert_eq!(adm.requested, cost(300));
    assert_eq!(adm.admitted, adm.requested);
    assert_eq!(adm.effective, adm.requested);
    let denial = m
        .admit(OwnerId(2), CostEstimate::Known(cost(800)), &[])
        .unwrap_err();
    assert_eq!(denial.requested, Some(cost(800)));
    assert!(matches!(
        denial.reason,
        DenialReason::OverCeiling {
            resource: Resource::Cells,
            would_use: 1100,
            ceiling: 1000
        }
    ));
    assert!(r.is_current());
}

#[test]
fn soft_overload_is_reported_while_hard_ceiling_still_denies() {
    let m = manager();
    assert!(m.pressure().is_empty());
    let (_a, _) = m
        .admit(OwnerId(1), CostEstimate::Known(cost(600)), &[])
        .unwrap();
    let pressure = m.pressure();
    assert!(
        pressure
            .iter()
            .any(|p| p.resource == Resource::Cells && p.used == 600 && p.soft_limit == 500)
    );
    assert!(
        m.admit(OwnerId(2), CostEstimate::Known(cost(401)), &[])
            .is_err()
    );
    assert!(m.snapshot().totals.cells <= 1000);
}

#[test]
fn runtime_actual_cost_feeds_effective_total() {
    let m = manager();
    let (r, _) = m
        .admit(OwnerId(1), CostEstimate::Known(cost(500)), &[])
        .unwrap();
    assert_eq!(m.effective_total().cells, 500);
    assert!(r.record_actual(cost(120)));
    assert_eq!(m.effective_total().cells, 120);
    // Admitted charge is unchanged by observation; hard accounting stays conservative.
    assert_eq!(m.snapshot().totals.cells, 500);
}

#[test]
fn invalid_limits_are_rejected() {
    let ceilings = ResourceCost {
        decoded_frames: 3,
        decoder_instances: 1,
        ..ResourceCost::default()
    };
    assert!(AdmissionLimits::new(ceilings, 4096, 50, 2048).is_ok());
    let bad = ResourceCost {
        decoded_frames: 4,
        ..ResourceCost::default()
    };
    assert_eq!(
        AdmissionLimits::new(bad, 4096, 50, 2048),
        Err(DenialReason::InvalidLimits)
    );
    assert_eq!(
        AdmissionLimits::new(ceilings, 4096, 0, 2048),
        Err(DenialReason::InvalidLimits)
    );
}
