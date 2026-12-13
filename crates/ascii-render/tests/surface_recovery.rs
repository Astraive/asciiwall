//! RND-003 surface/device recovery. The scripted host below injects surface and device outcomes
//! deterministically and records generation IDs and resource counts at every step; it is not
//! native-surface evidence. The adapter-gated test replaces a real offscreen device.
#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
#[allow(dead_code)]
mod synthetic_font;

use std::{collections::HashSet, collections::VecDeque, sync::Arc};

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, FrameMetadata, GlyphTableId, GridSize,
};
use ascii_render::{
    AlphaPreference, AtlasCache, CapabilityError, DeviceStatus, FallbackMode, Generation,
    GpuUnavailable, Migration, PresentOutcome, RecoverableReason, RecoveryAction, RecoveryEvent,
    RecoveryPolicy, RenderTarget, Renderer, SafeAssignment, SkippedReason, SurfaceRecovery,
    SurfaceSelection, required_device_limits,
};

const PRESENTED: PresentOutcome = PresentOutcome::Presented { suboptimal: false };

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Counts {
    devices_created: u64,
    device_requests: u64,
    surfaces_created: u64,
    configurations: u64,
    atlases_built: u64,
    pipelines_built: u64,
    cell_buffers: u64,
    renders: u64,
}

/// A scripted host: native handles are plain IDs, and retired IDs must never be touched again.
struct FakeHost {
    recovery: SurfaceRecovery,
    assignment: SafeAssignment<&'static str>,
    surface_outcomes: VecDeque<PresentOutcome>,
    device_results: VecDeque<Result<(), GpuUnavailable>>,
    next_handle: u64,
    surface: u64,
    atlas: u64,
    pipeline: u64,
    cell_buffer_size: Option<(u32, u32)>,
    retired: HashSet<u64>,
    queued: Vec<(Generation, u64, u64)>,
    counts: Counts,
    size: (u32, u32),
    step: usize,
}

impl FakeHost {
    fn new(width: u32, height: u32, policy: RecoveryPolicy) -> Self {
        let mut host = Self {
            recovery: SurfaceRecovery::new(width, height, policy),
            assignment: SafeAssignment::new(),
            surface_outcomes: VecDeque::new(),
            device_results: VecDeque::new(),
            next_handle: 1,
            surface: 0,
            atlas: 0,
            pipeline: 0,
            cell_buffer_size: None,
            retired: HashSet::new(),
            queued: Vec::new(),
            counts: Counts::default(),
            size: (width, height),
            step: 0,
        };
        host.surface = host.handle();
        host.counts.surfaces_created += 1;
        host.build_device_resources();
        host.assignment.propose("scene-a");
        host
    }

    fn handle(&mut self) -> u64 {
        self.next_handle += 1;
        self.next_handle
    }

    fn build_device_resources(&mut self) {
        self.counts.devices_created += 1;
        self.atlas = self.handle();
        self.pipeline = self.handle();
        self.counts.atlases_built += 1;
        self.counts.pipelines_built += 1;
        self.cell_buffer_size = None;
    }

    fn touch(&self, handle: u64) {
        assert!(
            !self.retired.contains(&handle),
            "retired handle {handle} was accessed"
        );
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.size = (width, height);
        self.recovery.resize(width, height);
    }

