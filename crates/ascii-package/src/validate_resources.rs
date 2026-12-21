//! Staged resource validation through restricted workers (PKG-007).
//!
//! This module is an orchestrator. It never decodes an image, parses a font, reads a
//! clip or opens a media container itself. For each inventoried asset it
//!
//! 1. reads the bytes through an [`ApprovedFiles`] handle (the private staging tree, never
//!    an arbitrary source path, shell command or broad directory),
//! 2. compares the cheap leading-magic sniff with the declared media type so an executable
//!    labelled `image/png` rejects before any worker sees it,
//! 3. derives every role the manifest and scene give the asset (source, scene media,
//!    preview, fallback, font) and asks a [`ResourceWorker`] to validate it for those roles,
//! 4. independently re-validates the worker's typed reply (dimensions, stride, extent,
//!    pixel format, frame count, duration, glyph and allocation bounds, checked
//!    arithmetic) and the shared aggregate budgets, and
//! 5. only then records [`RoleEvidence`] and returns an [`ActivationReadyManifest`].
//!
//! Worker crash, panic, timeout or malformed output is converted to a bounded
//! [`ResourceError`]; the controller is never terminated and nothing is committed.
//! [`validate_staged_resources`] consumes the staged package and discards it on failure,
//! so the library is unchanged by a rejected import.
//!
//! The restricted runner itself is SEC-005 ownership. [`ResourceWorker::isolation`] reports
//! the confinement the worker has proven; untrusted community input is refused with
//! [`ResourceErrorCode::ConfinementUnavailable`] unless it is [`IsolationState::Confined`].
//! [`InProcessDecoder`] runs the bounded `ascii-media` decoders and a bounded sfnt check in
//! the calling process and therefore reports `ReducedIsolation`: it is for trusted input and
//! for hosting inside a restricted worker process, never for the UI process on community
//! input. [`crate::ProcessResourceWorker`] is that host: it runs the same decoders in a
//! separate `ascii-resource-worker` process (an AppContainer with no capabilities inside a
//! restrictive Job Object on Windows). Messages and locations contain no package paths or file names.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ascii_core::{Budget, CancellationToken, Error as CoreError, PixelChannels, UnsupportedReason};
use ascii_media::{
    ClipReadLimits, DecodeLimits, DecodeResources, MAX_ANIMATION_DURATION, MAX_ANIMATION_FRAMES,
    decode_animation, decode_image, parse_ascii_clip_with_limits,
};
pub use ascii_media::{IsolationState, MediaOrigin};

use crate::{
    ActivationReadyManifest, CancelToken, ContentKind, MAX_DECODED_IMAGE_BYTES,
    MAX_DECODED_IMAGE_PIXELS, MAX_FONT_BYTES, Manifest, RoleEvidence, Scene, SceneNode, Source,
    StagedPackage, ValidatedManifest, sniff_content, verify_content_roles,
};

/// Bytes of an asset inspected for magic before any worker is involved.
const SNIFF_HEAD_BYTES: usize = 4096;
const MAX_VIDEO_PIXELS: u64 = MAX_DECODED_IMAGE_PIXELS;
const MAX_CLIP_CELLS_PER_FRAME: u64 = 1_048_576;
const MAX_CLIP_FRAMES: u64 = 65_536;
const MAX_CLIP_DECODED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FONT_GLYPHS: u32 = 65_535;

/// Hard budgets shared by every worker call of one import.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceLimits {
    /// Decoded still or animation canvas, in pixels (default 64,000,000).
    pub max_image_pixels: u64,
    /// One decoded canvas buffer, in bytes (default 256 MiB).
    pub max_image_bytes: u64,
    /// All retained animation canvases, in bytes (default 256 MiB).
    pub max_animation_bytes: u64,
    pub max_animation_frames: u32,
    pub max_animation_duration: Duration,
    /// Encoded font file (default 16 MiB).
    pub max_font_bytes: u64,
    /// Estimated glyph/atlas/raster allocation for a font (default 128 MiB).
    pub max_font_raster_bytes: u64,
    /// Sum of decoded buffers reported by all workers in one import (default 512 MiB).
    pub aggregate_decoded_bytes: u64,
    /// Sum of encoded bytes sent to workers in one import (default 1 GiB).
    pub aggregate_input_bytes: u64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_image_pixels: MAX_DECODED_IMAGE_PIXELS,
            max_image_bytes: MAX_DECODED_IMAGE_BYTES,
            max_animation_bytes: MAX_DECODED_IMAGE_BYTES,
            max_animation_frames: u32::try_from(MAX_ANIMATION_FRAMES).unwrap_or(u32::MAX),
            max_animation_duration: MAX_ANIMATION_DURATION,
            max_font_bytes: MAX_FONT_BYTES,
            max_font_raster_bytes: 128 * 1024 * 1024,
            aggregate_decoded_bytes: 2 * MAX_DECODED_IMAGE_BYTES,
            aggregate_input_bytes: 1024 * 1024 * 1024,
        }
    }
}

