//! Portable multi-output assignment modes, per-output pacing and aggregate resource accounting.
//!
//! An [`OutputGroup`] holds one of four assignment modes:
//!
//! - [`AssignmentMode::Independent`]: each output owns its scene (package, effective settings and
//!   font) and its own timeline. Pausing or seeking one output never moves another.
//! - [`AssignmentMode::Mirror`]: every output shows the same source at the same media time, but
//!   each output fits the scene into its own surface, so grids can differ.
//! - [`AssignmentMode::Span`]: one scene is fitted into a user-selected virtual desktop rectangle
//!   (which may have a negative origin and contain gaps between outputs); each output presents the
//!   part of that rectangle it covers.
//! - [`AssignmentMode::Synchronized`]: each output owns its scene, but every scene derives its
//!   media time from one shared monotonic phase. Sources, settings and timelines are not shared.
//!
//! [`OutputGroup::plan`] is a pure function from the group and the outputs currently present to an
//! [`AssignmentPlan`] with exact integer fit previews (content rectangle, visible scene window and
//! character grid per output). Outputs that are configured but absent are reported as missing.
//! Unplugging an output never stretches the remaining scene: a span keeps its selected virtual
//! rectangle unless the user explicitly selected [`MissingOutputPolicy::RefitToRemaining`].
//!
//! [`SharingPlan::from_plan`] decides which stages may be shared. Decode is shared only between
//! outputs bound to the same source on the same timeline; conversion is shared only when source,
//! timeline, effective settings, font metrics, grid and visible scene window all agree. GPU
//! allocations (glyph atlases and cell buffers) are keyed by adapter, so two adapters always count
//! two allocations and an upload per adapter: holding an `Arc` to a CPU value does not share
//! native GPU memory across devices.
//!
//! [`ResourceLedger`] enforces one aggregate budget across every output, counting the active,
//! prepared and replaced presentation states plus exports. At most two presentation states may be
//! held at once (the running state and one prepared or retiring state during an Apply overlap);
//! anything beyond the budget is refused rather than assumed to share memory.
//!
//! [`OutputPacer`] gives each output its own refresh-rate deadline and a bounded frame queue.
//! Producing frames never waits on a presenter: a stalled presenter only fills its own queue, after
//! which its oldest frames are dropped and counted, while healthy outputs keep advancing. Span and
//! mirror presentation across outputs with different refresh rates or GPUs is therefore best
//! effort; there is no synchronized scanout, and outputs can show media times up to one refresh
//! interval apart.
//!
//! This module performs no native calls and holds no locks; it is single-owner state for the
//! runtime thread.

use ascii_core::{Generation, MonitorId};

/// Maximum number of outputs in one assignment group.
pub const MAX_GROUP_OUTPUTS: usize = 16;
/// Maximum per-output presentation queue capacity.
pub const MAX_OUTPUT_QUEUE: usize = 8;
/// Maximum number of presentation states held at once (active plus one prepared or replaced).
pub const MAX_PRESENTATION_STATES: usize = 2;

const NANOS_PER_SECOND_MILLI: u64 = 1_000_000_000_000;

/// Errors from assignment-mode planning, clocks, pacing and accounting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputModeError {
    /// A rectangle, scene size, cell size, refresh rate or duration is zero or out of range.
    InvalidGeometry,
    /// A group must contain a mode-appropriate number of outputs within [`MAX_GROUP_OUTPUTS`].
    InvalidOutputCount,
    /// An output appears twice in a group or in the present-output list.
    DuplicateOutput,
    /// A span's present outputs overlap in desktop space.
    OverlappingOutputs,
    /// The output is not a member of this group or pacer.
    UnknownOutput,
    /// A clock operation was requested at a time earlier than the timeline's last anchor.
    NonMonotonicTime,
    /// The requested operation is not valid in the current lifecycle state.
    InvalidState,
    /// The caller's generation does not match the generation held by the ledger.
    StaleGeneration,
    /// A queue capacity is zero or exceeds [`MAX_OUTPUT_QUEUE`].
    InvalidQueueCapacity,
    /// Another presentation state would exceed [`MAX_PRESENTATION_STATES`].
    ApplyOverlapExceeded,
    /// The aggregate budget would be oversubscribed; the request was denied.
    BudgetExceeded(BudgetResource),
    /// A computation overflowed its integer domain.
    ArithmeticOverflow,
}

impl core::fmt::Display for OutputModeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let text = match self {
            Self::InvalidGeometry => "invalid output-mode geometry",
            Self::InvalidOutputCount => "invalid output count for assignment mode",
            Self::DuplicateOutput => "duplicate output",
            Self::OverlappingOutputs => "span outputs overlap",
            Self::UnknownOutput => "unknown output",
            Self::NonMonotonicTime => "non-monotonic clock time",
            Self::InvalidState => "invalid presentation state",
            Self::StaleGeneration => "stale presentation generation",
            Self::InvalidQueueCapacity => "invalid output queue capacity",
            Self::ApplyOverlapExceeded => "too many presentation states during apply",
            Self::BudgetExceeded(_) => "aggregate resource budget exceeded",
            Self::ArithmeticOverflow => "output-mode arithmetic overflow",
        };
        f.write_str(text)
    }
}

impl std::error::Error for OutputModeError {}

/// Budgeted resource that a request would oversubscribe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetResource {
    /// Aggregate CPU memory for decoded frames and converted cell grids.
    CpuMemory,
    /// Concurrent decoder instances.
    Decoders,
    /// Concurrent exports.
    Exports,
    /// Memory on one GPU adapter.
    AdapterMemory(GpuAdapterId),
    /// Memory summed over every GPU adapter.
    TotalGpuMemory,
}

/// A desktop-space pixel rectangle with a signed origin and half-open edges.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PixelRect {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
}

impl PixelRect {
    /// Creates a non-empty rectangle whose edges fit the signed 32-bit desktop domain.
    pub fn new(left: i32, top: i32, width: u32, height: u32) -> Result<Self, OutputModeError> {
        if width == 0 || height == 0 {
            return Err(OutputModeError::InvalidGeometry);
        }
        let right = i64::from(left) + i64::from(width);
        let bottom = i64::from(top) + i64::from(height);
        if right > i64::from(i32::MAX) || bottom > i64::from(i32::MAX) {
            return Err(OutputModeError::InvalidGeometry);
        }
        Ok(Self {
            left,
            top,
            width,
            height,
        })
    }

    /// Left edge.
    #[must_use]
    pub const fn left(self) -> i32 {
        self.left
    }

    /// Top edge.
    #[must_use]
    pub const fn top(self) -> i32 {
        self.top
    }

