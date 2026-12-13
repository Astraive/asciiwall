use ascii_core::{Generation, MonitorFallbackMatch, MonitorId, MonitorIdentity};
use ascii_platform::{
    AdapterVersion, CapabilityAvailability, CapabilityFeature, CapabilityReason, CapabilityRecord,
    CapabilityScope, CapabilitySet, CapabilitySnapshot, Confidence, DowngradeReason, FeedEvent,
    Freshness, HostAdapter, HostEvent, HostEventBatch, HostEventQueue, HostIdentity,
    HostRestrictions, HostStateSnapshot, HostStateSnapshotError, MAX_RECONCILIATION_FEEDS,
    MAX_RECONCILIATION_LEASES, PointerButtons, PointerButtonsUpdate, PointerPosition,
    PresentationMode, PresentationRequest, PresentationRoute, SurfaceLeaseError,
    SurfaceLeaseRegistry, resolve_capability, resolve_presentation,
};

fn host(instance_id: u64) -> HostIdentity {
    HostIdentity::new(
        "fixture.contract-only",
        AdapterVersion {
            major: 1,
            minor: 0,
            patch: 0,
        },
        instance_id,
    )
    .unwrap()
}

fn display(id: u8) -> MonitorIdentity {
    let monitor_id = MonitorId::new([id; 16]).unwrap();
    let fallback = MonitorFallbackMatch::new(0, 0, 1920, 1080).unwrap();
    MonitorIdentity::new(monitor_id, fallback)
}

fn record(
    feature: CapabilityFeature,
    scope: CapabilityScope,
    availability: CapabilityAvailability,
    reason: Option<CapabilityReason>,
    dependencies: CapabilitySet,
) -> CapabilityRecord {
    CapabilityRecord::new(
        feature,
        scope,
        availability,
        reason,
        Freshness::observed_at(100, 1_000),
        Confidence::High,
        dependencies,
    )
    .unwrap()
}

fn set_snapshot_health<const CAPACITY: usize>(
    registry: &mut SurfaceLeaseRegistry<CAPACITY>,
    health: ascii_platform::HostHealth,
) -> ascii_platform::CapabilityChangeSet {
    registry.update_host_health(health).unwrap().0
}

fn available_snapshot(
    instance_id: u64,
    restrictions: HostRestrictions,
    features: &[CapabilityFeature],
) -> (SurfaceLeaseRegistry<0>, CapabilitySnapshot) {
    let mut registry = SurfaceLeaseRegistry::<0>::new(host(instance_id), restrictions).unwrap();
    set_snapshot_health(&mut registry, ascii_platform::HostHealth::Healthy);
    for feature in features {
        registry
            .replace_capability_record(record(
                *feature,
                CapabilityScope::Host,
                CapabilityAvailability::Available,
                None,
                CapabilitySet::empty(),
            ))
            .unwrap();
    }
    let snapshot = *registry.capabilities();
    (registry, snapshot)
}

struct FixtureAdapter {
    capabilities: CapabilitySnapshot,
    reconciliation: HostStateSnapshot,
}

impl HostAdapter for FixtureAdapter {
    fn capabilities(&self) -> CapabilitySnapshot {
        self.capabilities
    }

    fn reconciliation_snapshot(&self) -> HostStateSnapshot {
        self.reconciliation
    }

    fn poll(&mut self) -> HostEventBatch {
        HostEventQueue::new().drain()
    }
}

