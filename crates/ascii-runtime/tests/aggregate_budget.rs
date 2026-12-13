use ascii_runtime::budget_manager::{
    AdmissionLimits, AdmissionWarning, AtlasKey, BudgetManager, CostEstimate, DecoderKey,
    DenialReason, OwnerId, PowerInput, Resource, ResourceCost, SharedKey, SharedRequest,
};

const MIB: u64 = 1 << 20;

fn limits() -> AdmissionLimits {
    let ceilings = ResourceCost {
        cells: 1_000_000,
        texture_bytes: 64 * MIB,
        gpu_buffer_bytes: 32 * MIB,
        cpu_bytes: 64 * MIB,
        particles: 10_000,
        decoder_instances: 2,
        decoded_frames: 6,
        upload_bytes: 16 * MIB,
        jobs: 2,
        outputs: 4,
        ..ResourceCost::default()
    };
    AdmissionLimits::new(ceilings, 8192, 80, 3840).unwrap()
}

fn output_cost(texture_mib: u64) -> ResourceCost {
    ResourceCost {
        cells: 100_000,
        texture_dim: 2048,
        texture_bytes: texture_mib * MIB,
        outputs: 1,
        ..ResourceCost::default()
    }
}

fn known(c: ResourceCost) -> CostEstimate {
    CostEstimate::Known(c)
}

fn decoder(key: u64) -> SharedRequest {
    SharedRequest {
        key: SharedKey::Decoder(DecoderKey {
            source_hash: key,
            timeline: 1,
            settings: 1,
            device: 1,
        }),
        cost: ResourceCost {
            decoder_instances: 1,
            decoded_frames: 3,
            cpu_bytes: MIB,
            ..ResourceCost::default()
        },
    }
}

#[test]
fn four_valid_outputs_cannot_exceed_one_total_cap() {
    let manager = BudgetManager::new(limits());
    let mut held = Vec::new();
    for i in 0..4 {
        match manager.admit(OwnerId(i), known(output_cost(20)), &[]) {
            Ok((r, _)) => held.push(r),
            Err(denial) => {
                assert_eq!(i, 3);
                assert!(matches!(
                    denial.reason,
                    DenialReason::OverCeiling {
                        resource: Resource::TextureBytes,
                        ..
                    }
                ));
            }
        }
    }
    assert_eq!(held.len(), 3);
    let snap = manager.snapshot();
    assert!(snap.totals.texture_bytes <= 64 * MIB);
    assert_eq!(snap.totals.texture_bytes, 60 * MIB);
    assert_eq!(snap.denials, 1);
}

#[test]
fn denied_transition_keeps_old_wallpaper_and_peak_under_ceiling() {
    let manager = BudgetManager::new(limits());
    let (base, _) = manager
        .admit(OwnerId(1), known(output_cost(30)), &[])
        .unwrap();
    // New graph with trails/bloom temporaries is counted in addition to the old graph.
    let candidate = ResourceCost {
        texture_dim: 4096,
        texture_bytes: 40 * MIB,
        ..output_cost(0)
    };
    let before = manager.snapshot();
    let denial = manager
        .admit_transition(&base, known(candidate), &[])
        .unwrap_err();
    assert!(matches!(denial.reason, DenialReason::OverCeiling { .. }));
    assert!(base.is_current());
    assert_eq!(manager.snapshot().totals, before.totals);

    let cheaper = ResourceCost {
        texture_bytes: 20 * MIB,
        ..candidate
    };
    let (cand, admission) = manager
        .admit_transition(&base, known(cheaper), &[])
        .unwrap();
    assert_eq!(
        admission.warning,
        Some(AdmissionWarning::HighResolutionDualScene)
    );
    assert_eq!(manager.snapshot().totals.texture_bytes, 50 * MIB);
    // At most two presentation states per owner.
    let again = manager
        .admit_transition(&base, known(output_cost(1)), &[])
        .unwrap_err();
    assert_eq!(again.reason, DenialReason::TooManyPresentationStates);
    drop(cand);
    assert_eq!(manager.snapshot().totals.texture_bytes, 30 * MIB);
    assert!(manager.snapshot().peak.texture_bytes <= 64 * MIB);
}

