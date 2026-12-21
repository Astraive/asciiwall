//! `asciiwall dev`: watch a scene project, rebuild on save and hot-reload a preview (SDK-009).
//!
//! Watching follows `ascii_runtime::source_watch` exactly, because it *is* that watcher: the
//! entry module and the stylesheet are selected files of one [`SourceWatcher`]. Their size and
//! modification stamps are polled every few milliseconds (no native watcher, no extra thread
//! per file); a changed stamp is a hint. The watcher debounces hints (quiet period, capped by a
//! maximum wait), re-canonicalizes the path (a path swapped to another file is refused), waits
//! for a stable stamp across one quiet period and across the read, caps the bytes read, and
//! keeps the last adopted bytes when a file is missing, empty, unreadable or too large.
//!
//! Every adopted change asks for a build of the latest bytes of all sources. Builds run on one
//! worker thread: at most one build is in flight and at most one is queued, so an edit storm
//! costs at most two builds. A build that fails (diagnostics, or a scene that does not activate
//! at the preview grid) never replaces the last good scene: its diagnostics are printed and the
//! preview shows a one-line banner. A good build is swapped in atomically: the next frame plays
//! it, with the parameter overrides given by `--param` kept by id while the parameter still
//! exists with a compatible type.
//!
//! The preview is an ordinary top-level window (Windows), never a desktop host: no wallpaper is
//! applied and the running daemon is not contacted. `--viewports` plus the V key cycles
//! emulated `SceneViewport`s, so breakpoints can be checked without changing the monitor.
//! Nothing opens a socket, reads the network or starts a process.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, FrameMetadata, Generation, GlyphTableId,
};
use ascii_program::{ParamDecl, ParamValue};
use ascii_runtime::invalidation::SettingsFingerprint;
use ascii_runtime::source_watch::{
    FileStamp, FsError, LocalSourceFs, PollOutcome, ReloadContext, ReloadOutcome, SourceFs,
    SourceId, SourceWatchLimits, SourceWatcher, ValidatedCandidate,
};
use ascii_scene::{CharFrame, PlayerOptions, ScenePlayer};
use serde_json::{Value, json};

use crate::arguments::DevArgs;
use crate::author::{self, Project, SourceBytes, Sources, display};
use crate::diagnostic::{CliError, strip_terminal_controls};
use crate::scene_test::{self, Viewport};
use crate::{ExecutionError, write_success_status};

/// Timing of the watch loop.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WatchTiming {
    /// Interval between stamp probes.
    pub poll: Duration,
    /// Quiet period after the latest change (and the stability interval).
    pub debounce: Duration,
    /// Upper bound from the first change to the first read.
    pub max_wait: Duration,
}

impl WatchTiming {
    /// The interactive defaults: a save is read within about 120 ms of the last write.
    pub(crate) const INTERACTIVE: Self = Self {
        poll: Duration::from_millis(25),
        debounce: Duration::from_millis(60),
        max_wait: Duration::from_millis(750),
    };
}

/// Which source a watched file is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Role {
    Script,
    Stylesheet,
}

struct Watched {
    id: SourceId,
    role: Role,
    path: PathBuf,
    /// Project-relative name for messages.
    name: String,
    last_stamp: Option<Result<FileStamp, FsError>>,
    /// The latest adopted (stable, complete, bounded) bytes.
    bytes: Option<SourceBytes>,
}

/// A good build, ready to play.
pub(crate) struct GoodScene {
    /// Build generation (1 for the first build of the session).
    pub generation: u64,
    pub scene: ascii_package::Scene,
    pub decls: Vec<ParamDecl>,
    pub scene_sha256: String,
}

/// What happened during one [`DevSession::tick`].
#[derive(Debug)]
pub(crate) enum DevEvent {
    /// A build of the latest sources started.
    Building { generation: u64 },
    /// A build succeeded and is the new good scene.
    Built {
        generation: u64,
        millis: u128,
        /// Rendered warnings, if any.
        warnings: String,
        sha256: String,
        /// Time from the first file change this build includes to its completion.
        since_change: Option<Duration>,
    },
    /// A build failed; the last good scene is kept.
    Failed {
        generation: u64,
        rendered: String,
        diagnostics: Vec<Value>,
    },
    /// A watched file cannot be used right now; its last good bytes are kept.
    Retained { file: String, reason: String },
}

impl std::fmt::Debug for GoodScene {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GoodScene")
            .field("generation", &self.generation)
            .field("scene_sha256", &self.scene_sha256)
            .finish_non_exhaustive()
    }
}

struct BuildRequest {
    generation: u64,
    sources: Sources,
}

/// A build on the worker: its generation, start and the first change it includes.
#[derive(Clone, Copy)]
struct InFlight {
    generation: u64,
    changed_at: Option<Instant>,
}

enum BuildResult {
    Good(Arc<GoodScene>, String, u128),
    Failed(String, Vec<Value>),
    Cancelled,
}

/// The watch-and-rebuild state machine of `asciiwall dev`, independent of any window.
pub(crate) struct DevSession {
    watcher: SourceWatcher,
    files: Vec<Watched>,
    timing: WatchTiming,
    start: Instant,
    requests: Sender<BuildRequest>,
    results: Receiver<(u64, BuildResult)>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Set when the session ends: stops a running build without touching the CLI's token.
    stop: Arc<AtomicBool>,
    in_flight: Option<InFlight>,
    queued: bool,
    /// The first change not yet included in a started build.
    changed_at: Option<Instant>,
    generation: u64,
    good: Option<Arc<GoodScene>>,
    /// Builds started, for tests and the edit-storm bound.
    builds_started: u64,
}

