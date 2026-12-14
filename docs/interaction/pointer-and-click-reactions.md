# Pointer and click reactions

## Event contract

Normalize events into `PointerMoved`, `ButtonPressed`, `ButtonReleased`, `PointerEnteredOutput`, `PointerLeftOutput`, and `FeedUnavailable`. Each contains monotonic timestamp, output/space, position when known, button where relevant, and confidence. Do not retain a raw device log.

The wallpaper remains non-focusable and pass-through. Input observation is passive. An observation feed is not permission to consume or synthesize input, and a pass-through surface is not automatically an observer. [S07](../research/source-register.md#s07) [S08](../research/source-register.md#s08) [S11](../research/source-register.md#s11) [S16](../research/source-register.md#s16)

## Reaction repertoire

| Reaction | Parameters | Stability guard |
|---|---|---|
| Attraction/repulsion | Radius, force, falloff, damping | Clamp acceleration and maximum speed |
| Ripple | Radius, propagation speed, amplitude, decay | Maximum concurrent ripples and duration |
| Glyph reveal | Brush radius, density, hold/fade | Restore underlying immutable frame |
| Magnetic text | Displacement, spring stiffness, friction | Maximum cell displacement |
| Particle burst | Count, spread, speed, seed | Global particle budget |
| Trail | Lifetime, spacing, opacity | Bounded ring buffer |
| Parallax | Depth, smoothing, maximum offset | Clamp outside output bounds |
| Click color pulse | Palette, duration, strength | Reduced-motion/flash-sensitive alternative |

Effects are built-in data-driven operators. The package chooses defaults within allowed bounds; users can disable or tune them. No arbitrary event callback script is loaded from a package.

## Scope

Offer `desktop-only` and explicit `global-observed` scopes only where supported. The default is desktop-only. A reliable classification is required: clicks over icons, menus, or other apps should not generate wallpaper responses unless the user specifically chooses broader observation. Unknown classification suppresses the reaction.

Implementation: `ascii_platform::ReactionScopePolicy` evaluates each observed event. Desktop-only reacts only to a fresh (at most 250 ms old) `EmptyWallpaper` classification; icons, context menus, application windows, drag-selection, taskbars, desktop chrome, coarse `Occupied`, stale, missing and `Unknown` results all suppress. `GlobalObserved` reacts to every event but only after a separate user acknowledgement, and its intents are flagged `visibly_global` so the UI can show them distinctly. Defaults: desktop-only, left button only, wheel off. With no legitimate observer feed (unsupported, not consented, denied, revoked, or a pass-through surface with no separate feed) the controls are `Disabled` with one explanation and every event is suppressed; the policy never asks for permission again. The policy only reads copyable data and returns an intent; there is no path that captures, consumes, synthesizes or replays the original event. Package data cannot supply callbacks or override this policy.

Desktop wiring (Windows host, `apps/asciiwall/src/desktop_input.rs`): every button transition the wallpaper loop would hand to a scene first passes `InputPolicy::qualify_step`, which runs `ReactionScopePolicy::evaluate` with the observer state and the freshest consented desktop-click classification for that button (from `WindowsObserver::drain_desktop_clicks_consented`). A press that does not yield `React` is removed, and so is its matching release, so a scene never sees half a click. Pointer position and motion are governed by consent alone and are not filtered by scope. The control window has a `Clicks: desktop only` / `Clicks: everywhere` button; desktop-only is the default and requests the title-free window-under-click check, while everywhere is the explicit global-observed acknowledgement, needs no window check and shows its own notice. The host report publishes `reaction_scope` as `desktop-only` or `global-observed`. An overflowed classification batch is discarded rather than guessed, and step bookkeeping commits only when the scene consumed the step, so a retried frame re-qualifies identically. The observer is read-only (Raw Input registered with `RIDEV_INPUTSINK`, without `RIDEV_NOLEGACY`, plus a `WindowFromPoint` class check of the window under a press; no hook, no `SendInput`), so original clicks reach the desktop and apps unchanged under every scope and button setting. Native preservation across double-click, icon drag, context menus, stylus and accessibility tools still needs a manual run on a named Windows machine; `cargo test -p asciiwall-windows --bin asciiwall-desktop input_policy` covers the policy table.

Do not interfere with double-click timing, drag-selection, icon dragging, context menus, taskbars, stylus gestures, or accessibility tools. Left/right/middle buttons are independently selectable. Wheel reaction is off by default because scrolling an application should not unexpectedly animate the desktop.

## Timing and event floods

Coalesce pointer motion to the latest position for each simulation step. Preserve bounded button transitions but rate-limit effect creation. At high polling rates, input volume must not increase physics updates above the configured simulation rate. Ignore stale events after pause, lock, or output reattachment.

Use timestep-based integration, not one force impulse per received mouse message. Limit maximum delta after stalls and reset trail interpolation when the pointer teleports between displays or a feed resumes.

## Preview and diagnostics

The editor preview supplies synthetic local pointer events without enabling global observation. This lets every platform demonstrate the scene even when desktop-wide reactions are unavailable. Label preview-only behavior clearly.

A debug overlay may show coordinate transforms and hit-policy result only after the user enables diagnostics. It is never written into exported artwork or logs by default. Acceptance tests include a 1000 Hz input source, negative monitor origins, missed releases, rapid toggle, and denied observer access.