#[test]
fn identical_streams_share_one_decoder_but_different_ones_are_accounted() {
    let manager = BudgetManager::new(limits());
    let (a, _) = manager
        .admit(OwnerId(1), known(output_cost(1)), &[decoder(7)])
        .unwrap();
    let (b, adm) = manager
        .admit(OwnerId(2), known(output_cost(1)), &[decoder(7)])
        .unwrap();
    assert_eq!(adm.admitted.decoder_instances, 0);
    assert_eq!(manager.snapshot().totals.decoder_instances, 1);
    let (c, _) = manager
        .admit(OwnerId(3), known(output_cost(1)), &[decoder(8)])
        .unwrap();
    assert_eq!(manager.snapshot().totals.decoder_instances, 2);
    let denied = manager
        .admit(OwnerId(4), known(output_cost(1)), &[decoder(9)])
        .unwrap_err();
    assert!(matches!(
        denied.reason,
        DenialReason::OverCeiling {
            resource: Resource::DecoderInstances,
            ..
        }
    ));
    // Decoder stays until its last holder leaves.
    drop(a);
    assert_eq!(manager.snapshot().totals.decoder_instances, 2);
    drop(b);
    assert_eq!(manager.snapshot().totals.decoder_instances, 1);
    drop(c);
    assert_eq!(manager.snapshot().totals, ResourceCost::default());
}

#[test]
fn atlas_is_never_shared_across_devices() {
    let manager = BudgetManager::new(limits());
    let atlas = |device| SharedRequest {
        key: SharedKey::Atlas(AtlasKey {
            atlas_hash: 5,
            device,
        }),
        cost: ResourceCost {
            texture_dim: 1024,
            texture_bytes: 4 * MIB,
            ..ResourceCost::default()
        },
    };
    let (_a, _) = manager
        .admit(OwnerId(1), known(output_cost(1)), &[atlas(1)])
        .unwrap();
    let (_b, adm) = manager
        .admit(OwnerId(2), known(output_cost(1)), &[atlas(1)])
        .unwrap();
    assert_eq!(adm.admitted.texture_bytes, MIB);
    let (_c, adm) = manager
        .admit(OwnerId(3), known(output_cost(1)), &[atlas(2)])
        .unwrap();
    assert_eq!(adm.admitted.texture_bytes, 5 * MIB);
}

#[test]
fn queue_bounds_jobs_and_invalid_dimensions_reject_before_allocation() {
    let manager = BudgetManager::new(limits());
    let mut deep = decoder(1);
    deep.cost.decoded_frames = 4;
    assert_eq!(
        manager
            .admit(OwnerId(1), known(output_cost(1)), &[deep])
            .unwrap_err()
            .reason,
        DenialReason::QueueLength
    );
    let mut shallow = decoder(1);
    shallow.cost.decoded_frames = 1;
    assert_eq!(
        manager
            .admit(OwnerId(1), known(output_cost(1)), &[shallow])
            .unwrap_err()
            .reason,
        DenialReason::QueueLength
    );
    assert_eq!(
        manager
            .admit(OwnerId(1), CostEstimate::Unknown, &[])
            .unwrap_err()
            .reason,
        DenialReason::UnknownCost
    );
    assert_eq!(
        ResourceCost::texture(0, 10, 4),
        Err(DenialReason::InvalidDimensions)
    );
    assert_eq!(
        ResourceCost::texture(u32::MAX, u32::MAX, u32::MAX),
        Err(DenialReason::InvalidDimensions)
    );
    let huge = ResourceCost {
        texture_dim: 9000,
        texture_bytes: 1,
        ..ResourceCost::default()
    };
    assert!(matches!(
        manager
            .admit(OwnerId(1), known(huge), &[])
            .unwrap_err()
            .reason,
        DenialReason::TextureDimension {
            requested: 9000,
            max: 8192
        }
    ));
    let overflow = ResourceCost {
        cells: u64::MAX,
        ..ResourceCost::default()
    };
    let two = [SharedRequest {
        key: decoder(2).key,
        cost: ResourceCost {
            cells: 1,
            ..decoder(2).cost
        },
    }];
    assert_eq!(
        manager
            .admit(OwnerId(1), known(overflow), &two)
            .unwrap_err()
            .reason,
        DenialReason::Overflow
    );
    let job = ResourceCost {
        jobs: 1,
        ..ResourceCost::default()
    };
    let _j1 = manager.admit(OwnerId(10), known(job), &[]).unwrap();
    let _j2 = manager.admit(OwnerId(11), known(job), &[]).unwrap();
    assert!(manager.admit(OwnerId(12), known(job), &[]).is_err());
    assert_eq!(manager.snapshot().totals.decoded_frames, 0);
    assert_eq!(manager.snapshot().totals.decoder_instances, 0);
}

