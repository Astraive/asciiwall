//! Live execution of the draft-v1 reaction nodes (`pointer-force`, `click-ripple`,
//! `window-avoid`).
//!
//! The node parameters are converted once, at compile time, into the validated configurations of
//! the bounded effect operators in [`crate::effects`]. At execution time the host hands in
//! [`ReactionFeeds`]: already consented, already scope-filtered, normalized data. A node whose feed
//! is missing is an exact pass-through and drops every piece of retained interaction state, so a
//! revoked or never-granted capability can never leave a stale impulse on screen.
//!
//! Nothing here can observe input: feeds are plain values, and no event, handle or callback flows
//! back to the host.

use ascii_core::{Budget, Error, MalformedReason};
use ascii_package::{PointerForceMode, SceneNode};

use crate::determinism::derive_effect_seed;
use crate::effects::{
    CLICK_REACTIONS_BYTES_PER_CELL, POINTER_REACTIONS_REVEAL_MASK_BYTES_PER_CELL,
    WINDOW_REACTIONS_MAX_BYTES_PER_CELL, WINDOW_REACTIONS_MAX_WINDOWS, ClickEvent, ClickMode, ClickReactions, ClickReactionsConfig, ClickReactionsParams,
    PointerReactionMode, PointerReactionState, PointerReactionsConfig, PointerReactionsParams,
    ReactionSample, WindowFeed, WindowLifecycleEvent, WindowObstacle, WindowReactions,
    WindowReactionsConfig, WindowStepInput,
};
use crate::nodes::CharFrame;
use crate::pointer::PointerFeed;

/// Default decay for `window-avoid`; the v1 node has no decay parameter.
pub const WINDOW_AVOID_DECAY_MS: u16 = 250;
/// Default per-event cooldown of `click-ripple`.
pub const CLICK_RIPPLE_COOLDOWN_MS: i64 = 60;
/// Default simultaneous ripples of `click-ripple`.
pub const CLICK_RIPPLE_MAX_ACTIVE: i64 = 8;

/// Validated configuration of one reaction node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReactionConfig {
    /// `pointer-force`: spring-smoothed attract/repel displacement around the pointer.
    PointerForce(PointerReactionsConfig),
    /// `click-ripple`: bounded ripple instances at qualified click positions.
    ClickRipple(ClickReactionsConfig),
    /// `window-avoid`: displacement away from consented window rectangles.
    WindowAvoid(WindowReactionsConfig),
}

impl ReactionConfig {
    /// Converts a reaction node's typed parameters. Non-reaction nodes return `None`.
    ///
    /// # Errors
    /// Values the bounded operators reject (they mirror the registry ranges).
    pub(crate) fn for_node(scene_seed: u32, node: &SceneNode) -> Result<Option<Self>, Error> {
        Ok(Some(match node {
            SceneNode::PointerForce { params, .. } => {
                Self::PointerForce(PointerReactionsConfig::parse(PointerReactionsParams {
                    mode: match params.mode {
                        PointerForceMode::Attract => PointerReactionMode::Attract,
                        PointerForceMode::Repel => PointerReactionMode::Repel,
                    },
                    radius_cells: params.radius_cells,
                    strength: params.strength,
                    ..PointerReactionsParams::default()
                })?)
            }
            SceneNode::ClickRipple { id, params } => {
                if !params.radius_cells.is_finite() {
                    return Err(invalid());
                }
                Self::ClickRipple(ClickReactionsConfig::parse(ClickReactionsParams {
                    mode: ClickMode::Ripple,
                    radius_cells: params.radius_cells.round() as i64,
                    duration_ms: i64::from(params.duration_ms),
                    strength: params.strength,
                    max_active: CLICK_RIPPLE_MAX_ACTIVE,
                    cooldown_ms: CLICK_RIPPLE_COOLDOWN_MS,
                    wheel_enabled: false,
                    seed: derive_effect_seed(scene_seed, id, "click-ripple")?,
                    pulse_rgb: [255, 255, 255],
                })?)
            }
            SceneNode::WindowAvoid { params, .. } => {
                if !params.margin_cells.is_finite() {
                    return Err(invalid());
                }
                Self::WindowAvoid(WindowReactionsConfig::parse(
                    "avoid",
                    params.margin_cells.round() as i64,
                    params.strength,
                    i64::from(WINDOW_AVOID_DECAY_MS),
                )?)
            }
            _ => return Ok(None),
        }))
    }