    /// Performs one host action and records its generation and resource counts.
    fn step(&mut self) -> RecoveryAction {
        self.step += 1;
        let action = self.recovery.next_action();
        match action {
            RecoveryAction::Render(generation) => {
                self.touch(self.surface);
                self.touch(self.atlas);
                self.touch(self.pipeline);
                self.counts.renders += 1;
                if self.cell_buffer_size != Some(self.size) {
                    self.cell_buffer_size = Some(self.size);
                    self.counts.cell_buffers += 1;
                }
                let outcome = self.surface_outcomes.pop_front().unwrap_or(PRESENTED);
                if matches!(outcome, PresentOutcome::Presented { .. }) {
                    self.queued.push((generation, self.surface, self.atlas));
                }
                self.assignment.confirm(&self.recovery, generation, outcome);
                assert!(self.recovery.observe(generation, outcome));
            }
            RecoveryAction::ReconfigureSurface { width, height } => {
                self.touch(self.surface);
                self.counts.configurations += 1;
                self.recovery.surface_configured(width, height).unwrap();
            }
            RecoveryAction::RecreateSurface { width, height } => {
                self.retired.insert(self.surface);
                self.surface = self.handle();
                self.counts.surfaces_created += 1;
                self.counts.configurations += 1;
                self.recovery.surface_configured(width, height).unwrap();
            }
            RecoveryAction::RecreateDevice => {
                self.counts.device_requests += 1;
                match self.device_results.pop_front().unwrap_or(Ok(())) {
                    Ok(()) => {
                        self.retired.extend([self.atlas, self.pipeline]);
                        self.build_device_resources();
                        self.counts.configurations += 1;
                        let (width, height) = self.size;
                        self.recovery.device_recreated(width, height).unwrap();
                    }
                    Err(error) => {
                        self.recovery.device_failed(error);
                    }
                }
            }
            RecoveryAction::Wait | RecoveryAction::Fallback(_) | RecoveryAction::Stopped => {}
        }
        let generation = self.recovery.generation();
        // Idle steps are counted by the tests rather than logged one by one.
        if action == RecoveryAction::Wait {
            return action;
        }
        println!(
            "step={} action={action:?} generation=device:{}/surface:{} event={:?} counts={:?}",
            self.step,
            generation.device(),
            generation.surface(),
            self.recovery.last_event(),
            self.counts
        );
        action
    }

    /// Completes queued frames. Stale completions are rejected without touching their handles.
    fn complete_queued(&mut self) -> (usize, usize) {
        let mut accepted = 0;
        let mut rejected = 0;
        for (generation, surface, atlas) in std::mem::take(&mut self.queued) {
            if self.recovery.accept_completion(generation) {
                self.touch(surface);
                self.touch(atlas);
                accepted += 1;
            } else {
                rejected += 1;
            }
        }
        (accepted, rejected)
    }
}

fn generation_of(action: RecoveryAction) -> Generation {
    match action {
        RecoveryAction::Render(generation) => generation,
        other => panic!("expected a render action, got {other:?}"),
    }
}

#[test]
fn injected_lost_and_outdated_surfaces_recover_on_the_next_valid_generation() {
    let mut host = FakeHost::new(1280, 720, RecoveryPolicy::default());
    host.surface_outcomes.extend([
        PRESENTED,
        PresentOutcome::Recoverable(RecoverableReason::SurfaceOutdated),
        PRESENTED,
        PresentOutcome::Recoverable(RecoverableReason::SurfaceLost),
        PRESENTED,
        PresentOutcome::Recoverable(RecoverableReason::SurfaceTimeout),
        PresentOutcome::Presented { suboptimal: true },
        PRESENTED,
    ]);

    let first = generation_of(host.step());
    assert_eq!((first.device(), first.surface()), (1, 1));
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::Presented(first))
    );
    assert_eq!(host.assignment.safe(), Some(&"scene-a"));

    // Outdated: reconfigure the same live surface, then present on its next generation.
    host.assignment.propose("scene-b");
    assert_eq!(generation_of(host.step()), first);
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::RecoveryRequired(
            RecoverableReason::SurfaceOutdated
        ))
    );
    assert_eq!(host.assignment.safe(), Some(&"scene-a"));
    let old_surface = host.surface;
    assert_eq!(
        host.step(),
        RecoveryAction::ReconfigureSurface {
            width: 1280,
            height: 720
        }
    );
    assert_eq!(host.surface, old_surface, "outdated keeps the live surface");
    let reconfigured = host.recovery.generation();
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::SurfaceReconfigured(reconfigured))
    );
    assert_eq!(generation_of(host.step()), reconfigured);
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::Presented(reconfigured))
    );
    assert_eq!(host.assignment.safe(), Some(&"scene-b"));

    // Lost: the surface is replaced and the lost handle is retired, never reconfigured.
    assert_eq!(generation_of(host.step()), reconfigured);
    assert_eq!(
        host.step(),
        RecoveryAction::RecreateSurface {
            width: 1280,
            height: 720
        }
    );
    assert!(host.retired.contains(&old_surface));
    let recreated = host.recovery.generation();
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::SurfaceRecreated(recreated))
    );
    assert_eq!(recreated.device(), 1);
    assert!(recreated.surface() > reconfigured.surface());
    assert_eq!(generation_of(host.step()), recreated);
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::Presented(recreated))
    );

    // Timeout keeps the generation and is retried at the host's next scheduled render.
    assert_eq!(generation_of(host.step()), recreated);
    assert_eq!(
        host.recovery.next_action(),
        RecoveryAction::Render(recreated)
    );

    // Suboptimal is presented, then reconfigured.
    assert_eq!(generation_of(host.step()), recreated);
    assert!(matches!(
        host.recovery.next_action(),
        RecoveryAction::ReconfigureSurface { .. }
    ));
    host.step();
    let last = generation_of(host.step());
    assert!(last.surface() > recreated.surface());
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::Presented(last))
    );

    // Frames queued on retired surface generations are rejected; only the current one completes.
    assert_eq!(host.complete_queued(), (1, 4));
    let stats = host.recovery.stats();
    assert_eq!(stats.presented, 5);
    assert_eq!(stats.reconfigurations, 2);
    assert_eq!(stats.surface_recreations, 1);
    assert_eq!(stats.device_recreations, 0);
    assert_eq!(stats.stale_rejections, 4);
    assert_eq!(
        host.counts.devices_created, 1,
        "surface issues never churn devices"
    );
    assert_eq!(host.counts.surfaces_created, 2);
}

