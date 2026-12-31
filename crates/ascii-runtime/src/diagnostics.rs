//! Redacted diagnostic reports, bounded structured event logs and symptom-driven diagnosis.
//!
//! [`DiagnosticSnapshot`] is the in-memory view a host collects; it may carry sensitive local data
//! (window titles, paths, input history, source pixels). [`redact`] is the only way to obtain a
//! [`DiagnosticReport`], and the report type has no field able to hold that data: it is dropped by
//! construction rather than filtered afterwards. Every free-form string that does survive is
//! sanitized (control characters removed, length bounded, path-like text replaced) so a driver or
//! device string cannot smuggle a full path into an export.
//!
//! Nothing here uploads anything. A report is previewed locally with [`DiagnosticReport::preview`]
//! and only an [`ExportPreview`] the user confirmed yields bytes to save.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use serde::Serialize;

use crate::power::PauseReason;

/// Schema version of [`DiagnosticReport`].
pub const DIAGNOSTIC_SCHEMA_VERSION: u32 = 1;

/// Placeholder that replaces a redacted value.
pub const REDACTED: &str = "<redacted>";
/// Placeholder that replaces path-like text.
pub const REDACTED_PATH: &str = "<redacted-path>";

const MAX_TEXT_CHARS: usize = 96;
/// Upper bound on each list/map in a report.
pub const MAX_REPORT_ENTRIES: usize = 64;

/// Product, document-format and IPC protocol versions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VersionInfo {
    pub app: String,
    pub format: String,
    pub ipc: u32,
}

/// Host adapter and its support tier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostInfo {
    pub adapter: String,
    pub support_tier: String,
    pub os: String,
}

/// Graphics backend and device limits.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GpuInfo {
    pub backend: String,
    /// Device name; removed when the policy redacts driver details.
    pub device_name: String,
    /// Driver name and version; removed when the policy redacts driver details.
    pub driver: String,
    pub limits: BTreeMap<String, u64>,
}

/// One display with its transform.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayInfo {
    /// User-visible display name; removed when the policy redacts display names.
    pub name: String,
    pub width_px: u32,
    pub height_px: u32,
    pub scale_percent: u32,
    pub rotation_degrees: u16,
}

/// Permission or capability state: `granted`, `denied`, `unavailable`, ...
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapabilityState {
    pub name: String,
    pub state: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodecEntry {
    pub name: String,
    pub decode: bool,
    pub encode: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkerHealth {
    pub name: String,
    pub state: String,
    pub restarts: u32,
}

/// Data a host may hold locally but a default report must never contain.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SensitiveData {
    pub window_titles: Vec<String>,
    pub local_paths: Vec<PathBuf>,
    pub input_history: Vec<String>,
    pub source_pixels: Option<Vec<u8>>,
}

/// Everything a host can say about itself, including sensitive local data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticSnapshot {
    pub versions: VersionInfo,
    pub host: HostInfo,
    pub gpu: Option<GpuInfo>,
    pub displays: Vec<DisplayInfo>,
    pub capabilities: Vec<CapabilityState>,
    pub pause_reasons: Vec<PauseReason>,
    pub codecs: Vec<CodecEntry>,
    pub workers: Vec<WorkerHealth>,
    pub counters: BTreeMap<String, u64>,
    pub safe_mode: bool,
    pub sensitive: SensitiveData,
}