impl DevSession {
    /// Selects the project's sources and schedules the first build.
    pub(crate) fn new(
        project: Project,
        timing: WatchTiming,
        cancel: Arc<CancellationToken>,
    ) -> Result<Self, CliError> {
        let limits = SourceWatchLimits {
            max_sources: 2,
            max_source_bytes: author::MAX_STYLESHEET_BYTES
                .max(ascii_author::TsLimits::DEFAULT.max_source_bytes)
                as u64,
            debounce: timing.debounce,
            max_wait: timing.max_wait,
            retry_interval: timing.debounce,
            max_retry_interval: Duration::from_secs(2),
            ..SourceWatchLimits::default()
        };
        let context = ReloadContext::new(Generation::INITIAL, SettingsFingerprint::new(0, 0), 0);
        let mut watcher = SourceWatcher::new(limits, context).map_err(|_| {
            CliError::dynamic(15, "dev.internal", "internal", "invalid watch limits")
        })?;
        let fs = LocalSourceFs;
        let mut files = Vec::new();
        let mut selected = vec![(Role::Script, project.entry.clone(), project.entry_path())];
        if let (Some(name), Some(path)) = (project.stylesheet.clone(), project.stylesheet_path()) {
            selected.push((Role::Stylesheet, name, path));
        }
        for (role, name, path) in selected {
            let path = std::path::absolute(&path)
                .map_err(|error| author::io_error("cannot resolve a source path", &error))?;
            let id = watcher.select_file(&fs, &path, Vec::new()).map_err(|_| {
                CliError::dynamic(
                    8,
                    "build.source-missing",
                    "io",
                    format!("cannot watch {name}: the file must exist and be a regular file"),
                )
            })?;
            files.push(Watched {
                id,
                role,
                last_stamp: Some(fs.stamp(&path)),
                path,
                name,
                bytes: None,
            });
        }
        let (requests, worker_requests) = mpsc::channel::<BuildRequest>();
        let (worker_results, results) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_project = project.clone();
        let worker = std::thread::Builder::new()
            .name("asciiwall-dev-build".to_owned())
            .spawn(move || {
                while let Ok(request) = worker_requests.recv() {
                    let started = Instant::now();
                    let result = build_once(
                        &worker_project,
                        request.sources,
                        &|| cancel.is_cancelled() || worker_stop.load(Ordering::Acquire),
                        request.generation,
                        started,
                    );
                    if worker_results.send((request.generation, result)).is_err() {
                        return;
                    }
                }
            })
            .map_err(|_| {
                CliError::dynamic(
                    15,
                    "dev.internal",
                    "internal",
                    "cannot start the build worker",
                )
            })?;
        let start = Instant::now();
        for file in &files {
            watcher.request_reload(file.id, Duration::ZERO);
        }
        Ok(Self {
            watcher,
            files,
            timing,
            start,
            requests,
            results,
            worker: Some(worker),
            stop,
            in_flight: None,
            queued: false,
            changed_at: None,
            generation: 0,
            good: None,
            builds_started: 0,
        })
    }

    /// The last good scene.
    pub(crate) fn good(&self) -> Option<Arc<GoodScene>> {
        self.good.clone()
    }

    /// Whether a build is running or queued.
    #[cfg(test)]
    pub(crate) const fn busy(&self) -> bool {
        self.in_flight.is_some() || self.queued
    }

    #[cfg(test)]
    pub(crate) const fn builds_started(&self) -> u64 {
        self.builds_started
    }

    pub(crate) const fn poll_interval(&self) -> Duration {
        self.timing.poll
    }

    /// Probes stamps, runs due watcher reads, starts builds and collects finished ones.
    pub(crate) fn tick(&mut self) -> Vec<DevEvent> {
        let now = self.start.elapsed();
        let fs = LocalSourceFs;
        let mut events = Vec::new();
        for file in &mut self.files {
            let stamp = Some(fs.stamp(&file.path));
            if stamp != file.last_stamp {
                file.last_stamp = stamp;
                self.watcher.notify(&file.path, now);
                self.changed_at.get_or_insert_with(Instant::now);
            }
        }
        let mut changed = false;
        for outcome in self.watcher.poll(&fs, now) {
            match outcome {
                PollOutcome::Job(job) => {
                    let (ticket, _, bytes) = job.into_parts();
                    let source = ticket.source();
                    if let ReloadOutcome::Adopted(adoption) = self.watcher.complete(
                        ticket,
                        Ok(ValidatedCandidate {
                            references: Vec::new(),
                            payload: bytes,
                        }),
                    ) && let Some(file) = self.files.iter_mut().find(|file| file.id == source)
                    {
                        let limit = match file.role {
                            Role::Script => ascii_author::TsLimits::DEFAULT.max_source_bytes,
                            Role::Stylesheet => author::MAX_STYLESHEET_BYTES,
                        };
                        file.bytes = Some(if adoption.payload.len() > limit {
                            SourceBytes::TooLarge(adoption.payload.len() as u64)
                        } else {
                            SourceBytes::Text(adoption.payload)
                        });
                        changed = true;
                    }
                }
                PollOutcome::Retained(source, reason) => {
                    if let Some(file) = self.files.iter().find(|file| file.id == source) {
                        events.push(DevEvent::Retained {
                            file: file.name.clone(),
                            reason: reason.to_string(),
                        });
                    }
                }
                PollOutcome::Denied(source, change) => {
                    if let Some(file) = self.files.iter().find(|file| file.id == source) {
                        events.push(DevEvent::Retained {
                            file: file.name.clone(),
                            reason: change.explain(),
                        });
                    }
                }
                PollOutcome::Settling(_) | PollOutcome::Unchanged(_) => {}
            }
        }
        if changed {
            if self.in_flight.is_some() {
                self.queued = true;
            } else {
                self.start_build(&mut events);
            }
        }
        while let Ok((generation, result)) = self.results.try_recv() {
            let mut changed_at = None;
            if let Some(build) = self
                .in_flight
                .filter(|build| build.generation == generation)
            {
                changed_at = build.changed_at;
                self.in_flight = None;
            }
            match result {
                BuildResult::Good(scene, warnings, millis) => {
                    events.push(DevEvent::Built {
                        generation,
                        millis,
                        warnings,
                        sha256: scene.scene_sha256.clone(),
                        since_change: changed_at.map(|at| at.elapsed()),
                    });
                    self.good = Some(scene);
                }
                BuildResult::Failed(rendered, diagnostics) => events.push(DevEvent::Failed {
                    generation,
                    rendered,
                    diagnostics,
                }),
                BuildResult::Cancelled => {}
            }
            if self.queued && self.in_flight.is_none() {
                self.queued = false;
                self.start_build(&mut events);
            }
        }
        events
    }

