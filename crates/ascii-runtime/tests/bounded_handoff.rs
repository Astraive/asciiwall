use std::{
    mem::size_of,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, Error as CoreError,
    MalformedReason, PixelChannels, PixelFormat, RasterOrientation, UnsupportedReason,
};
use ascii_runtime::{
    BoundedHandoff, BufferPool, ControlEvent, ControlQueue, FrameDescriptor, FrameQueue,
    MemoryUsage, PermitKind, RasterDescriptorMetadata, ResourceBudget, ResourceLimits,
    RuntimeError, SlotState,
};

fn budget() -> Budget {
    Budget::new(1 << 20, 1 << 20, 1 << 20)
}

fn runtime_budget() -> ResourceBudget {
    ResourceBudget::new(ResourceLimits::new(1, 1, 1, u64::MAX, u64::MAX))
}

fn resource_budget_with_cpu_limit(cpu_memory_bytes: u64) -> ResourceBudget {
    ResourceBudget::new(ResourceLimits::new(1, 1, 1, cpu_memory_bytes, u64::MAX))
}

fn metadata(timestamp: u64) -> RasterDescriptorMetadata {
    RasterDescriptorMetadata {
        width: 1,
        height: 1,
        row_stride: 3,
        format: PixelFormat::rgb8(),
        color: ColorDescription::srgb(AlphaMode::Opaque),
        orientation: RasterOrientation::TopDown,
        media_timestamp_ns: timestamp,
    }
}

fn publish(pool: &BufferPool, timestamp: u64) -> FrameDescriptor {
    let mut fill = pool.begin_fill().unwrap();
    fill.write(&[timestamp as u8, 2, 3]).unwrap();
    fill.publish(metadata(timestamp), &budget(), &CancellationToken::new())
        .unwrap()
}

#[test]
fn control_queue_emptiness_includes_urgent_events_but_len_counts_only_ordinary() {
    let controls = ControlQueue::new(&runtime_budget(), 1).unwrap();

    assert!(controls.is_empty());
    assert_eq!(controls.len(), 0);

    controls.try_send(ControlEvent::Stop).unwrap();
    assert_eq!(controls.len(), 0);
    assert!(!controls.is_empty());
    assert_eq!(controls.try_recv(), Some(ControlEvent::Stop));
    assert!(controls.is_empty());

    controls.try_send(ControlEvent::RevokePermissions).unwrap();
    assert_eq!(controls.len(), 0);
    assert!(!controls.is_empty());
    assert_eq!(controls.try_recv(), Some(ControlEvent::RevokePermissions));
    assert!(controls.is_empty());

    controls.try_send(ControlEvent::Refresh).unwrap();
    assert_eq!(controls.len(), 1);
    assert!(!controls.is_empty());
    assert_eq!(controls.try_recv(), Some(ControlEvent::Refresh));
    assert!(controls.is_empty());
}

