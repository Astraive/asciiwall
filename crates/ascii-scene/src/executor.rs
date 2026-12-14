//! Bounded execution of a compiled draft-v1 program.
//!
//! The executor re-checks cost against the caller's [`Budget`] before allocating any frame,
//! observes cancellation between nodes, releases intermediates after their final consumer, and
//! drops all retained history when the cache identity changes.

use ascii_core::{Budget, CancellationToken, Error, GridSize, MalformedReason};

use crate::effects::trails::{TrailConfig, TrailHistory, blend};
use crate::effects::{GlyphColorConfig, apply_glyph_color, composite_frames};
use crate::graph::{CacheContext, SceneProgram};
use crate::nodes::{CharCell, CharFrame, NodeOp};
use crate::reaction_nodes::{ReactionFeeds, ReactionRuntime, run_reaction};

/// Request handed to the host-approved source provider.
///
/// For raster sources `asset` is the package-relative asset path declared in the manifest; it is an
/// opaque handle the provider resolves against already-approved assets. The graph itself never
/// opens files or sockets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceRequest<'a> {
    pub node_id: &'a str,
    pub kind: &'static str,
    pub asset: Option<&'a str>,
    pub grid: GridSize,
    pub seed: u32,
    pub time_millis: u64,
    /// The execution's budget; providers bound their own snapshots with it.
    pub budget: &'a Budget,
    /// Cooperative cancellation for long conversions.
    pub cancellation: &'a CancellationToken,
}

/// Approved asset/decoder/generator interface used by source nodes.
///
/// Raster providers must run the shared conversion path internally and return validated
/// character frames; no pixel buffer crosses the graph.
pub trait FrameSourceProvider {
    fn render(&mut self, request: SourceRequest<'_>) -> Result<CharFrame, Error>;
}

/// Provider that supports no sources; zero-input nodes other than `solid` fail as unsupported.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoSources;

impl FrameSourceProvider for NoSources {
    fn render(&mut self, _request: SourceRequest<'_>) -> Result<CharFrame, Error> {
        Err(Error::Unsupported(
            ascii_core::UnsupportedReason::UnsupportedFormat,
        ))
    }
}

/// Per-execution inputs.
#[derive(Clone, Copy, Debug)]
pub struct ExecutionContext<'a> {
    pub cache: CacheContext,
    pub time_millis: u64,
    pub budget: &'a Budget,
    pub cancellation: &'a CancellationToken,
}

/// Executes one compiled program, keeping only bounded per-node history between frames.
pub struct SceneExecutor {
    program: SceneProgram,
    history: Vec<Option<TrailHistory>>,
    reactions: Vec<Option<ReactionRuntime>>,
    identity: Option<u64>,
}

impl SceneExecutor {
    #[must_use]
    pub fn new(program: SceneProgram) -> Self {
        let history = vec![None; program.nodes().len()];
        let reactions = vec![None; program.nodes().len()];
        Self {
            program,
            history,
            reactions,
            identity: None,
        }
    }

    #[must_use]
    pub const fn program(&self) -> &SceneProgram {
        &self.program
    }

    /// Number of retained history frames (trails state).
    #[must_use]
    pub fn retained_frames(&self) -> usize {
        self.history.iter().flatten().count()
    }