    fn start_build(&mut self, events: &mut Vec<DevEvent>) {
        let Some(script) = self
            .files
            .iter()
            .find(|file| file.role == Role::Script)
            .and_then(|file| file.bytes.clone())
        else {
            return;
        };
        let stylesheet = match self.files.iter().find(|file| file.role == Role::Stylesheet) {
            Some(file) => match &file.bytes {
                Some(bytes) => Some(bytes.clone()),
                // The stylesheet has not been read yet: build once it is.
                None => return,
            },
            None => None,
        };
        self.generation += 1;
        self.builds_started += 1;
        let request = BuildRequest {
            generation: self.generation,
            sources: Sources { script, stylesheet },
        };
        if self.requests.send(request).is_ok() {
            self.in_flight = Some(InFlight {
                generation: self.generation,
                changed_at: self.changed_at.take(),
            });
            events.push(DevEvent::Building {
                generation: self.generation,
            });
        }
    }
}

impl Drop for DevSession {
    fn drop(&mut self) {
        // Closing the request channel ends the worker after its current build.
        let (closed, _) = mpsc::channel();
        self.requests = closed;
        if let Some(worker) = self.worker.take() {
            self.stop.store(true, Ordering::Release);
            let _ = worker.join();
        }
    }
}

fn build_once(
    project: &Project,
    sources: Sources,
    cancelled: &(dyn Fn() -> bool + Sync),
    generation: u64,
    started: Instant,
) -> BuildResult {
    let Some(compiled) = author::compile(project, sources, cancelled) else {
        return BuildResult::Cancelled;
    };
    let Some(build) = compiled
        .output
        .build
        .as_ref()
        .filter(|_| !compiled.output.has_errors())
    else {
        return BuildResult::Failed(compiled.render_human(true), compiled.diagnostics_json());
    };
    let scene = match ascii_package::validate_scene(build.scene_json.as_bytes()) {
        Ok(scene) => scene,
        Err(error) => {
            return BuildResult::Failed(
                format!("the compiled scene failed package validation: {error:?}\n"),
                Vec::new(),
            );
        }
    };
    let decls = scene
        .program
        .as_deref()
        .map(|program| program.params().to_vec())
        .unwrap_or_default();
    BuildResult::Good(
        Arc::new(GoodScene {
            generation,
            scene_sha256: author::sha256_hex(build.scene_json.as_bytes()),
            scene,
            decls,
        }),
        if compiled.warnings() > 0 {
            compiled.render_human(true)
        } else {
            String::new()
        },
        started.elapsed().as_millis(),
    )
}

// ---------------------------------------------------------------------------------------------
// Command
// ---------------------------------------------------------------------------------------------

/// Context the CLI dispatcher passes in.
pub(crate) struct Context<'a> {
    pub json: bool,
    pub quiet: bool,
    pub config: Option<&'a Path>,
}

/// A key the preview window forwards.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
// Read only by the Windows preview window.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum DevKey {
    NextViewport,
    PreviousViewport,
    Restart,
}

/// One rendered preview frame in BGRA8 rows.
// Read only by the Windows preview window.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct LiveFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// State shared by the dev loop and the preview window.
pub(crate) struct LiveShared {
    pub frame: Mutex<Option<Arc<LiveFrame>>>,
    pub frame_generation: AtomicU64,
    pub title: Mutex<String>,
    pub title_generation: AtomicU64,
    pub keys: Mutex<VecDeque<DevKey>>,
    pub closed: AtomicBool,
}

impl LiveShared {
    fn new() -> Self {
        Self {
            frame: Mutex::new(None),
            frame_generation: AtomicU64::new(0),
            title: Mutex::new(String::new()),
            title_generation: AtomicU64::new(0),
            keys: Mutex::new(VecDeque::new()),
            closed: AtomicBool::new(false),
        }
    }

    fn publish(&self, frame: LiveFrame) {
        if let Ok(mut slot) = self.frame.lock() {
            *slot = Some(Arc::new(frame));
        }
        self.frame_generation.fetch_add(1, Ordering::Release);
    }

    fn set_title(&self, title: String) {
        if let Ok(mut slot) = self.title.lock()
            && *slot != title
        {
            *slot = title;
            self.title_generation.fetch_add(1, Ordering::Release);
        }
    }

    // Read only by the Windows preview window.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn push_key(&self, key: DevKey) {
        if let Ok(mut keys) = self.keys.lock()
            && keys.len() < 64
        {
            keys.push_back(key);
        }
    }

    fn take_keys(&self) -> Vec<DevKey> {
        self.keys
            .lock()
            .map(|mut keys| keys.drain(..).collect())
            .unwrap_or_default()
    }
}