    /// Width in pixels.
    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    fn right(self) -> i64 {
        i64::from(self.left) + i64::from(self.width)
    }

    fn bottom(self) -> i64 {
        i64::from(self.top) + i64::from(self.height)
    }

    fn area(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let left = i64::from(self.left).max(i64::from(other.left));
        let top = i64::from(self.top).max(i64::from(other.top));
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= left || bottom <= top {
            return None;
        }
        Some(Self {
            left: i32::try_from(left).ok()?,
            top: i32::try_from(top).ok()?,
            width: u32::try_from(right - left).ok()?,
            height: u32::try_from(bottom - top).ok()?,
        })
    }

    fn union(self, other: Self) -> Self {
        let left = self.left.min(other.left);
        let top = self.top.min(other.top);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        // Both inputs are valid, so the union stays inside the validated i32 edge domain.
        Self {
            left,
            top,
            width: (right - i64::from(left)) as u32,
            height: (bottom - i64::from(top)) as u32,
        }
    }
}

/// An unsigned window relative to a surface or a scene.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Window {
    /// Left offset.
    pub left: u32,
    /// Top offset.
    pub top: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl Window {
    /// Creates a window.
    #[must_use]
    pub const fn new(left: u32, top: u32, width: u32, height: u32) -> Self {
        Self {
            left,
            top,
            width,
            height,
        }
    }
}

/// Character-grid dimensions for one output's fitted content.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct GridDims {
    /// Columns.
    pub columns: u32,
    /// Rows.
    pub rows: u32,
}

impl GridDims {
    fn cells(self) -> u64 {
        u64::from(self.columns) * u64::from(self.rows)
    }
}

/// Local identity of a GPU adapter (for example a hashed adapter LUID); never portable.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct GpuAdapterId(u64);

impl GpuAdapterId {
    /// Creates an adapter identity.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// One present output as probed by the host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputDescriptor {
    monitor: MonitorId,
    desktop: PixelRect,
    refresh_millihertz: u32,
    gpu: GpuAdapterId,
}

impl OutputDescriptor {
    /// Creates a descriptor; the refresh rate must be between 1 Hz and 1000 Hz.
    pub fn new(
        monitor: MonitorId,
        desktop: PixelRect,
        refresh_millihertz: u32,
        gpu: GpuAdapterId,
    ) -> Result<Self, OutputModeError> {
        if !(1_000..=1_000_000).contains(&refresh_millihertz) {
            return Err(OutputModeError::InvalidGeometry);
        }
        Ok(Self {
            monitor,
            desktop,
            refresh_millihertz,
            gpu,
        })
    }

    /// Local monitor identity.
    #[must_use]
    pub const fn monitor(&self) -> MonitorId {
        self.monitor
    }

    /// Desktop rectangle in physical pixels.
    #[must_use]
    pub const fn desktop(&self) -> PixelRect {
        self.desktop
    }

    /// GPU adapter that presents this output.
    #[must_use]
    pub const fn gpu(&self) -> GpuAdapterId {
        self.gpu
    }

    fn refresh_interval_ns(&self) -> u64 {
        NANOS_PER_SECOND_MILLI / u64::from(self.refresh_millihertz)
    }
}

/// How a scene is fitted into a surface or span rectangle. Stretch is only used when selected.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FitPolicy {
    /// Preserve the whole scene; unused surface area is blank bars.
    Letterbox,
    /// Fill the surface; the scene is centered and cropped.
    Crop,
    /// Fill the surface with the whole scene, distorting its aspect ratio.
    Stretch,
}

/// Monospace font metrics that determine cell size and the glyph atlas.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FontMetrics {
    key: u64,
    cell_width: u32,
    cell_height: u32,
    atlas_bytes: u64,
}

impl FontMetrics {
    /// Creates metrics; `key` is a digest of font face, size and rasterization settings.
    pub fn new(
        key: u64,
        cell_width: u32,
        cell_height: u32,
        atlas_bytes: u64,
    ) -> Result<Self, OutputModeError> {
        if cell_width == 0 || cell_height == 0 {
            return Err(OutputModeError::InvalidGeometry);
        }
        Ok(Self {
            key,
            cell_width,
            cell_height,
            atlas_bytes,
        })
    }
}

/// One scene: source, effective settings, font, native size, loop duration and fit policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SceneSpec {
    source: u64,
    settings: u64,
    font: FontMetrics,
    width: u32,
    height: u32,
    duration_ns: u64,
    fit: FitPolicy,
}

impl SceneSpec {
    /// Creates a scene. `source` and `settings` are digests of the media source and the effective
    /// (post-override) settings; package identity alone is not a compatibility key.
    pub fn new(
        source: u64,
        settings: u64,
        font: FontMetrics,
        (width, height): (u32, u32),
        duration_ns: u64,
        fit: FitPolicy,
    ) -> Result<Self, OutputModeError> {
        if width == 0 || height == 0 || duration_ns == 0 {
            return Err(OutputModeError::InvalidGeometry);
        }
        Ok(Self {
            source,
            settings,
            font,
            width,
            height,
            duration_ns,
            fit,
        })
    }

    /// Returns a copy with a different fit policy.
    #[must_use]
    pub const fn with_fit(mut self, fit: FitPolicy) -> Self {
        self.fit = fit;
        self
    }

    fn decoded_frame_bytes(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * 4
    }
}

/// What a span does when one of its outputs is missing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MissingOutputPolicy {
    /// Keep the selected virtual rectangle; the missing output's area is simply not shown.
    KeepLayout,
    /// Explicitly refit the scene to the bounding rectangle of the remaining outputs.
    RefitToRemaining,
    /// Suspend the whole span until every output is present again.
    SuspendGroup,
}

/// Assignment mode for a group of outputs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssignmentMode {
    /// Separate scene and timeline per output.
    Independent(Vec<(MonitorId, SceneSpec)>),
    /// One scene and timeline shown on every output, fitted independently.
    Mirror {
        /// The shared scene.
        scene: SceneSpec,
        /// Member outputs.
        outputs: Vec<MonitorId>,
    },
    /// One scene fitted into a selected virtual rectangle across outputs.
    Span {
        /// The shared scene.
        scene: SceneSpec,
        /// Member outputs.
        outputs: Vec<MonitorId>,
        /// Selected virtual desktop rectangle, including gaps and negative origins.
        virtual_rect: PixelRect,
        /// Behavior when a member output is absent.
        missing: MissingOutputPolicy,
    },
    /// Separate scenes sharing only one monotonic phase.
    Synchronized(Vec<(MonitorId, SceneSpec)>),
}