/// Orchestration options. `cancel` is checked between workers and forwarded to them.
#[derive(Clone, Debug)]
pub struct ResourceOptions {
    pub limits: ResourceLimits,
    /// Wall time for one worker call before it is abandoned (default 30 s).
    pub per_resource_timeout: Duration,
    /// Wall time for the whole validation (default 120 s).
    pub total_timeout: Duration,
    pub cancel: CancelToken,
}

impl Default for ResourceOptions {
    fn default() -> Self {
        Self {
            limits: ResourceLimits::default(),
            per_resource_timeout: Duration::from_secs(30),
            total_timeout: Duration::from_secs(120),
            cancel: CancelToken::new(),
        }
    }
}

/// A role an asset plays in the manifest or scene.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ResourceRole {
    Source,
    SceneImage,
    SceneVideo,
    Preview,
    Fallback,
    Font,
    /// Declared in the inventory but not referenced by a role (for example a license).
    Declared,
}

impl ResourceRole {
    /// Static previews and fallbacks must be a single still raster.
    const fn requires_static(self) -> bool {
        matches!(self, Self::Preview | Self::Fallback)
    }
}

/// An approved, bounded view of one staged file handed to a worker. It carries a
/// package-relative label for evidence only; a worker must not open it as a path.
#[derive(Debug)]
pub struct WorkerRequest {
    pub label: String,
    pub kind: ContentKind,
    pub roles: Vec<ResourceRole>,
    pub bytes: Vec<u8>,
    pub limits: ResourceLimits,
    pub cancel: CancelToken,
}

impl WorkerRequest {
    /// Whether any role demands a single still image.
    #[must_use]
    pub fn requires_static(&self) -> bool {
        self.roles.iter().any(|role| role.requires_static())
    }
}

/// What a worker measured about a raster still or animation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RasterReport {
    pub width: u32,
    pub height: u32,
    pub row_stride: u64,
    pub bytes_per_pixel: u8,
    /// Reported size of one canvas buffer.
    pub buffer_bytes: u64,
    pub frames: u32,
    pub total_duration_ms: u64,
}

/// What a worker measured about a font.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FontReport {
    pub glyph_count: u32,
    pub units_per_em: u32,
    pub raster_bytes: u64,
}

/// What a worker measured about an ascii-clip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipReport {
    pub columns: u32,
    pub rows: u32,
    pub frames: u64,
    pub decoded_bytes: u64,
}

/// What a restricted video worker measured about a container.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoReport {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    /// Playlist, URL or unrelated-file references the demuxer found; must be zero.
    pub external_references: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkerReply {
    Raster(RasterReport),
    Font(FontReport),
    Clip(ClipReport),
    Video(VideoReport),
}

/// Why a worker refused a resource.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rejection {
    Malformed,
    BudgetExceeded,
    Unsupported,
    Animated,
    NestedReference,
}

/// A worker's typed failure. Worker-supplied text is never propagated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerFailure {
    Rejected(Rejection),
    /// The required codec or confinement is not available in this build.
    Unavailable,
    /// The worker process crashed or exited without a trustworthy reply.
    Crashed,
    /// The worker process overran its wall-clock or CPU budget and was terminated.
    TimedOut,
    /// The worker process wrote something other than one well-formed reply.
    MalformedReply,
}

/// A restricted validator. Implementations run decoders, font and clip parsers and container
/// demuxers outside the UI/controller process (SEC-005); the controller never does.
pub trait ResourceWorker: Send + Sync {
    /// Confinement this worker has proven on this host.
    fn isolation(&self) -> IsolationState;
    fn validate(&self, request: &WorkerRequest) -> Result<WorkerReply, WorkerFailure>;
}

/// Read-only access to approved staged files. Implementations expose only inventoried files.
pub trait ApprovedFiles {
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

impl ApprovedFiles for StagedPackage {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        StagedPackage::read(self, path)
    }
}