#[test]
fn zero_size_target_idles_for_sixty_simulated_seconds_then_resumes_on_new_generation() {
    let mut host = FakeHost::new(1920, 1080, RecoveryPolicy::default());
    let live = generation_of(host.step());
    host.complete_queued();
    host.resize(0, 0);
    assert_eq!(host.recovery.last_event(), Some(RecoveryEvent::Minimized));
    let counts = host.counts;
    let stats = host.recovery.stats();

    // 60 simulated seconds of 60 Hz scheduler deadlines.
    let ticks = 60 * 60;
    let mut idle = 0;
    for _ in 0..ticks {
        if host.step() == RecoveryAction::Wait {
            idle += 1;
        }
    }
    assert_eq!(idle, ticks);
    println!(
        "minimized for {ticks} simulated 60 Hz ticks: counts={:?}",
        host.counts
    );
    assert_eq!(
        host.counts, counts,
        "no render, device or buffer work while minimized"
    );
    assert_eq!(host.recovery.stats(), stats);
    assert_eq!(host.recovery.generation(), live);

    // Repeated zero-size reports are idempotent.
    host.resize(0, 720);
    assert_eq!(host.step(), RecoveryAction::Wait);
    assert_eq!(host.counts, counts);

    // Restoring at a new size reconfigures once and resumes on the next generation.
    host.resize(1280, 720);
    assert_eq!(
        host.step(),
        RecoveryAction::ReconfigureSurface {
            width: 1280,
            height: 720
        }
    );
    let resumed = generation_of(host.step());
    assert_eq!(resumed.device(), live.device());
    assert_eq!(resumed.surface(), live.surface() + 1);
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::Presented(resumed))
    );
    assert_eq!(host.counts.configurations, counts.configurations + 1);
    assert_eq!(host.counts.cell_buffers, counts.cell_buffers + 1);
    assert_eq!(host.counts.devices_created, 1);

    // Restoring at the configured size needs no reconfiguration.
    host.resize(0, 0);
    host.resize(1280, 720);
    assert_eq!(generation_of(host.step()), resumed);
    assert_eq!(host.counts.configurations, counts.configurations + 1);

    // A renderer-reported zero-sized skip also parks the loop until the next resize.
    host.surface_outcomes
        .push_back(PresentOutcome::Skipped(SkippedReason::ZeroSized));
    host.step();
    assert_eq!(host.recovery.last_event(), Some(RecoveryEvent::Minimized));
    let parked = host.counts;
    for _ in 0..ticks {
        assert_eq!(host.step(), RecoveryAction::Wait);
    }
    assert_eq!(host.counts, parked);
}