/// Discriminant of [`AssignmentMode`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModeKind {
    /// See [`AssignmentMode::Independent`].
    Independent,
    /// See [`AssignmentMode::Mirror`].
    Mirror,
    /// See [`AssignmentMode::Span`].
    Span,
    /// See [`AssignmentMode::Synchronized`].
    Synchronized,
}

/// Index of a timeline owned by a group's [`ModeClock`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TimelineSlot(u32);

/// How an output's media time is derived.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockSharing {
    /// The output owns its timeline.
    Own,
    /// The output shares source time with the other members.
    SharedTimeline,
    /// The output owns its timeline but derives it from a shared monotonic phase.
    SharedPhase,
}

/// Clock binding for one output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockBinding {
    /// Timeline identity used for decode-sharing decisions.
    pub timeline: TimelineSlot,
    /// Sharing semantics.
    pub sharing: ClockSharing,
}

/// Fit preview for one output: where scene content lands and which scene window it shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputContent {
    /// Content rectangle in this output's surface pixels; the rest is blank.
    pub surface: Window,
    /// Visible scene window in scene pixels.
    pub scene: Window,
    /// Character grid covering the content rectangle.
    pub grid: GridDims,
}

/// Plan for one present output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputPlan {
    /// Local monitor identity.
    pub monitor: MonitorId,
    /// Presenting GPU adapter.
    pub gpu: GpuAdapterId,
    /// Surface size in pixels.
    pub surface: (u32, u32),
    /// Scene shown on this output.
    pub scene: SceneSpec,
    /// Clock binding.
    pub clock: ClockBinding,
    /// Fitted content; `None` when the output shows no scene content (for example a span output
    /// covered only by letterbox bars, or content smaller than one cell).
    pub content: Option<OutputContent>,
}

/// Span preview for the effective virtual rectangle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpanPreview {
    /// Effective virtual rectangle (the selected one unless refit was explicitly chosen).
    pub virtual_rect: PixelRect,
    /// Desktop rectangle covered by scene content after fitting into `virtual_rect`.
    pub scene_content: PixelRect,
    /// Scene window visible inside `scene_content`.
    pub visible_scene: Window,
    /// Scene-content pixels not covered by a present output (gaps and missing outputs).
    pub uncovered_pixels: u64,
}

/// Exact, pure plan for one topology generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssignmentPlan {
    /// Topology generation the plan was computed for.
    pub generation: Generation,
    /// Assignment mode.
    pub mode: ModeKind,
    /// Plans for member outputs that are present, in group order.
    pub outputs: Vec<OutputPlan>,
    /// Member outputs that are absent.
    pub missing: Vec<MonitorId>,
    /// Span preview, for span mode.
    pub span: Option<SpanPreview>,
    /// The group is suspended because of [`MissingOutputPolicy::SuspendGroup`].
    pub suspended: bool,
}

impl AssignmentPlan {
    /// Returns the plan for one output.
    #[must_use]
    pub fn output(&self, monitor: MonitorId) -> Option<&OutputPlan> {
        self.outputs.iter().find(|plan| plan.monitor == monitor)
    }
}

/// A validated group of outputs in one assignment mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputGroup {
    mode: AssignmentMode,
}

impl OutputGroup {
    /// Validates a mode: unique members, mirror/synchronized with at least two outputs, and at
    /// most [`MAX_GROUP_OUTPUTS`].
    pub fn new(mode: AssignmentMode) -> Result<Self, OutputModeError> {
        let (members, minimum) = match &mode {
            AssignmentMode::Independent(scenes) => {
                (scenes.iter().map(|(m, _)| *m).collect::<Vec<_>>(), 1)
            }
            AssignmentMode::Synchronized(scenes) => (scenes.iter().map(|(m, _)| *m).collect(), 2),
            AssignmentMode::Mirror { outputs, .. } => (outputs.clone(), 2),
            AssignmentMode::Span { outputs, .. } => (outputs.clone(), 1),
        };
        if members.len() < minimum || members.len() > MAX_GROUP_OUTPUTS {
            return Err(OutputModeError::InvalidOutputCount);
        }
        ensure_unique(&members)?;
        Ok(Self { mode })
    }

    /// The validated mode.
    #[must_use]
    pub const fn mode(&self) -> &AssignmentMode {
        &self.mode
    }

    /// Mode discriminant.
    #[must_use]
    pub const fn kind(&self) -> ModeKind {
        match self.mode {
            AssignmentMode::Independent(_) => ModeKind::Independent,
            AssignmentMode::Mirror { .. } => ModeKind::Mirror,
            AssignmentMode::Span { .. } => ModeKind::Span,
            AssignmentMode::Synchronized(_) => ModeKind::Synchronized,
        }
    }

    /// Member outputs in group order.
    #[must_use]
    pub fn members(&self) -> Vec<MonitorId> {
        match &self.mode {
            AssignmentMode::Independent(scenes) | AssignmentMode::Synchronized(scenes) => {
                scenes.iter().map(|(m, _)| *m).collect()
            }
            AssignmentMode::Mirror { outputs, .. } | AssignmentMode::Span { outputs, .. } => {
                outputs.clone()
            }
        }
    }

    fn scene_for(&self, index: usize) -> SceneSpec {
        match &self.mode {
            AssignmentMode::Independent(scenes) | AssignmentMode::Synchronized(scenes) => {
                scenes[index].1
            }
            AssignmentMode::Mirror { scene, .. } | AssignmentMode::Span { scene, .. } => *scene,
        }
    }

    fn binding_for(&self, index: usize) -> ClockBinding {
        let own = TimelineSlot(index as u32);
        match self.mode {
            AssignmentMode::Independent(_) => ClockBinding {
                timeline: own,
                sharing: ClockSharing::Own,
            },
            AssignmentMode::Synchronized(_) => ClockBinding {
                timeline: own,
                sharing: ClockSharing::SharedPhase,
            },
            AssignmentMode::Mirror { .. } | AssignmentMode::Span { .. } => ClockBinding {
                timeline: TimelineSlot(0),
                sharing: ClockSharing::SharedTimeline,
            },
        }
    }