#[test]
fn frame_flood_stays_bounded_and_stop_bypasses_full_control_queue() {
    let handoff = BoundedHandoff::new(&runtime_budget(), 1, 2, 3, 2, 1).unwrap();
    let limits = budget();
    let cancellation = CancellationToken::new();

    handoff.controls().try_send(ControlEvent::Refresh).unwrap();
    assert_eq!(
        handoff
            .controls()
            .try_send(ControlEvent::AssignmentChanged { generation: 1 }),
        Err(RuntimeError::QueueFull)
    );

    for timestamp in 0..128 {
        handoff
            .submit_frame(
                metadata(timestamp),
                &[timestamp as u8, 2, 3],
                &limits,
                &cancellation,
            )
            .unwrap();
        assert!(handoff.queued_frames() <= 1);
    }

    handoff.controls().try_send(ControlEvent::Stop).unwrap();
    handoff
        .controls()
        .try_send(ControlEvent::RevokePermissions)
        .unwrap();
    assert_eq!(handoff.controls().try_recv(), Some(ControlEvent::Stop));
    assert_eq!(
        handoff.controls().try_recv(),
        Some(ControlEvent::RevokePermissions)
    );
    assert_eq!(handoff.controls().try_recv(), Some(ControlEvent::Refresh));
    assert_eq!(handoff.queued_frames(), 1);
    let published_slots = (0..2)
        .filter(|&slot| handoff.slot_state(slot).unwrap() == SlotState::Published)
        .count();
    let free_slots = (0..2)
        .filter(|&slot| handoff.slot_state(slot).unwrap() == SlotState::Free)
        .count();
    assert_eq!(published_slots, 1);
    assert_eq!(free_slots, 1);
    let mut latest = handoff
        .receive_frame(&limits, &cancellation)
        .unwrap()
        .unwrap();
    assert_eq!(latest.descriptor().media_timestamp_ns, 127);
    latest.completion_token().unwrap().acknowledge();
    latest.release().unwrap();
}
#[test]
fn one_slot_handoff_replaces_the_queued_frame_with_the_latest_frame() {
    let handoff = BoundedHandoff::new(&runtime_budget(), 1, 1, 3, 1, 1).unwrap();
    let limits = budget();

    let first = handoff
        .submit_frame(metadata(1), &[1, 2, 3], &limits, &CancellationToken::new())
        .unwrap();
    let latest = handoff
        .submit_frame(metadata(2), &[4, 5, 6], &limits, &CancellationToken::new())
        .unwrap();

    assert_ne!(first.publication_id, latest.publication_id);
    assert_eq!(handoff.queued_frames(), 1);
    let mut lease = handoff
        .receive_frame(&limits, &CancellationToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(lease.descriptor().media_timestamp_ns, 2);
    assert_eq!(
        lease.with_pixels(|pixels| pixels.to_vec()).unwrap(),
        vec![4, 5, 6]
    );
    lease.completion_token().unwrap().acknowledge();
    lease.release().unwrap();
}

#[test]
fn invalid_one_slot_replacement_preserves_the_queued_frame() {
    let handoff = BoundedHandoff::new(&runtime_budget(), 1, 1, 3, 1, 1).unwrap();
    let limits = budget();
    handoff
        .submit_frame(metadata(1), &[1, 2, 3], &limits, &CancellationToken::new())
        .unwrap();
    let mut invalid = metadata(2);
    invalid.width = 0;

    assert_eq!(
        handoff.submit_frame(invalid, &[4, 5, 6], &limits, &CancellationToken::new()),
        Err(RuntimeError::CoreValidation(CoreError::Malformed(
            MalformedReason::EmptyDimensions
        )))
    );
    assert_eq!(handoff.queued_frames(), 1);
    let mut lease = handoff
        .receive_frame(&limits, &CancellationToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(lease.descriptor().media_timestamp_ns, 1);
    assert_eq!(
        lease.with_pixels(|pixels| pixels.to_vec()).unwrap(),
        vec![1, 2, 3]
    );
    lease.completion_token().unwrap().acknowledge();
    lease.release().unwrap();
}

#[test]
fn stop_is_delivered_before_repeated_permission_revocation() {
    let controls = ControlQueue::new(&runtime_budget(), 1).unwrap();
    controls.try_send(ControlEvent::RevokePermissions).unwrap();
    controls.try_send(ControlEvent::Stop).unwrap();
    for _ in 0..1024 {
        controls.try_send(ControlEvent::RevokePermissions).unwrap();
    }

    assert_eq!(controls.try_recv(), Some(ControlEvent::Stop));
    assert_eq!(controls.try_recv(), Some(ControlEvent::RevokePermissions));
    assert!(controls.is_empty());
}

#[test]
fn concurrent_revocations_do_not_starve_a_pending_stop() {
    let controls = Arc::new(ControlQueue::new(&runtime_budget(), 1).unwrap());
    let stop_flood = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(2));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();

    let sender_controls = Arc::clone(&controls);
    let sender_stop_flood = Arc::clone(&stop_flood);
    let sender_start = Arc::clone(&start);
    let sender = std::thread::spawn(move || {
        sender_start.wait();
        for _ in 0..1_024 {
            sender_controls
                .try_send(ControlEvent::RevokePermissions)
                .unwrap();
        }
        ready_tx.send(()).unwrap();
        while !sender_stop_flood.load(Ordering::Acquire) {
            sender_controls
                .try_send(ControlEvent::RevokePermissions)
                .unwrap();
            std::thread::yield_now();
        }
    });

    controls.try_send(ControlEvent::Stop).unwrap();
    start.wait();
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("revocation flood should make progress while Stop is pending");
    let first = controls.try_recv();
    stop_flood.store(true, Ordering::Release);
    sender.join().unwrap();

    assert_eq!(first, Some(ControlEvent::Stop));
    assert_eq!(controls.try_recv(), Some(ControlEvent::RevokePermissions));
    assert!(controls.is_empty());
}

#[test]
fn retryable_receive_failures_retain_published_frame_for_later_receive() {
    let handoff = BoundedHandoff::new(&runtime_budget(), 1, 1, 3, 1, 1).unwrap();
    handoff
        .submit_frame(
            metadata(1),
            &[1, 2, 3],
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap();

    let too_small = Budget::new(1 << 20, 2, 1 << 20);
    assert_eq!(
        handoff
            .receive_frame(&too_small, &CancellationToken::new())
            .unwrap_err(),
        RuntimeError::CoreValidation(CoreError::BudgetExceeded(BudgetKind::RasterBytes))
    );
    assert_eq!(handoff.queued_frames(), 1);
    assert_eq!(handoff.slot_state(0).unwrap(), SlotState::Published);

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        handoff.receive_frame(&budget(), &cancelled).unwrap_err(),
        RuntimeError::CoreValidation(CoreError::Cancelled)
    );
    assert_eq!(handoff.queued_frames(), 1);
    assert_eq!(handoff.slot_state(0).unwrap(), SlotState::Published);

    let mut lease = handoff
        .receive_frame(&budget(), &CancellationToken::new())
        .unwrap()
        .unwrap();
    lease.completion_token().unwrap().acknowledge();
    lease.release().unwrap();
}

#[test]
fn slot_ownership_requires_explicit_completion_and_release() {
    let pool = BufferPool::new(&runtime_budget(), 1, 1, 3).unwrap();
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Free);

    let mut fill = pool.begin_fill().unwrap();
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Filling);
    fill.write(&[1, 2, 3]).unwrap();
    let descriptor = fill
        .publish(metadata(0), &budget(), &CancellationToken::new())
        .unwrap();
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Published);

    let mut lease = pool
        .consume(&descriptor, &budget(), &CancellationToken::new())
        .unwrap();
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Consumed);
    assert_eq!(
        pool.consume(&descriptor, &budget(), &CancellationToken::new())
            .unwrap_err(),
        RuntimeError::InvalidState
    );
    assert_eq!(lease.with_pixels(|pixels| pixels.len()).unwrap(), 3);
    assert_eq!(lease.release(), Err(RuntimeError::CompletionPending));
    assert_eq!(pool.begin_fill().unwrap_err(), RuntimeError::NoFreeSlots);

    let token = lease.completion_token().unwrap();
    assert_eq!(
        lease.completion_token().unwrap_err(),
        RuntimeError::InvalidState
    );
    assert_eq!(lease.release(), Err(RuntimeError::CompletionPending));
    token.acknowledge();
    lease.release().unwrap();
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Released);
    assert_eq!(pool.reclaim_released(), 1);
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Free);
}