impl ApprovedFiles for BTreeMap<String, Vec<u8>> {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.get(path).cloned()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceErrorCode {
    MissingFile,
    ExecutableContent,
    NestedArchive,
    ContentMismatch,
    UnsupportedContent,
    ImageMalformed,
    ImageBudget,
    ImageAnimatedInStaticRole,
    FontMalformed,
    FontBudget,
    ClipInvalid,
    VideoInvalid,
    NestedReference,
    AggregateBudget,
    WorkerCrashed,
    WorkerTimedOut,
    WorkerMalformedReply,
    /// A required codec is not available; the package is incompatible here, not validated.
    CodecUnavailable,
    /// Community input needs confined workers and this host has not proven them.
    ConfinementUnavailable,
    Cancelled,
    RoleMismatch,
    Staging,
}

impl ResourceErrorCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingFile => "missing-file",
            Self::ExecutableContent => "executable-content",
            Self::NestedArchive => "nested-archive",
            Self::ContentMismatch => "content-mismatch",
            Self::UnsupportedContent => "unsupported-content",
            Self::ImageMalformed => "image-malformed",
            Self::ImageBudget => "image-budget",
            Self::ImageAnimatedInStaticRole => "image-animated-in-static-role",
            Self::FontMalformed => "font-malformed",
            Self::FontBudget => "font-budget",
            Self::ClipInvalid => "clip-invalid",
            Self::VideoInvalid => "video-invalid",
            Self::NestedReference => "nested-reference",
            Self::AggregateBudget => "aggregate-budget",
            Self::WorkerCrashed => "worker-crashed",
            Self::WorkerTimedOut => "worker-timed-out",
            Self::WorkerMalformedReply => "worker-malformed-reply",
            Self::CodecUnavailable => "codec-unavailable",
            Self::ConfinementUnavailable => "confinement-unavailable",
            Self::Cancelled => "cancelled",
            Self::RoleMismatch => "role-mismatch",
            Self::Staging => "staging",
        }
    }
}

/// A sanitized, bounded resource failure. `location` is a JSON-path style manifest location.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceError {
    pub code: ResourceErrorCode,
    pub location: String,
    pub message: String,
}

impl std::fmt::Display for ResourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} at {}: {}",
            self.code.as_str(),
            self.location,
            self.message
        )
    }
}

impl std::error::Error for ResourceError {}

fn fail(code: ResourceErrorCode, location: &str, message: &str) -> ResourceError {
    ResourceError {
        code,
        location: location.to_owned(),
        message: message.to_owned(),
    }
}

/// One validated resource and what the worker established about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceRecord {
    pub location: String,
    pub kind: ContentKind,
    pub roles: Vec<ResourceRole>,
    /// `None` for text/JSON assets that need no worker.
    pub report: Option<WorkerReply>,
}

/// Evidence attached to the import result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceEvidence {
    pub origin: MediaOrigin,
    pub isolation: IsolationState,
    pub records: Vec<ResourceRecord>,
    pub decoded_bytes: u64,
    pub worker_calls: u32,
}

/// An activation-eligible manifest and its resource evidence.
#[derive(Debug)]
pub struct ValidatedResources {
    pub manifest: ActivationReadyManifest,
    pub evidence: ResourceEvidence,
}

fn collect_roles(
    manifest: &Manifest,
    scene: Option<&Scene>,
) -> BTreeMap<String, Vec<ResourceRole>> {
    let mut roles: BTreeMap<String, Vec<ResourceRole>> = BTreeMap::new();
    let mut add = |path: &str, role| {
        let entry = roles.entry(path.to_owned()).or_default();
        if !entry.contains(&role) {
            entry.push(role);
        }
    };
    match &manifest.source {
        Source::Scene { path }
        | Source::Image { path }
        | Source::Video { path }
        | Source::AsciiClip { path }
        | Source::RenderedVideo { path } => add(path, ResourceRole::Source),
    }
    if let Some(preview) = &manifest.preview {
        add(&preview.path, ResourceRole::Preview);
    }
    if let Some(fallback) = &manifest.fallback {
        add(&fallback.path, ResourceRole::Fallback);
    }
    if let Some(font) = &manifest.font {
        add(&font.path, ResourceRole::Font);
    }
    if let Some(scene) = scene {
        for node in &scene.nodes {
            match node {
                SceneNode::ImageSource { params, .. } => {
                    add(&params.path, ResourceRole::SceneImage);
                }
                SceneNode::VideoSource { params, .. } => {
                    add(&params.path, ResourceRole::SceneVideo);
                }
                _ => {}
            }
        }
    }
    roles
}

enum CallOutcome {
    Reply(Result<WorkerReply, WorkerFailure>),
    Crashed,
    TimedOut,
}