    /// Worst-case bytes per grid cell this node allocates beyond its own output frame (which the
    /// graph estimate already counts): the pointer reveal mask, the click scratch frame, or the
    /// window wake and force fields. Used by the compile-time cost estimate.
    #[must_use]
    pub const fn state_bytes_per_cell(self) -> u64 {
        match self {
            Self::PointerForce(_) => POINTER_REACTIONS_REVEAL_MASK_BYTES_PER_CELL,
            Self::ClickRipple(_) => {
                CLICK_REACTIONS_BYTES_PER_CELL.saturating_sub(OUTPUT_FRAME_BYTES_PER_CELL)
            }
            Self::WindowAvoid(_) => {
                WINDOW_REACTIONS_MAX_BYTES_PER_CELL.saturating_sub(OUTPUT_FRAME_BYTES_PER_CELL)
            }
        }
    }

    /// Worst-case grid-independent bytes this node retains: one bookkeeping record per live
    /// ripple or tracked window, or the pointer spring state.
    #[must_use]
    pub const fn state_fixed_bytes(self) -> u64 {
        match self {
            Self::PointerForce(_) => INSTANCE_BYTES,
            Self::ClickRipple(_) => CLICK_RIPPLE_MAX_ACTIVE.unsigned_abs() * INSTANCE_BYTES,
            Self::WindowAvoid(_) => WINDOW_REACTIONS_MAX_WINDOWS as u64 * INSTANCE_BYTES,
        }
    }

    /// The capability feed this node consumes.
    #[must_use]
    pub const fn feed(self) -> ReactionFeedKind {
        match self {
            Self::PointerForce(_) => ReactionFeedKind::PointerPosition,
            Self::ClickRipple(_) => ReactionFeedKind::PointerButtons,
            Self::WindowAvoid(_) => ReactionFeedKind::WindowRectangles,
        }
    }
}

/// The feed a reaction node depends on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReactionFeedKind {
    PointerPosition,
    PointerButtons,
    WindowRectangles,
}

/// Approved pointer position for `pointer-force`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerFeedSample {
    /// Latest approved scene position; `None` while the pointer is off this output or unknown.
    pub position: Option<crate::NormalizedPoint>,
    /// Teleport, output change, feed resume or clear: do not interpolate across this sample.
    pub reset: bool,
}

/// Approved click feed for `click-ripple`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClickFeed<'a> {
    /// Clicks that already passed button selection, reaction scope and consent, in arrival order.
    pub events: &'a [ClickEvent],
}

/// Approved window feed for `window-avoid`, already mapped to this grid's cells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowFeedSample<'a> {
    pub feed: WindowFeed,
    pub windows: &'a [WindowObstacle],
    pub events: &'a [WindowLifecycleEvent],
}

/// Feeds for one execution. `None` means the capability is missing (not requested, denied,
/// revoked, locked or unsupported): the matching nodes pass their input through unchanged.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReactionFeeds<'a> {
    pub pointer: Option<PointerFeedSample>,
    pub clicks: Option<ClickFeed<'a>>,
    pub windows: Option<WindowFeedSample<'a>>,
    /// Reduced-motion preference: displacement layers are disabled, colour-only cues remain.
    pub reduced_motion: bool,
}

impl ReactionFeeds<'_> {
    /// No feeds at all: every reaction node is a pass-through.
    pub const NONE: ReactionFeeds<'static> = ReactionFeeds {
        pointer: None,
        clicks: None,
        windows: None,
        reduced_motion: false,
    };

    const fn has(&self, kind: ReactionFeedKind) -> bool {
        match kind {
            ReactionFeedKind::PointerPosition => self.pointer.is_some(),
            ReactionFeedKind::PointerButtons => self.clicks.is_some(),
            ReactionFeedKind::WindowRectangles => self.windows.is_some(),
        }
    }
}