#[test]
fn device_loss_while_minimized_defers_replacement_until_restore() {
    let mut host = FakeHost::new(800, 600, RecoveryPolicy::default());
    host.surface_outcomes
        .push_back(PresentOutcome::Recoverable(RecoverableReason::DeviceLost));
    let lost = generation_of(host.step());
    host.resize(0, 0);
    let counts = host.counts;
    for _ in 0..3600 {
        assert_eq!(host.step(), RecoveryAction::Wait);
    }
    assert_eq!(host.counts, counts);
    host.resize(800, 600);
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    let replaced = generation_of(host.step());
    assert_eq!(replaced.device(), lost.device() + 1);
    assert_eq!(host.counts.devices_created, 2);
    assert_eq!(host.counts.device_requests, 1);
}

#[test]
fn device_loss_and_migration_reject_stale_frames_and_rebuild_resources() {
    let mut host = FakeHost::new(1280, 720, RecoveryPolicy::default());
    let first = generation_of(host.step());
    generation_of(host.step());
    let old_atlas = host.atlas;
    let old_pipeline = host.pipeline;
    host.surface_outcomes
        .push_back(PresentOutcome::Recoverable(RecoverableReason::DeviceLost));
    host.assignment.propose("scene-b");
    assert_eq!(generation_of(host.step()), first);
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::RecoveryRequired(
            RecoverableReason::DeviceLost
        ))
    );
    assert_eq!(host.assignment.safe(), Some(&"scene-a"));
    assert_eq!(host.recovery.next_action(), RecoveryAction::RecreateDevice);

    // Host-reported surface issues cannot bypass the pending device replacement.
    host.recovery.resize(1024, 768);
    host.size = (1024, 768);
    assert_eq!(host.recovery.surface_configured(1024, 768), None);
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    let replaced = host.recovery.generation();
    assert_eq!((replaced.device(), replaced.surface()), (2, 2));
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::DeviceRecreated(replaced))
    );
    assert!(host.retired.contains(&old_atlas) && host.retired.contains(&old_pipeline));
    assert_eq!(host.counts.atlases_built, 2);
    assert_eq!(host.counts.pipelines_built, 2);

    // Two frames queued on device 1 are stale: they are rejected without touching retired handles.
    assert_eq!(host.complete_queued(), (0, 2));
    assert!(!host.recovery.observe(first, PRESENTED));
    assert_eq!(
        host.recovery.next_action(),
        RecoveryAction::Render(replaced)
    );

    // The retained semantic assignment is redrawn on the new device.
    assert_eq!(host.assignment.current(), Some(&"scene-b"));
    assert_eq!(generation_of(host.step()), replaced);
    assert_eq!(host.assignment.safe(), Some(&"scene-b"));
    assert_eq!(host.complete_queued(), (1, 0));

    // Monitor migration on the same adapter reconfigures the surface without new device work.
    generation_of(host.step());
    host.recovery.migrate(Migration::Monitor);
    assert!(matches!(
        host.step(),
        RecoveryAction::ReconfigureSurface { .. }
    ));
    let moved = generation_of(host.step());
    assert_eq!(moved.device(), replaced.device());
    assert_eq!(moved.surface(), replaced.surface() + 1);
    assert_eq!(host.counts.devices_created, 2);
    assert_eq!(host.complete_queued(), (1, 1));

    // Adapter migration retires the device-local atlas and pipeline and rejects queued frames.
    generation_of(host.step());
    let adapter_atlas = host.atlas;
    host.recovery.migrate(Migration::Adapter);
    host.recovery.migrate(Migration::Monitor);
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    assert!(host.retired.contains(&adapter_atlas));
    let migrated = generation_of(host.step());
    assert_eq!(migrated.device(), 3);
    assert_eq!(host.complete_queued(), (1, 1));
    assert_eq!(host.counts.devices_created, 3);
    assert_eq!(host.counts.device_requests, 2);
    assert_eq!(host.recovery.stats().device_recreations, 2);
}