/// Runs one worker call on its own thread so a panic or hang cannot take down the caller.
/// A timed-out call is abandoned and its cancel token set; a real worker is a process that
/// the supervisor terminates.
fn run_worker(
    worker: &Arc<dyn ResourceWorker>,
    request: WorkerRequest,
    timeout: Duration,
) -> CallOutcome {
    let cancel = request.cancel.clone();
    let (sender, receiver) = mpsc::channel();
    let worker = Arc::clone(worker);
    let spawned = thread::Builder::new()
        .name("resource-worker".into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                worker.validate(&request)
            }));
            drop(sender.send(outcome));
        });
    if spawned.is_err() {
        return CallOutcome::Crashed;
    }
    match receiver.recv_timeout(timeout) {
        Ok(Ok(reply)) => CallOutcome::Reply(reply),
        Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => CallOutcome::Crashed,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancel.cancel();
            CallOutcome::TimedOut
        }
    }
}

fn malformed_reply(location: &str) -> ResourceError {
    fail(
        ResourceErrorCode::WorkerMalformedReply,
        location,
        "worker returned a reply that failed revalidation",
    )
}

fn rejection_error(kind: ContentKind, rejection: Rejection, location: &str) -> ResourceError {
    use ResourceErrorCode as C;
    let (code, message) = match (kind, rejection) {
        (_, Rejection::NestedReference) => (
            C::NestedReference,
            "resource references another file, playlist or URL",
        ),
        (ContentKind::Png | ContentKind::Jpeg, Rejection::Animated) => (
            C::ImageAnimatedInStaticRole,
            "a static preview or fallback must not be animated",
        ),
        (ContentKind::Png | ContentKind::Jpeg, Rejection::BudgetExceeded) => {
            (C::ImageBudget, "image exceeds the decode budget")
        }
        (ContentKind::Png | ContentKind::Jpeg, _) => {
            (C::ImageMalformed, "image failed restricted validation")
        }
        (ContentKind::Ttf, Rejection::BudgetExceeded) => {
            (C::FontBudget, "font exceeds the parser budget")
        }
        (ContentKind::Ttf, _) => (C::FontMalformed, "font failed restricted validation"),
        (ContentKind::AsciiClip, _) => (C::ClipInvalid, "ascii-clip failed bounded validation"),
        (ContentKind::WebM, _) => (C::VideoInvalid, "video failed restricted validation"),
        _ => (C::UnsupportedContent, "resource type is not supported"),
    };
    fail(code, location, message)
}

fn checked_raster(
    report: &RasterReport,
    request: &WorkerRequest,
    location: &str,
) -> Result<u64, ResourceError> {
    let limits = &request.limits;
    let bad = || malformed_reply(location);
    if report.width == 0 || report.height == 0 || !(3..=4).contains(&report.bytes_per_pixel) {
        return Err(bad());
    }
    let pixels = u64::from(report.width)
        .checked_mul(u64::from(report.height))
        .ok_or_else(bad)?;
    if pixels > limits.max_image_pixels {
        return Err(fail(
            ResourceErrorCode::ImageBudget,
            location,
            "decoded image exceeds the pixel budget",
        ));
    }
    let min_stride = u64::from(report.width)
        .checked_mul(u64::from(report.bytes_per_pixel))
        .ok_or_else(bad)?;
    if report.row_stride < min_stride {
        return Err(bad());
    }
    let buffer = report
        .row_stride
        .checked_mul(u64::from(report.height))
        .ok_or_else(bad)?;
    if buffer != report.buffer_bytes {
        return Err(bad());
    }
    if buffer > limits.max_image_bytes {
        return Err(fail(
            ResourceErrorCode::ImageBudget,
            location,
            "decoded image exceeds the buffer budget",
        ));
    }
    if report.frames == 0 {
        return Err(bad());
    }
    if report.frames > limits.max_animation_frames
        || Duration::from_millis(report.total_duration_ms) > limits.max_animation_duration
    {
        return Err(fail(
            ResourceErrorCode::ImageBudget,
            location,
            "animation exceeds the frame or duration budget",
        ));
    }
    let total = buffer
        .checked_mul(u64::from(report.frames))
        .ok_or_else(bad)?;
    if total > limits.max_animation_bytes {
        return Err(fail(
            ResourceErrorCode::ImageBudget,
            location,
            "animation compositing exceeds the memory budget",
        ));
    }
    if request.requires_static() && (report.frames != 1 || report.total_duration_ms != 0) {
        return Err(fail(
            ResourceErrorCode::ImageAnimatedInStaticRole,
            location,
            "a static preview or fallback must not be animated",
        ));
    }
    Ok(total)
}