    /// Computes the exact plan for the outputs currently present. Present outputs that are not
    /// members are ignored; absent members are reported in [`AssignmentPlan::missing`].
    pub fn plan(
        &self,
        present: &[OutputDescriptor],
        generation: Generation,
    ) -> Result<AssignmentPlan, OutputModeError> {
        if present.len() > MAX_GROUP_OUTPUTS * 4 {
            return Err(OutputModeError::InvalidOutputCount);
        }
        ensure_unique(
            &present
                .iter()
                .map(OutputDescriptor::monitor)
                .collect::<Vec<_>>(),
        )?;
        let members = self.members();
        let mut found: Vec<(usize, OutputDescriptor)> = Vec::new();
        let mut missing = Vec::new();
        for (index, member) in members.iter().enumerate() {
            match present.iter().find(|output| output.monitor == *member) {
                Some(output) => found.push((index, *output)),
                None => missing.push(*member),
            }
        }

        let mut plan = AssignmentPlan {
            generation,
            mode: self.kind(),
            outputs: Vec::with_capacity(found.len()),
            missing,
            span: None,
            suspended: false,
        };

        if let AssignmentMode::Span {
            scene,
            virtual_rect,
            missing: policy,
            ..
        } = &self.mode
        {
            for (position, (_, output)) in found.iter().enumerate() {
                for (_, earlier) in &found[..position] {
                    if output.desktop.intersect(earlier.desktop).is_some() {
                        return Err(OutputModeError::OverlappingOutputs);
                    }
                }
            }
            let effective = match policy {
                MissingOutputPolicy::RefitToRemaining if !plan.missing.is_empty() => found
                    .iter()
                    .filter_map(|(_, output)| output.desktop.intersect(*virtual_rect))
                    .reduce(PixelRect::union),
                _ => Some(*virtual_rect),
            };
            plan.suspended =
                *policy == MissingOutputPolicy::SuspendGroup && !plan.missing.is_empty();
            let Some(effective) = effective else {
                return Ok(plan);
            };
            let (content, visible) = fit(scene, effective.width, effective.height)?;
            let scene_content = PixelRect::new(
                checked_i32(i64::from(effective.left) + i64::from(content.left))?,
                checked_i32(i64::from(effective.top) + i64::from(content.top))?,
                content.width,
                content.height,
            )?;
            let mut covered = 0_u64;
            for (index, output) in &found {
                let intersection = output.desktop.intersect(scene_content);
                if let Some(part) = intersection {
                    covered += part.area();
                }
                let content = intersection
                    .map(|part| span_content(scene, output, part, scene_content, visible))
                    .transpose()?
                    .flatten();
                plan.outputs.push(OutputPlan {
                    monitor: output.monitor,
                    gpu: output.gpu,
                    surface: (output.desktop.width, output.desktop.height),
                    scene: *scene,
                    clock: self.binding_for(*index),
                    content: if plan.suspended { None } else { content },
                });
            }
            plan.span = Some(SpanPreview {
                virtual_rect: effective,
                scene_content,
                visible_scene: visible,
                uncovered_pixels: scene_content.area() - covered,
            });
            return Ok(plan);
        }

        for (index, output) in &found {
            let scene = self.scene_for(*index);
            let (surface, visible) = fit(&scene, output.desktop.width, output.desktop.height)?;
            plan.outputs.push(OutputPlan {
                monitor: output.monitor,
                gpu: output.gpu,
                surface: (output.desktop.width, output.desktop.height),
                scene,
                clock: self.binding_for(*index),
                content: content_for(&scene, surface, visible),
            });
        }
        Ok(plan)
    }
}

fn ensure_unique(monitors: &[MonitorId]) -> Result<(), OutputModeError> {
    for (index, monitor) in monitors.iter().enumerate() {
        if monitors[..index].contains(monitor) {
            return Err(OutputModeError::DuplicateOutput);
        }
    }
    Ok(())
}

fn checked_i32(value: i64) -> Result<i32, OutputModeError> {
    i32::try_from(value).map_err(|_| OutputModeError::ArithmeticOverflow)
}

fn checked_u32(value: u64) -> Result<u32, OutputModeError> {
    u32::try_from(value).map_err(|_| OutputModeError::ArithmeticOverflow)
}

/// Fits a scene into a target; returns (content window in target, visible scene window).
fn fit(
    scene: &SceneSpec,
    target_width: u32,
    target_height: u32,
) -> Result<(Window, Window), OutputModeError> {
    let (sw, sh) = (u64::from(scene.width), u64::from(scene.height));
    let (tw, th) = (u64::from(target_width), u64::from(target_height));
    let full_target = Window::new(0, 0, target_width, target_height);
    let full_scene = Window::new(0, 0, scene.width, scene.height);
    match scene.fit {
        FitPolicy::Stretch => Ok((full_target, full_scene)),
        FitPolicy::Letterbox => {
            if tw * sh <= th * sw {
                let height = checked_u32(tw * sh / sw)?.max(1);
                let top = (target_height - height) / 2;
                Ok((Window::new(0, top, target_width, height), full_scene))
            } else {
                let width = checked_u32(th * sw / sh)?.max(1);
                let left = (target_width - width) / 2;
                Ok((Window::new(left, 0, width, target_height), full_scene))
            }
        }
        FitPolicy::Crop => {
            if tw * sh >= th * sw {
                let height = checked_u32(sw * th / tw)?.max(1);
                let top = (scene.height - height) / 2;
                Ok((full_target, Window::new(0, top, scene.width, height)))
            } else {
                let width = checked_u32(sh * tw / th)?.max(1);
                let left = (scene.width - width) / 2;
                Ok((full_target, Window::new(left, 0, width, scene.height)))
            }
        }
    }
}

fn content_for(scene: &SceneSpec, surface: Window, visible: Window) -> Option<OutputContent> {
    let grid = GridDims {
        columns: surface.width / scene.font.cell_width,
        rows: surface.height / scene.font.cell_height,
    };
    (grid.columns > 0 && grid.rows > 0).then_some(OutputContent {
        surface,
        scene: visible,
        grid,
    })
}