/// Retained state of one reaction node between frames.
#[derive(Clone, Debug)]
pub(crate) enum ReactionRuntime {
    Pointer(Box<PointerReactionState>),
    Click(Box<ClickReactions>),
    Window {
        state: Box<WindowReactions>,
        last_ms: Option<u64>,
    },
}

impl ReactionRuntime {
    pub(crate) fn retained_bytes(&self) -> u64 {
        match self {
            // The spring focus/gain/pull state plus any reveal mask.
            Self::Pointer(state) => state.retained_bytes().saturating_add(INSTANCE_BYTES),
            Self::Click(state) => {
                u64::try_from(state.active_count()).unwrap_or(u64::MAX) * INSTANCE_BYTES
            }
            Self::Window { state, .. } => state.retained_bytes().saturating_add(
                u64::try_from(state.tracked_windows()).unwrap_or(u64::MAX) * INSTANCE_BYTES,
            ),
        }
    }
}

const INSTANCE_BYTES: u64 = 32;
/// Bytes of one output character cell, already counted per node by the graph estimate.
const OUTPUT_FRAME_BYTES_PER_CELL: u64 = core::mem::size_of::<crate::nodes::CharCell>() as u64;

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

/// Runs one reaction node. `state` is the node's retained runtime (updated in place by the
/// caller's staged copy). A missing feed clears the state and returns the input unchanged.
pub(crate) fn run_reaction(
    config: ReactionConfig,
    state: &mut Option<ReactionRuntime>,
    input: &CharFrame,
    feeds: &ReactionFeeds<'_>,
    time_millis: u64,
    budget: Budget,
) -> Result<CharFrame, Error> {
    if !feeds.has(config.feed()) {
        *state = None;
        return Ok(input.clone());
    }
    let grid = input.grid();
    match config {
        ReactionConfig::PointerForce(config) => {
            let Some(sample) = feeds.pointer else {
                return Ok(input.clone());
            };
            let runtime = match state {
                Some(ReactionRuntime::Pointer(runtime)) => runtime,
                _ => {
                    *state = Some(ReactionRuntime::Pointer(Box::new(
                        PointerReactionState::new(config),
                    )));
                    let Some(ReactionRuntime::Pointer(runtime)) = state else {
                        return Err(invalid());
                    };
                    runtime
                }
            };
            let sample = ReactionSample {
                position: sample.position,
                scope_allows: true,
                reset: sample.reset,
            };
            runtime.update(time_millis, &sample, grid, budget)?;
            runtime.apply(input, feeds.reduced_motion, budget)
        }
        ReactionConfig::ClickRipple(config) => {
            let Some(clicks) = feeds.clicks else {
                return Ok(input.clone());
            };
            let runtime = match state {
                Some(ReactionRuntime::Click(runtime)) => runtime,
                _ => {
                    *state = Some(ReactionRuntime::Click(Box::new(ClickReactions::new(
                        config,
                    ))));
                    let Some(ReactionRuntime::Click(runtime)) = state else {
                        return Err(invalid());
                    };
                    runtime
                }
            };
            runtime.step(time_millis, PointerFeed::Global, clicks.events);
            runtime.apply(input, time_millis, feeds.reduced_motion, budget)
        }
        ReactionConfig::WindowAvoid(config) => {
            let Some(windows) = feeds.windows else {
                return Ok(input.clone());
            };
            let fresh = !matches!(
                state,
                Some(ReactionRuntime::Window { state, .. }) if state.grid() == grid
            );
            if fresh {
                *state = Some(ReactionRuntime::Window {
                    state: Box::new(WindowReactions::new(config, grid, budget)?),
                    last_ms: None,
                });
            }
            let Some(ReactionRuntime::Window { state, last_ms }) = state else {
                return Err(invalid());
            };
            let dt_ms = last_ms.map_or(0, |last| {
                u32::try_from(time_millis.saturating_sub(last)).unwrap_or(u32::MAX)
            });
            *last_ms = Some(time_millis);
            state.step(
                dt_ms,
                &WindowStepInput {
                    feed: windows.feed,
                    windows: windows.windows,
                    events: windows.events,
                    focused: None,
                    workspace_changed: false,
                },
            );
            state.apply(input, feeds.reduced_motion, budget)
        }
    }
}
