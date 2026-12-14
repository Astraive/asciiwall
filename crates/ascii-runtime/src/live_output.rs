//! One responsive live-wallpaper output: grid plan, scene, re-layout and tier pacing (MON-004).
//!
//! A host keeps one [`LiveOutput`] per monitor. Display changes (resize, DPI, rotation, hotplug,
//! work area) are only *notifications*: they feed a [`RelayoutDebouncer`], and when it settles
//! the output plans a new grid for the new [`OutputMetrics`] and rebuilds its scene for the new
//! [`SceneViewport`], like a browser reflow. A frame is only ever rendered for the grid that
//! matches the metrics it was planned for, so no frame is stretched across a size change.
//! Frame pacing feeds a [`TierLadder`]; a tier change is one more re-layout.

use std::time::Duration;

use ascii_convert::GlyphTable;
use ascii_core::{AsciiFrame, Budget, CancellationToken, Error, FrameMetadata, MalformedReason};
use ascii_scene::{
    AdvanceReport, ApprovedSnapshots, Insets, LiveScene, LiveSceneKind, LiveSource,
    SceneDimensions, SceneParameters, SceneResourceBudget, SceneViewport,
};

use crate::quality::QualityProfile;
use crate::responsive::{
    DisplayChanges, FontCell, GridPlan, OutputMetrics, RelayoutDebouncer, TierLadder,
    TierLadderConfig, plan_grid,
};

/// Static configuration of one live output.
#[derive(Clone, Copy, Debug)]
pub struct LiveOutputConfig {
    /// Measured font advance and line height at 100% scale.
    pub font: FontCell,
    /// The requested quality profile (the ladder never exceeds it).
    pub profile: QualityProfile,
    /// Per-frame CPU deadline used for automatic tier steps.
    pub deadline_ns: u64,
    pub parameters: SceneParameters,
    pub quiet_ms: u64,
    pub max_delay_ms: u64,
}

impl LiveOutputConfig {
    /// Defaults: 30 FPS deadline, 150 ms quiet period, 500 ms maximum re-layout delay.
    #[must_use]
    pub const fn new(font: FontCell, profile: QualityProfile) -> Self {
        Self {
            font,
            profile,
            deadline_ns: 33_333_333,
            parameters: SceneParameters::DEFAULT,
            quiet_ms: RelayoutDebouncer::QUIET_MS,
            max_delay_ms: RelayoutDebouncer::MAX_DELAY_MS,
        }
    }
}

/// Converts a grid plan for `metrics` into hosted scene dimensions.
pub fn scene_dimensions(plan: &GridPlan, metrics: OutputMetrics) -> Result<SceneDimensions, Error> {
    let invalid = Error::Malformed(MalformedReason::InvalidConfiguration);
    let viewport = SceneViewport::new(metrics.width_px, metrics.height_px)
        .and_then(|viewport| viewport.with_scale_percent(metrics.scale_percent))
        .and_then(|viewport| {
            viewport.with_safe_insets(Insets {
                left: metrics.insets.left,
                top: metrics.insets.top,
                right: metrics.insets.right,
                bottom: metrics.insets.bottom,
            })
        })
        .ok_or(invalid)?;
    SceneDimensions::new(plan.columns, plan.rows)?.with_viewport(viewport)
}

/// One output's responsive scene state.
pub struct LiveOutput<'a> {
    table: &'a GlyphTable,
    config: LiveOutputConfig,
    metrics: OutputMetrics,
    plan: GridPlan,
    /// What the output plays; a re-layout rebuilds exactly this source for the new grid.
    source: LiveSource<'a>,
    scene: LiveScene<'a>,
    debouncer: RelayoutDebouncer,
    ladder: TierLadder,
    relayouts: u64,
}

impl<'a> LiveOutput<'a> {
    /// Plans and prepares `source` (a built-in kind or an activated package node) for `metrics`.
    pub fn new(
        table: &'a GlyphTable,
        source: impl Into<LiveSource<'a>>,
        metrics: OutputMetrics,
        config: LiveOutputConfig,
        budget: &SceneResourceBudget,
    ) -> Result<Self, Error> {
        let source = source.into();
        let ladder = TierLadder::new(config.profile, TierLadderConfig::DEFAULT);
        let (plan, scene) = Self::build(table, source, metrics, &config, ladder.current(), budget)?;
        let mut debouncer = RelayoutDebouncer::new(config.quiet_ms, config.max_delay_ms);
        debouncer.set_applied(metrics);
        Ok(Self {
            table,
            config,
            metrics,
            plan,
            source,
            scene,
            debouncer,
            ladder,
            relayouts: 0,
        })
    }