#[test]
fn device_recreation_failures_are_bounded_then_fall_back() {
    let policy = RecoveryPolicy::new(3, FallbackMode::StaticWallpaper);
    let mut host = FakeHost::new(1280, 720, policy);
    generation_of(host.step());
    host.surface_outcomes
        .push_back(PresentOutcome::Recoverable(RecoverableReason::DeviceLost));
    host.device_results
        .extend([Err(GpuUnavailable::DeviceRequestFailed); 5]);
    host.step();

    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::DeviceFailed {
            attempts: 1,
            error: GpuUnavailable::DeviceRequestFailed
        })
    );
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    let exhausted = GpuUnavailable::RecoveryExhausted { attempts: 3 };
    assert_eq!(
        host.recovery.last_event(),
        Some(RecoveryEvent::Fallback {
            mode: FallbackMode::StaticWallpaper,
            error: exhausted
        })
    );
    assert_eq!(
        host.recovery.fallback(),
        Some((FallbackMode::StaticWallpaper, exhausted))
    );
    assert!(exhausted.to_string().contains("retry"));

    // No further automatic attempts, renders or stale completions in fallback.
    let counts = host.counts;
    for _ in 0..1000 {
        assert_eq!(
            host.step(),
            RecoveryAction::Fallback(FallbackMode::StaticWallpaper)
        );
    }
    assert_eq!(host.counts, counts);
    assert_eq!(host.counts.device_requests, 3);
    assert_eq!(host.recovery.stats().device_failures, 3);
    assert_eq!(host.assignment.safe(), Some(&"scene-a"));

    // Only an explicit host retry starts one new bounded series.
    host.recovery.retry_gpu();
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    host.device_results.clear();
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    let recovered = generation_of(host.step());
    assert_eq!(recovered.device(), 2);
    assert_eq!(host.counts.device_requests, 6);
    assert_eq!(host.counts.devices_created, 2);
}

#[test]
fn no_adapter_exposes_explicit_fallback_and_leaves_host_stoppable() {
    let policy = RecoveryPolicy::new(3, FallbackMode::StaticWallpaper);
    let mut recovery = SurfaceRecovery::unavailable(GpuUnavailable::NoAdapter, policy);
    assert_eq!(
        recovery.next_action(),
        RecoveryAction::Fallback(FallbackMode::StaticWallpaper)
    );
    assert_eq!(
        recovery.last_event(),
        Some(RecoveryEvent::Fallback {
            mode: FallbackMode::StaticWallpaper,
            error: GpuUnavailable::NoAdapter
        })
    );
    let message = GpuUnavailable::NoAdapter.to_string();
    assert!(message.contains("no compatible GPU adapter"));
    assert!(message.contains("animated wallpaper rendering is disabled"));
    assert!(message.contains("install or enable a graphics driver"));
    assert!(!recovery.is_current(recovery.generation()));
    assert!(!recovery.observe(recovery.generation(), PRESENTED));
    recovery.resize(1920, 1080);
    assert_eq!(
        recovery.next_action(),
        RecoveryAction::Fallback(FallbackMode::StaticWallpaper)
    );
    recovery.stop();
    assert_eq!(recovery.next_action(), RecoveryAction::Stopped);
    assert_eq!(recovery.last_event(), Some(RecoveryEvent::Stopped));
    recovery.retry_gpu();
    recovery.migrate(Migration::Adapter);
    recovery.resize(10, 10);
    assert_eq!(recovery.next_action(), RecoveryAction::Stopped);

    // A missing adapter during device replacement falls back immediately, without retries.
    let mut host = FakeHost::new(640, 480, RecoveryPolicy::default());
    host.recovery.migrate(Migration::Adapter);
    host.device_results
        .push_back(Err(GpuUnavailable::NoAdapter));
    assert_eq!(host.step(), RecoveryAction::RecreateDevice);
    assert_eq!(
        host.recovery.next_action(),
        RecoveryAction::Fallback(FallbackMode::PreviewOnly)
    );
    assert_eq!(host.counts.device_requests, 1);
    host.recovery.stop();
    assert_eq!(host.step(), RecoveryAction::Stopped);

    // Stopping is also available while minimized.
    let mut minimized = SurfaceRecovery::new(0, 0, RecoveryPolicy::default());
    minimized.stop();
    assert_eq!(minimized.next_action(), RecoveryAction::Stopped);
}