#[test]
fn dropped_unacknowledged_completion_token_keeps_lease_pending() {
    let resources = runtime_budget();
    let pool = BufferPool::new(&resources, 1, 1, 3).unwrap();
    let descriptor = publish(&pool, 1);
    let mut lease = pool
        .consume(&descriptor, &budget(), &CancellationToken::new())
        .unwrap();

    drop(lease.completion_token().unwrap());
    assert_eq!(
        lease.completion_token().unwrap_err(),
        RuntimeError::InvalidState
    );
    assert_eq!(lease.release(), Err(RuntimeError::CompletionPending));
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Consumed);
    assert_eq!(resources.snapshot().outputs, 1);

    assert_eq!(pool.invalidate_generation(2).unwrap(), 1);
    assert_eq!(resources.snapshot().outputs, 0);
    lease.release().unwrap();
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Free);
}

#[test]
fn dropping_last_owner_releases_unacknowledged_pool_resources_without_invalidation() {
    let resources = runtime_budget();
    let pool = BufferPool::new(&resources, 1, 1, 3).unwrap();
    let descriptor = publish(&pool, 1);
    let mut lease = pool
        .consume(&descriptor, &budget(), &CancellationToken::new())
        .unwrap();
    let token = lease.completion_token().unwrap();

    let outstanding = resources.snapshot();
    assert!(outstanding.memory.cpu_bytes > 0);
    assert_eq!(outstanding.outputs, 1);

    drop(pool);
    let while_lease_and_token_live = resources.snapshot();
    assert_eq!(while_lease_and_token_live.memory, outstanding.memory);
    assert_eq!(while_lease_and_token_live.outputs, 1);

    drop(lease);
    let while_token_live = resources.snapshot();
    assert_eq!(while_token_live.memory, outstanding.memory);
    assert_eq!(while_token_live.outputs, 1);

    drop(token);
    let after_last_owner_drop = resources.snapshot();
    assert_eq!(after_last_owner_drop.memory, MemoryUsage::default());
    assert_eq!(after_last_owner_drop.outputs, 0);
}

#[test]
fn acknowledgement_reclaims_a_slot_after_its_lease_was_dropped() {
    let resources = runtime_budget();
    let pool = BufferPool::new(&resources, 1, 1, 3).unwrap();
    let descriptor = publish(&pool, 1);
    let mut lease = pool
        .consume(&descriptor, &budget(), &CancellationToken::new())
        .unwrap();
    let token = lease.completion_token().unwrap();
    drop(lease);
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Consumed);
    assert_eq!(resources.snapshot().outputs, 1);

    token.acknowledge();

    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Free);
    assert_eq!(resources.snapshot().outputs, 0);
    drop(pool.begin_fill().unwrap());
}

#[test]
fn concurrent_lease_drop_and_completion_ack_reclaim_the_slot() {
    let resources = runtime_budget();
    let pool = BufferPool::new(&resources, 1, 1, 3).unwrap();
    let descriptor = publish(&pool, 1);
    let mut lease = pool
        .consume(&descriptor, &budget(), &CancellationToken::new())
        .unwrap();
    let token = lease.completion_token().unwrap();
    let barrier = Arc::new(Barrier::new(3));

    let drop_barrier = Arc::clone(&barrier);
    let drop_lease = std::thread::spawn(move || {
        drop_barrier.wait();
        drop(lease);
    });
    let ack_barrier = Arc::clone(&barrier);
    let acknowledge = std::thread::spawn(move || {
        ack_barrier.wait();
        token.acknowledge();
    });
    barrier.wait();
    drop_lease.join().unwrap();
    acknowledge.join().unwrap();

    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Free);
    assert_eq!(resources.snapshot().outputs, 0);
    drop(pool.begin_fill().unwrap());
}

#[test]
fn live_completion_token_owns_pool_until_external_acknowledgement() {
    let resources = runtime_budget();
    let pool = BufferPool::new(&resources, 1, 1, 3).unwrap();
    let descriptor = publish(&pool, 1);
    let charged_memory = resources.snapshot().memory;
    let mut lease = pool
        .consume(&descriptor, &budget(), &CancellationToken::new())
        .unwrap();
    let token = lease.completion_token().unwrap();
    drop(lease);
    drop(pool);

    assert_eq!(resources.snapshot().memory, charged_memory);
    assert_eq!(resources.snapshot().outputs, 1);
    token.acknowledge();
    assert_eq!(resources.snapshot().memory, MemoryUsage::default());
    assert_eq!(resources.snapshot().outputs, 0);
}