/// Parses `ID=VALUE` overrides; the value is JSON when it parses, otherwise a string.
fn parse_overrides(params: &[String]) -> Result<Vec<(String, Value)>, CliError> {
    params
        .iter()
        .map(|param| {
            let (id, value) = param
                .split_once('=')
                .filter(|(id, _)| ascii_program::Ident::new(id).is_some())
                .ok_or_else(|| CliError::usage("--param must be ID=VALUE with a parameter id"))?;
            let value =
                serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.to_owned()));
            Ok((id.to_owned(), value))
        })
        .collect()
}

/// The overrides that still apply to `scene`; the others are reported once per build.
fn applicable(
    overrides: &[(String, Value)],
    scene: &GoodScene,
) -> (Vec<(String, ParamValue)>, Vec<String>) {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for (id, value) in overrides {
        match scene.decls.iter().find(|decl| decl.id.as_str() == id) {
            Some(decl) => match scene_test::param_value(decl, value) {
                Ok(value) => kept.push((id.clone(), value)),
                Err(reason) => dropped.push(reason),
            },
            None => dropped.push(format!("parameter `{id}` is no longer declared")),
        }
    }
    (kept, dropped)
}

struct Reporter<'a, W: Write> {
    json: bool,
    quiet: bool,
    stdout: &'a mut W,
}

impl<W: Write> Reporter<'_, W> {
    fn record(&mut self, kind: &str, data: Value) {
        if self.json {
            let line = json!({ "schema_version": 1, "type": "progress", "data": { "event": kind, "detail": data } });
            let _ = writeln!(self.stdout, "{line}");
            let _ = self.stdout.flush();
        }
    }

    fn human(&self, text: &str) {
        if !self.json && !self.quiet {
            let _ = write!(
                std::io::stderr().lock(),
                "{}",
                strip_terminal_controls(text)
            );
        }
    }

    fn error(&self, text: &str) {
        if !self.json {
            let _ = write!(
                std::io::stderr().lock(),
                "{}",
                strip_terminal_controls(text)
            );
        }
    }
}

/// Converts a composed frame to the glyph-indexed frame the CPU rasterizer draws.
fn ascii_frame(
    frame: &CharFrame,
    table: &GlyphTable,
    budget: &Budget,
    token: &CancellationToken,
) -> Result<AsciiFrame, ascii_core::Error> {
    let glyphs = table.glyphs();
    let cells = frame
        .cells()
        .iter()
        .map(|cell| {
            let index = glyphs
                .iter()
                .position(|glyph| glyph.character() == cell.ch)
                .unwrap_or(0);
            AsciiCell::new(index as u32, cell.fg, cell.bg)
        })
        .collect();
    AsciiFrame::try_new(
        frame.grid(),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 0, 1, 0, 0),
        cells,
        glyphs.len() as u32,
        budget,
        token,
    )
}

/// Rasterizes `frame` and draws `banner` (if any) as a red bottom line.
fn rasterize(
    frame: &CharFrame,
    table: &GlyphTable,
    banner_table: &GlyphTable,
    banner: Option<&str>,
    token: &CancellationToken,
) -> Result<LiveFrame, ascii_core::Error> {
    let budget = scene_test::render_budget();
    let raster = ascii_render::rasterize_static(
        &ascii_frame(frame, table, &budget, token)?,
        table,
        &budget,
        token,
    )?;
    let (width, height) = (raster.width(), raster.height());
    let mut bgra: Vec<u8> = raster
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], u8::MAX])
        .collect();
    if let Some(text) = banner {
        let columns = (width / banner_table.cell_width()).max(1);
        let glyphs = banner_table.glyphs();
        let mut chars: Vec<char> = text
            .chars()
            .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
            .take(columns as usize)
            .collect();
        chars.resize(columns as usize, ' ');
        let cells = chars
            .iter()
            .map(|c| {
                let index = glyphs
                    .iter()
                    .position(|glyph| glyph.character() == *c)
                    .unwrap_or(0);
                AsciiCell::new(index as u32, [255, 255, 255, 255], [160, 24, 24, 255])
            })
            .collect();
        let line = AsciiFrame::try_new(
            ascii_core::GridSize::new(columns, 1),
            FrameMetadata::new(GlyphTableId::new(*banner_table.fingerprint()), 0, 1, 0, 0),
            cells,
            glyphs.len() as u32,
            &budget,
            token,
        )?;
        let strip = ascii_render::rasterize_static(&line, banner_table, &budget, token)?;
        let rows = strip.height().min(height) as usize;
        let strip_width = strip.width().min(width) as usize;
        let top = height as usize - rows;
        for row in 0..rows {
            for column in 0..strip_width {
                let source = (row * strip.width() as usize + column) * 4;
                let target = ((top + row) * width as usize + column) * 4;
                let pixel = &strip.pixels()[source..source + 4];
                bgra[target..target + 4].copy_from_slice(&[pixel[2], pixel[1], pixel[0], u8::MAX]);
            }
        }
    }
    Ok(LiveFrame {
        width,
        height,
        bgra,
    })
}

/// The final summary of a dev session.
#[derive(Default)]
struct Summary {
    builds: u64,
    failed: u64,
    last_good: Option<u64>,
}

impl Summary {
    fn json(&self, project: &Project) -> Value {
        json!({
            "project": project.id,
            "builds": self.builds,
            "failed_builds": self.failed,
            "last_good_build": self.last_good,
            "window": "ordinary",
            "desktop_host": false,
        })
    }
}

