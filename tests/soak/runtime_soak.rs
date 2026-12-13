//! QA-005: deterministic resource-lifetime soak and fault-recovery harness for the runtime models.
//!
//! Scope and honesty: this drives the in-process budget, cancellation, generation, recovery and
//! storage models with a seeded fault schedule. It is NOT a native multi-output desktop soak:
//! no GPU, monitor, shell, worker process, suspend/resume or OS handle counter is exercised here.
//! Those observations are recorded as not-run in `tests/platform/recovery-soak.md`.
//!
//! Repeat count is `ASCIIWALL_SOAK_ITERATIONS` (default 3000). When `ASCIIWALL_SOAK_OUT` names a
//! file, the exact fault schedule and the sampled time series are written there as JSON lines.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

use ascii_runtime::{
    MemoryUsage, ResourceBudget, ResourceLimits,
    cancel::{CancelLevel, CancelReason, CancelScope, CommitOutcome, JobKind},
    recovery::{Control, available_controls},
    storage::{AtomicWriteStage, DirectoryInputs, ParsedToml, Storage, StorageRoots},
};
use toml::Value as TomlValue;

const OUTPUT_COUNTS: [usize; 2] = [2, 4];
const WARMUP_FRACTION: usize = 5; // first 1/5 of samples is warmup
const SAMPLE_EVERY: usize = 50;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Scene {
    Static,
    Video,
    Procedural,
}

impl Scene {
    fn usage(self) -> MemoryUsage {
        match self {
            Self::Static => MemoryUsage::new(4 << 20, 2 << 20),
            Self::Video => MemoryUsage::new(24 << 20, 16 << 20),
            Self::Procedural => MemoryUsage::new(8 << 20, 8 << 20),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fault {
    Apply,
    Seek,
    Loop,
    OutputChange,
    PermissionChange,
    ShellRestart,
    WorkerCrash,
    GpuLoss,
    MonitorUnplug,
    DiskFull,
    Cancellation,
    ControllerDeath,
    SuspendResume,
}

const FAULTS: [Fault; 13] = [
    Fault::Apply,
    Fault::Seek,
    Fault::Loop,
    Fault::OutputChange,
    Fault::PermissionChange,
    Fault::ShellRestart,
    Fault::WorkerCrash,
    Fault::GpuLoss,
    Fault::MonitorUnplug,
    Fault::DiskFull,
    Fault::Cancellation,
    Fault::ControllerDeath,
    Fault::SuspendResume,
];

/// Deterministic xorshift so the fault schedule is reproducible from its seed.
struct Schedule(u64);

impl Schedule {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[(self.next() % items.len() as u64) as usize]
    }
}

/// One sample of every counter the soak watches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Sample {
    iteration: usize,
    cpu_jobs: usize,
    decode_jobs: usize,
    outputs: usize,
    cpu_bytes: u64,
    gpu_bytes: u64,
    live_children: usize,
    retained_states: usize,
}

impl Sample {
    fn series(&self) -> [u64; 6] {
        [
            self.cpu_jobs as u64,
            self.decode_jobs as u64,
            self.outputs as u64,
            self.cpu_bytes,
            self.gpu_bytes,
            (self.live_children + self.retained_states) as u64,
        ]
    }
}

/// Classifies a series as sustained growth: after warmup, the end-window mean exceeds the
/// start-window mean AND the post-warmup series never returns to its post-warmup minimum in the
/// last window. Bounded oscillation (steady state) is not growth.
fn sustained_growth(values: &[u64]) -> bool {
    let warm = values.len() / WARMUP_FRACTION;
    let tail = &values[warm..];
    if tail.len() < 8 {
        return false;
    }
    let window = tail.len() / 4;
    let min_first = *tail[..window].iter().min().unwrap();
    let max_first = *tail[..window].iter().max().unwrap();
    let min_last = *tail[tail.len() - window..].iter().min().unwrap();
    // Growth: even the lowest late value sits above the highest early value.
    min_last > max_first && min_last > min_first
}

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("asciiwall-qa005-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temporary soak directory");
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn roots(base: &Path) -> StorageRoots {
    StorageRoots::resolve(
        "org.astraive.asciiwall",
        &DirectoryInputs::Linux {
            home: base.join("home"),
            config_home: Some(base.join("xdg-config")),
            data_home: Some(base.join("xdg-data")),
            cache_home: Some(base.join("xdg-cache")),
            runtime_dir: Some(base.join("xdg-runtime")),
        },
    )
    .expect("portable storage roots")
}

fn table_ok(value: &TomlValue) -> Result<(), &'static str> {
    matches!(value, TomlValue::Table(_))
        .then_some(())
        .ok_or("configuration must be a TOML table")
}