#[test]
fn descriptor_mapping_and_generation_are_checked_before_reading() {
    let pool = BufferPool::new(&runtime_budget(), 1, 2, 4).unwrap();
    let descriptor = publish(&pool, 1);

    let mut outside_slot = descriptor;
    // Still within the full 8-byte region, but not within the declared slot 0 mapping.
    outside_slot.mapped_offset = 4;
    assert_eq!(
        pool.consume(&outside_slot, &budget(), &CancellationToken::new())
            .unwrap_err(),
        RuntimeError::MappingBounds
    );

    let mut outside_region = descriptor;
    outside_region.mapped_offset = u64::MAX;
    assert_eq!(
        pool.consume(&outside_region, &budget(), &CancellationToken::new())
            .unwrap_err(),
        RuntimeError::MappingBounds
    );
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Published);

    assert_eq!(pool.invalidate_generation(2).unwrap(), 1);
    assert_eq!(
        pool.consume(&descriptor, &budget(), &CancellationToken::new())
            .unwrap_err(),
        RuntimeError::StaleGeneration
    );
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Free);
}

#[test]
fn same_generation_pool_descriptors_cannot_alias() {
    let resources = runtime_budget();
    let old_pool = BufferPool::new(&resources, 7, 1, 3).unwrap();
    let old_descriptor = publish(&old_pool, 42);
    let new_pool = BufferPool::new(&resources, 7, 1, 3).unwrap();
    let new_descriptor = publish(&new_pool, 42);

    assert_eq!(old_descriptor.slot_id, new_descriptor.slot_id);
    assert_eq!(old_descriptor.generation, new_descriptor.generation);
    assert_eq!(old_descriptor.publication_id, new_descriptor.publication_id);
    assert_ne!(old_descriptor.pool_identity, new_descriptor.pool_identity);
    let mut old_descriptor_with_new_identity = old_descriptor;
    old_descriptor_with_new_identity.pool_identity = new_descriptor.pool_identity;
    assert_eq!(old_descriptor_with_new_identity, new_descriptor);

    assert_eq!(
        new_pool
            .consume(&old_descriptor, &budget(), &CancellationToken::new())
            .unwrap_err(),
        RuntimeError::InvalidDescriptor
    );
    assert!(!new_pool.discard(&old_descriptor).unwrap());
    assert_eq!(
        new_pool.slot_state(new_descriptor.slot_id).unwrap(),
        SlotState::Published
    );

    let mut lease = new_pool
        .consume(&new_descriptor, &budget(), &CancellationToken::new())
        .unwrap();
    assert_eq!(
        lease.with_pixels(|pixels| pixels.to_vec()).unwrap(),
        vec![42, 2, 3]
    );
    lease.completion_token().unwrap().acknowledge();
    lease.release().unwrap();
}

fn invalid_publish(metadata: RasterDescriptorMetadata, pixels: &[u8]) -> RuntimeError {
    let pool = BufferPool::new(&runtime_budget(), 1, 1, 8).unwrap();
    let mut fill = pool.begin_fill().unwrap();
    fill.write(pixels).unwrap();
    fill.publish(metadata, &budget(), &CancellationToken::new())
        .unwrap_err()
}

#[test]
fn raster_dimensions_stride_format_and_length_use_core_validation() {
    let mut empty = metadata(0);
    empty.width = 0;
    assert_eq!(
        invalid_publish(empty, &[1, 2, 3]),
        RuntimeError::CoreValidation(CoreError::Malformed(MalformedReason::EmptyDimensions))
    );

    let mut short_stride = metadata(0);
    short_stride.width = 2;
    assert_eq!(
        invalid_publish(short_stride, &[1, 2, 3, 4, 5, 6]),
        RuntimeError::CoreValidation(CoreError::Malformed(MalformedReason::RowStrideTooSmall))
    );

    let mut unsupported_format = metadata(0);
    unsupported_format.format = PixelFormat::new(PixelChannels::Other(1), 8);
    assert_eq!(
        invalid_publish(unsupported_format, &[1, 2, 3]),
        RuntimeError::CoreValidation(CoreError::Unsupported(UnsupportedReason::PixelFormat))
    );

    assert_eq!(
        invalid_publish(metadata(0), &[1, 2]),
        RuntimeError::CoreValidation(CoreError::Malformed(MalformedReason::RasterBackingTooShort))
    );
}