fn revalidate(
    request: &WorkerRequest,
    reply: &WorkerReply,
    location: &str,
) -> Result<u64, ResourceError> {
    match (request.kind, reply) {
        (ContentKind::Png | ContentKind::Jpeg, WorkerReply::Raster(report)) => {
            checked_raster(report, request, location)
        }
        (ContentKind::Ttf, WorkerReply::Font(report)) => {
            if report.glyph_count == 0
                || report.glyph_count > MAX_FONT_GLYPHS
                || !(16..=16_384).contains(&report.units_per_em)
            {
                return Err(malformed_reply(location));
            }
            if report.raster_bytes > request.limits.max_font_raster_bytes {
                return Err(fail(
                    ResourceErrorCode::FontBudget,
                    location,
                    "font glyph or atlas allocation exceeds the budget",
                ));
            }
            Ok(report.raster_bytes)
        }
        (ContentKind::AsciiClip, WorkerReply::Clip(report)) => {
            let cells = u64::from(report.columns)
                .checked_mul(u64::from(report.rows))
                .ok_or_else(|| malformed_reply(location))?;
            if report.columns == 0
                || report.rows == 0
                || report.frames == 0
                || cells > MAX_CLIP_CELLS_PER_FRAME
                || report.frames > MAX_CLIP_FRAMES
                || report.decoded_bytes > MAX_CLIP_DECODED_BYTES
            {
                return Err(malformed_reply(location));
            }
            Ok(report.decoded_bytes)
        }
        (ContentKind::WebM, WorkerReply::Video(report)) => {
            if report.external_references > 0 {
                return Err(fail(
                    ResourceErrorCode::NestedReference,
                    location,
                    "resource references another file, playlist or URL",
                ));
            }
            let pixels = u64::from(report.width)
                .checked_mul(u64::from(report.height))
                .ok_or_else(|| malformed_reply(location))?;
            if report.width == 0 || report.height == 0 || pixels > MAX_VIDEO_PIXELS {
                return Err(malformed_reply(location));
            }
            Ok(0)
        }
        _ => Err(malformed_reply(location)),
    }
}