#[test]
fn invalid_candidates_and_unexpected_reports_preserve_safe_state() {
    let mut recovery = SurfaceRecovery::new(320, 200, RecoveryPolicy::default());
    let mut assignment = SafeAssignment::new();
    let live = recovery.generation();
    assignment.propose(1);
    assert!(assignment.confirm(&recovery, live, PRESENTED));
    assignment.propose(2);
    assert!(!assignment.confirm(
        &recovery,
        live,
        PresentOutcome::Recoverable(RecoverableReason::SurfaceLost)
    ));
    assert_eq!(assignment.reject(), Some(2));
    assert_eq!(assignment.current(), Some(&1));

    // Unexpected recovery reports are rejected without advancing generations.
    assert_eq!(recovery.device_recreated(320, 200), None);
    assert_eq!(recovery.surface_configured(0, 200), None);
    assert_eq!(recovery.generation(), live);

    // A configuration for an older size advances the generation but still requires the new size.
    recovery.resize(640, 400);
    assert_eq!(
        recovery.surface_configured(320, 200).map(|g| g.surface()),
        Some(2)
    );
    assert_eq!(
        recovery.next_action(),
        RecoveryAction::ReconfigureSurface {
            width: 640,
            height: 400
        }
    );
    assignment.propose(3);
    assert!(!assignment.confirm(&recovery, live, PRESENTED));
    assert_eq!(assignment.safe(), Some(&1));
    assert_eq!(
        RecoveryPolicy::new(0, FallbackMode::PreviewOnly).max_device_attempts(),
        1
    );
}

fn capabilities(
    formats: &[wgpu::TextureFormat],
    present_modes: &[wgpu::PresentMode],
    alpha_modes: &[wgpu::CompositeAlphaMode],
) -> wgpu::SurfaceCapabilities {
    wgpu::SurfaceCapabilities {
        formats: formats.to_vec(),
        present_modes: present_modes.to_vec(),
        alpha_modes: alpha_modes.to_vec(),
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
    }
}