/// What an export additionally redacts. The defaults already exclude pixels, input history,
/// titles and paths; they cannot be re-enabled.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RedactionPolicy {
    pub redact_display_names: bool,
    pub redact_driver_details: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReportVersions {
    pub app: String,
    pub format: String,
    pub ipc: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReportHost {
    pub adapter: String,
    pub support_tier: String,
    pub os: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReportGpu {
    pub backend: String,
    pub device_name: String,
    pub driver: String,
    pub limits: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReportDisplay {
    pub name: String,
    pub width_px: u32,
    pub height_px: u32,
    pub scale_percent: u32,
    pub rotation_degrees: u16,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReportCapability {
    pub name: String,
    pub state: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReportCodec {
    pub name: String,
    pub decode: bool,
    pub encode: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReportWorker {
    pub name: String,
    pub state: String,
    pub restarts: u32,
}

/// Exportable report. Holds no field for pixels, input history, titles or paths.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DiagnosticReport {
    pub schema_version: u32,
    pub versions: ReportVersions,
    pub host: ReportHost,
    pub gpu: Option<ReportGpu>,
    pub displays: Vec<ReportDisplay>,
    pub capabilities: Vec<ReportCapability>,
    pub pause_reasons: Vec<String>,
    pub codecs: Vec<ReportCodec>,
    pub workers: Vec<ReportWorker>,
    pub counters: BTreeMap<String, u64>,
    pub safe_mode: bool,
    /// Categories the report omitted or redacted, never the omitted values.
    pub redactions: Vec<String>,
}

/// Stable identifier of a pause reason in reports.
#[must_use]
pub const fn pause_reason_id(reason: PauseReason) -> &'static str {
    match reason {
        PauseReason::HostFault => "host-fault",
        PauseReason::InvalidHost => "invalid-host",
        PauseReason::SessionLocked => "session-locked",
        PauseReason::SystemSuspend => "system-suspend",
        PauseReason::DisplaySleep => "display-sleep",
        PauseReason::UserPause => "user-pause",
        PauseReason::ApplicationRule => "application-rule",
        PauseReason::PowerSaver => "power-saver",
        PauseReason::Battery => "battery",
        PauseReason::Thermal => "thermal",
        PauseReason::Fullscreen => "fullscreen",
        PauseReason::Coverage => "coverage",
    }
}

/// Whether text looks like a filesystem path: drive, UNC, or rooted/home/relative path with a separator.
fn looks_like_path(word: &str) -> bool {
    let word =
        word.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';'));
    let bytes = word.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return true;
    }
    if word.starts_with("\\\\") || word.starts_with("~/") || word.starts_with("~\\") {
        return true;
    }
    if word.starts_with("./")
        || word.starts_with("../")
        || word.starts_with(".\\")
        || word.starts_with("..\\")
    {
        return true;
    }
    // Any rooted word is treated as a path; ordinary identifiers do not start with '/'.
    word.len() > 1 && word.starts_with('/')
}

/// Removes control characters, replaces path-like words and bounds the length.
#[must_use]
pub fn sanitize_text(text: &str) -> String {
    let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
    let mut out = String::new();
    for (index, word) in cleaned.split(' ').enumerate() {
        if index > 0 {
            out.push(' ');
        }
        if looks_like_path(word) {
            out.push_str(REDACTED_PATH);
        } else {
            out.push_str(word);
        }
    }
    if out.chars().count() > MAX_TEXT_CHARS {
        out = out.chars().take(MAX_TEXT_CHARS).collect();
    }
    out
}

fn bounded<T, U>(items: &[T], map: impl Fn(&T) -> U) -> Vec<U> {
    items.iter().take(MAX_REPORT_ENTRIES).map(map).collect()
}

/// Builds the exportable report. Sensitive local data in the snapshot is not copied.
#[must_use]
pub fn redact(snapshot: &DiagnosticSnapshot, policy: &RedactionPolicy) -> DiagnosticReport {
    let mut redactions = vec![
        "source-pixels".to_owned(),
        "input-history".to_owned(),
        "window-titles".to_owned(),
        "full-paths".to_owned(),
    ];
    if policy.redact_display_names {
        redactions.push("display-names".to_owned());
    }
    if policy.redact_driver_details {
        redactions.push("driver-details".to_owned());
    }
    let gpu = snapshot.gpu.as_ref().map(|gpu| ReportGpu {
        backend: sanitize_text(&gpu.backend),
        device_name: if policy.redact_driver_details {
            REDACTED.to_owned()
        } else {
            sanitize_text(&gpu.device_name)
        },
        driver: if policy.redact_driver_details {
            REDACTED.to_owned()
        } else {
            sanitize_text(&gpu.driver)
        },
        limits: gpu
            .limits
            .iter()
            .take(MAX_REPORT_ENTRIES)
            .map(|(key, value)| (sanitize_text(key), *value))
            .collect(),
    });
    let mut pause_reasons: Vec<String> = snapshot
        .pause_reasons
        .iter()
        .map(|reason| pause_reason_id(*reason).to_owned())
        .collect();
    pause_reasons.dedup();
    DiagnosticReport {
        schema_version: DIAGNOSTIC_SCHEMA_VERSION,
        versions: ReportVersions {
            app: sanitize_text(&snapshot.versions.app),
            format: sanitize_text(&snapshot.versions.format),
            ipc: snapshot.versions.ipc,
        },
        host: ReportHost {
            adapter: sanitize_text(&snapshot.host.adapter),
            support_tier: sanitize_text(&snapshot.host.support_tier),
            os: sanitize_text(&snapshot.host.os),
        },
        gpu,
        displays: snapshot
            .displays
            .iter()
            .take(MAX_REPORT_ENTRIES)
            .enumerate()
            .map(|(index, display)| ReportDisplay {
                name: if policy.redact_display_names {
                    format!("display-{index}")
                } else {
                    sanitize_text(&display.name)
                },
                width_px: display.width_px,
                height_px: display.height_px,
                scale_percent: display.scale_percent,
                rotation_degrees: display.rotation_degrees,
            })
            .collect(),
        capabilities: bounded(&snapshot.capabilities, |c| ReportCapability {
            name: sanitize_text(&c.name),
            state: sanitize_text(&c.state),
        }),
        pause_reasons,
        codecs: bounded(&snapshot.codecs, |c| ReportCodec {
            name: sanitize_text(&c.name),
            decode: c.decode,
            encode: c.encode,
        }),
        workers: bounded(&snapshot.workers, |w| ReportWorker {
            name: sanitize_text(&w.name),
            state: sanitize_text(&w.state),
            restarts: w.restarts,
        }),
        counters: snapshot
            .counters
            .iter()
            .take(MAX_REPORT_ENTRIES)
            .map(|(key, value)| (sanitize_text(key), *value))
            .collect(),
        safe_mode: snapshot.safe_mode,
        redactions,
    }
}

/// A rendered report awaiting the user's confirmation. It has no network capability.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportPreview {
    text: String,
}