#[test]
fn static_workloads_retain_only_necessary_resources() {
    let manager = BudgetManager::new(limits());
    let live = ResourceCost {
        particles: 500,
        jobs: 1,
        upload_bytes: MIB,
        ..output_cost(4)
    };
    let mut live = {
        let (r, _) = manager
            .admit(OwnerId(1), known(live), &[decoder(1)])
            .unwrap();
        r
    };
    assert!(live.retain_static());
    let t = manager.snapshot().totals;
    assert_eq!(
        (
            t.decoder_instances,
            t.decoded_frames,
            t.particles,
            t.jobs,
            t.upload_bytes
        ),
        (0, 0, 0, 0, 0)
    );
    assert_eq!(t.texture_bytes, 4 * MIB);
    assert_eq!(manager.snapshot().shared_entries, 0);
    manager.set_power(PowerInput::Static);
    let err = manager
        .admit(
            OwnerId(2),
            known(ResourceCost {
                particles: 1,
                ..output_cost(1)
            }),
            &[],
        )
        .unwrap_err();
    assert_eq!(err.reason, DenialReason::PowerPolicy);
    assert!(
        manager
            .admit(OwnerId(2), known(output_cost(1)), &[])
            .is_ok()
    );
    drop(live);
}

#[test]
fn stale_generation_cannot_reclaim_or_consume_another_reservation() {
    let manager = BudgetManager::new(limits());
    let (old, _) = manager
        .admit(OwnerId(1), known(output_cost(10)), &[decoder(1)])
        .unwrap();
    manager.invalidate_owner(OwnerId(1)); // device loss / monitor migration
    assert_eq!(manager.snapshot().totals, ResourceCost::default());
    let (fresh, _) = manager
        .admit(OwnerId(1), known(output_cost(10)), &[decoder(1)])
        .unwrap();
    assert!(!old.is_current());
    assert!(!old.record_actual(output_cost(1)));
    assert!(!old.release());
    assert!(fresh.is_current());
    assert_eq!(manager.snapshot().totals.texture_bytes, 10 * MIB);
    assert_eq!(manager.snapshot().totals.decoder_instances, 1);
}

#[test]
fn failed_resize_and_allocation_rollback_keep_current_state() {
    let manager = BudgetManager::new(limits());
    let (mut r, _) = manager
        .admit(OwnerId(1), known(output_cost(10)), &[])
        .unwrap();
    assert!(r.resize(known(output_cost(100))).is_err());
    assert_eq!(manager.snapshot().totals.texture_bytes, 10 * MIB);
    r.resize(known(output_cost(5))).unwrap();
    assert_eq!(manager.snapshot().totals.texture_bytes, 5 * MIB);
    // Allocation failure after admission: dropping the candidate rolls it back.
    let cand = manager
        .admit_transition(&r, known(output_cost(20)), &[])
        .unwrap()
        .0;
    drop(cand);
    assert!(r.is_current());
    assert_eq!(manager.snapshot().totals.texture_bytes, 5 * MIB);
}

#[test]
fn hundred_random_lifecycle_cycles_return_to_baseline() {
    let manager = BudgetManager::new(limits());
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut live = Vec::new();
    for cycle in 0..100_u64 {
        for slot in 0..6 {
            let owner = OwnerId(next() % 5);
            let cost = ResourceCost {
                jobs: next() % 2,
                ..output_cost(next() % 25 + 1)
            };
            let shared: Vec<_> = (next() % 2 == 0)
                .then(|| decoder(next() % 3))
                .into_iter()
                .collect();
            if let Ok((r, adm)) = manager.admit(owner, known(cost), &shared) {
                assert_eq!(
                    adm.requested.cells,
                    cost.cells + shared.iter().map(|s| s.cost.cells).sum::<u64>()
                );
                live.push(r);
            }
            let t = manager.snapshot().totals;
            assert!(
                t.texture_bytes <= 64 * MIB
                    && t.outputs <= 4
                    && t.jobs <= 2
                    && t.decoded_frames <= 6
            );
            match next() % 4 {
                0 if !live.is_empty() => drop(live.swap_remove((next() as usize) % live.len())),
                1 => manager.invalidate_owner(OwnerId(next() % 5)),
                2 if !live.is_empty() => {
                    let i = (next() as usize) % live.len();
                    let _ = live[i].resize(known(output_cost(next() % 30 + 1)));
                }
                _ => {}
            }
            let _ = (cycle, slot);
        }
        if cycle % 10 == 0 {
            live.clear();
            assert_eq!(manager.snapshot().totals, ResourceCost::default());
        }
    }
    live.clear();
    let snap = manager.snapshot();
    assert_eq!(snap.totals, ResourceCost::default());
    assert_eq!((snap.reservations, snap.shared_entries), (0, 0));
}