fn span_content(
    scene: &SceneSpec,
    output: &OutputDescriptor,
    part: PixelRect,
    scene_content: PixelRect,
    visible: Window,
) -> Result<Option<OutputContent>, OutputModeError> {
    let surface = Window::new(
        checked_u32((i64::from(part.left) - i64::from(output.desktop.left)) as u64)?,
        checked_u32((i64::from(part.top) - i64::from(output.desktop.top)) as u64)?,
        part.width,
        part.height,
    );
    let map = |offset: i64, origin: i32, extent: u32, visible_origin: u32, visible_extent: u32| {
        let relative = (offset - i64::from(origin)) as u64;
        u64::from(visible_origin) + relative * u64::from(visible_extent) / u64::from(extent)
    };
    let x0 = map(
        i64::from(part.left),
        scene_content.left,
        scene_content.width,
        visible.left,
        visible.width,
    );
    let x1 = map(
        part.right(),
        scene_content.left,
        scene_content.width,
        visible.left,
        visible.width,
    );
    let y0 = map(
        i64::from(part.top),
        scene_content.top,
        scene_content.height,
        visible.top,
        visible.height,
    );
    let y1 = map(
        part.bottom(),
        scene_content.top,
        scene_content.height,
        visible.top,
        visible.height,
    );
    let window = Window::new(
        checked_u32(x0)?,
        checked_u32(y0)?,
        checked_u32(x1 - x0)?,
        checked_u32(y1 - y0)?,
    );
    Ok(content_for(scene, surface, window))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Timeline {
    anchor_now: u64,
    anchor_elapsed: u64,
    paused: bool,
}

impl Timeline {
    const fn new(start: u64) -> Self {
        Self {
            anchor_now: start,
            anchor_elapsed: 0,
            paused: false,
        }
    }

    fn elapsed(&self, now: u64) -> Result<u64, OutputModeError> {
        if now < self.anchor_now {
            return Err(OutputModeError::NonMonotonicTime);
        }
        if self.paused {
            return Ok(self.anchor_elapsed);
        }
        self.anchor_elapsed
            .checked_add(now - self.anchor_now)
            .ok_or(OutputModeError::ArithmeticOverflow)
    }

    fn pause(&mut self, now: u64) -> Result<(), OutputModeError> {
        self.anchor_elapsed = self.elapsed(now)?;
        self.anchor_now = now;
        self.paused = true;
        Ok(())
    }

    fn resume(&mut self, now: u64) -> Result<(), OutputModeError> {
        self.anchor_elapsed = self.elapsed(now)?;
        self.anchor_now = now;
        self.paused = false;
        Ok(())
    }

    fn seek(&mut self, now: u64, elapsed: u64) -> Result<(), OutputModeError> {
        self.elapsed(now)?;
        self.anchor_elapsed = elapsed;
        self.anchor_now = now;
        Ok(())
    }
}

/// Monotonic media clock for one group, driven by caller-supplied nanosecond instants.
///
/// Independent outputs own separate timelines. Mirror and span members share one timeline, so a
/// pause, resume or seek through any member moves every member. Synchronized members share one
/// monotonic phase: each derives its media time as the shared elapsed phase modulo its own scene
/// duration, and control operations move the shared phase.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeClock {
    members: Vec<(MonitorId, usize, u64)>,
    timelines: Vec<Timeline>,
}

impl ModeClock {
    /// Creates a clock whose timelines all start at `start_ns`.
    #[must_use]
    pub fn new(group: &OutputGroup, start_ns: u64) -> Self {
        let members = group.members();
        let shared = !matches!(group.kind(), ModeKind::Independent);
        let timelines = if shared { 1 } else { members.len() };
        Self {
            members: members
                .iter()
                .enumerate()
                .map(|(index, monitor)| {
                    let slot = if shared { 0 } else { index };
                    (*monitor, slot, group.scene_for(index).duration_ns)
                })
                .collect(),
            timelines: vec![Timeline::new(start_ns); timelines],
        }
    }

    fn member(&self, monitor: MonitorId) -> Result<(usize, u64), OutputModeError> {
        self.members
            .iter()
            .find(|(member, _, _)| *member == monitor)
            .map(|(_, slot, duration)| (*slot, *duration))
            .ok_or(OutputModeError::UnknownOutput)
    }

    fn affected(&self, slot: usize) -> Vec<MonitorId> {
        self.members
            .iter()
            .filter(|(_, member_slot, _)| *member_slot == slot)
            .map(|(monitor, _, _)| *monitor)
            .collect()
    }

    /// Media position of `monitor` at `now_ns`, modulo its scene duration.
    pub fn position(&self, monitor: MonitorId, now_ns: u64) -> Result<u64, OutputModeError> {
        let (slot, duration) = self.member(monitor)?;
        Ok(self.timelines[slot].elapsed(now_ns)? % duration)
    }

    /// Pauses the timeline that `monitor` uses; returns every output that paused.
    pub fn pause(
        &mut self,
        monitor: MonitorId,
        now_ns: u64,
    ) -> Result<Vec<MonitorId>, OutputModeError> {
        let (slot, _) = self.member(monitor)?;
        self.timelines[slot].pause(now_ns)?;
        Ok(self.affected(slot))
    }

    /// Resumes the timeline that `monitor` uses; returns every output that resumed.
    pub fn resume(
        &mut self,
        monitor: MonitorId,
        now_ns: u64,
    ) -> Result<Vec<MonitorId>, OutputModeError> {
        let (slot, _) = self.member(monitor)?;
        self.timelines[slot].resume(now_ns)?;
        Ok(self.affected(slot))
    }

    /// Seeks the timeline that `monitor` uses to `position_ns`; returns every affected output.
    pub fn seek(
        &mut self,
        monitor: MonitorId,
        now_ns: u64,
        position_ns: u64,
    ) -> Result<Vec<MonitorId>, OutputModeError> {
        let (slot, _) = self.member(monitor)?;
        self.timelines[slot].seek(now_ns, position_ns)?;
        Ok(self.affected(slot))
    }
}

/// Decode-stage identity: same source on the same timeline.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DecodeKey {
    /// Source digest.
    pub source: u64,
    /// Timeline slot.
    pub timeline: TimelineSlot,
}

/// Conversion-stage identity: every input that affects converted cells.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ConvertKey {
    /// Decode stage.
    pub decode: DecodeKey,
    /// Effective settings digest.
    pub settings: u64,
    /// Font metrics.
    pub font: FontMetrics,
    /// Character grid.
    pub grid: GridDims,
    /// Visible scene window.
    pub scene: Window,
}

/// One shareable stage and the outputs that consume it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stage<K> {
    /// Stage identity.
    pub key: K,
    /// Consuming outputs.
    pub consumers: Vec<MonitorId>,
}

/// Kind of a per-adapter GPU allocation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum GpuAllocationKind {
    /// Glyph atlas for one font on one adapter.
    GlyphAtlas {
        /// Font metrics key.
        font: u64,
    },
    /// Uploaded cell buffer for one conversion stage on one adapter.
    CellBuffer {
        /// Index into [`SharingPlan::convert`].
        convert: usize,
    },
}

/// One native allocation on one adapter. Allocations on different adapters are never shared.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GpuAllocation {
    /// Adapter that owns the allocation.
    pub gpu: GpuAdapterId,
    /// Allocation kind.
    pub kind: GpuAllocationKind,
    /// Size in bytes.
    pub bytes: u64,
    /// Consuming outputs.
    pub consumers: Vec<MonitorId>,
}