fn config(theme: &str) -> ParsedToml {
    ParsedToml::from_toml(format!("theme = \"{theme}\"\n").as_bytes()).expect("config")
}

fn save(
    storage: &Storage,
    config: &ParsedToml,
    hook: impl FnMut(AtomicWriteStage) -> io::Result<()>,
) -> Result<(), ascii_runtime::storage::StorageError> {
    let current = storage.load_config(table_ok)?;
    storage.save_config_with_hook(
        current.as_ref().map(ParsedToml::as_bytes),
        config,
        table_ok,
        hook,
    )
}

/// One simulated output: its scene permit plus per-output job scope.
struct OutputSlot {
    scene: Scene,
    memory: ascii_runtime::MemoryPermit,
    _output: ascii_runtime::ConcurrencyPermit,
    decode: Option<ascii_runtime::ConcurrencyPermit>,
    job: CancelScope,
}

struct World {
    budget: ResourceBudget,
    app: CancelScope,
    assignment: CancelScope,
    slots: Vec<OutputSlot>,
    scenes: Vec<Scene>,
    stale_commits_accepted: usize,
    stale_commits_rejected: usize,
}

impl World {
    fn new(outputs: usize) -> Self {
        let limits = ResourceLimits::new(8, outputs, outputs, 512 << 20, 256 << 20);
        let app = CancelScope::application();
        let assignment = app.child(CancelLevel::Assignment).unwrap();
        let mut world = Self {
            budget: ResourceBudget::new(limits),
            app,
            assignment,
            slots: Vec::new(),
            scenes: [Scene::Static, Scene::Video, Scene::Procedural]
                .into_iter()
                .cycle()
                .take(outputs)
                .collect(),
            stale_commits_accepted: 0,
            stale_commits_rejected: 0,
        };
        world.populate();
        world
    }

    fn open_slot(&self, scene: Scene) -> Option<OutputSlot> {
        let output = self.budget.try_acquire_output().ok()?;
        let memory = self.budget.try_reserve_memory(scene.usage()).ok()?;
        let decode = if scene == Scene::Video {
            Some(self.budget.try_acquire_decode().ok()?)
        } else {
            None
        };
        let source = self.assignment.child(CancelLevel::Source).ok()?;
        let job = source.child(CancelLevel::Job(JobKind::Frame)).ok()?;
        Some(OutputSlot {
            scene,
            memory,
            _output: output,
            decode,
            job,
        })
    }

    fn populate(&mut self) {
        self.slots.clear();
        for scene in self.scenes.clone() {
            if let Some(slot) = self.open_slot(scene) {
                self.slots.push(slot);
            }
        }
    }

    /// Stale work must never publish: commit through every job scope after a teardown.
    fn probe_stale(&mut self, stale: &[CancelScope]) {
        for job in stale {
            match job.commit(0_u8, |v| v) {
                CommitOutcome::Committed(_) => self.stale_commits_accepted += 1,
                CommitOutcome::Discarded(_) => self.stale_commits_rejected += 1,
            }
        }
    }

    /// Cancels the assignment generation, rejecting every outstanding commit, then rebuilds.
    fn supersede(&mut self, reason: CancelReason) {
        let stale: Vec<CancelScope> = self.slots.iter().map(|s| s.job.clone()).collect();
        self.assignment.cancel(reason);
        self.probe_stale(&stale);
        self.slots.clear();
        self.assignment = self.app.child(CancelLevel::Assignment).unwrap();
        self.populate();
    }

    fn sample(&self, iteration: usize) -> Sample {
        let snap = self.budget.snapshot();
        Sample {
            iteration,
            cpu_jobs: snap.cpu_jobs,
            decode_jobs: snap.decode_jobs,
            outputs: snap.outputs,
            cpu_bytes: snap.memory.cpu_bytes,
            gpu_bytes: snap.memory.gpu_bytes,
            live_children: self.assignment.live_children() + self.app.live_children(),
            retained_states: self.slots.len(),
        }
    }