/// Reports one session event; returns the banner text of a failure.
fn report_event<W: Write>(
    event: DevEvent,
    reporter: &mut Reporter<'_, W>,
    summary: &mut Summary,
) -> Option<String> {
    match event {
        DevEvent::Building { generation } => {
            reporter.record("building", json!({ "generation": generation }));
            None
        }
        DevEvent::Built {
            generation,
            millis,
            warnings,
            sha256,
            since_change,
        } => {
            summary.builds += 1;
            summary.last_good = Some(generation);
            reporter.human(&warnings);
            reporter.human(&format!(
                "[dev] build {generation} ok in {millis} ms{} (scene.json sha256 {})\n",
                since_change
                    .map(|since| format!(", {} ms after the save", since.as_millis()))
                    .unwrap_or_default(),
                &sha256[..12]
            ));
            reporter.record(
                "built",
                json!({
                    "generation": generation,
                    "build_ms": millis,
                    "since_change_ms": since_change.map(|since| since.as_millis()),
                    "sha256": sha256,
                }),
            );
            None
        }
        DevEvent::Failed {
            generation,
            rendered,
            diagnostics,
        } => {
            summary.failed += 1;
            reporter.error(&rendered);
            reporter.error(&format!(
                "[dev] build {generation} failed; keeping the last good scene\n"
            ));
            let banner = diagnostics
                .first()
                .map(|first| {
                    format!(
                        "{} {}:{}:{} {}",
                        first["code"].as_str().unwrap_or("error"),
                        first["file"].as_str().unwrap_or(""),
                        first["primary"]["line"],
                        first["primary"]["column"],
                        first["message"].as_str().unwrap_or("")
                    )
                })
                .unwrap_or_else(|| rendered.lines().next().unwrap_or("build failed").to_owned());
            reporter.record(
                "failed",
                json!({ "generation": generation, "diagnostics": diagnostics }),
            );
            Some(format!("BUILD FAILED (showing last good scene): {banner}"))
        }
        DevEvent::Retained { file, reason } => {
            reporter.error(&format!(
                "[dev] {file}: {reason}; keeping its last good contents\n"
            ));
            reporter.record("retained", json!({ "file": file, "reason": reason }));
            None
        }
    }
}

fn wait(shared: &LiveShared, cancellation: &CancellationToken, duration: Duration) -> bool {
    let until = Instant::now() + duration;
    while Instant::now() < until {
        if cancellation.is_cancelled() || shared.closed.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep((until - Instant::now()).min(Duration::from_millis(10)));
    }
    true
}

/// Frames per second of the preview.
const PREVIEW_FPS: u32 = 30;
/// Most fixed steps caught up per preview frame; a longer stall re-bases the clock.
const MAX_STEPS_PER_FRAME: u64 = 8;