    /// Bytes retained by trail history.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.history.iter().flatten().map(TrailHistory::bytes).sum()
    }

    /// Number of reaction nodes currently retaining interaction state.
    #[must_use]
    pub fn live_reactions(&self) -> usize {
        self.reactions.iter().flatten().count()
    }

    /// Bytes retained by reaction-node interaction state.
    #[must_use]
    pub fn reaction_bytes(&self) -> u64 {
        self.reactions
            .iter()
            .flatten()
            .map(ReactionRuntime::retained_bytes)
            .fold(0, u64::saturating_add)
    }

    /// Clears all history at a privacy/session lock boundary; execution resumes cold.
    pub fn lock(&mut self) {
        self.invalidate();
    }

    /// Drops only reaction-node interaction state (a consent revocation or scope change);
    /// trail history of the wallpaper itself is kept.
    pub fn clear_reactions(&mut self) {
        self.reactions.iter_mut().for_each(|slot| *slot = None);
    }

    /// Drops all retained state.
    pub fn invalidate(&mut self) {
        self.history.iter_mut().for_each(|slot| *slot = None);
        self.clear_reactions();
        self.identity = None;
    }

    /// Executes the graph with no reaction feeds: every reaction node passes through.
    pub fn execute(
        &mut self,
        context: &ExecutionContext<'_>,
        provider: &mut dyn FrameSourceProvider,
    ) -> Result<CharFrame, Error> {
        self.execute_with_feeds(context, &ReactionFeeds::NONE, provider)
    }

    /// Executes the graph and returns a validated character frame. Reaction nodes consume the
    /// matching approved feed; a node whose feed is missing passes its input through and drops
    /// its retained state.
    pub fn execute_with_feeds(
        &mut self,
        context: &ExecutionContext<'_>,
        feeds: &ReactionFeeds<'_>,
        provider: &mut dyn FrameSourceProvider,
    ) -> Result<CharFrame, Error> {
        let grid = context.cache.grid;
        // Cost is verified before any frame is allocated.
        self.program
            .fit(grid, context.budget)
            .map_err(|failure| failure.error)?;
        if context.cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // History is scoped to the program plus generation, font, grid and epoch.
        let scope = self.program.structure_key() ^ scope_hash(&context.cache);
        if self.identity != Some(scope) {
            self.invalidate();
            self.identity = Some(scope);
        }

        let last_use = self.program.last_use();
        let count = self.program.nodes().len();
        let mut frames: Vec<Option<CharFrame>> = vec![None; count];
        let mut staged_history: Vec<(usize, Option<TrailHistory>)> = Vec::new();
        let mut staged_reactions: Vec<(usize, Option<ReactionRuntime>)> = Vec::new();
        for position in 0..count {
            if context.cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let node = &self.program.nodes()[position];
            let input = |slot: usize| -> Result<&CharFrame, Error> {
                node.inputs[slot]
                    .and_then(|source| frames[source].as_ref())
                    .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))
            };
            let output = match &node.op {
                NodeOp::Solid { color } => CharFrame::filled(
                    grid,
                    CharCell {
                        ch: ' ',
                        fg: *color,
                        bg: *color,
                    },
                )?,
                NodeOp::GeneratorSource { kind } | NodeOp::RasterSource { kind, .. } => {
                    let asset = match &node.op {
                        NodeOp::RasterSource { path, .. } => Some(path.as_str()),
                        _ => None,
                    };
                    let frame = provider.render(SourceRequest {
                        node_id: &node.id,
                        kind,
                        asset,
                        grid,
                        seed: self.program.seed(),
                        time_millis: context.time_millis,
                        budget: context.budget,
                        cancellation: context.cancellation,
                    })?;
                    // Providers are untrusted for shape: re-validate before use.
                    CharFrame::try_new(frame.grid(), frame.cells().to_vec())
                        .ok()
                        .filter(|checked| checked.grid() == grid)
                        .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?
                }
                NodeOp::GlyphColor { color, strength_q8 } => apply_glyph_color(
                    input(0)?,
                    GlyphColorConfig::from_parts(*color, *strength_q8),
                ),
                NodeOp::Reaction { config, .. } => {
                    // Work on a staged copy so a failed or cancelled frame commits nothing.
                    let mut state = self.reactions[position].clone();
                    let output = run_reaction(
                        *config,
                        &mut state,
                        input(0)?,
                        feeds,
                        context.time_millis,
                        *context.budget,
                    )?;
                    staged_reactions.push((position, state));
                    output
                }
                NodeOp::Trails { decay_q16 } => {
                    // Decay 0 is the identity: no history is created or retained.
                    let config = TrailConfig::from_q16(*decay_q16);
                    let (result, retained) = blend(
                        input(0)?,
                        self.history[position].as_ref(),
                        config,
                        context.time_millis,
                    );
                    staged_history.push((position, retained));
                    result
                }
                NodeOp::Composite { mode, opacity_q8 } => {
                    composite_frames(input(0)?, input(1)?, *mode, *opacity_q8)?
                }
            };
            frames[position] = Some(output);
            for source in node.inputs.iter().flatten() {
                if last_use[*source] == position {
                    frames[*source] = None;
                }
            }
        }
        let result = frames[self.program.output_index()]
            .take()
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let validated = CharFrame::try_new(result.grid(), result.cells().to_vec())?;
        // Commit history only after the whole frame succeeded and was not cancelled.
        if context.cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        for (position, frame) in staged_history {
            self.history[position] = frame;
        }
        for (position, state) in staged_reactions {
            self.reactions[position] = state;
        }
        Ok(validated)
    }
}

fn scope_hash(context: &CacheContext) -> u64 {
    let mut hash = crate::nodes::Fnv::new();
    hash.u32(context.grid.columns());
    hash.u32(context.grid.rows());
    hash.u64(context.source_generation);
    hash.u64(context.font_fingerprint);
    hash.u64(context.timeline_epoch);
    hash.finish()
}