/// Validates every inventoried asset through `worker` and returns activation evidence.
///
/// Pure with respect to the library: nothing is installed or modified. `files` must expose
/// only approved staged files.
pub fn validate_resources(
    validated: ValidatedManifest,
    scene: Option<&Scene>,
    files: &dyn ApprovedFiles,
    worker: &Arc<dyn ResourceWorker>,
    origin: MediaOrigin,
    options: &ResourceOptions,
) -> Result<ValidatedResources, ResourceError> {
    let started = Instant::now();
    let isolation = worker.isolation();
    let roles = collect_roles(&validated.manifest, scene);
    let mut evidence = RoleEvidence::default();
    let mut records = Vec::new();
    let mut decoded_total: u64 = 0;
    let mut input_total: u64 = 0;
    let mut calls: u32 = 0;

    for (index, asset) in validated.manifest.assets.iter().enumerate() {
        let location = format!("$.assets[{index}]");
        if options.cancel.is_cancelled() {
            return Err(fail(
                ResourceErrorCode::Cancelled,
                &location,
                "validation was cancelled",
            ));
        }
        if started.elapsed() > options.total_timeout {
            return Err(fail(
                ResourceErrorCode::WorkerTimedOut,
                &location,
                "total validation time budget exhausted",
            ));
        }
        let bytes = files.read(&asset.path).ok_or_else(|| {
            fail(
                ResourceErrorCode::MissingFile,
                &location,
                "approved staged file is unavailable",
            )
        })?;
        let head = &bytes[..bytes.len().min(SNIFF_HEAD_BYTES)];
        let kind = sniff_content(head);
        match kind {
            ContentKind::Executable => {
                return Err(fail(
                    ResourceErrorCode::ExecutableContent,
                    &location,
                    "asset content is executable",
                ));
            }
            ContentKind::Archive => {
                return Err(fail(
                    ResourceErrorCode::NestedArchive,
                    &location,
                    "asset content is a nested archive",
                ));
            }
            _ => {}
        }
        if matches!(kind, ContentKind::Json | ContentKind::Text) && crate::is_scene_source_map(head)
        {
            // SDK-010: a renamed compiler source map is still a build input.
            return Err(fail(
                ResourceErrorCode::UnsupportedContent,
                &location,
                "asset content is a scene source map, a build input that is never packaged",
            ));
        }
        if !declared_type_matches(kind, &asset.media_type) {
            return Err(fail(
                ResourceErrorCode::ContentMismatch,
                &location,
                "asset content does not match its declared media type",
            ));
        }
        let asset_roles = roles
            .get(&asset.path)
            .cloned()
            .unwrap_or_else(|| vec![ResourceRole::Declared]);
        evidence.record_kind(asset.path.clone(), kind);

        if matches!(kind, ContentKind::Json | ContentKind::Text) {
            records.push(ResourceRecord {
                location,
                kind,
                roles: asset_roles,
                report: None,
            });
            continue;
        }
        if kind == ContentKind::Unknown {
            return Err(fail(
                ResourceErrorCode::UnsupportedContent,
                &location,
                "resource type is not supported",
            ));
        }
        if let Err(refused) = isolation.admit(origin) {
            return Err(fail(
                ResourceErrorCode::ConfinementUnavailable,
                &location,
                &format!("{refused}"),
            ));
        }
        let size = bytes.len() as u64;
        if kind == ContentKind::Ttf && size > options.limits.max_font_bytes {
            return Err(fail(
                ResourceErrorCode::FontBudget,
                &location,
                "font exceeds the encoded size budget",
            ));
        }
        input_total = input_total.saturating_add(size);
        if input_total > options.limits.aggregate_input_bytes {
            return Err(fail(
                ResourceErrorCode::AggregateBudget,
                &location,
                "aggregate worker input budget exhausted",
            ));
        }
        let request = WorkerRequest {
            label: location.clone(),
            kind,
            roles: asset_roles.clone(),
            bytes,
            limits: options.limits.clone(),
            cancel: options.cancel.clone(),
        };
        let probe = WorkerRequest {
            label: String::new(),
            kind,
            roles: asset_roles.clone(),
            bytes: Vec::new(),
            limits: options.limits.clone(),
            cancel: options.cancel.clone(),
        };
        calls += 1;
        let remaining = options.total_timeout.saturating_sub(started.elapsed());
        let timeout = options.per_resource_timeout.min(remaining);
        let reply = match run_worker(worker, request, timeout) {
            CallOutcome::Reply(Ok(reply)) => reply,
            CallOutcome::Reply(Err(WorkerFailure::Rejected(rejection))) => {
                return Err(rejection_error(kind, rejection, &location));
            }
            CallOutcome::Reply(Err(WorkerFailure::Crashed)) | CallOutcome::Crashed => {
                return Err(fail(
                    ResourceErrorCode::WorkerCrashed,
                    &location,
                    "worker crashed",
                ));
            }
            CallOutcome::Reply(Err(WorkerFailure::TimedOut)) | CallOutcome::TimedOut => {
                return Err(fail(
                    ResourceErrorCode::WorkerTimedOut,
                    &location,
                    "worker timed out",
                ));
            }
            CallOutcome::Reply(Err(WorkerFailure::MalformedReply)) => {
                return Err(malformed_reply(&location));
            }
            CallOutcome::Reply(Err(WorkerFailure::Unavailable)) => {
                return Err(fail(
                    ResourceErrorCode::CodecUnavailable,
                    &location,
                    "required codec or confinement is unavailable; package is incompatible here",
                ));
            }
        };
        let decoded = revalidate(&probe, &reply, &location)?;
        decoded_total = decoded_total.saturating_add(decoded);
        if decoded_total > options.limits.aggregate_decoded_bytes {
            return Err(fail(
                ResourceErrorCode::AggregateBudget,
                &location,
                "aggregate decoded memory budget exhausted",
            ));
        }
        records.push(ResourceRecord {
            location,
            kind,
            roles: asset_roles,
            report: Some(reply),
        });
    }

    let manifest =
        verify_content_roles(validated, scene, &evidence).map_err(|error| ResourceError {
            code: ResourceErrorCode::RoleMismatch,
            location: error.location,
            message: error.message,
        })?;
    Ok(ValidatedResources {
        manifest,
        evidence: ResourceEvidence {
            origin,
            isolation,
            records,
            decoded_bytes: decoded_total,
            worker_calls: calls,
        },
    })
}

/// Validates a staged package and discards its staging tree on any failure, so a rejected
/// import leaves the library unchanged. On success the staged package is returned for the
/// caller's commit step.
pub fn validate_staged_resources(
    staged: StagedPackage,
    validated: ValidatedManifest,
    scene: Option<&Scene>,
    worker: &Arc<dyn ResourceWorker>,
    origin: MediaOrigin,
    options: &ResourceOptions,
) -> Result<(StagedPackage, ValidatedResources), ResourceError> {
    match validate_resources(validated, scene, &staged, worker, origin, options) {
        Ok(resources) => Ok((staged, resources)),
        Err(error) => {
            if staged.discard().is_err() {
                return Err(ResourceError {
                    code: ResourceErrorCode::Staging,
                    location: error.location,
                    message: "staging could not be removed after a rejected import".into(),
                });
            }
            Err(error)
        }
    }
}