#[allow(clippy::too_many_arguments)]
fn dev_loop<W: Write>(
    mut session: DevSession,
    project: &Project,
    viewports: &[Viewport],
    overrides: &[(String, Value)],
    tables: Option<&(GlyphTable, GlyphTable)>,
    shared: &LiveShared,
    cancellation: &CancellationToken,
    reporter: &mut Reporter<'_, W>,
) -> Result<Summary, CliError> {
    let mut summary = Summary::default();
    let mut viewport = 0usize;
    let mut current: Option<Arc<GoodScene>> = None;
    let mut rejected: Option<u64> = None;
    let mut banner: Option<String> = None;
    let stopped = |summary: Summary| -> Result<Summary, CliError> {
        if cancellation.is_cancelled() {
            Err(CliError::cancelled(
                "dev was cancelled; the preview was closed",
            ))
        } else {
            Ok(summary)
        }
    };
    'scene: loop {
        // Wait for (or adopt) the scene to play.
        let candidate = session.good();
        let newer = candidate.as_ref().filter(|candidate| {
            current
                .as_ref()
                .is_none_or(|current| current.generation != candidate.generation)
                && rejected != Some(candidate.generation)
        });
        let scene = match (newer, &current) {
            (Some(candidate), _) => Arc::clone(candidate),
            (None, Some(current)) => Arc::clone(current),
            (None, None) => {
                for event in session.tick() {
                    if let Some(text) = report_event(event, reporter, &mut summary) {
                        banner = Some(text);
                    }
                }
                if !wait(shared, cancellation, session.poll_interval()) {
                    return stopped(summary);
                }
                continue 'scene;
            }
        };
        let Some((table, banner_table)) = tables else {
            // Without a window the compiler's verification is the whole check.
            drop(scene);
            loop {
                for event in session.tick() {
                    report_event(event, reporter, &mut summary);
                }
                if !wait(shared, cancellation, session.poll_interval()) {
                    return stopped(summary);
                }
            }
        };
        let dimensions = viewports[viewport]
            .dimensions()
            .map_err(|message| CliError::dynamic(2, "cli.usage", "usage", message))?;
        let (params, dropped) = applicable(overrides, &scene);
        for reason in dropped {
            reporter.error(&format!("[dev] --param ignored: {reason}\n"));
        }
        // The preview window feeds no pointer samples: a scene that reads the pointer (and so
        // declares the capability) activates and reads zero and inactive, as without consent.
        let reads_pointer = scene.scene.program.as_deref().is_some_and(|program| {
            program
                .programs()
                .iter()
                .any(ascii_program::Program::reads_pointer)
        });
        let options = PlayerOptions {
            dimensions,
            pointer: reads_pointer,
            preferences: ascii_scene::MediaPreferences::default(),
            params,
        };
        let mut player =
            match ScenePlayer::new(&scene.scene, table, &options, &scene_test::scene_budget()) {
                Ok(player) => player,
                Err(error) => {
                    let message = format!(
                        "build {} does not activate at {}: {error}",
                        scene.generation, viewports[viewport]
                    );
                    reporter.error(&format!("[dev] {message}; keeping the last good scene\n"));
                    reporter.record(
                        "activation-failed",
                        json!({ "generation": scene.generation, "message": message }),
                    );
                    banner = Some(format!(
                        "NOT ACTIVATED (showing last good scene): {message}"
                    ));
                    rejected = Some(scene.generation);
                    if current
                        .as_ref()
                        .is_some_and(|current| current.generation == scene.generation)
                    {
                        // The playing scene itself failed at a new viewport: go back to a size it fits.
                        viewport = 0;
                        if viewports[0].dimensions().is_err() {
                            return Err(CliError::usage("the first viewport is invalid"));
                        }
                    }
                    if !wait(shared, cancellation, session.poll_interval()) {
                        return stopped(summary);
                    }
                    continue 'scene;
                }
            };
        if current
            .as_ref()
            .is_none_or(|current| current.generation != scene.generation)
        {
            banner = None;
            reporter.record("playing", json!({ "generation": scene.generation, "viewport": viewports[viewport].to_string() }));
        }
        current = Some(Arc::clone(&scene));
        let mut clock = Instant::now();
        let frame_interval = Duration::from_secs(1) / PREVIEW_FPS;
        loop {
            let frame_started = Instant::now();
            for event in session.tick() {
                if let Some(text) = report_event(event, reporter, &mut summary) {
                    banner = Some(text);
                }
            }
            if session.good().is_some_and(|good| {
                good.generation != scene.generation && rejected != Some(good.generation)
            }) {
                continue 'scene;
            }
            for key in shared.take_keys() {
                match key {
                    DevKey::NextViewport | DevKey::PreviousViewport if viewports.len() > 1 => {
                        viewport = if key == DevKey::NextViewport {
                            (viewport + 1) % viewports.len()
                        } else {
                            (viewport + viewports.len() - 1) % viewports.len()
                        };
                        reporter.human(&format!("[dev] viewport {}\n", viewports[viewport]));
                        reporter.record(
                            "viewport",
                            json!({ "viewport": viewports[viewport].to_string() }),
                        );
                        rejected = None;
                        continue 'scene;
                    }
                    DevKey::Restart => continue 'scene,
                    _ => {}
                }
            }
            let target = (clock.elapsed().as_micros() * u128::from(ascii_scene::PLAYER_HZ)
                / 1_000_000) as u64;
            if target.saturating_sub(player.steps()) > MAX_STEPS_PER_FRAME {
                // A long stall (a slow frame or a suspended process): re-base, never spiral.
                clock = Instant::now()
                    - Duration::from_micros(
                        player.steps() * 1_000_000 / u64::from(ascii_scene::PLAYER_HZ),
                    );
            }
            let mut stepped = 0;
            while player.steps() < target && stepped < MAX_STEPS_PER_FRAME {
                if let Err(error) = player.step(None) {
                    reporter.error(&format!("[dev] the scene stopped stepping: {error}\n"));
                    break;
                }
                stepped += 1;
            }
            let budget = scene_test::render_budget();
            match player.render(&budget, cancellation).and_then(|frame| {
                rasterize(&frame, table, banner_table, banner.as_deref(), cancellation)
            }) {
                Ok(frame) => shared.publish(frame),
                Err(_) if cancellation.is_cancelled() => return stopped(summary),
                Err(error) => {
                    reporter.error(&format!("[dev] cannot render the frame: {error}\n"));
                }
            }
            shared.set_title(format!(
                "asciiwall dev - {} - {} ({}/{}) - build {}{}",
                project.id,
                viewports[viewport],
                viewport + 1,
                viewports.len(),
                scene.generation,
                if banner.is_some() {
                    " - BUILD FAILED, showing the last good scene"
                } else {
                    ""
                }
            ));
            let spent = frame_started.elapsed();
            if !wait(
                shared,
                cancellation,
                frame_interval
                    .saturating_sub(spent)
                    .max(Duration::from_millis(1)),
            ) {
                return stopped(summary);
            }
        }
    }
}