#[test]
fn logical_generation_invalidation_severs_an_outstanding_lease() {
    let handoff = BoundedHandoff::new(&runtime_budget(), 1, 1, 3, 1, 1).unwrap();
    handoff
        .submit_frame(
            metadata(1),
            &[1, 2, 3],
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap();
    let mut old_lease = handoff
        .receive_frame(&budget(), &CancellationToken::new())
        .unwrap()
        .unwrap();
    let old_token = old_lease.completion_token().unwrap();

    assert_eq!(handoff.invalidate_generation(2).unwrap(), 1);
    assert_eq!(
        old_lease.with_pixels(|pixels| pixels.len()),
        Err(RuntimeError::StaleLease)
    );
    // The invalidated slot is reusable without waiting for an unreachable old acknowledgement.
    let new_descriptor = handoff
        .submit_frame(
            metadata(2),
            &[4, 5, 6],
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap();
    old_token.acknowledge();
    old_lease.release().unwrap();
    assert_eq!(
        handoff.slot_state(new_descriptor.slot_id).unwrap(),
        SlotState::Published
    );

    let mut new_lease = handoff
        .receive_frame(&budget(), &CancellationToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(new_lease.descriptor().generation, 2);
    new_lease.completion_token().unwrap().acknowledge();
    new_lease.release().unwrap();
    assert_eq!(
        handoff.slot_state(new_descriptor.slot_id).unwrap(),
        SlotState::Released
    );
}

#[test]
fn releasing_completed_lease_drops_its_pool_handle() {
    let resources = runtime_budget();
    let pool = BufferPool::new(&resources, 1, 1, 3).unwrap();
    let descriptor = publish(&pool, 1);
    let charged = resources.snapshot().memory;
    let mut lease = pool
        .consume(&descriptor, &budget(), &CancellationToken::new())
        .unwrap();

    lease.completion_token().unwrap().acknowledge();
    drop(pool);
    assert_eq!(resources.snapshot().memory, charged);

    lease.release().unwrap();
    assert_eq!(resources.snapshot().memory, MemoryUsage::default());
    assert_eq!(
        lease.with_pixels(|pixels| pixels.len()),
        Err(RuntimeError::StaleLease)
    );
}

#[test]
fn active_handoff_output_holds_the_shared_output_permit_until_lease_release() {
    let resources = runtime_budget();
    let handoff = BoundedHandoff::new(&resources, 1, 1, 3, 1, 1).unwrap();
    handoff
        .submit_frame(
            metadata(1),
            &[1, 2, 3],
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap();
    let mut lease = handoff
        .receive_frame(&budget(), &CancellationToken::new())
        .unwrap()
        .unwrap();

    assert_eq!(resources.snapshot().outputs, 1);
    assert_eq!(
        lease
            .with_pixels(|pixels| {
                assert_eq!(pixels.len(), 3);
                resources.try_acquire_cpu().unwrap_err()
            })
            .unwrap(),
        RuntimeError::ConcurrencyLimit(PermitKind::Cpu)
    );
    assert_eq!(
        resources.try_acquire_output().unwrap_err(),
        RuntimeError::ConcurrencyLimit(PermitKind::Output)
    );
    lease.completion_token().unwrap().acknowledge();
    assert_eq!(resources.snapshot().outputs, 1);
    lease.release().unwrap();
    assert_eq!(resources.snapshot().outputs, 0);
}

#[test]
fn shared_cpu_limit_is_enforced_across_worker_threads() {
    let resources = runtime_budget();
    let held = resources.try_acquire_cpu().unwrap();
    let worker_resources = resources.clone();

    let competing = std::thread::spawn(move || worker_resources.try_acquire_cpu().unwrap_err())
        .join()
        .unwrap();
    assert_eq!(competing, RuntimeError::ConcurrencyLimit(PermitKind::Cpu));

    drop(held);
    assert_eq!(resources.try_acquire_cpu().unwrap().kind(), PermitKind::Cpu);
}

#[test]
fn buffer_pool_storage_uses_shared_cpu_budget_until_last_clone_drops() {
    let probe_budget = runtime_budget();
    let probe_pool = BufferPool::new(&probe_budget, 1, 2, 3).unwrap();
    let charged_bytes = probe_budget.snapshot().memory.cpu_bytes;
    assert!(charged_bytes > 6);
    drop(probe_pool);
    assert_eq!(probe_budget.snapshot().memory, MemoryUsage::default());

    let too_small_budget = resource_budget_with_cpu_limit(charged_bytes);
    let existing_charge = too_small_budget
        .try_reserve_memory(MemoryUsage::new(1, 0))
        .unwrap();
    assert_eq!(too_small_budget.snapshot().memory, MemoryUsage::new(1, 0));
    assert_eq!(
        BufferPool::new(&too_small_budget, 1, 2, 3).unwrap_err(),
        RuntimeError::MemoryBudgetExceeded
    );
    assert_eq!(
        BoundedHandoff::new(&too_small_budget, 1, 2, 3, 2, 1).unwrap_err(),
        RuntimeError::MemoryBudgetExceeded
    );
    assert_eq!(
        too_small_budget.snapshot().memory,
        MemoryUsage::new(1, 0),
        "failed reservations must leave prior accounting unchanged"
    );
    drop(existing_charge);
    assert_eq!(too_small_budget.snapshot().memory, MemoryUsage::default());

    let exact_budget = resource_budget_with_cpu_limit(charged_bytes);
    let pool = BufferPool::new(&exact_budget, 1, 2, 3).unwrap();
    assert_eq!(
        exact_budget.snapshot().memory,
        MemoryUsage::new(charged_bytes, 0)
    );
    let clone = pool.clone();
    assert_eq!(
        exact_budget.snapshot().memory,
        MemoryUsage::new(charged_bytes, 0),
        "cloning a pool shares its single memory permit"
    );

    drop(pool);
    assert_eq!(
        exact_budget.snapshot().memory,
        MemoryUsage::new(charged_bytes, 0),
        "the reservation remains while a pool clone exists"
    );
    drop(clone);
    assert_eq!(exact_budget.snapshot().memory, MemoryUsage::default());

    let later_pool = BufferPool::new(&exact_budget, 1, 2, 3).unwrap();
    assert_eq!(
        exact_budget.snapshot().memory,
        MemoryUsage::new(charged_bytes, 0)
    );
    drop(later_pool);
    assert_eq!(exact_budget.snapshot().memory, MemoryUsage::default());
}

#[test]
fn queue_storage_is_charged_and_released_with_queue_owners() {
    let frame_queue_bytes = u64::try_from(size_of::<FrameDescriptor>())
        .unwrap()
        .checked_mul(2)
        .unwrap();
    let control_queue_bytes = u64::try_from(size_of::<ControlEvent>())
        .unwrap()
        .checked_mul(3)
        .unwrap();

    let insufficient = resource_budget_with_cpu_limit(frame_queue_bytes - 1);
    assert_eq!(
        FrameQueue::new(&insufficient, 2).unwrap_err(),
        RuntimeError::MemoryBudgetExceeded
    );
    assert_eq!(
        insufficient.snapshot().memory,
        MemoryUsage::default(),
        "a rejected queue reservation leaves accounting unchanged"
    );

    let budget = runtime_budget();
    let frames = FrameQueue::new(&budget, 2).unwrap();
    assert_eq!(
        budget.snapshot().memory,
        MemoryUsage::new(frame_queue_bytes, 0)
    );
    let controls = ControlQueue::new(&budget, 3).unwrap();
    assert_eq!(
        budget.snapshot().memory,
        MemoryUsage::new(frame_queue_bytes + control_queue_bytes, 0)
    );
    drop(frames);
    assert_eq!(
        budget.snapshot().memory,
        MemoryUsage::new(control_queue_bytes, 0)
    );
    drop(controls);
    assert_eq!(budget.snapshot().memory, MemoryUsage::default());
}

#[test]
fn handoff_constructor_releases_earlier_permits_when_control_queue_charge_fails() {
    let probe_budget = runtime_budget();
    let probe_pool = BufferPool::new(&probe_budget, 1, 1, 3).unwrap();
    let pool_bytes = probe_budget.snapshot().memory.cpu_bytes;
    drop(probe_pool);

    let frame_queue_bytes = u64::try_from(size_of::<FrameDescriptor>()).unwrap();
    let control_queue_bytes = u64::try_from(size_of::<ControlEvent>()).unwrap();
    let existing_bytes = 1_u64;
    let limit = existing_bytes
        .checked_add(pool_bytes)
        .and_then(|bytes| bytes.checked_add(frame_queue_bytes))
        .and_then(|bytes| bytes.checked_add(control_queue_bytes))
        .and_then(|bytes| bytes.checked_sub(1))
        .unwrap();
    let budget = resource_budget_with_cpu_limit(limit);
    let existing_charge = budget
        .try_reserve_memory(MemoryUsage::new(existing_bytes, 0))
        .unwrap();

    assert_eq!(
        BoundedHandoff::new(&budget, 1, 1, 3, 1, 1).unwrap_err(),
        RuntimeError::MemoryBudgetExceeded,
        "pool and frame queue fit; the control queue backing exceeds the remaining budget"
    );
    assert_eq!(
        budget.snapshot().memory,
        MemoryUsage::new(existing_bytes, 0),
        "failed construction releases pool and frame queue permits"
    );
    drop(existing_charge);
    assert_eq!(budget.snapshot().memory, MemoryUsage::default());
}

#[test]
fn dropping_staged_transition_releases_candidate_charge_and_keeps_old_scene_active() {
    let budget = ResourceBudget::new(ResourceLimits::new(1, 1, 1, 10, 10));
    let mut old_scene = budget.try_reserve_memory(MemoryUsage::new(4, 4)).unwrap();
    let transition = budget
        .try_begin_transition(&mut old_scene, MemoryUsage::new(5, 5))
        .unwrap();

    assert_eq!(budget.snapshot().memory, MemoryUsage::new(9, 9));
    drop(transition);
    assert_eq!(budget.snapshot().memory, MemoryUsage::new(4, 4));
    assert_eq!(
        budget
            .try_reserve_memory(MemoryUsage::new(7, 7))
            .unwrap_err(),
        RuntimeError::MemoryBudgetExceeded
    );

    old_scene.release();
    assert_eq!(budget.snapshot().memory, MemoryUsage::default());
}

#[test]
fn fixed_bounds_and_aggregate_permits_are_enforced_and_released() {
    assert_eq!(
        BufferPool::new(&runtime_budget(), 0, 1, 4).unwrap_err(),
        RuntimeError::InvalidCapacity
    );
    assert_eq!(
        BufferPool::new(&runtime_budget(), 1, 0, 4).unwrap_err(),
        RuntimeError::InvalidCapacity
    );
    assert_eq!(
        BufferPool::new(&runtime_budget(), 1, 1, usize::MAX).unwrap_err(),
        RuntimeError::SizeOverflow
    );
    assert_eq!(
        ControlQueue::new(&runtime_budget(), 0).unwrap_err(),
        RuntimeError::InvalidCapacity
    );

    let pool = BufferPool::new(&runtime_budget(), 1, 1, 3).unwrap();
    let mut fill = pool.begin_fill().unwrap();
    assert_eq!(fill.write(&[0, 1, 2, 3]), Err(RuntimeError::MappingBounds));
    drop(fill);
    assert_eq!(pool.slot_state(0).unwrap(), SlotState::Free);
    assert_eq!(pool.mapped_region_len(), 3);

    let budget = ResourceBudget::new(ResourceLimits::new(1, 1, 1, 10, 10));
    let clone = budget.clone();
    let cpu = budget.try_acquire_cpu().unwrap();
    assert!(matches!(
        clone.try_acquire_cpu(),
        Err(RuntimeError::ConcurrencyLimit(_))
    ));
    let decode = clone.try_acquire_decode().unwrap();
    assert_eq!(
        budget.try_acquire_decode().unwrap_err(),
        RuntimeError::ConcurrencyLimit(PermitKind::Decode)
    );
    let output = budget.try_acquire_output().unwrap();
    assert_eq!(budget.snapshot().cpu_jobs, 1);
    assert_eq!(budget.snapshot().decode_jobs, 1);
    assert_eq!(budget.snapshot().outputs, 1);
    drop(cpu);
    assert_eq!(clone.snapshot().cpu_jobs, 0);
    let cpu_again = clone.try_acquire_cpu().unwrap();
    drop((cpu_again, decode, output));
    assert_eq!(budget.snapshot().cpu_jobs, 0);
    assert_eq!(budget.snapshot().decode_jobs, 0);
    assert_eq!(budget.snapshot().outputs, 0);

    let mut old_scene = budget.try_reserve_memory(MemoryUsage::new(6, 6)).unwrap();
    assert_eq!(budget.snapshot().memory, MemoryUsage::new(6, 6));
    assert_eq!(
        budget
            .try_begin_transition(&mut old_scene, MemoryUsage::new(5, 5))
            .unwrap_err(),
        RuntimeError::MemoryBudgetExceeded
    );
    assert_eq!(budget.snapshot().memory, MemoryUsage::new(6, 6));
    drop(old_scene);
    assert_eq!(budget.snapshot().memory, MemoryUsage::default());

    let other_budget = runtime_budget();
    let mut foreign_old = other_budget
        .try_reserve_memory(MemoryUsage::new(1, 0))
        .unwrap();
    assert_eq!(
        budget
            .try_begin_transition(&mut foreign_old, MemoryUsage::default())
            .unwrap_err(),
        RuntimeError::ResourceBudgetMismatch
    );
    assert_eq!(budget.snapshot().memory, MemoryUsage::default());
    assert_eq!(
        other_budget.snapshot().memory,
        MemoryUsage::new(1, 0),
        "a failed cross-budget transfer leaves the source permit intact"
    );
    drop(foreign_old);

    let mut old_scene = budget.try_reserve_memory(MemoryUsage::new(4, 4)).unwrap();
    let transition = budget
        .try_begin_transition(&mut old_scene, MemoryUsage::new(5, 5))
        .unwrap();
    assert_eq!(budget.snapshot().memory, MemoryUsage::new(9, 9));
    let new_scene = transition.complete();
    assert_eq!(budget.snapshot().memory, MemoryUsage::new(5, 5));
    assert_eq!(old_scene.usage(), MemoryUsage::default());
    drop(old_scene);
    assert_eq!(budget.snapshot().memory, MemoryUsage::new(5, 5));
    drop(new_scene);
    assert_eq!(budget.snapshot().memory, MemoryUsage::default());
}

#[test]
fn frame_flood_with_stop_then_producer_crash_reclaims_slots_only_after_completion_or_invalidation()
{
    const PRODUCER_CRASH: &str = "simulated producer crash during fill";
    const CONSUMER_CRASH: &str = "simulated consumer crash with an outstanding lease";
    const FLOOD: u64 = 256;

    let resources = ResourceBudget::new(ResourceLimits::new(4, 1, 3, u64::MAX, u64::MAX));
    let pool = BufferPool::new(&resources, 1, 4, 3).unwrap();
    let frames = Arc::new(FrameQueue::new(&resources, 1).unwrap());
    let controls = ControlQueue::new(&resources, 1).unwrap();
    let limits = budget();
    let cancellation = CancellationToken::new();

    // A consumer lease whose external (native/GPU) work has not completed yet.
    let pending_descriptor = publish(&pool, 0);
    let mut pending = pool
        .consume(&pending_descriptor, &limits, &cancellation)
        .unwrap();
    let pending_token = pending.completion_token().unwrap();

    // A consumer that crashes mid-use: its lease and token unwind without acknowledgement.
    let abandoned_descriptor = publish(&pool, 1);
    let consumer_crash = std::thread::spawn({
        let pool = pool.clone();
        move || {
            let mut lease = pool
                .consume(&abandoned_descriptor, &budget(), &CancellationToken::new())
                .unwrap();
            let _token = lease.completion_token().unwrap();
            std::panic::panic_any(CONSUMER_CRASH);
        }
    })
    .join()
    .unwrap_err();
    assert_eq!(consumer_crash.downcast_ref::<&str>(), Some(&CONSUMER_CRASH));
    assert_eq!(
        pool.slot_state(abandoned_descriptor.slot_id).unwrap(),
        SlotState::Consumed,
        "dropping an unacknowledged lease quarantines its slot"
    );

    // Saturate ordinary controls so urgent signals must bypass the bounded FIFO.
    controls.try_send(ControlEvent::Refresh).unwrap();
    assert_eq!(
        controls.try_send(ControlEvent::AssignmentChanged { generation: 2 }),
        Err(RuntimeError::QueueFull)
    );

    let flood_midpoint = Arc::new(Barrier::new(2));
    let first_evicted = Arc::new(Mutex::new(None));
    let published = Arc::new(AtomicU64::new(0));
    let producer = std::thread::spawn({
        let pool = pool.clone();
        let frames = Arc::clone(&frames);
        let flood_midpoint = Arc::clone(&flood_midpoint);
        let first_evicted = Arc::clone(&first_evicted);
        let published = Arc::clone(&published);
        move || {
            let limits = budget();
            let cancellation = CancellationToken::new();
            for timestamp in 2..2 + FLOOD {
                if timestamp == 2 + FLOOD / 2 {
                    flood_midpoint.wait();
                }
                let mut fill = pool.begin_fill().unwrap();
                fill.write(&[timestamp as u8, 2, 3]).unwrap();
                let descriptor = fill
                    .publish(metadata(timestamp), &limits, &cancellation)
                    .unwrap();
                assert_ne!(descriptor.slot_id, pending_descriptor.slot_id);
                assert_ne!(descriptor.slot_id, abandoned_descriptor.slot_id);
                if let Some(evicted) = frames.push_latest(descriptor) {
                    assert!(pool.discard(&evicted).unwrap());
                    assert_eq!(pool.reclaim_released(), 1);
                    first_evicted.lock().unwrap().get_or_insert(evicted);
                }
                assert!(frames.len() <= 1);
                published.fetch_add(1, Ordering::Release);
            }
            // Crash after writing partial bytes into a fresh slot, before publication.
            let mut fill = pool.begin_fill().unwrap();
            fill.write(&[0xEE]).unwrap();
            std::panic::panic_any(PRODUCER_CRASH);
        }
    });

    // Stop and revocation are issued while frames are still flooding and are not blocked by them.
    flood_midpoint.wait();
    controls.try_send(ControlEvent::Stop).unwrap();
    controls.try_send(ControlEvent::RevokePermissions).unwrap();
    assert_eq!(controls.try_recv(), Some(ControlEvent::Stop));
    assert_eq!(controls.try_recv(), Some(ControlEvent::RevokePermissions));
    assert_eq!(controls.try_recv(), Some(ControlEvent::Refresh));
    assert_eq!(controls.try_recv(), None);

    let producer_crash = producer.join().unwrap_err();
    assert_eq!(producer_crash.downcast_ref::<&str>(), Some(&PRODUCER_CRASH));
    assert_eq!(published.load(Ordering::Acquire), FLOOD);

    // Fixed bounds held through the flood and crash: one queued frame, both leased slots still
    // quarantined, and the crashed fill returned to Free without exposing partial bytes.
    assert_eq!(frames.len(), 1);
    let states: Vec<_> = (0..4).map(|slot| pool.slot_state(slot).unwrap()).collect();
    assert_eq!(
        states.iter().filter(|&&s| s == SlotState::Consumed).count(),
        2
    );
    assert_eq!(
        states
            .iter()
            .filter(|&&s| s == SlotState::Published)
            .count(),
        1
    );
    assert_eq!(states.iter().filter(|&&s| s == SlotState::Free).count(), 1);
    assert_eq!(resources.snapshot().outputs, 2);

    // Stale and tampered descriptors are rejected before any bytes are exposed.
    let stale = first_evicted.lock().unwrap().take().unwrap();
    assert!(matches!(
        pool.consume(&stale, &limits, &cancellation),
        Err(RuntimeError::InvalidState | RuntimeError::InvalidDescriptor)
    ));
    let latest = frames.try_recv().unwrap();
    assert_eq!(latest.media_timestamp_ns, 1 + FLOOD);
    let shifted = FrameDescriptor {
        mapped_offset: latest.mapped_offset + 1,
        ..latest
    };
    assert_eq!(
        pool.consume(&shifted, &limits, &cancellation).unwrap_err(),
        RuntimeError::MappingBounds
    );

    // The pending lease cannot be reclaimed until its external work is acknowledged.
    assert_eq!(pending.release(), Err(RuntimeError::CompletionPending));
    assert_eq!(pool.reclaim_released(), 0);
    assert_eq!(
        pool.slot_state(pending_descriptor.slot_id).unwrap(),
        SlotState::Consumed
    );
    let latest_lease = pool.consume(&latest, &limits, &cancellation).unwrap();
    assert_eq!(resources.snapshot().outputs, 3);
    pending_token.acknowledge();
    pending.release().unwrap();
    assert_eq!(pool.reclaim_released(), 1);
    assert_eq!(
        pool.slot_state(pending_descriptor.slot_id).unwrap(),
        SlotState::Free
    );
    assert_eq!(resources.snapshot().outputs, 2);

    // The transport owner retires the crashed producer's mapping generation. Only then are the
    // abandoned consumer slot and the outstanding latest lease reclaimed.
    assert_eq!(
        pool.slot_state(abandoned_descriptor.slot_id).unwrap(),
        SlotState::Consumed
    );
    assert_eq!(pool.invalidate_generation(2).unwrap(), 2);
    assert!((0..4).all(|slot| pool.slot_state(slot).unwrap() == SlotState::Free));
    assert_eq!(resources.snapshot().outputs, 0);
    assert_eq!(
        latest_lease.with_pixels(|_| ()).unwrap_err(),
        RuntimeError::StaleLease
    );
    assert_eq!(
        pool.consume(&latest, &limits, &cancellation).unwrap_err(),
        RuntimeError::StaleGeneration
    );
    drop(latest_lease);
    assert!((0..4).all(|slot| pool.slot_state(slot).unwrap() == SlotState::Free));
}