/// Bytes the user confirmed for a local save.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalExport {
    bytes: Vec<u8>,
}

impl DiagnosticReport {
    /// Compact JSON, as printed by `asciiwall doctor --json`.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Local preview shown before any export.
    #[must_use]
    pub fn preview(&self) -> ExportPreview {
        ExportPreview {
            text: serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_owned()),
        }
    }
}

impl ExportPreview {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Consumes the preview after the user confirmed it.
    #[must_use]
    pub fn confirm(self) -> LocalExport {
        LocalExport {
            bytes: self.text.into_bytes(),
        }
    }
}

impl LocalExport {
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

// ---------------------------------------------------------------------------------------------
// Structured events
// ---------------------------------------------------------------------------------------------

/// Stable event identifiers. The string forms are part of the diagnostics contract.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum EventId {
    DoctorReport,
    HostStarted,
    HostStopped,
    ControlUnavailable,
    SafeModeEntered,
    AutoloadSuppressed,
    HostCrash,
    ComponentRecreated,
    CircuitBreakerOpened,
    GenerationInvalidated,
    CacheCleared,
    CatalogUnavailable,
    ImportRejected,
}

impl EventId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DoctorReport => "diag.doctor.report",
            Self::HostStarted => "host.started",
            Self::HostStopped => "host.stopped",
            Self::ControlUnavailable => "control.endpoint.unavailable",
            Self::SafeModeEntered => "recovery.safe-mode.entered",
            Self::AutoloadSuppressed => "recovery.autoload.suppressed",
            Self::HostCrash => "host.crash",
            Self::ComponentRecreated => "recovery.component.recreated",
            Self::CircuitBreakerOpened => "recovery.breaker.opened",
            Self::GenerationInvalidated => "recovery.generation.invalidated",
            Self::CacheCleared => "storage.cache.cleared",
            Self::CatalogUnavailable => "catalog.unavailable",
            Self::ImportRejected => "package.import.rejected",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCategory {
    None,
    Host,
    Graphics,
    Media,
    Permission,
    Integrity,
    Network,
    Io,
    Resource,
}