    fn apply_one(&mut self, index: usize, next: Scene) {
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };
        // Transition keeps the old scene charged while the candidate is also charged.
        let new_permit = self
            .budget
            .try_begin_transition(&mut slot.memory, next.usage())
            .ok()
            .map(ascii_runtime::TransitionMemoryPermit::complete);
        let ok = new_permit.is_some();
        if let Some(new_permit) = new_permit {
            slot.memory = new_permit; // old charge was released by complete()
        }
        if ok {
            slot.scene = next;
            slot.decode = if next == Scene::Video {
                slot.decode
                    .take()
                    .or_else(|| self.budget.try_acquire_decode().ok())
            } else {
                None
            };
        }
    }
}

struct Outcome {
    samples: Vec<Sample>,
    schedule: Vec<(usize, Fault)>,
    disk_full_rejected: usize,
    stale_accepted: usize,
    stale_rejected: usize,
    peak_cpu_bytes: u64,
    peak_gpu_bytes: u64,
    limits: ResourceLimits,
}

fn run_soak(outputs: usize, iterations: usize, seed: u64) -> Outcome {
    let temp = TempDir::new();
    let storage = Storage::new(roots(temp.path()));
    save(&storage, &config("original"), |_| Ok(())).expect("seed user config");
    let original = fs::read(storage.config_path()).expect("original bytes");

    let mut world = World::new(outputs);
    let limits = ResourceLimits::new(8, outputs, outputs, 512 << 20, 256 << 20);
    let mut schedule = Schedule(seed);
    let mut samples = Vec::new();
    let mut log = Vec::new();
    let mut disk_full_rejected = 0;
    let (mut peak_cpu, mut peak_gpu) = (0, 0);

    for i in 0..iterations {
        let fault = schedule.pick(&FAULTS);
        log.push((i, fault));
        match fault {
            Fault::Apply => {
                let slot = (schedule.next() % outputs as u64) as usize;
                let scene = schedule.pick(&[Scene::Static, Scene::Video, Scene::Procedural]);
                world.apply_one(slot, scene);
            }
            Fault::Seek | Fault::Loop => {
                // A seek/loop restarts the per-output job under the same assignment generation.
                let slot = (schedule.next() % outputs as u64) as usize;
                if let Some(s) = world.slots.get_mut(slot) {
                    let old = s.job.clone();
                    old.cancel(CancelReason::Superseded);
                    let source = world.assignment.child(CancelLevel::Source).unwrap();
                    s.job = source.child(CancelLevel::Job(JobKind::Frame)).unwrap();
                    world.probe_stale(&[old]);
                }
            }
            Fault::OutputChange | Fault::MonitorUnplug => {
                // Drop one output (unplug), then replug it: the slot count stays bounded.
                if !world.slots.is_empty() {
                    let victim = (schedule.next() % world.slots.len() as u64) as usize;
                    let gone = world.slots.remove(victim);
                    let stale = [gone.job.clone()];
                    gone.job.cancel(CancelReason::Superseded);
                    drop(gone);
                    world.probe_stale(&stale);
                }
                if fault == Fault::OutputChange {
                    let scene = schedule.pick(&[Scene::Static, Scene::Video, Scene::Procedural]);
                    if let Some(slot) = world.open_slot(scene) {
                        world.slots.push(slot);
                    }
                }
            }
            Fault::PermissionChange | Fault::SuspendResume => {
                let reason = if fault == Fault::PermissionChange {
                    CancelReason::PermissionRevoked
                } else {
                    CancelReason::Superseded
                };
                let stale: Vec<CancelScope> = world.slots.iter().map(|s| s.job.clone()).collect();
                world.assignment.invalidate_children(reason).unwrap();
                world.probe_stale(&stale);
                let source = world.assignment.child(CancelLevel::Source).unwrap();
                for s in &mut world.slots {
                    s.job = source.child(CancelLevel::Job(JobKind::Frame)).unwrap();
                }
            }
            Fault::ShellRestart | Fault::WorkerCrash | Fault::Cancellation => {
                let reason = match fault {
                    Fault::ShellRestart => CancelReason::Stop,
                    Fault::WorkerCrash => CancelReason::WorkerTimeout,
                    _ => CancelReason::Stop,
                };
                world.supersede(reason);
            }
            Fault::GpuLoss => {
                // All GPU residency is lost: every scene permit is released and rebuilt.
                world.supersede(CancelReason::Superseded);
            }
            Fault::ControllerDeath => {
                let stale: Vec<CancelScope> = world.slots.iter().map(|s| s.job.clone()).collect();
                world.app.cancel(CancelReason::ControllerLost);
                world.probe_stale(&stale);
                world.slots.clear();
                // Relaunched controller starts a fresh application scope.
                world.app = CancelScope::application();
                world.assignment = world.app.child(CancelLevel::Assignment).unwrap();
                world.populate();
            }
            Fault::DiskFull => {
                let before = fs::read(storage.config_path()).unwrap();
                let result = save(&storage, &config("interrupted"), |stage| {
                    if stage == AtomicWriteStage::TemporarySynced {
                        Err(io::Error::other("injected disk full"))
                    } else {
                        Ok(())
                    }
                });
                assert!(
                    result.is_err(),
                    "injected disk-full must surface a typed error"
                );
                disk_full_rejected += 1;
                assert_eq!(
                    fs::read(storage.config_path()).unwrap(),
                    before,
                    "user settings survive an interrupted write at iteration {i}"
                );
                assert_eq!(before, original, "original config bytes unchanged");
            }
        }

        // Invariants checked every iteration, not just at samples.
        let snap = world.budget.snapshot();
        assert!(snap.cpu_jobs <= limits.cpu_jobs, "cpu jobs over cap at {i}");
        assert!(
            snap.decode_jobs <= limits.decode_jobs,
            "decode over cap at {i}"
        );
        assert!(snap.outputs <= limits.outputs, "outputs over cap at {i}");
        assert!(
            snap.memory.cpu_bytes <= limits.cpu_memory_bytes,
            "cpu bytes over cap at {i}"
        );
        assert!(
            snap.memory.gpu_bytes <= limits.gpu_memory_bytes,
            "gpu bytes over cap at {i}"
        );
        assert!(
            world.slots.len() <= outputs,
            "retained states over cap at {i}"
        );
        assert!(
            available_controls(false).contains(&Control::CliStop),
            "stop reachable without tray"
        );
        peak_cpu = peak_cpu.max(snap.memory.cpu_bytes);
        peak_gpu = peak_gpu.max(snap.memory.gpu_bytes);
        if i % SAMPLE_EVERY == 0 {
            samples.push(world.sample(i));
        }
    }

    // Teardown returns every counter to zero: nothing leaks past the world.
    let stale_accepted = world.stale_commits_accepted;
    let stale_rejected = world.stale_commits_rejected;
    let budget = world.budget.clone();
    drop(world);
    let end = budget.snapshot();
    assert_eq!(
        (end.cpu_jobs, end.decode_jobs, end.outputs, end.memory),
        (0, 0, 0, MemoryUsage::new(0, 0)),
        "all permits released after teardown"
    );
    Outcome {
        samples,
        schedule: log,
        disk_full_rejected,
        stale_accepted,
        stale_rejected,
        peak_cpu_bytes: peak_cpu,
        peak_gpu_bytes: peak_gpu,
        limits,
    }
}