fn declared_type_matches(kind: ContentKind, media_type: &str) -> bool {
    match media_type {
        "image/png" => kind == ContentKind::Png,
        "image/jpeg" => kind == ContentKind::Jpeg,
        "video/webm" => kind == ContentKind::WebM,
        "font/ttf" => kind == ContentKind::Ttf,
        "application/vnd.asciiwall.ascii-clip" => kind == ContentKind::AsciiClip,
        "application/json" => kind == ContentKind::Json,
        "text/plain" => matches!(kind, ContentKind::Text | ContentKind::Json),
        _ => false,
    }
}

/// Bounded decoders run in the calling process.
///
/// This is the code a restricted worker process executes; hosting it in the UI process on
/// community input would defeat the boundary, so it reports `ReducedIsolation` and untrusted
/// community packages are refused unless a confined host wraps it. WebM requires the
/// restricted FFmpeg worker (VID-001/SEC-005) and is reported `Unavailable`.
#[derive(Clone, Debug)]
pub struct InProcessDecoder {
    resources: DecodeResources,
}

impl Default for InProcessDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl InProcessDecoder {
    #[must_use]
    pub fn new() -> Self {
        Self {
            resources: DecodeResources::new(4, 1024 * 1024 * 1024),
        }
    }
}

fn map_core(error: &CoreError) -> WorkerFailure {
    match error {
        CoreError::BudgetExceeded(_) | CoreError::SizeOverflow | CoreError::AllocationFailed => {
            WorkerFailure::Rejected(Rejection::BudgetExceeded)
        }
        CoreError::Unsupported(UnsupportedReason::AnimatedImage) => {
            WorkerFailure::Rejected(Rejection::Animated)
        }
        CoreError::Unsupported(_) => WorkerFailure::Rejected(Rejection::Unsupported),
        CoreError::Cancelled | CoreError::TemporarilyUnavailable => WorkerFailure::Unavailable,
        _ => WorkerFailure::Rejected(Rejection::Malformed),
    }
}

fn bytes_per_pixel(channels: PixelChannels) -> Result<u8, WorkerFailure> {
    match channels {
        PixelChannels::Rgb => Ok(3),
        PixelChannels::Rgba => Ok(4),
        _ => Err(WorkerFailure::Rejected(Rejection::Unsupported)),
    }
}

fn decode_limits(request: &WorkerRequest, resources: &DecodeResources) -> DecodeLimits {
    let raster = request.limits.max_image_bytes;
    DecodeLimits::new(
        Budget::new(raster, raster, raster.saturating_mul(16)),
        resources.clone(),
        65_535,
        65_535,
        request.limits.max_image_bytes,
        raster,
    )
}

impl ResourceWorker for InProcessDecoder {
    fn isolation(&self) -> IsolationState {
        IsolationState::ReducedIsolation
    }

    fn validate(&self, request: &WorkerRequest) -> Result<WorkerReply, WorkerFailure> {
        let cancel = CancellationToken::new();
        match request.kind {
            ContentKind::Png | ContentKind::Jpeg => {
                // Refuse an oversized declared raster before any pixel or CRC work.
                if request.kind == ContentKind::Png {
                    let width = be32(&request.bytes, 16);
                    let height = be32(&request.bytes, 20);
                    if let (Some(width), Some(height)) = (width, height) {
                        let pixels = u64::from(width) * u64::from(height);
                        if width == 0 || height == 0 || pixels > request.limits.max_image_pixels {
                            return Err(WorkerFailure::Rejected(if pixels == 0 {
                                Rejection::Malformed
                            } else {
                                Rejection::BudgetExceeded
                            }));
                        }
                    }
                }
                let limits = decode_limits(request, &self.resources);
                match decode_image(&mut Cursor::new(&request.bytes), &limits, &cancel) {
                    Ok(frame) => {
                        let bpp = bytes_per_pixel(frame.format().channels())?;
                        Ok(WorkerReply::Raster(RasterReport {
                            width: frame.width(),
                            height: frame.height(),
                            row_stride: frame.row_stride() as u64,
                            bytes_per_pixel: bpp,
                            buffer_bytes: frame.pixels().len() as u64,
                            frames: 1,
                            total_duration_ms: 0,
                        }))
                    }
                    Err(CoreError::Unsupported(UnsupportedReason::AnimatedImage)) => {
                        if request.requires_static() {
                            return Err(WorkerFailure::Rejected(Rejection::Animated));
                        }
                        let animation =
                            decode_animation(&mut Cursor::new(&request.bytes), &limits, &cancel)
                                .map_err(|error| map_core(&error))?;
                        let first = animation
                            .frames()
                            .first()
                            .ok_or(WorkerFailure::Rejected(Rejection::Malformed))?
                            .image();
                        let bpp = bytes_per_pixel(first.format().channels())?;
                        Ok(WorkerReply::Raster(RasterReport {
                            width: first.width(),
                            height: first.height(),
                            row_stride: first.row_stride() as u64,
                            bytes_per_pixel: bpp,
                            buffer_bytes: first.pixels().len() as u64,
                            frames: u32::try_from(animation.frames().len())
                                .map_err(|_| WorkerFailure::Rejected(Rejection::Malformed))?,
                            total_duration_ms: u64::try_from(animation.loop_duration().as_millis())
                                .unwrap_or(u64::MAX),
                        }))
                    }
                    Err(error) => Err(map_core(&error)),
                }
            }
            ContentKind::Ttf => {
                let report = inspect_sfnt(&request.bytes, &request.limits)?;
                Ok(WorkerReply::Font(report))
            }
            ContentKind::AsciiClip => {
                let mut limits = ClipReadLimits::default();
                limits.resources = self.resources.clone();
                limits.max_input_bytes = request.limits.max_image_bytes;
                let clip = parse_ascii_clip_with_limits(&request.bytes, &limits)
                    .map_err(|_| WorkerFailure::Rejected(Rejection::Malformed))?;
                let frames = clip.frames();
                let columns = clip.columns();
                let rows = clip.rows();
                Ok(WorkerReply::Clip(ClipReport {
                    columns,
                    rows,
                    frames: frames.len() as u64,
                    decoded_bytes: u64::from(columns)
                        .saturating_mul(u64::from(rows))
                        .saturating_mul(frames.len() as u64)
                        .saturating_mul(12),
                }))
            }
            // WebM needs the restricted FFmpeg worker; never pretend it validated.
            _ => Err(WorkerFailure::Unavailable),
        }
    }
}

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(2)?)?;
    Some(u32::from(u16::from_be_bytes([slice[0], slice[1]])))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Bounded structural TrueType check: table directory, required tables, bounds, overlap,