impl ErrorCategory {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Host => "host",
            Self::Graphics => "graphics",
            Self::Media => "media",
            Self::Permission => "permission",
            Self::Integrity => "integrity",
            Self::Network => "network",
            Self::Io => "io",
            Self::Resource => "resource",
        }
    }
}

/// A structured event. It has no free-text field, so titles, cell buffers and media packets
/// cannot be logged through it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogEvent {
    pub id: EventId,
    pub category: ErrorCategory,
    pub duration_ms: Option<u64>,
    pub revision: u64,
    pub generation: u64,
}

/// Bounds for [`EventLog`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogPolicy {
    /// Retained bytes of rendered lines; the oldest lines rotate out beyond it.
    pub max_bytes: usize,
    /// Accepted events per id per window.
    pub max_per_id_per_window: u32,
    pub window_ms: u64,
}

impl Default for LogPolicy {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024,
            max_per_id_per_window: 5,
            window_ms: 10_000,
        }
    }
}

/// Explicit, time-limited opt-in to verbose native path logging for one session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerboseSession {
    expires_at_ms: u64,
}

impl VerboseSession {
    #[must_use]
    pub const fn start(now_ms: u64, duration_ms: u64) -> Self {
        Self {
            expires_at_ms: now_ms.saturating_add(duration_ms),
        }
    }

    #[must_use]
    pub const fn active(&self, now_ms: u64) -> bool {
        now_ms < self.expires_at_ms
    }
}

/// Bounded, rate-limited, rotating in-memory event log.
#[derive(Debug)]
pub struct EventLog {
    policy: LogPolicy,
    lines: VecDeque<String>,
    bytes: usize,
    windows: BTreeMap<EventId, (u64, u32)>,
    suppressed: BTreeMap<EventId, u64>,
    verbose: Option<VerboseSession>,
    /// Retained lines not yet handed to a persistent sink.
    unflushed: usize,
}

impl EventLog {
    #[must_use]
    pub fn new(policy: LogPolicy) -> Self {
        Self {
            policy,
            lines: VecDeque::new(),
            bytes: 0,
            windows: BTreeMap::new(),
            suppressed: BTreeMap::new(),
            verbose: None,
            unflushed: 0,
        }
    }

    /// Enables verbose native path logging until the session expires.
    pub fn enable_verbose(&mut self, session: VerboseSession) {
        self.verbose = Some(session);
    }

    /// Records an event; returns whether it was kept (false when rate limited).
    pub fn record(&mut self, now_ms: u64, event: LogEvent) -> bool {
        let entry = self.windows.entry(event.id).or_insert((now_ms, 0));
        if now_ms.saturating_sub(entry.0) >= self.policy.window_ms {
            *entry = (now_ms, 0);
        }
        if entry.1 >= self.policy.max_per_id_per_window {
            *self.suppressed.entry(event.id).or_insert(0) += 1;
            return false;
        }
        entry.1 += 1;
        let suppressed = self.suppressed.remove(&event.id).unwrap_or(0);
        let mut line = format!(
            "t={now_ms} id={} cat={} rev={} gen={}",
            event.id.as_str(),
            event.category.as_str(),
            event.revision,
            event.generation
        );
        if let Some(duration) = event.duration_ms {
            line.push_str(&format!(" dur_ms={duration}"));
        }
        if suppressed > 0 {
            line.push_str(&format!(" suppressed={suppressed}"));
        }
        self.push_line(line);
        true
    }

    /// Records a native path line. It is kept only during an active verbose session and always
    /// carries the path as [`REDACTED_PATH`] when rendered for export.
    pub fn record_native_path(&mut self, now_ms: u64, id: EventId, path: &std::path::Path) -> bool {
        if !self.verbose.is_some_and(|session| session.active(now_ms)) {
            return false;
        }
        let local = path.display().to_string();
        let line = format!("t={now_ms} id={} path={local}", id.as_str());
        self.push_line(line);
        true
    }