#[test]
fn surface_selection_uses_supported_conservative_defaults_only() {
    use wgpu::{CompositeAlphaMode as Alpha, PresentMode as Mode, TextureFormat as Format};
    let limits = wgpu::Limits::default();
    let caps = capabilities(
        &[
            Format::Rgba16Float,
            Format::Bgra8UnormSrgb,
            Format::Rgba8UnormSrgb,
        ],
        &[Mode::Mailbox, Mode::Immediate, Mode::Fifo],
        &[Alpha::PreMultiplied, Alpha::Opaque],
    );
    let selection = SurfaceSelection::select(&caps, &limits, AlphaPreference::Opaque).unwrap();
    assert_eq!(selection.format(), Format::Bgra8UnormSrgb);
    assert_eq!(selection.present_mode(), Mode::Fifo);
    assert_eq!(selection.alpha_mode(), Alpha::Opaque);
    let config = selection.configuration(1920, 1080).unwrap().unwrap();
    assert_eq!((config.width, config.height), (1920, 1080));
    assert_eq!(config.present_mode, Mode::Fifo);
    assert_eq!(config.usage, wgpu::TextureUsages::RENDER_ATTACHMENT);
    assert!(config.view_formats.is_empty());
    assert_eq!(selection.configuration(0, 1080), Ok(None));
    assert_eq!(selection.configuration(1920, 0), Ok(None));
    assert_eq!(
        selection.configuration(limits.max_texture_dimension_2d + 1, 1),
        Err(CapabilityError::ExtentTooLarge {
            width: limits.max_texture_dimension_2d + 1,
            height: 1,
            max: limits.max_texture_dimension_2d
        })
    );
    let premultiplied =
        SurfaceSelection::select(&caps, &limits, AlphaPreference::PreMultiplied).unwrap();
    assert_eq!(premultiplied.alpha_mode(), Alpha::PreMultiplied);
    let inherit = capabilities(&[Format::Rgba8UnormSrgb], &[Mode::Fifo], &[Alpha::Inherit]);
    assert_eq!(
        SurfaceSelection::select(&inherit, &limits, AlphaPreference::Opaque)
            .unwrap()
            .alpha_mode(),
        Alpha::Inherit
    );

    // Unsupported modes are rejected explicitly rather than force-enabled or substituted.
    let cases = [
        (
            capabilities(&[], &[Mode::Fifo], &[Alpha::Opaque]),
            AlphaPreference::Opaque,
            CapabilityError::IncompatibleSurface,
        ),
        (
            capabilities(
                &[Format::Rgba16Float, Format::Bgra8Unorm],
                &[Mode::Fifo],
                &[Alpha::Opaque],
            ),
            AlphaPreference::Opaque,
            CapabilityError::NoSupportedFormat,
        ),
        (
            capabilities(
                &[Format::Bgra8UnormSrgb],
                &[Mode::Mailbox, Mode::Immediate],
                &[Alpha::Opaque],
            ),
            AlphaPreference::Opaque,
            CapabilityError::NoSupportedPresentMode,
        ),
        (
            capabilities(
                &[Format::Bgra8UnormSrgb],
                &[Mode::Fifo],
                &[Alpha::Opaque, Alpha::Inherit],
            ),
            AlphaPreference::PreMultiplied,
            CapabilityError::UnsupportedAlphaMode(AlphaPreference::PreMultiplied),
        ),
        (
            capabilities(
                &[Format::Bgra8UnormSrgb],
                &[Mode::Fifo],
                &[Alpha::PostMultiplied],
            ),
            AlphaPreference::Opaque,
            CapabilityError::UnsupportedAlphaMode(AlphaPreference::Opaque),
        ),
    ];
    for (caps, alpha, expected) in cases {
        assert_eq!(
            SurfaceSelection::select(&caps, &limits, alpha),
            Err(expected)
        );
        assert!(!expected.to_string().is_empty());
    }
    let mut no_attachment =
        capabilities(&[Format::Bgra8UnormSrgb], &[Mode::Fifo], &[Alpha::Opaque]);
    no_attachment.usages = wgpu::TextureUsages::COPY_SRC;
    assert_eq!(
        SurfaceSelection::select(&no_attachment, &limits, AlphaPreference::Opaque),
        Err(CapabilityError::MissingRenderAttachment)
    );
}

#[test]
fn device_limits_are_checked_against_the_downlevel_baseline() {
    let adapter = wgpu::Limits::default();
    let required = required_device_limits(&adapter).unwrap();
    assert_eq!(
        required.max_texture_dimension_2d,
        adapter.max_texture_dimension_2d
    );
    assert_eq!(
        required.max_storage_buffers_per_shader_stage,
        wgpu::Limits::downlevel_defaults().max_storage_buffers_per_shader_stage
    );
    let error = required_device_limits(&wgpu::Limits::downlevel_webgl2_defaults()).unwrap_err();
    assert!(matches!(error, CapabilityError::AdapterLimit(_)));
    assert!(error.to_string().contains("update the graphics driver"));
    assert_eq!(
        GpuUnavailable::Unsupported(error).to_string(),
        error.to_string()
    );
}

fn native_device() -> (Arc<wgpu::Device>, Arc<wgpu::Queue>, wgpu::AdapterInfo) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::default());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("native evidence requires an available adapter; unavailable is not a pass");
    let required_limits = required_device_limits(&adapter.limits()).expect("baseline adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("ascii recovery evidence"),
            required_features: wgpu::Features::empty(),
            required_limits,
        },
        None,
    ))
    .expect("native evidence requires a compatible device");
    (Arc::new(device), Arc::new(queue), adapter.get_info())
}