#[test]
fn denied_pointer_and_state_only_window_feed_do_not_disable_wallpaper() {
    let mut registry = SurfaceLeaseRegistry::<0>::new(host(1), HostRestrictions::empty()).unwrap();
    set_snapshot_health(&mut registry, ascii_platform::HostHealth::Healthy);
    registry
        .replace_capability_record(record(
            CapabilityFeature::WallpaperSurface,
            CapabilityScope::Host,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();
    registry
        .replace_capability_record(record(
            CapabilityFeature::PointerPosition,
            CapabilityScope::Desktop,
            CapabilityAvailability::Denied,
            Some(CapabilityReason::PermissionRevoked),
            CapabilitySet::empty(),
        ))
        .unwrap();
    registry
        .replace_capability_record(record(
            CapabilityFeature::WindowState,
            CapabilityScope::Desktop,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();
    registry
        .replace_capability_record(record(
            CapabilityFeature::WindowRectangles,
            CapabilityScope::Desktop,
            CapabilityAvailability::Unsupported,
            Some(CapabilityReason::UnsupportedByHost),
            CapabilitySet::empty(),
        ))
        .unwrap();
    let snapshot = *registry.capabilities();

    assert!(
        snapshot
            .effective_at(
                CapabilityFeature::WallpaperSurface,
                CapabilityScope::Host,
                101,
            )
            .is_available()
    );
    assert_eq!(
        snapshot
            .effective_at(
                CapabilityFeature::PointerPosition,
                CapabilityScope::Desktop,
                101,
            )
            .availability(),
        CapabilityAvailability::Denied
    );
    assert!(
        snapshot
            .effective_at(
                CapabilityFeature::WindowState,
                CapabilityScope::Desktop,
                101,
            )
            .is_available()
    );
    assert_eq!(
        snapshot
            .effective_at(
                CapabilityFeature::WindowRectangles,
                CapabilityScope::Desktop,
                101,
            )
            .availability(),
        CapabilityAvailability::Unsupported
    );

    let requested_pointer = resolve_capability(
        &snapshot,
        CapabilityFeature::PointerPosition,
        CapabilityScope::Desktop,
        true,
        101,
    );
    assert!(requested_pointer.requested());
    assert!(!requested_pointer.effective());
}

#[test]
fn denied_unknown_and_valid_empty_data_are_distinct() {
    let snapshot = CapabilitySnapshot::unknown(host(2), HostRestrictions::empty());
    assert_eq!(
        snapshot
            .effective_at(
                CapabilityFeature::PointerButtons,
                CapabilityScope::Desktop,
                100,
            )
            .availability(),
        CapabilityAvailability::Unknown
    );
    let empty_buttons = PointerButtons::new(0).unwrap();
    assert_eq!(empty_buttons.bits(), 0);
    let empty_update = PointerButtonsUpdate {
        buttons: empty_buttons,
        observed_at_ms: 100,
    };
    assert_eq!(empty_update.buttons.bits(), 0);
    assert_ne!(
        snapshot
            .effective_at(
                CapabilityFeature::PointerButtons,
                CapabilityScope::Desktop,
                100,
            )
            .availability(),
        CapabilityAvailability::Available
    );
}

#[test]
fn permission_loss_revokes_only_declared_dependents() {
    let mut registry = SurfaceLeaseRegistry::<0>::new(host(3), HostRestrictions::empty()).unwrap();
    set_snapshot_health(&mut registry, ascii_platform::HostHealth::Healthy);
    registry
        .replace_capability_record(record(
            CapabilityFeature::PointerPosition,
            CapabilityScope::Desktop,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();
    registry
        .replace_capability_record(record(
            CapabilityFeature::PointerButtons,
            CapabilityScope::Desktop,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::one(CapabilityFeature::PointerPosition),
        ))
        .unwrap();
    registry
        .replace_capability_record(record(
            CapabilityFeature::WallpaperSurface,
            CapabilityScope::Host,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();
    registry
        .replace_capability_record(record(
            CapabilityFeature::WindowState,
            CapabilityScope::Desktop,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();

    let changes = registry
        .replace_capability_record(record(
            CapabilityFeature::PointerPosition,
            CapabilityScope::Desktop,
            CapabilityAvailability::Denied,
            Some(CapabilityReason::PermissionRevoked),
            CapabilitySet::empty(),
        ))
        .unwrap();
    let snapshot = *registry.capabilities();

    assert!(changes.iter().any(|change| {
        change.feature() == CapabilityFeature::PointerButtons
            && change.current().availability() == CapabilityAvailability::Unavailable
            && change.current().blocked_by() == Some(CapabilityFeature::PointerPosition)
    }));
    assert!(
        !changes
            .iter()
            .any(|change| change.feature() == CapabilityFeature::WallpaperSurface)
    );
    assert!(
        !changes
            .iter()
            .any(|change| change.feature() == CapabilityFeature::WindowState)
    );
    assert!(
        snapshot
            .effective_at(
                CapabilityFeature::WallpaperSurface,
                CapabilityScope::Host,
                101,
            )
            .is_available()
    );
}

#[test]
fn output_scale_records_are_scoped_per_display() {
    let first = display(1);
    let second = display(2);
    let mut snapshot = CapabilitySnapshot::unknown(host(4), HostRestrictions::empty());
    snapshot
        .replace(record(
            CapabilityFeature::OutputScale,
            CapabilityScope::Output(first),
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();
    snapshot
        .replace(record(
            CapabilityFeature::OutputScale,
            CapabilityScope::Output(second),
            CapabilityAvailability::Denied,
            Some(CapabilityReason::PermissionDenied),
            CapabilitySet::empty(),
        ))
        .unwrap();

    assert!(
        snapshot
            .effective_at(
                CapabilityFeature::OutputScale,
                CapabilityScope::Output(first),
                101,
            )
            .is_available()
    );
    assert_eq!(
        snapshot
            .effective_at(
                CapabilityFeature::OutputScale,
                CapabilityScope::Output(second),
                101,
            )
            .availability(),
        CapabilityAvailability::Denied
    );
}

#[test]
fn dependency_cycle_reason_survives_parent_resolution() {
    let mut snapshot = CapabilitySnapshot::unknown(host(31), HostRestrictions::empty());
    snapshot
        .replace(record(
            CapabilityFeature::PointerPosition,
            CapabilityScope::Desktop,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::one(CapabilityFeature::PointerButtons),
        ))
        .unwrap();
    snapshot
        .replace(record(
            CapabilityFeature::PointerButtons,
            CapabilityScope::Desktop,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::one(CapabilityFeature::PointerPosition),
        ))
        .unwrap();

    let resolved = snapshot.effective_at(
        CapabilityFeature::PointerPosition,
        CapabilityScope::Desktop,
        101,
    );
    assert_eq!(resolved.availability(), CapabilityAvailability::Unavailable);
    assert_eq!(resolved.reason(), Some(CapabilityReason::DependencyCycle));
}

#[test]
fn bounded_event_overflow_reconciles_current_feed_and_lease_values() {
    let owner = host(5);
    let mut queue = HostEventQueue::new();
    let mut registry = SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
    registry
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    let retained_event = HostEvent::Feed(FeedEvent::PointerButtons(PointerButtonsUpdate {
        buttons: PointerButtons::new(0).unwrap(),
        observed_at_ms: 100,
    }));
    for _ in 0..32 {
        let revision = registry.advance_revision().unwrap();
        assert!(queue.push(retained_event, revision));
    }
    let latest_position = PointerPosition {
        display: display(12),
        x: -81,
        y: 44,
        observed_at_ms: 133,
    };
    let dropped_event = HostEvent::Feed(FeedEvent::PointerPosition(latest_position));
    let lost_revision = registry.advance_revision().unwrap();
    assert!(!queue.push(dropped_event, lost_revision));

    let batch = queue.drain();
    assert_eq!(batch.len(), 32);
    assert_eq!(batch.iter().count(), 32);
    assert_eq!(batch.reconciliation_revision(), Some(lost_revision));
    assert!(
        !batch
            .iter()
            .any(|event| matches!(event, HostEvent::Feed(FeedEvent::PointerPosition(_))))
    );
    assert!(queue.is_empty());

    let lease = registry.attach(display(12)).unwrap();
    let mut current_state = HostStateSnapshot::new(*registry.capabilities());
    current_state
        .set_feed(FeedEvent::PointerPosition(latest_position))
        .unwrap();
    for active_lease in registry.active_leases() {
        current_state.set_lease(*active_lease).unwrap();
    }
    assert_eq!(registry.active_count(), 1);
    let adapter = FixtureAdapter {
        capabilities: *registry.capabilities(),
        reconciliation: current_state,
    };
    let reconciled = adapter.reconcile(lost_revision).unwrap();
    assert_eq!(reconciled.revision(), lost_revision);
    assert!(reconciled.is_complete());
    assert!(matches!(
        reconciled.feeds().next(),
        Some(FeedEvent::PointerPosition(position)) if *position == latest_position
    ));
    assert_eq!(reconciled.leases().copied().next(), Some(lease));
    assert_eq!(reconciled.lease_count(), 1);
    assert_eq!(
        adapter.reconcile(lost_revision + 1),
        Err(ascii_platform::ReconciliationError::SnapshotBehind {
            requested_revision: lost_revision + 1,
            snapshot_revision: lost_revision,
        })
    );

    let next_revision = registry.advance_revision().unwrap();
    assert!(queue.push(retained_event, next_revision));
    let next = queue.drain();
    assert_eq!(next.len(), 1);
    assert_eq!(next.reconciliation_revision(), None);
}

#[test]
fn bounded_reconciliation_snapshot_reports_feed_and_lease_truncation() {
    let owner = host(30);
    let mut registry = SurfaceLeaseRegistry::<33>::new(owner, HostRestrictions::empty()).unwrap();
    registry
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    let capabilities = *registry.capabilities();
    let mut state = HostStateSnapshot::new(capabilities);
    for id in 1..=MAX_RECONCILIATION_FEEDS as u8 {
        state
            .set_feed(FeedEvent::OutputScale {
                display: display(id),
                scale_milli: u32::from(id) * 1_000,
                observed_at_ms: 100,
            })
            .unwrap();
    }
    assert_eq!(
        state.set_feed(FeedEvent::OutputScale {
            display: display(33),
            scale_milli: 1_000,
            observed_at_ms: 101,
        }),
        Err(HostStateSnapshotError::FeedCapacityExhausted)
    );

    for id in 1..=MAX_RECONCILIATION_LEASES as u8 {
        let lease = registry.attach(display(id)).unwrap();
        state.set_lease(lease).unwrap();
    }
    let overflow_lease = registry.attach(display(33)).unwrap();
    assert_eq!(
        state.set_lease(overflow_lease),
        Err(HostStateSnapshotError::LeaseCapacityExhausted)
    );
    assert_eq!(state.feed_count(), MAX_RECONCILIATION_FEEDS);
    assert_eq!(state.lease_count(), MAX_RECONCILIATION_LEASES);
    assert!(state.feeds_truncated());
    assert!(state.leases_truncated());
    assert!(!state.is_complete());
    let snapshot_revision = state.revision();
    let adapter = FixtureAdapter {
        capabilities,
        reconciliation: state,
    };
    assert_eq!(
        adapter.reconcile(snapshot_revision + 1),
        Err(ascii_platform::ReconciliationError::SnapshotBehind {
            requested_revision: snapshot_revision + 1,
            snapshot_revision,
        })
    );
    let ascii_platform::ReconciliationError::IncompleteSnapshot { snapshot } =
        adapter.reconcile(snapshot_revision).unwrap_err()
    else {
        panic!("a truncated snapshot must not report successful reconciliation");
    };
    assert_eq!(snapshot.revision(), snapshot_revision);
    assert_eq!(snapshot.feed_count(), MAX_RECONCILIATION_FEEDS);
    assert_eq!(snapshot.lease_count(), MAX_RECONCILIATION_LEASES);
    assert!(snapshot.feeds_truncated());
    assert!(snapshot.leases_truncated());
    assert!(!snapshot.is_complete());
    assert!(snapshot.feeds().next().is_some());
    assert!(snapshot.leases().next().is_some());
}

#[test]
fn detach_reattach_rejects_stale_generation_even_when_native_handle_is_reused() {
    let monitor = display(9);
    let owner = host(9);
    let mut registry = SurfaceLeaseRegistry::<2>::new(owner, HostRestrictions::empty()).unwrap();
    registry
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    // The numeric token belongs only to this synthetic test fixture, never to SurfaceLease.
    let recycled_native_handle = 0x1234_u64;
    let old = registry.attach(monitor).unwrap();
    assert!(registry.validate_present(old, monitor).is_ok());
    assert_eq!(
        registry.validate_present(old, display(10)),
        Err(SurfaceLeaseError::DisplayMismatch)
    );
    registry.retire(old).unwrap();

    // Simulate the OS assigning the same opaque handle value to the replacement native surface.
    let reused_native_handle = recycled_native_handle;
    assert_eq!(reused_native_handle, recycled_native_handle);
    let current = registry.attach(monitor).unwrap();
    assert_ne!(current.generation(), old.generation());
    assert_eq!(
        registry.validate_present(old, monitor),
        Err(SurfaceLeaseError::StaleGeneration)
    );
    assert!(registry.validate_present(current, monitor).is_ok());
    assert_eq!(registry.active_count(), 1);
}

#[test]
fn registry_recreation_rejects_old_lease_with_same_owner_display_and_generation() {
    let owner = host(32);
    let monitor = display(12);
    let old = {
        let mut old_registry =
            SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
        old_registry
            .update_host_health(ascii_platform::HostHealth::Healthy)
            .unwrap();
        old_registry.attach(monitor).unwrap()
    };

    let mut replacement = SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
    replacement
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    let current = replacement.attach(monitor).unwrap();
    assert_eq!(old.owner(), current.owner());
    assert_eq!(old.display(), current.display());
    assert_eq!(old.generation(), current.generation());
    assert_ne!(old.registry_epoch(), current.registry_epoch());
    assert_eq!(
        replacement.validate_present(old, monitor),
        Err(SurfaceLeaseError::WrongRegistry)
    );
    assert_eq!(
        replacement.retire(old),
        Err(SurfaceLeaseError::WrongRegistry)
    );
    assert!(replacement.validate_present(current, monitor).is_ok());
}

#[test]
fn registry_capability_snapshot_copies_are_historical_only() {
    let owner = host(33);
    let monitor = display(13);
    let mut registry = SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
    registry
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    let active_lease = registry.attach(monitor).unwrap();
    let healthy_snapshot = *registry.capabilities();
    let healthy_revision = healthy_snapshot.revision();

    let (_, retired) = registry
        .update_host_health(ascii_platform::HostHealth::Faulted)
        .unwrap();
    assert_eq!(retired.iter().copied().next(), Some(active_lease));
    assert_eq!(registry.active_count(), 0);
    assert_eq!(
        healthy_snapshot.health(),
        ascii_platform::HostHealth::Healthy
    );
    assert_eq!(
        registry.capabilities().health(),
        ascii_platform::HostHealth::Faulted
    );
    assert_eq!(registry.capabilities().revision(), healthy_revision + 1);
    assert_eq!(
        registry.validate_present(active_lease, monitor),
        Err(SurfaceLeaseError::HostNotPresentable)
    );

    registry
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    assert_eq!(
        healthy_snapshot.health(),
        ascii_platform::HostHealth::Healthy
    );
    assert_eq!(
        registry.capabilities().health(),
        ascii_platform::HostHealth::Healthy
    );
    assert_eq!(registry.active_count(), 0);
    assert_eq!(
        registry.validate_present(active_lease, monitor),
        Err(SurfaceLeaseError::RetiredLease)
    );
}

#[test]
fn same_owner_registries_keep_capability_health_and_leases_independent() {
    let owner = host(34);
    let display_a = display(34);
    let display_b = display(35);
    let mut registry_a = SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
    let mut registry_b = SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
    registry_a
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    registry_b
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    let lease_a = registry_a.attach(display_a).unwrap();
    let lease_b = registry_b.attach(display_b).unwrap();
    let historical_a = *registry_a.capabilities();

    let (_, retired_b) = registry_b
        .update_host_health(ascii_platform::HostHealth::Faulted)
        .unwrap();
    assert_eq!(retired_b.iter().copied().next(), Some(lease_b));
    assert_eq!(
        registry_b.capabilities().health(),
        ascii_platform::HostHealth::Faulted
    );
    assert_eq!(registry_b.active_count(), 0);
    assert!(registry_a.validate_present(lease_a, display_a).is_ok());
    assert_eq!(
        registry_a.capabilities().health(),
        ascii_platform::HostHealth::Healthy
    );
    assert_eq!(historical_a.health(), ascii_platform::HostHealth::Healthy);
}

#[test]
fn lease_retirement_and_capacity_are_explicit_errors() {
    let first = display(10);
    let second = display(11);
    let owner = host(10);
    let mut registry = SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
    registry
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    let lease = registry.attach(first).unwrap();
    assert_eq!(
        registry.attach(second),
        Err(SurfaceLeaseError::CapacityExhausted)
    );
    registry.retire(lease).unwrap();
    assert_eq!(
        registry.validate_present(lease, first),
        Err(SurfaceLeaseError::RetiredLease)
    );
}

#[test]
fn host_health_loss_retires_leases_and_recovery_requires_reattach() {
    for (instance_id, lost_health) in [
        (40_u64, ascii_platform::HostHealth::Unavailable),
        (41_u64, ascii_platform::HostHealth::Faulted),
    ] {
        let first_display = display(instance_id as u8);
        let second_display = display(instance_id as u8 + 50);
        let owner = host(instance_id);
        let mut registry =
            SurfaceLeaseRegistry::<2>::new(owner, HostRestrictions::empty()).unwrap();
        let (_, initially_retired) = registry
            .update_host_health(ascii_platform::HostHealth::Healthy)
            .unwrap();
        assert!(initially_retired.is_empty());
        assert_eq!(
            registry.capabilities().health(),
            ascii_platform::HostHealth::Healthy
        );

        let old_first = registry.attach(first_display).unwrap();
        let old_second = registry.attach(second_display).unwrap();
        assert!(registry.validate_present(old_first, first_display).is_ok());
        assert!(
            registry
                .validate_present(old_second, second_display)
                .is_ok()
        );

        let (_, retired) = registry.update_host_health(lost_health).unwrap();
        assert_eq!(registry.capabilities().health(), lost_health);
        assert_eq!(retired.len(), 2);
        assert!(retired.iter().copied().eq([old_first, old_second]));
        assert_eq!(registry.active_count(), 0);
        assert_eq!(
            registry.validate_present(old_first, first_display),
            Err(SurfaceLeaseError::HostNotPresentable)
        );
        assert_eq!(
            registry.validate_present(old_second, second_display),
            Err(SurfaceLeaseError::HostNotPresentable)
        );
        assert_eq!(
            registry.attach(first_display),
            Err(SurfaceLeaseError::HostNotPresentable)
        );

        let (_, recovered_retirements) = registry
            .update_host_health(ascii_platform::HostHealth::Healthy)
            .unwrap();
        assert!(recovered_retirements.is_empty());
        assert_eq!(
            registry.capabilities().health(),
            ascii_platform::HostHealth::Healthy
        );
        assert_eq!(registry.active_count(), 0);
        assert_eq!(
            registry.validate_present(old_first, first_display),
            Err(SurfaceLeaseError::RetiredLease)
        );
        assert_eq!(
            registry.validate_present(old_second, second_display),
            Err(SurfaceLeaseError::RetiredLease)
        );
        let replacement_first = registry.attach(first_display).unwrap();
        let replacement_second = registry.attach(second_display).unwrap();
        assert_ne!(replacement_first.generation(), old_first.generation());
        assert_ne!(replacement_second.generation(), old_second.generation());
        assert_eq!(
            registry.validate_present(old_first, first_display),
            Err(SurfaceLeaseError::StaleGeneration)
        );
        assert_eq!(
            registry.validate_present(old_second, second_display),
            Err(SurfaceLeaseError::StaleGeneration)
        );
        assert!(
            registry
                .validate_present(replacement_first, first_display)
                .is_ok()
        );
        assert!(
            registry
                .validate_present(replacement_second, second_display)
                .is_ok()
        );
    }
}

#[test]
fn starting_health_rejects_attach_until_recovery_reattaches() {
    let owner = host(47);
    let monitor = display(47);
    let mut registry = SurfaceLeaseRegistry::<1>::new(owner, HostRestrictions::empty()).unwrap();
    registry
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    let old_lease = registry.attach(monitor).unwrap();

    let (_, retired) = registry
        .update_host_health(ascii_platform::HostHealth::Starting)
        .unwrap();
    assert_eq!(retired.iter().copied().next(), Some(old_lease));
    assert_eq!(registry.active_count(), 0);
    assert_eq!(
        registry.attach(monitor),
        Err(SurfaceLeaseError::HostNotPresentable)
    );
    assert_eq!(
        registry.validate_present(old_lease, monitor),
        Err(SurfaceLeaseError::HostNotPresentable)
    );

    registry
        .update_host_health(ascii_platform::HostHealth::Healthy)
        .unwrap();
    assert_eq!(
        registry.validate_present(old_lease, monitor),
        Err(SurfaceLeaseError::RetiredLease)
    );
    let new_lease = registry.attach(monitor).unwrap();
    assert_ne!(new_lease.generation(), old_lease.generation());
    assert!(registry.validate_present(new_lease, monitor).is_ok());
}

#[test]
fn host_restrictions_deny_native_surface_leases() {
    for (instance_id, restriction) in [
        (48_u64, HostRestrictions::NO_NATIVE_SURFACE),
        (49_u64, HostRestrictions::SHELL_OWNS_PRESENTATION),
        (50_u64, HostRestrictions::STATIC_WALLPAPER_ONLY),
    ] {
        let restrictions = HostRestrictions::empty().with(restriction).unwrap();
        let mut registry = SurfaceLeaseRegistry::<1>::new(host(instance_id), restrictions).unwrap();
        registry
            .update_host_health(ascii_platform::HostHealth::Healthy)
            .unwrap();
        assert_eq!(
            registry.attach(display(instance_id as u8)),
            Err(SurfaceLeaseError::NativeSurfaceRestricted)
        );
        assert_eq!(registry.active_count(), 0);
    }
}

#[test]
fn host_identity_restrictions_and_consent_boundary_are_reported() {
    let restrictions = HostRestrictions::empty()
        .with(HostRestrictions::WINDOW_GEOMETRY_UNAVAILABLE)
        .unwrap();
    assert!(restrictions.contains(HostRestrictions::WINDOW_GEOMETRY_UNAVAILABLE));
    assert!(
        HostIdentity::new(
            "fixture.contract-only",
            AdapterVersion {
                major: 1,
                minor: 0,
                patch: 0
            },
            21,
        )
        .is_some()
    );

    let mut snapshot = CapabilitySnapshot::unknown(host(21), restrictions);
    snapshot
        .replace(record(
            CapabilityFeature::StaticWallpaper,
            CapabilityScope::Host,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();
    let requested = PresentationRequest {
        mode: PresentationMode::LiveWallpaper,
        consent_static_fallback: false,
    };
    let result = resolve_presentation(&snapshot, requested, 101);
    assert_eq!(result.requested(), PresentationMode::LiveWallpaper);
    assert_eq!(result.effective(), PresentationMode::PreviewOnly);
    assert!(matches!(
        result.downgrade(),
        Some(DowngradeReason::StaticFallbackRequiresConsent(_))
    ));
    assert_eq!(snapshot.host().adapter_id(), "fixture.contract-only");
    assert_eq!(snapshot.health(), ascii_platform::HostHealth::Unknown);
}

#[test]
fn adapter_fault_requires_safe_preview_or_consented_static_fallback() {
    let mut registry = SurfaceLeaseRegistry::<0>::new(host(22), HostRestrictions::empty()).unwrap();
    set_snapshot_health(&mut registry, ascii_platform::HostHealth::Healthy);
    registry
        .replace_capability_record(record(
            CapabilityFeature::WallpaperSurface,
            CapabilityScope::Host,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();
    registry
        .replace_capability_record(record(
            CapabilityFeature::StaticWallpaper,
            CapabilityScope::Host,
            CapabilityAvailability::Available,
            None,
            CapabilitySet::empty(),
        ))
        .unwrap();
    let health_changes = set_snapshot_health(&mut registry, ascii_platform::HostHealth::Faulted);
    let snapshot = *registry.capabilities();
    assert!(health_changes.iter().any(|change| {
        change.feature() == CapabilityFeature::WallpaperSurface
            && change.current().availability() == CapabilityAvailability::Faulted
    }));
    assert!(
        !health_changes
            .iter()
            .any(|change| change.feature() == CapabilityFeature::StaticWallpaper)
    );

    assert_eq!(
        snapshot
            .effective_at(
                CapabilityFeature::WallpaperSurface,
                CapabilityScope::Host,
                101,
            )
            .availability(),
        CapabilityAvailability::Faulted
    );
    let safe_preview = resolve_presentation(
        &snapshot,
        PresentationRequest {
            mode: PresentationMode::LiveWallpaper,
            consent_static_fallback: false,
        },
        101,
    );
    assert_eq!(safe_preview.effective(), PresentationMode::PreviewOnly);
    assert!(safe_preview.downgrade().is_some());

    let consented_static = resolve_presentation(
        &snapshot,
        PresentationRequest {
            mode: PresentationMode::LiveWallpaper,
            consent_static_fallback: true,
        },
        101,
    );
    assert_eq!(
        consented_static.effective(),
        PresentationMode::StaticWallpaper
    );
    let directly_requested_static = resolve_presentation(
        &snapshot,
        PresentationRequest {
            mode: PresentationMode::StaticWallpaper,
            consent_static_fallback: false,
        },
        101,
    );
    assert_eq!(
        directly_requested_static.effective(),
        PresentationMode::StaticWallpaper
    );
}

#[test]
fn live_presentation_route_selection_respects_host_restrictions() {
    let request = PresentationRequest {
        mode: PresentationMode::LiveWallpaper,
        consent_static_fallback: true,
    };
    let live_features = [
        CapabilityFeature::WallpaperSurface,
        CapabilityFeature::ShellFrameGlyphPresenter,
    ];

    let (mut native_registry, native) =
        available_snapshot(42, HostRestrictions::empty(), &live_features);
    let native_route = resolve_presentation(&native, request, 101);
    assert_eq!(native_route.effective(), PresentationMode::LiveWallpaper);
    assert_eq!(native_route.route(), PresentationRoute::NativeSurfaceLease);

    set_snapshot_health(&mut native_registry, ascii_platform::HostHealth::Unknown);
    let host_unknown = *native_registry.capabilities();
    assert_eq!(
        resolve_presentation(&host_unknown, request, 101).route(),
        PresentationRoute::PreviewOnly
    );
    let shell_owned_restrictions = HostRestrictions::empty()
        .with(HostRestrictions::SHELL_OWNS_PRESENTATION)
        .unwrap();
    let (mut shell_registry, shell_owned) =
        available_snapshot(43, shell_owned_restrictions, &live_features);
    let shell_route = resolve_presentation(&shell_owned, request, 101);
    assert_eq!(shell_route.effective(), PresentationMode::LiveWallpaper);
    assert_eq!(shell_route.route(), PresentationRoute::ShellOwnedFrameGlyph);

    set_snapshot_health(&mut shell_registry, ascii_platform::HostHealth::Faulted);
    let faulted_shell = *shell_registry.capabilities();
    assert_eq!(
        faulted_shell
            .effective_at(
                CapabilityFeature::ShellFrameGlyphPresenter,
                CapabilityScope::Host,
                101,
            )
            .availability(),
        CapabilityAvailability::Faulted
    );
    assert_eq!(
        resolve_presentation(&faulted_shell, request, 101).route(),
        PresentationRoute::PreviewOnly
    );

    let no_native_restrictions = HostRestrictions::empty()
        .with(HostRestrictions::NO_NATIVE_SURFACE)
        .unwrap();
    let (_, shell_without_native) = available_snapshot(44, no_native_restrictions, &live_features);
    assert_eq!(
        resolve_presentation(&shell_without_native, request, 101).route(),
        PresentationRoute::ShellOwnedFrameGlyph
    );

    let static_only_restrictions = HostRestrictions::empty()
        .with(HostRestrictions::STATIC_WALLPAPER_ONLY)
        .unwrap();
    let (_, static_only) = available_snapshot(
        45,
        static_only_restrictions,
        &[
            CapabilityFeature::WallpaperSurface,
            CapabilityFeature::ShellFrameGlyphPresenter,
            CapabilityFeature::StaticWallpaper,
        ],
    );
    let consented_fallback = resolve_presentation(&static_only, request, 101);
    assert_eq!(
        consented_fallback.effective(),
        PresentationMode::StaticWallpaper
    );
    assert_eq!(
        consented_fallback.route(),
        PresentationRoute::StaticWallpaper
    );
    assert!(matches!(
        consented_fallback.downgrade(),
        Some(DowngradeReason::LivePresentationUnavailable(_))
    ));

    let mut no_consent_request = request;
    no_consent_request.consent_static_fallback = false;
    let no_consent = resolve_presentation(&static_only, no_consent_request, 101);
    assert_eq!(no_consent.effective(), PresentationMode::PreviewOnly);
    assert_eq!(no_consent.route(), PresentationRoute::PreviewOnly);

    let (_, shell_required_without_shell) = available_snapshot(
        46,
        shell_owned_restrictions,
        &[CapabilityFeature::WallpaperSurface],
    );
    let no_shell_route = resolve_presentation(&shell_required_without_shell, request, 101);
    assert_eq!(no_shell_route.effective(), PresentationMode::PreviewOnly);
    assert_eq!(no_shell_route.route(), PresentationRoute::PreviewOnly);
}

#[test]
fn host_restriction_contains_requires_all_known_bits() {
    let first = HostRestrictions::WINDOW_GEOMETRY_UNAVAILABLE;
    let second = HostRestrictions::SHELL_OWNS_PRESENTATION;
    let only_first = HostRestrictions::empty().with(first).unwrap();
    let both = only_first.with(second).unwrap();

    assert!(!only_first.contains(first | second));
    assert!(both.contains(first | second));
    assert!(!both.contains(0));
    assert!(!both.contains(1 << 15));
}

#[test]
fn pointer_button_contains_requires_all_known_bits() {
    let first = PointerButtons::LEFT;
    let second = PointerButtons::RIGHT;
    let only_first = PointerButtons::new(first).unwrap();
    let both = PointerButtons::new(first | second).unwrap();

    assert!(!only_first.contains(first | second));
    assert!(both.contains(first | second));
    assert!(!both.contains(0));
    assert!(!both.contains(1 << 7));
}

#[test]
fn window_tokens_include_core_generation_identity() {
    let old = ascii_platform::WindowIdentity::new(7, Generation::INITIAL);
    let replacement =
        ascii_platform::WindowIdentity::new(7, Generation::INITIAL.checked_next().unwrap());
    assert_ne!(old, replacement);
}