    fn push_line(&mut self, mut line: String) {
        line.truncate(512);
        self.bytes += line.len();
        self.lines.push_back(line);
        self.unflushed += 1;
        while self.bytes > self.policy.max_bytes {
            match self.lines.pop_front() {
                Some(old) => self.bytes -= old.len(),
                None => break,
            }
        }
        self.unflushed = self.unflushed.min(self.lines.len());
    }

    /// Export-form (path-redacted) lines recorded since the previous call, oldest first, for a
    /// persistent sink such as [`RotatingLogFile`]. Lines rotated out of memory before they were
    /// taken are lost rather than unbounded.
    pub fn take_unflushed(&mut self) -> Vec<String> {
        let start = self.lines.len() - self.unflushed;
        self.unflushed = 0;
        self.lines
            .iter()
            .skip(start)
            .map(|line| redact_line(line))
            .collect()
    }

    /// Lines as kept locally.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.lines.iter().cloned().collect()
    }

    /// Lines for export: any native path is replaced.
    #[must_use]
    pub fn export_lines(&self) -> Vec<String> {
        self.lines.iter().map(|line| redact_line(line)).collect()
    }

    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.bytes
    }
}

fn redact_line(line: &str) -> String {
    match line.find(" path=") {
        Some(index) => format!("{} path={REDACTED_PATH}", &line[..index]),
        None => line.to_owned(),
    }
}

/// File name of the newest persisted event log.
pub const EVENT_LOG_FILE: &str = "events.log";

/// Bounded, rotating on-disk event log. Only export-form lines are written (structured fields,
/// native paths already redacted), so the files can be attached to a bug report as they are.
/// Files written by this sink use at most `max_file_bytes * (max_rotations + 1)` bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RotatingLogFile {
    directory: std::path::PathBuf,
    max_file_bytes: u64,
    max_rotations: u32,
}

impl RotatingLogFile {
    /// Default bounds: 256 KiB per file, three rotated files.
    pub const DEFAULT_FILE_BYTES: u64 = 256 * 1024;
    pub const DEFAULT_ROTATIONS: u32 = 3;
    const MAX_ROTATIONS: u32 = 16;
    const MAX_LINE_BYTES: u64 = 512;

    #[must_use]
    pub fn new(directory: &std::path::Path, max_file_bytes: u64, max_rotations: u32) -> Self {
        Self {
            directory: directory.to_path_buf(),
            max_file_bytes: max_file_bytes.max(512),
            max_rotations: max_rotations.min(Self::MAX_ROTATIONS),
        }
    }

    fn file(&self, rotation: u32) -> std::path::PathBuf {
        if rotation == 0 {
            self.directory.join(EVENT_LOG_FILE)
        } else {
            self.directory.join(format!("events.{rotation}.log"))
        }
    }

    fn max_line_bytes(&self) -> usize {
        Self::MAX_LINE_BYTES.min(self.max_file_bytes - 1) as usize
    }