    fn build(
        table: &'a GlyphTable,
        source: LiveSource<'a>,
        metrics: OutputMetrics,
        config: &LiveOutputConfig,
        tier: QualityProfile,
        budget: &SceneResourceBudget,
    ) -> Result<(GridPlan, LiveScene<'a>), Error> {
        let plan = plan_grid(metrics, config.font, tier)
            .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let dimensions = scene_dimensions(&plan, metrics)?;
        let scene = LiveScene::from_source(source, table, dimensions, config.parameters, budget)?;
        Ok((plan, scene))
    }

    #[must_use]
    pub const fn metrics(&self) -> OutputMetrics {
        self.metrics
    }

    #[must_use]
    pub const fn plan(&self) -> GridPlan {
        self.plan
    }

    #[must_use]
    pub const fn scene(&self) -> &LiveScene<'a> {
        &self.scene
    }

    #[must_use]
    pub fn kind(&self) -> LiveSceneKind {
        self.scene.kind()
    }

    /// The source the output plays.
    #[must_use]
    pub const fn source(&self) -> LiveSource<'a> {
        self.source
    }

    #[must_use]
    pub fn tier(&self) -> QualityProfile {
        self.ladder.current()
    }

    /// Completed re-layouts (diagnostics and tests).
    #[must_use]
    pub const fn relayouts(&self) -> u64 {
        self.relayouts
    }

    /// Records a display change. Nothing is rebuilt until [`Self::poll_relayout`] says so.
    pub fn notify(&mut self, changes: DisplayChanges, metrics: OutputMetrics, now_ms: u64) {
        self.debouncer.notify(changes, metrics, now_ms);
    }

    /// Whether a re-layout is waiting for its quiet period.
    #[must_use]
    pub const fn relayout_pending(&self) -> bool {
        self.debouncer.is_pending()
    }

    /// Applies a settled re-layout. Returns true when the grid and scene were rebuilt.
    ///
    /// On failure the previous grid and scene stay current.
    pub fn poll_relayout(
        &mut self,
        now_ms: u64,
        budget: &SceneResourceBudget,
    ) -> Result<bool, Error> {
        let Some(relayout) = self.debouncer.poll(now_ms) else {
            return Ok(false);
        };
        self.apply(relayout.metrics, budget)?;
        Ok(true)
    }

    /// Re-lays out immediately for `metrics` (first attach, explicit refresh).
    ///
    /// The replacement is prepared while the current scene is still alive, so `budget` must
    /// admit two scenes of this output; on failure the current grid and scene stay in use.
    pub fn apply(
        &mut self,
        metrics: OutputMetrics,
        budget: &SceneResourceBudget,
    ) -> Result<(), Error> {
        let (plan, scene) = Self::build(
            self.table,
            self.source,
            metrics,
            &self.config,
            self.ladder.current(),
            budget,
        )?;
        self.scene = scene;
        self.plan = plan;
        self.metrics = metrics;
        self.debouncer.set_applied(metrics);
        self.relayouts += 1;
        Ok(())
    }

    /// Reports one frame's CPU time. Returns true when the tier changed and the grid was rebuilt.
    pub fn observe_frame_time(
        &mut self,
        frame_ns: u64,
        budget: &SceneResourceBudget,
    ) -> Result<bool, Error> {
        if self
            .ladder
            .observe(frame_ns, self.config.deadline_ns)
            .is_none()
        {
            return Ok(false);
        }
        self.apply(self.metrics, budget)?;
        Ok(true)
    }

    /// Replaces the scene on the current grid. On failure the current scene stays.
    pub fn switch_scene(
        &mut self,
        source: impl Into<LiveSource<'a>>,
        budget: &SceneResourceBudget,
    ) -> Result<(), Error> {
        let source = source.into();
        let dimensions = self.scene.dimensions();
        let replacement = LiveScene::from_source(
            source,
            self.table,
            dimensions,
            self.config.parameters,
            budget,
        )?;
        self.scene = replacement;
        self.source = source;
        Ok(())
    }

    /// Advances the scene. Pass [`ApprovedSnapshots::empty`] without pointer consent.
    pub fn advance(
        &mut self,
        elapsed: Duration,
        snapshots: &ApprovedSnapshots<'_>,
    ) -> Result<AdvanceReport, Error> {
        self.scene.advance(elapsed, snapshots)
    }

    /// Renders the current colour frame; its grid always equals the current plan.
    pub fn render(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        let frame = self
            .scene
            .render_ascii_frame(metadata, budget, cancellation)?;
        debug_assert_eq!(
            (frame.size().columns(), frame.size().rows()),
            (self.plan.columns, self.plan.rows)
        );
        Ok(frame)
    }
}