fn offscreen_target(device: &wgpu::Device, size: GridSize) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("recovery evidence target"),
        size: wgpu::Extent3d {
            width: size.columns() * 8,
            height: size.rows() * 12,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

#[test]
#[ignore = "requires a real wgpu adapter; offscreen device replacement is not native surface evidence"]
fn offscreen_device_replacement_rebuilds_atlas_and_rejects_retired_generation() {
    let budget = Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 20_000_000);
    let token = Arc::new(CancellationToken::new());
    let config = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let table: Arc<GlyphTable> = Arc::new(
        build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &repertoire,
            &config,
            &budget,
            &token,
        )
        .unwrap(),
    );
    let size = GridSize::new(4, 4);
    let cells = (0..size.cell_count())
        .map(|index| AsciiCell::new((index % 3) as u32, [255, 255, 255, 255], [0, 0, 0, 255]))
        .collect();
    let frame = Arc::new(
        AsciiFrame::try_new(
            size,
            FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
            cells,
            table.glyphs().len() as u32,
            &budget,
            &token,
        )
        .unwrap(),
    );
    let mut assignment = SafeAssignment::new();
    assignment.propose(frame.clone());
    let (width, height) = (size.columns() * 8, size.rows() * 12);
    let mut recovery = SurfaceRecovery::new(width, height, RecoveryPolicy::default());

    let (device_a, queue_a, info_a) = native_device();
    println!("device_a={info_a:?}");
    let cache_a = Arc::new(AtlasCache::new(device_a.clone(), queue_a, 1 << 20));
    let status_a = DeviceStatus::new();
    let mut renderer_a = Renderer::new_with_cache(
        cache_a.clone(),
        table.clone(),
        budget,
        token.clone(),
        status_a.clone(),
    );
    let output_a = offscreen_target(&device_a, size);
    let first = recovery.generation();
    let target = RenderTarget::texture(&output_a, first.device(), first.surface());
    let outcome = renderer_a.present(&frame, &target).unwrap();
    assert_eq!(outcome, PRESENTED);
    assert!(assignment.confirm(&recovery, first, outcome));
    assert!(recovery.observe(first, outcome));
    assert_eq!(renderer_a.stats().atlas_textures, 1);
    let pipelines_a = renderer_a.stats().pipelines;
    assert!(pipelines_a > 0);
    println!(
        "generation={first:?} renderer_a={:?} cache_a_bytes={}",
        renderer_a.stats(),
        cache_a.resident_bytes()
    );

    status_a.mark_lost();
    let lost = renderer_a.present(&frame, &target).unwrap();
    assert_eq!(
        lost,
        PresentOutcome::Recoverable(RecoverableReason::DeviceLost)
    );
    assert!(recovery.observe(first, lost));
    assert_eq!(recovery.next_action(), RecoveryAction::RecreateDevice);

    // Retire device A's renderer and atlas generation before building replacements.
    drop(target);
    drop(renderer_a);
    let _ = device_a.poll(wgpu::Maintain::Wait);
    let retired_bytes = cache_a.reclaim_unused();
    assert!(retired_bytes > 0);
    assert_eq!(cache_a.resident_bytes(), 0);

    let (device_b, queue_b, info_b) = native_device();
    println!("device_b={info_b:?}");
    let cache_b = Arc::new(AtlasCache::new(device_b.clone(), queue_b, 1 << 20));
    let mut renderer_b =
        Renderer::new_with_cache(cache_b.clone(), table, budget, token, DeviceStatus::new());
    let output_b = offscreen_target(&device_b, size);
    let replaced = recovery.device_recreated(width, height).unwrap();
    assert_eq!((replaced.device(), replaced.surface()), (2, 2));
    assert!(
        !recovery.accept_completion(first),
        "device-A completion is stale"
    );
    assert_eq!(recovery.next_action(), RecoveryAction::Render(replaced));

    let retained = assignment.current().unwrap().clone();
    let target = RenderTarget::texture(&output_b, replaced.device(), replaced.surface());
    let outcome = renderer_b.present(&retained, &target).unwrap();
    assert_eq!(outcome, PRESENTED);
    assert!(recovery.observe(replaced, outcome));
    assert!(recovery.accept_completion(replaced));
    let stats = renderer_b.stats();
    assert_eq!(
        stats.atlas_textures, 1,
        "atlas rebuilt from the semantic table"
    );
    assert_eq!(
        stats.pipelines, pipelines_a,
        "pipelines rebuilt on the replacement device"
    );
    assert_eq!(cache_b.resident_bytes(), retired_bytes);
    println!(
        "generation={replaced:?} renderer_b={stats:?} cache_b_bytes={} retired_a_bytes={retired_bytes} recovery={:?}",
        cache_b.resident_bytes(),
        recovery.stats()
    );
}