/// Runs `asciiwall dev`.
pub(crate) fn run(
    request: &DevArgs,
    context: Context<'_>,
    cancellation: &Arc<CancellationToken>,
    stdout: &mut impl Write,
) -> Result<(), ExecutionError> {
    if context.config.is_some() {
        return Err(CliError::capability(
            "--config is only supported by convert; dev does not read settings",
        )
        .into());
    }
    let usage = |message: String| CliError::dynamic(2, "cli.usage", "usage", message);
    let dpr = request.dpr.unwrap_or(1.0);
    let viewports: Vec<Viewport> = match (&request.viewports, &request.size) {
        (Some(list), _) => list
            .split(',')
            .map(|item| Viewport::parse(item, dpr))
            .collect::<Result<_, _>>()
            .map_err(usage)?,
        (None, Some(size)) => vec![Viewport::parse(size, dpr).map_err(usage)?],
        (None, None) => vec![Viewport::parse("1280x720", dpr).map_err(usage)?],
    };
    if viewports.is_empty() || viewports.len() > 16 {
        return Err(CliError::usage("--viewports lists 1 to 16 viewports").into());
    }
    for viewport in &viewports {
        viewport.dimensions().map_err(usage)?;
    }
    let overrides = parse_overrides(&request.params)?;
    let project = author::load_project(&request.project)?;
    let window = !request.no_window;
    if window && !cfg!(windows) {
        return Err(CliError::capability(
            "the preview window backend is only built for Windows; use --no-window to watch and rebuild only",
        )
        .into());
    }
    let tables = if window {
        let font = request
            .font
            .clone()
            .or_else(scene_test::default_font)
            .ok_or_else(|| {
                CliError::capability(
                    "no built-in font is available; select a local font with --font",
                )
            })?;
        let table = scene_test::glyph_table(&font, scene_test::DEFAULT_REPERTOIRE, cancellation)?;
        let printable: String = (' '..='~').collect();
        let banner = scene_test::glyph_table(&font, &printable, cancellation)?;
        Some((table, banner))
    } else {
        None
    };
    // The build worker stops with the session; Ctrl+C reaches it through this token.
    let session = DevSession::new(
        project.clone(),
        WatchTiming::INTERACTIVE,
        Arc::clone(cancellation),
    )?;
    let shared = LiveShared::new();
    let mut reporter = Reporter {
        json: context.json,
        quiet: context.quiet,
        stdout,
    };
    reporter.human(&format!(
        "[dev] watching {} ({}{}); Ctrl+C stops{}\n",
        display(&request.project),
        project.entry,
        project
            .stylesheet
            .as_deref()
            .map(|sheet| format!(", {sheet}"))
            .unwrap_or_default(),
        if window {
            "; in the preview V/Shift+V cycle viewports, R restarts the clock, Esc closes"
        } else {
            ""
        }
    ));
    let result = std::thread::scope(|scope| {
        let window_thread = window.then(|| {
            let shared = &shared;
            let first = viewports[0].dimensions().ok();
            let title = format!("asciiwall dev - {}", project.id);
            scope.spawn(move || {
                let size = first.map_or((1280, 720), |dimensions| {
                    (
                        dimensions.columns() * scene_test::CELL_PX.0,
                        dimensions.rows() * scene_test::CELL_PX.1,
                    )
                });
                let opened = show_window(shared, size, &title, cancellation);
                shared.closed.store(true, Ordering::Release);
                opened
            })
        });
        let result = dev_loop(
            session,
            &project,
            &viewports,
            &overrides,
            tables.as_ref(),
            &shared,
            cancellation,
            &mut reporter,
        );
        shared.closed.store(true, Ordering::Release);
        let opened = window_thread.map_or(Ok(()), |thread| {
            thread.join().unwrap_or(Err(CliError::graphics(
                "the preview window stopped unexpectedly",
            )))
        });
        opened.and(result)
    })?;
    if context.json {
        let status = json!({
            "schema_version": 1,
            "command": "dev",
            "status": "ok",
            "result": result.json(&project),
        });
        write_success_status(reporter.stdout, &status).map_err(ExecutionError::SuccessStatus)?;
    } else {
        reporter.human("[dev] preview closed\n");
    }
    Ok(())
}

#[cfg(windows)]
fn show_window(
    shared: &LiveShared,
    size: (u32, u32),
    title: &str,
    cancellation: &Arc<CancellationToken>,
) -> Result<(), CliError> {
    crate::dev_window::show(shared, size, title, cancellation)
        .map_err(|_| CliError::graphics("cannot open the preview window"))
}