/// Cost constants for resource estimation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CostModel {
    /// Bytes per converted cell (glyph index, colors) in CPU and GPU cell buffers.
    pub cell_bytes: u64,
}

impl Default for CostModel {
    fn default() -> Self {
        Self { cell_bytes: 8 }
    }
}

/// Aggregate demand of one presentation state.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResourceDemand {
    /// CPU bytes for decoded frames and converted grids.
    pub cpu_bytes: u64,
    /// Decoder instances.
    pub decoders: u32,
    /// Bytes per GPU adapter.
    pub gpu_bytes: Vec<(GpuAdapterId, u64)>,
    /// Bytes uploaded per presented frame across all adapters (one upload per adapter).
    pub transfer_bytes_per_frame: u64,
}

impl ResourceDemand {
    fn add_gpu(&mut self, gpu: GpuAdapterId, bytes: u64) {
        match self.gpu_bytes.iter_mut().find(|(id, _)| *id == gpu) {
            Some((_, total)) => *total += bytes,
            None => self.gpu_bytes.push((gpu, bytes)),
        }
    }

    /// Bytes held on one adapter.
    #[must_use]
    pub fn adapter_bytes(&self, gpu: GpuAdapterId) -> u64 {
        self.gpu_bytes
            .iter()
            .find(|(id, _)| *id == gpu)
            .map_or(0, |(_, bytes)| *bytes)
    }

    /// Bytes summed over every adapter.
    #[must_use]
    pub fn total_gpu_bytes(&self) -> u64 {
        self.gpu_bytes.iter().map(|(_, bytes)| bytes).sum()
    }
}

/// Which stages a plan may share, and what it costs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SharingPlan {
    /// Decode stages.
    pub decode: Vec<Stage<DecodeKey>>,
    /// Conversion stages.
    pub convert: Vec<Stage<ConvertKey>>,
    /// Per-adapter allocations.
    pub gpu: Vec<GpuAllocation>,
    /// Aggregate demand.
    pub demand: ResourceDemand,
}

fn push_consumer<K: PartialEq>(stages: &mut Vec<Stage<K>>, key: K, monitor: MonitorId) -> usize {
    if let Some(index) = stages.iter().position(|stage| stage.key == key) {
        stages[index].consumers.push(monitor);
        index
    } else {
        stages.push(Stage {
            key,
            consumers: vec![monitor],
        });
        stages.len() - 1
    }
}

impl SharingPlan {
    /// Derives compatible sharing from a plan. Suspended plans and outputs with no content hold
    /// no stages.
    #[must_use]
    pub fn from_plan(plan: &AssignmentPlan, costs: CostModel) -> Self {
        let mut decode = Vec::new();
        let mut convert = Vec::new();
        let mut gpu: Vec<GpuAllocation> = Vec::new();
        for output in &plan.outputs {
            let Some(content) = output.content else {
                continue;
            };
            let decode_key = DecodeKey {
                source: output.scene.source,
                timeline: output.clock.timeline,
            };
            push_consumer(&mut decode, decode_key, output.monitor);
            let convert_key = ConvertKey {
                decode: decode_key,
                settings: output.scene.settings,
                font: output.scene.font,
                grid: content.grid,
                scene: content.scene,
            };
            let convert_index = push_consumer(&mut convert, convert_key, output.monitor);
            let wanted = [
                (
                    GpuAllocationKind::GlyphAtlas {
                        font: output.scene.font.key,
                    },
                    output.scene.font.atlas_bytes,
                ),
                (
                    GpuAllocationKind::CellBuffer {
                        convert: convert_index,
                    },
                    content.grid.cells() * costs.cell_bytes,
                ),
            ];
            for (kind, bytes) in wanted {
                match gpu
                    .iter_mut()
                    .find(|alloc| alloc.gpu == output.gpu && alloc.kind == kind)
                {
                    Some(alloc) => alloc.consumers.push(output.monitor),
                    None => gpu.push(GpuAllocation {
                        gpu: output.gpu,
                        kind,
                        bytes,
                        consumers: vec![output.monitor],
                    }),
                }
            }
        }

        let mut demand = ResourceDemand {
            decoders: decode.len() as u32,
            ..ResourceDemand::default()
        };
        for stage in &decode {
            let scene = plan
                .outputs
                .iter()
                .find(|output| output.monitor == stage.consumers[0])
                .map(|output| output.scene);
            if let Some(scene) = scene {
                demand.cpu_bytes += scene.decoded_frame_bytes();
            }
        }
        for stage in &convert {
            demand.cpu_bytes += stage.key.grid.cells() * costs.cell_bytes;
        }
        for alloc in &gpu {
            demand.add_gpu(alloc.gpu, alloc.bytes);
            if matches!(alloc.kind, GpuAllocationKind::CellBuffer { .. }) {
                demand.transfer_bytes_per_frame += alloc.bytes;
            }
        }
        Self {
            decode,
            convert,
            gpu,
            demand,
        }
    }
}

/// Aggregate limits across every output, including prepared and replaced states.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AggregateBudget {
    /// CPU memory bytes.
    pub cpu_bytes: u64,
    /// Concurrent decoders.
    pub decoders: u32,
    /// Concurrent exports.
    pub exports: u32,
    /// Memory bytes per GPU adapter.
    pub adapter_bytes: u64,
    /// Memory bytes over all adapters.
    pub total_gpu_bytes: u64,
}

/// Lifecycle role of a presentation state held by the ledger.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentationRole {
    /// Currently presenting.
    Active,
    /// Prepared by an Apply and not yet committed.
    Prepared,
    /// Replaced by a commit and not yet released.
    Replaced,
}

/// Opaque export reservation; release it with [`ResourceLedger::end_export`].
#[derive(Debug, Eq, PartialEq)]
pub struct ExportReservation {
    id: u64,
}

/// Aggregate usage snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResourceUsage {
    /// CPU bytes in use.
    pub cpu_bytes: u64,
    /// Decoders in use.
    pub decoders: u32,
    /// Exports in progress.
    pub exports: u32,
    /// Bytes per adapter.
    pub gpu_bytes: Vec<(GpuAdapterId, u64)>,
    /// Presentation states held.
    pub states: usize,
}

/// Aggregate budget enforcement for presentation states and exports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceLedger {
    budget: AggregateBudget,
    states: Vec<(PresentationRole, Generation, ResourceDemand)>,
    exports: Vec<(u64, ResourceDemand)>,
    next_export: u64,
}

impl ResourceLedger {
    /// Creates an empty ledger.
    #[must_use]
    pub const fn new(budget: AggregateBudget) -> Self {
        Self {
            budget,
            states: Vec::new(),
            exports: Vec::new(),
            next_export: 1,
        }
    }