fn iterations() -> usize {
    std::env::var("ASCIIWALL_SOAK_ITERATIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n| *n >= 100)
        .unwrap_or(3000)
}

fn write_receipt(outputs: usize, seed: u64, elapsed_ms: u128, outcome: &Outcome) {
    let Ok(path) = std::env::var("ASCIIWALL_SOAK_OUT") else {
        return;
    };
    let mut lines = vec![format!(
        "{{\"kind\":\"header\",\"outputs\":{outputs},\"seed\":{seed},\"iterations\":{},\"duration_ms\":{elapsed_ms},\"stale_accepted\":{},\"stale_rejected\":{},\"disk_full_rejected\":{}}}",
        outcome.schedule.len(),
        outcome.stale_accepted,
        outcome.stale_rejected,
        outcome.disk_full_rejected
    )];
    // Compact exact fault schedule: indexes into FAULTS, one per iteration.
    let codes: Vec<String> = outcome
        .schedule
        .iter()
        .map(|(_, fault)| FAULTS.iter().position(|f| f == fault).unwrap().to_string())
        .collect();
    lines.push(format!(
        "{{\"kind\":\"schedule\",\"faults\":{:?},\"codes\":\"{}\"}}",
        FAULTS.map(|f| format!("{f:?}")),
        codes.join(",")
    ));
    for s in &outcome.samples {
        lines.push(format!(
            "{{\"kind\":\"sample\",\"i\":{},\"cpu_jobs\":{},\"decode_jobs\":{},\"outputs\":{},\"cpu_bytes\":{},\"gpu_bytes\":{},\"live_children\":{},\"retained\":{}}}",
            s.iteration, s.cpu_jobs, s.decode_jobs, s.outputs, s.cpu_bytes, s.gpu_bytes,
            s.live_children, s.retained_states
        ));
    }
    let mut existing = fs::read_to_string(&path).unwrap_or_default();
    existing.push_str(&lines.join("\n"));
    existing.push('\n');
    fs::write(path, existing).expect("write soak receipt");
}

#[test]
fn soak_two_and_four_outputs_stays_bounded_and_rejects_stale_work() {
    let iterations = iterations();
    for outputs in OUTPUT_COUNTS {
        let seed = 0x5EED_0005 + outputs as u64;
        let started = Instant::now();
        let outcome = run_soak(outputs, iterations, seed);
        write_receipt(outputs, seed, started.elapsed().as_millis(), &outcome);

        assert_eq!(outcome.schedule.len(), iterations);
        assert_eq!(
            outcome.stale_accepted, 0,
            "a stale generation published output"
        );
        assert!(
            outcome.stale_rejected > 0,
            "schedule must exercise stale rejection"
        );
        assert!(
            outcome.disk_full_rejected > 0,
            "schedule must exercise disk-full"
        );
        assert!(outcome.peak_cpu_bytes <= outcome.limits.cpu_memory_bytes);
        assert!(outcome.peak_gpu_bytes <= outcome.limits.gpu_memory_bytes);
        for fault in FAULTS {
            assert!(
                outcome.schedule.iter().any(|(_, f)| *f == fault),
                "fault {fault:?} never scheduled"
            );
        }
        for (index, name) in [
            "cpu_jobs",
            "decode_jobs",
            "outputs",
            "cpu_bytes",
            "gpu_bytes",
            "retained",
        ]
        .iter()
        .enumerate()
        {
            let series: Vec<u64> = outcome.samples.iter().map(|s| s.series()[index]).collect();
            assert!(
                !sustained_growth(&series),
                "{name} shows sustained growth with {outputs} outputs (seed {seed})"
            );
        }
    }
}

#[test]
fn identical_seed_reproduces_the_fault_schedule() {
    let a = run_soak(2, 300, 0xABCD);
    let b = run_soak(2, 300, 0xABCD);
    assert_eq!(
        a.schedule, b.schedule,
        "fault schedule must be reproducible from its seed"
    );
    assert_eq!(
        a.samples, b.samples,
        "resource series must be reproducible from its seed"
    );
}

#[test]
fn growth_classifier_flags_leaks_and_accepts_bounded_oscillation() {
    let leaking: Vec<u64> = (0..200).map(|i| 100 + i).collect();
    assert!(sustained_growth(&leaking));
    let steady: Vec<u64> = (0..200)
        .map(|i| if i % 2 == 0 { 100 } else { 300 })
        .collect();
    assert!(!sustained_growth(&steady));
    let warmup_then_flat: Vec<u64> = (0..200).map(|i| (i.min(30)) as u64 * 10).collect();
    assert!(!sustained_growth(&warmup_then_flat));
    let step_leak: Vec<u64> = (0..200).map(|i| 100 + (i / 20) * 5).collect();
    assert!(sustained_growth(&step_leak));
}

#[test]
fn injected_leak_is_detected_by_the_ledger() {
    // A deliberately leaked permit must show up as nonzero end-of-run counters.
    let budget = ResourceBudget::new(ResourceLimits::new(2, 2, 2, 1 << 20, 1 << 20));
    let leaked = budget
        .try_reserve_memory(MemoryUsage::new(1024, 0))
        .unwrap();
    std::mem::forget(leaked);
    assert_eq!(budget.snapshot().memory, MemoryUsage::new(1024, 0));
}

#[test]
fn stop_and_safe_controls_stay_reachable_without_tray() {
    let controls = available_controls(false);
    assert!(!controls.contains(&Control::TrayMenu));
    for required in [
        Control::CliStop,
        Control::CliQuit,
        Control::RelaunchSettings,
    ] {
        assert!(
            controls.contains(&required),
            "{required:?} unreachable without tray"
        );
    }
}