    /// Appends `lines`, rotating `events.log` -> `events.1.log` -> ... before a write would
    /// exceed the per-file bound. The oldest rotation is deleted.
    pub fn append(&self, lines: &[String]) -> std::io::Result<()> {
        use std::io::Write;
        if lines.is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.directory)?;
        for line in lines {
            let line = &line[..line.floor_char_boundary(self.max_line_bytes())];
            let mut bounded = String::with_capacity(line.len() + 1);
            bounded.extend(line.chars().map(|ch| match ch {
                '\r' | '\n' => ' ',
                ch => ch,
            }));
            bounded.push('\n');
            let current = std::fs::metadata(self.file(0)).map_or(0, |m| m.len());
            if current > self.max_file_bytes - bounded.len() as u64 {
                self.rotate()?;
            }
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.file(0))?
                .write_all(bounded.as_bytes())?;
        }
        Ok(())
    }

    fn rotate(&self) -> std::io::Result<()> {
        if self.max_rotations == 0 {
            return std::fs::remove_file(self.file(0));
        }
        match std::fs::remove_file(self.file(self.max_rotations)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        for rotation in (0..self.max_rotations).rev() {
            match std::fs::rename(self.file(rotation), self.file(rotation + 1)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    /// Up to `max_lines` most recent lines across the rotation set, oldest first.
    /// Files and records beyond the configured log bounds are skipped.
    pub fn read_recent(&self, max_lines: usize) -> std::io::Result<Vec<String>> {
        use std::io::Read;
        let mut recent = Vec::new();
        let mut bytes = Vec::new();
        for rotation in 0..=self.max_rotations {
            if recent.len() == max_lines {
                break;
            }
            let file = match std::fs::File::open(self.file(rotation)) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if file.metadata()?.len() > self.max_file_bytes {
                continue;
            }
            bytes.clear();
            // The file can grow after metadata was read.
            file.take(self.max_file_bytes.saturating_add(1))
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > self.max_file_bytes {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            recent.extend(
                text.lines()
                    .rev()
                    .filter(|line| line.len() <= self.max_line_bytes())
                    .take(max_lines - recent.len())
                    .map(str::to_owned),
            );
        }
        recent.reverse();
        Ok(recent)
    }
}

// ---------------------------------------------------------------------------------------------
// Symptom-driven diagnosis
// ---------------------------------------------------------------------------------------------

/// Symptoms from the troubleshooting playbook.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Symptom {
    WallpaperAbsent,
    WallpaperAboveIcons,
    CursorEffectAbsent,
    WindowReactionAbsent,
    ChoppyVideo,
    HighGpuWhileStatic,
    UnexpectedPause,
    ImportFails,
    ExportDiffers,
    SourceMissing,
    TrayMissing,
    CatalogUnavailable,
}

impl Symptom {
    pub const ALL: [Self; 12] = [
        Self::WallpaperAbsent,
        Self::WallpaperAboveIcons,
        Self::CursorEffectAbsent,
        Self::WindowReactionAbsent,
        Self::ChoppyVideo,
        Self::HighGpuWhileStatic,
        Self::UnexpectedPause,
        Self::ImportFails,
        Self::ExportDiffers,
        Self::SourceMissing,
        Self::TrayMissing,
        Self::CatalogUnavailable,
    ];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::WallpaperAbsent => "wallpaper-absent",
            Self::WallpaperAboveIcons => "wallpaper-above-icons",
            Self::CursorEffectAbsent => "cursor-effect-absent",
            Self::WindowReactionAbsent => "window-reaction-absent",
            Self::ChoppyVideo => "choppy-video",
            Self::HighGpuWhileStatic => "high-gpu-static",
            Self::UnexpectedPause => "unexpected-pause",
            Self::ImportFails => "import-fails",
            Self::ExportDiffers => "export-differs",
            Self::SourceMissing => "source-missing",
            Self::TrayMissing => "tray-missing",
            Self::CatalogUnavailable => "catalog-unavailable",
        }
    }

    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|symptom| symptom.id() == id)
    }

    const fn check_first(self) -> &'static str {
        match self {
            Self::WallpaperAbsent => "Host capability/layering, shell version",
            Self::WallpaperAboveIcons => "Wrong native parent/level or shell regression",
            Self::CursorEffectAbsent => "Observer permission/capability and scope",
            Self::WindowReactionAbsent => "Window geometry bridge, not just the toplevel list",
            Self::ChoppyVideo => "Decode/convert/present timing and late frames",
            Self::HighGpuWhileStatic => "Continuous redraw, hidden preview, bloom",
            Self::UnexpectedPause => "The active pause-reason set",
            Self::ImportFails => "Exact validation code, path and budget",
            Self::ExportDiffers => "Font/grid/color/seed/encoder fingerprints",
            Self::SourceMissing => "Original moved or removable disk absent",
            Self::TrayMissing => "Desktop tray support",
            Self::CatalogUnavailable => "Network disabled, expiration, signature, TLS",
        }
    }

    const fn safe_action(self) -> &'static str {
        match self {
            Self::WallpaperAbsent => "Reattach once; otherwise use the preview/static fallback",
            Self::WallpaperAboveIcons => "Detach immediately; collect safe host metadata",
            Self::CursorEffectAbsent => "Explain the unavailable feed; do not force capture",
            Self::WindowReactionAbsent => {
                "Disable the optional effect or install an explicit supported adapter"
            }
            Self::ChoppyVideo => "Lower density/FPS; inspect variable-frame-rate scheduling",
            Self::HighGpuWhileStatic => "Stop unnecessary redraw loops and effects",
            Self::UnexpectedPause => "Show every reason; clear only the one the user requests",
            Self::ImportFails => "Repair the package; never bypass integrity checks globally",
            Self::ExportDiffers => "Compare effective settings and representation",
            Self::SourceMissing => "Use the Locate action; no filesystem crawl",
            Self::TrayMissing => "Relaunch settings, or use CLI stop/quit",
            Self::CatalogUnavailable => "Keep the local library; do not disable verification",
        }
    }
}