    fn totals(&self) -> ResourceUsage {
        let mut usage = ResourceUsage {
            states: self.states.len(),
            exports: self.exports.len() as u32,
            ..ResourceUsage::default()
        };
        let demands = self
            .states
            .iter()
            .map(|(_, _, demand)| demand)
            .chain(self.exports.iter().map(|(_, demand)| demand));
        for demand in demands {
            usage.cpu_bytes += demand.cpu_bytes;
            usage.decoders += demand.decoders;
            for (gpu, bytes) in &demand.gpu_bytes {
                match usage.gpu_bytes.iter_mut().find(|(id, _)| id == gpu) {
                    Some((_, total)) => *total += bytes,
                    None => usage.gpu_bytes.push((*gpu, *bytes)),
                }
            }
        }
        usage
    }

    /// Current aggregate usage.
    #[must_use]
    pub fn usage(&self) -> ResourceUsage {
        self.totals()
    }

    /// Role currently held by `generation`.
    #[must_use]
    pub fn role(&self, generation: Generation) -> Option<PresentationRole> {
        self.states
            .iter()
            .find(|(_, held, _)| *held == generation)
            .map(|(role, _, _)| *role)
    }

    fn admit(&self, extra: &ResourceDemand, extra_export: bool) -> Result<(), OutputModeError> {
        let usage = self.totals();
        let exceeded = |resource| Err(OutputModeError::BudgetExceeded(resource));
        if usage.cpu_bytes.saturating_add(extra.cpu_bytes) > self.budget.cpu_bytes {
            return exceeded(BudgetResource::CpuMemory);
        }
        if usage.decoders.saturating_add(extra.decoders) > self.budget.decoders {
            return exceeded(BudgetResource::Decoders);
        }
        if extra_export && usage.exports >= self.budget.exports {
            return exceeded(BudgetResource::Exports);
        }
        let mut total = 0_u64;
        for (gpu, bytes) in &extra.gpu_bytes {
            let held = usage
                .gpu_bytes
                .iter()
                .find(|(id, _)| id == gpu)
                .map_or(0, |(_, held)| *held);
            if held.saturating_add(*bytes) > self.budget.adapter_bytes {
                return exceeded(BudgetResource::AdapterMemory(*gpu));
            }
            total = total.saturating_add(*bytes);
        }
        let held_total: u64 = usage.gpu_bytes.iter().map(|(_, bytes)| bytes).sum();
        if held_total.saturating_add(total) > self.budget.total_gpu_bytes {
            return exceeded(BudgetResource::TotalGpuMemory);
        }
        Ok(())
    }

    /// Admits the first state directly as active (initial attach). Fails if any state is held.
    pub fn activate_initial(
        &mut self,
        generation: Generation,
        demand: ResourceDemand,
    ) -> Result<(), OutputModeError> {
        if !self.states.is_empty() {
            return Err(OutputModeError::InvalidState);
        }
        self.admit(&demand, false)?;
        self.states
            .push((PresentationRole::Active, generation, demand));
        Ok(())
    }

    /// Reserves a prepared state for an Apply. Refuses a third state and any oversubscription;
    /// the prepared state is charged in full alongside the active one.
    pub fn prepare(
        &mut self,
        generation: Generation,
        demand: ResourceDemand,
    ) -> Result<(), OutputModeError> {
        if self.states.len() >= MAX_PRESENTATION_STATES {
            return Err(OutputModeError::ApplyOverlapExceeded);
        }
        if self.role(generation).is_some() {
            return Err(OutputModeError::InvalidState);
        }
        self.admit(&demand, false)?;
        let role = if self.states.is_empty() {
            PresentationRole::Active
        } else {
            PresentationRole::Prepared
        };
        self.states.push((role, generation, demand));
        Ok(())
    }

    /// Commits a prepared state: it becomes active and the old active state becomes replaced
    /// until [`Self::release_replaced`].
    pub fn commit(&mut self, generation: Generation) -> Result<(), OutputModeError> {
        match self.role(generation) {
            Some(PresentationRole::Prepared) => {}
            Some(_) => return Err(OutputModeError::InvalidState),
            None => return Err(OutputModeError::StaleGeneration),
        }
        for (role, held, _) in &mut self.states {
            *role = if *held == generation {
                PresentationRole::Active
            } else {
                PresentationRole::Replaced
            };
        }
        Ok(())
    }

    /// Abandons a prepared state.
    pub fn abort(&mut self, generation: Generation) -> Result<(), OutputModeError> {
        self.remove(generation, PresentationRole::Prepared)
    }

    /// Releases a replaced state once its presentation has retired.
    pub fn release_replaced(&mut self, generation: Generation) -> Result<(), OutputModeError> {
        self.remove(generation, PresentationRole::Replaced)
    }

    /// Releases the active state (stop).
    pub fn release_active(&mut self, generation: Generation) -> Result<(), OutputModeError> {
        self.remove(generation, PresentationRole::Active)
    }

    fn remove(
        &mut self,
        generation: Generation,
        expected: PresentationRole,
    ) -> Result<(), OutputModeError> {
        match self.role(generation) {
            Some(role) if role == expected => {
                self.states.retain(|(_, held, _)| *held != generation);
                Ok(())
            }
            Some(_) => Err(OutputModeError::InvalidState),
            None => Err(OutputModeError::StaleGeneration),
        }
    }

    /// Reserves one export with its own demand, counted in the same aggregate budget.
    pub fn begin_export(
        &mut self,
        demand: ResourceDemand,
    ) -> Result<ExportReservation, OutputModeError> {
        self.admit(&demand, true)?;
        let id = self.next_export;
        self.next_export += 1;
        self.exports.push((id, demand));
        Ok(ExportReservation { id })
    }

    /// Ends an export and releases its charge.
    pub fn end_export(&mut self, reservation: ExportReservation) {
        self.exports.retain(|(id, _)| *id != reservation.id);
    }
}

/// One frame queued for an output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PacedFrame {
    /// Plan generation the frame was produced for.
    pub generation: Generation,
    /// Target output.
    pub monitor: MonitorId,
    /// Media position at production.
    pub position_ns: u64,
    /// Output deadline the frame was produced for.
    pub deadline_ns: u64,
}

/// Per-output pacing statistics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PacingStats {
    /// Frames produced for this output.
    pub produced: u64,
    /// Frames taken by its presenter.
    pub presented: u64,
    /// Oldest frames dropped because the queue was full.
    pub dropped: u64,
    /// Refresh deadlines skipped because production fell behind.
    pub skipped_deadlines: u64,
    /// Stale-generation frames discarded on retarget.
    pub discarded_stale: u64,
    /// Frames currently queued.
    pub queued: usize,
}