/// `head`/`maxp`/`loca` consistency, and an estimated glyph raster allocation.
fn inspect_sfnt(bytes: &[u8], limits: &ResourceLimits) -> Result<FontReport, WorkerFailure> {
    let bad = WorkerFailure::Rejected(Rejection::Malformed);
    if bytes.len() as u64 > limits.max_font_bytes {
        return Err(WorkerFailure::Rejected(Rejection::BudgetExceeded));
    }
    let table_count = be16(bytes, 4).ok_or(bad)? as usize;
    if !(1..=64).contains(&table_count) {
        return Err(bad);
    }
    let directory_end = 12 + table_count * 16;
    if directory_end > bytes.len() {
        return Err(bad);
    }
    let mut tables: BTreeMap<[u8; 4], (usize, usize)> = BTreeMap::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for index in 0..table_count {
        let at = 12 + index * 16;
        let tag = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
        let offset = be32(bytes, at + 8).ok_or(bad)? as usize;
        let length = be32(bytes, at + 12).ok_or(bad)? as usize;
        let end = offset.checked_add(length).ok_or(bad)?;
        if offset < directory_end
            || end > bytes.len()
            || tables.insert(tag, (offset, length)).is_some()
        {
            return Err(bad);
        }
        spans.push((offset, end));
    }
    spans.sort_unstable();
    if spans.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(bad);
    }
    let table = |tag: &[u8; 4]| tables.get(tag).copied().ok_or(bad);
    for required in [
        b"cmap", b"glyf", b"head", b"hhea", b"hmtx", b"loca", b"maxp",
    ] {
        table(required)?;
    }
    let (head, head_len) = table(b"head")?;
    if head_len < 54 || be32(bytes, head + 12) != Some(0x5F0F_3CF5) {
        return Err(bad);
    }
    let units_per_em = be16(bytes, head + 18).ok_or(bad)?;
    let loca_format = be16(bytes, head + 50).ok_or(bad)?;
    if !(16..=16_384).contains(&units_per_em) || loca_format > 1 {
        return Err(bad);
    }
    let (maxp, maxp_len) = table(b"maxp")?;
    if maxp_len < 6 {
        return Err(bad);
    }
    let glyph_count = be16(bytes, maxp + 4).ok_or(bad)?;
    if glyph_count == 0 {
        return Err(bad);
    }
    let entries = glyph_count as usize + 1;
    let entry_size = if loca_format == 0 { 2 } else { 4 };
    let (_, loca_len) = table(b"loca")?;
    if loca_len < entries * entry_size {
        return Err(bad);
    }
    // Estimated per-glyph raster/atlas allocation: a 32x32 single-channel cell.
    let raster_bytes = u64::from(glyph_count) * 32 * 32;
    Ok(FontReport {
        glyph_count,
        units_per_em,
        raster_bytes,
    })
}