/// Diagnosis of one symptom against a report.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Diagnosis {
    pub symptom: String,
    pub check_first: String,
    pub safe_action: String,
    /// Facts from the report relevant to the symptom.
    pub evidence: Vec<String>,
    /// Always false: a diagnosis never recommends bypassing a permission or integrity check.
    pub bypasses_checks: bool,
}

/// Produces a diagnosis whose evidence comes only from the (already redacted) report.
#[must_use]
pub fn diagnose(symptom: Symptom, report: &DiagnosticReport) -> Diagnosis {
    let mut evidence = Vec::new();
    let capability = |name: &str| {
        report
            .capabilities
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.state.as_str())
    };
    match symptom {
        Symptom::WallpaperAbsent | Symptom::WallpaperAboveIcons => {
            evidence.push(format!(
                "host adapter {} at support tier {}",
                report.host.adapter, report.host.support_tier
            ));
            if let Some(state) = capability("layering") {
                evidence.push(format!("layering capability: {state}"));
            }
        }
        Symptom::CursorEffectAbsent => evidence.push(format!(
            "pointer observer: {}",
            capability("pointer-observer").unwrap_or("not reported")
        )),
        Symptom::WindowReactionAbsent => evidence.push(format!(
            "window geometry: {}",
            capability("window-geometry").unwrap_or("not reported")
        )),
        Symptom::ChoppyVideo => {
            for key in ["frames-late", "frames-dropped"] {
                if let Some(value) = report.counters.get(key) {
                    evidence.push(format!("{key}: {value}"));
                }
            }
        }
        Symptom::HighGpuWhileStatic => {
            if let Some(value) = report.counters.get("frames-presented-static") {
                evidence.push(format!("frames presented while static: {value}"));
            }
        }
        Symptom::UnexpectedPause => {
            if report.pause_reasons.is_empty() {
                evidence.push("no pause reason is active".to_owned());
            }
            for reason in &report.pause_reasons {
                evidence.push(format!("pause reason: {reason}"));
            }
        }
        Symptom::ImportFails => evidence.push(format!(
            "import rejections: {}",
            report
                .counters
                .get("import-rejections")
                .copied()
                .unwrap_or(0)
        )),
        Symptom::ExportDiffers => {
            for codec in report.codecs.iter().filter(|c| c.encode) {
                evidence.push(format!("encoder available: {}", codec.name));
            }
            evidence.push(format!(
                "app {} format {}",
                report.versions.app, report.versions.format
            ));
        }
        Symptom::SourceMissing => evidence.push(format!(
            "missing sources: {}",
            report.counters.get("missing-sources").copied().unwrap_or(0)
        )),
        Symptom::TrayMissing => evidence.push(format!(
            "tray: {}",
            capability("tray").unwrap_or("not reported")
        )),
        Symptom::CatalogUnavailable => evidence.push(format!(
            "online catalog: {}",
            capability("online-catalog").unwrap_or("not reported")
        )),
    }
    if report.safe_mode {
        evidence.push("safe mode is active".to_owned());
    }
    Diagnosis {
        symptom: symptom.id().to_owned(),
        check_first: symptom.check_first().to_owned(),
        safe_action: symptom.safe_action().to_owned(),
        evidence,
        bypasses_checks: false,
    }
}