#[derive(Clone, Debug)]
struct PacedOutput {
    monitor: MonitorId,
    interval_ns: u64,
    next_deadline: u64,
    queue: std::collections::VecDeque<PacedFrame>,
    stats: PacingStats,
}

/// Per-output refresh pacing with bounded, drop-oldest queues.
#[derive(Clone, Debug)]
pub struct OutputPacer {
    generation: Generation,
    capacity: usize,
    outputs: Vec<PacedOutput>,
}

impl OutputPacer {
    /// Creates pacers for every output in `plan` that shows content.
    pub fn new(
        plan: &AssignmentPlan,
        present: &[OutputDescriptor],
        capacity: usize,
        start_ns: u64,
    ) -> Result<Self, OutputModeError> {
        if capacity == 0 || capacity > MAX_OUTPUT_QUEUE {
            return Err(OutputModeError::InvalidQueueCapacity);
        }
        let mut pacer = Self {
            generation: plan.generation,
            capacity,
            outputs: Vec::new(),
        };
        pacer.retarget(plan, present, start_ns)?;
        Ok(pacer)
    }

    /// Switches to a new plan. Outputs that remain keep their deadlines; queued frames from older
    /// generations are discarded and counted; removed outputs are dropped. Returns the number of
    /// discarded frames.
    pub fn retarget(
        &mut self,
        plan: &AssignmentPlan,
        present: &[OutputDescriptor],
        now_ns: u64,
    ) -> Result<usize, OutputModeError> {
        let mut discarded = 0;
        let mut next = Vec::new();
        for output in plan
            .outputs
            .iter()
            .filter(|output| output.content.is_some())
        {
            let descriptor = present
                .iter()
                .find(|descriptor| descriptor.monitor == output.monitor)
                .ok_or(OutputModeError::UnknownOutput)?;
            let interval_ns = descriptor.refresh_interval_ns();
            let mut paced = match self
                .outputs
                .iter()
                .position(|existing| existing.monitor == output.monitor)
            {
                Some(index) => self.outputs.swap_remove(index),
                None => PacedOutput {
                    monitor: output.monitor,
                    interval_ns,
                    next_deadline: now_ns,
                    queue: std::collections::VecDeque::with_capacity(self.capacity),
                    stats: PacingStats::default(),
                },
            };
            paced.interval_ns = interval_ns;
            let before = paced.queue.len();
            paced
                .queue
                .retain(|frame| frame.generation == plan.generation);
            let stale = before - paced.queue.len();
            paced.stats.discarded_stale += stale as u64;
            discarded += stale;
            next.push(paced);
        }
        discarded += self
            .outputs
            .iter()
            .map(|output| output.queue.len())
            .sum::<usize>();
        self.outputs = next;
        self.generation = plan.generation;
        Ok(discarded)
    }

    /// Produces frames for every output whose deadline has passed. Never waits on a presenter:
    /// a full queue drops its oldest frame. Missed deadlines are skipped, not replayed. Returns
    /// the outputs that received a frame.
    pub fn tick(
        &mut self,
        now_ns: u64,
        clock: &ModeClock,
    ) -> Result<Vec<MonitorId>, OutputModeError> {
        let mut produced = Vec::new();
        for output in &mut self.outputs {
            if output.next_deadline > now_ns {
                continue;
            }
            let frame = PacedFrame {
                generation: self.generation,
                monitor: output.monitor,
                position_ns: clock.position(output.monitor, now_ns)?,
                deadline_ns: output.next_deadline,
            };
            if output.queue.len() == self.capacity {
                output.queue.pop_front();
                output.stats.dropped += 1;
            }
            output.queue.push_back(frame);
            output.stats.produced += 1;
            produced.push(output.monitor);
            let behind = (now_ns - output.next_deadline) / output.interval_ns;
            output.stats.skipped_deadlines += behind;
            output.next_deadline += (behind + 1) * output.interval_ns;
        }
        Ok(produced)
    }

    /// Takes the oldest current-generation frame for one output's presenter.
    pub fn take(&mut self, monitor: MonitorId) -> Result<Option<PacedFrame>, OutputModeError> {
        let output = self
            .outputs
            .iter_mut()
            .find(|output| output.monitor == monitor)
            .ok_or(OutputModeError::UnknownOutput)?;
        let frame = output.queue.pop_front();
        if frame.is_some() {
            output.stats.presented += 1;
        }
        Ok(frame)
    }

    /// Statistics for one output.
    pub fn stats(&self, monitor: MonitorId) -> Result<PacingStats, OutputModeError> {
        self.outputs
            .iter()
            .find(|output| output.monitor == monitor)
            .map(|output| PacingStats {
                queued: output.queue.len(),
                ..output.stats
            })
            .ok_or(OutputModeError::UnknownOutput)
    }

    /// Per-output queue capacity.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(byte: u8) -> MonitorId {
        let mut bytes = [0_u8; 16];
        bytes[0] = byte;
        MonitorId::new(bytes).expect("non-zero monitor")
    }

    #[test]
    fn pixel_rect_rejects_empty_and_overflowing_edges() {
        assert_eq!(
            PixelRect::new(0, 0, 0, 1),
            Err(OutputModeError::InvalidGeometry)
        );
        assert_eq!(
            PixelRect::new(i32::MAX, 0, 1, 1),
            Err(OutputModeError::InvalidGeometry)
        );
        let a = PixelRect::new(-100, 0, 100, 50).unwrap();
        let b = PixelRect::new(0, 0, 10, 10).unwrap();
        assert_eq!(a.intersect(b), None, "half-open edges do not touch");
        assert_eq!(a.union(b), PixelRect::new(-100, 0, 110, 50).unwrap());
    }

    #[test]
    fn group_rejects_duplicates_and_degenerate_mirror() {
        let font = FontMetrics::new(1, 8, 16, 0).unwrap();
        let scene = SceneSpec::new(1, 1, font, (16, 9), 1, FitPolicy::Letterbox).unwrap();
        assert_eq!(
            OutputGroup::new(AssignmentMode::Mirror {
                scene,
                outputs: vec![monitor(1)],
            }),
            Err(OutputModeError::InvalidOutputCount)
        );
        assert_eq!(
            OutputGroup::new(AssignmentMode::Independent(vec![
                (monitor(1), scene),
                (monitor(1), scene),
            ])),
            Err(OutputModeError::DuplicateOutput)
        );
    }
}