#[cfg(not(windows))]
fn show_window(
    _shared: &LiveShared,
    _size: (u32, u32),
    _title: &str,
    _cancellation: &Arc<CancellationToken>,
) -> Result<(), CliError> {
    Err(CliError::capability(
        "the preview window backend is only built for Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMING: WatchTiming = WatchTiming {
        poll: Duration::from_millis(5),
        debounce: Duration::from_millis(25),
        max_wait: Duration::from_millis(250),
    };

    /// A fresh project in a directory whose path has spaces and non-ASCII characters.
    fn project() -> (tempfile::TempDir, Project) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("my scène ü");
        author::init(&dir, Some("dev-loop")).unwrap();
        let project = author::load_project(&dir).unwrap();
        (root, project)
    }

    fn session(project: &Project) -> DevSession {
        DevSession::new(project.clone(), TIMING, Arc::new(CancellationToken::new())).unwrap()
    }

    /// Ticks until `done` holds for the events seen so far, or fails after 30 s.
    fn until(session: &mut DevSession, done: impl Fn(&[DevEvent]) -> bool) -> Vec<DevEvent> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut events = Vec::new();
        loop {
            events.extend(session.tick());
            if done(&events) {
                return events;
            }
            assert!(
                Instant::now() < deadline,
                "timed out; events so far: {events:#?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn built(events: &[DevEvent]) -> bool {
        events
            .iter()
            .any(|event| matches!(event, DevEvent::Built { .. }))
    }

    fn failed(events: &[DevEvent]) -> bool {
        events
            .iter()
            .any(|event| matches!(event, DevEvent::Failed { .. }))
    }

    /// Lets the watcher settle so the next write is a new change.
    fn settle(session: &mut DevSession) {
        let quiet = Instant::now() + Duration::from_millis(120);
        while Instant::now() < quiet || session.busy() {
            session.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn expected_sha(project: &Project) -> String {
        let sources = author::read_sources(project).unwrap();
        let compiled = author::compile(project, sources, &|| false).unwrap();
        author::sha256_hex(compiled.output.build.unwrap().scene_json.as_bytes())
    }

    fn edit(path: &Path, from: &str, to: &str) {
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains(from));
        std::fs::write(path, text.replacen(from, to, 1)).unwrap();
    }

    #[test]
    fn good_broken_fixed_keeps_the_last_good_scene_and_recovers() {
        let (_root, project) = project();
        let mut session = session(&project);
        until(&mut session, built);
        let first = session.good().unwrap();
        assert_eq!(first.scene_sha256, expected_sha(&project));
        settle(&mut session);

        // Broken: a syntax error mid-edit.
        let entry = project.entry_path();
        edit(
            &entry,
            "const r = math.length(c.pos);",
            "const r = math.length(c.pos;",
        );
        let events = until(&mut session, failed);
        let Some(DevEvent::Failed { diagnostics, .. }) = events
            .iter()
            .find(|event| matches!(event, DevEvent::Failed { .. }))
        else {
            unreachable!()
        };
        assert_eq!(diagnostics[0]["file"], "src/scene.ts");
        assert!(diagnostics[0]["primary"]["line"].as_u64().unwrap() > 0);
        let kept = session.good().unwrap();
        assert_eq!(
            kept.generation, first.generation,
            "a failed build replaced the scene"
        );
        assert_eq!(kept.scene_sha256, first.scene_sha256);
        settle(&mut session);

        // Fixed, with a real change.
        edit(
            &entry,
            "const r = math.length(c.pos;",
            "const r = math.length(c.pos) * 2;",
        );
        until(&mut session, built);
        let fixed = session.good().unwrap();
        assert!(fixed.generation > first.generation);
        assert_ne!(fixed.scene_sha256, first.scene_sha256);
        assert_eq!(fixed.scene_sha256, expected_sha(&project));

        // A stylesheet error is reported against the stylesheet and also keeps the scene.
        settle(&mut session);
        edit(
            &project.stylesheet_path().unwrap(),
            "--gain: 1;",
            "--gain: ;",
        );
        let events = until(&mut session, failed);
        let Some(DevEvent::Failed { diagnostics, .. }) = events
            .iter()
            .find(|event| matches!(event, DevEvent::Failed { .. }))
        else {
            unreachable!()
        };
        assert_eq!(diagnostics[0]["file"], "src/style.css");
        assert_eq!(session.good().unwrap().generation, fixed.generation);
    }

    #[test]
    fn an_edit_storm_costs_at_most_one_build_in_flight_and_one_queued() {
        let (_root, project) = project();
        let mut session = session(&project);
        until(&mut session, built);
        settle(&mut session);
        let before = session.builds_started();
        let entry = project.entry_path();
        let template = std::fs::read_to_string(&entry).unwrap();
        for step in 1..=30 {
            std::fs::write(
                &entry,
                template.replace("r * 6", &format!("r * {}", 6 + step)),
            )
            .unwrap();
            session.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        settle(&mut session);
        let builds = session.builds_started() - before;
        assert!((1..=2).contains(&builds), "{builds} builds for one storm");
        assert_eq!(session.good().unwrap().scene_sha256, expected_sha(&project));
    }

    #[test]
    fn missing_replaced_and_oversized_sources_keep_the_last_good_scene() {
        let (_root, project) = project();
        let mut session = session(&project);
        until(&mut session, built);
        let first = session.good().unwrap();
        settle(&mut session);

        // Deleting the entry file keeps its last bytes.
        let entry = project.entry_path();
        let text = std::fs::read_to_string(&entry).unwrap();
        std::fs::remove_file(&entry).unwrap();
        let events = until(&mut session, |events| {
            events.iter().any(
                |event| matches!(event, DevEvent::Retained { file, .. } if file == "src/scene.ts"),
            )
        });
        assert!(!built(&events) && !failed(&events));
        assert_eq!(session.good().unwrap().generation, first.generation);

        // Replacing it by rename (an editor's atomic save) is adopted.
        let staged = entry.with_extension("ts.tmp");
        std::fs::write(&staged, text.replace("r * 6", "r * 9")).unwrap();
        std::fs::rename(&staged, &entry).unwrap();
        until(&mut session, built);
        let renamed = session.good().unwrap();
        assert_ne!(renamed.scene_sha256, first.scene_sha256);
        settle(&mut session);

        // A 10 MB stylesheet is refused by the watcher's size cap without being read whole.
        let sheet = project.stylesheet_path().unwrap();
        let css = std::fs::read_to_string(&sheet).unwrap();
        std::fs::write(&sheet, format!("{css}/*{}*/", "x".repeat(10 << 20))).unwrap();
        let events = until(&mut session, |events| {
            events.iter().any(
                |event| matches!(event, DevEvent::Retained { file, .. } if file == "src/style.css"),
            )
        });
        assert!(!built(&events));
        settle(&mut session);

        // Over the CSS front end's limit but under the watch cap: a coded diagnostic.
        std::fs::write(&sheet, format!("{css}/*{}*/", "x".repeat(300 << 10))).unwrap();
        let events = until(&mut session, failed);
        let Some(DevEvent::Failed { diagnostics, .. }) = events
            .iter()
            .find(|event| matches!(event, DevEvent::Failed { .. }))
        else {
            unreachable!()
        };
        assert_eq!(diagnostics[0]["code"], "SDK-CSS001");
        assert_eq!(session.good().unwrap().generation, renamed.generation);
    }

    #[test]
    fn overrides_follow_the_declared_parameters() {
        let (_root, project) = project();
        let mut session = session(&project);
        until(&mut session, built);
        let scene = session.good().unwrap();
        let overrides = parse_overrides(&[
            "speed=2".to_owned(),
            "tint=#00ff00".to_owned(),
            "gone=1".to_owned(),
            "speed2=true".to_owned(),
        ])
        .unwrap();
        let (kept, dropped) = applicable(&overrides, &scene);
        assert_eq!(
            kept,
            vec![
                ("speed".to_owned(), ParamValue::Number(2 << 16)),
                ("tint".to_owned(), ParamValue::Color([0, 255, 0, 255])),
            ]
        );
        assert_eq!(dropped.len(), 2);
        assert!(parse_overrides(&["noequals".to_owned()]).is_err());
    }
}
