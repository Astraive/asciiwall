# Local signals and rule-based automation

## Scope

A data-driven rule system can react to time of day, local playback phase, pointer/window feeds, battery state, idle state where supported, and optional bounded system-load measurements. No cloud service is needed. Rules do not execute shell commands, access arbitrary files, or grant permissions.

Initial built-in signal types are time, pointer, button, window-coverage, fullscreen, and power. CPU/load and audio-derived signals are later optional adapters. Reading a CPU number is not required for core wallpaper playback.

## Rule contract

A rule has a stable ID, enabled flag, trigger, bounded condition set, priority, cooldown, and allowlisted action. Actions include setting an effect parameter, switching a local preset, pausing an assignment with a named reason, and choosing a local playlist entry. They cannot install packages, change system settings, or contact URLs.

Proposed evaluation order: hard safety constraints first; explicit user pause next; higher-priority matching rules next; ties break by stable ID. Actions are idempotent and carry their origin. No rule may recursively trigger itself without a bounded state change and cooldown.

## Time and playlists

Use wall clock only for schedules and monotonic time for simulation/durations. Handle DST, timezone changes, manual clock jumps, and overnight ranges. Re-evaluate current intended state after a clock change instead of replaying every missed trigger.

Playlist shuffle is seeded and avoids immediate repeats when more than one item exists. Missing/incompatible entries are skipped with a bounded retry count; an all-invalid playlist retains the last valid scene or static fallback. No endless import loop.

Implementation (`ascii-runtime::schedule`, `ascii-runtime::playlist`, INT-004): schedules are half-open local civil intervals `[start, end)` on selected weekdays; `start > end` is overnight and its after-midnight tail belongs to the previous weekday's rule. The current assignment is a pure function of civil time, so a DST gap activates a rule starting inside the gap at the first existing time, a DST fold repeats the same assignment with no new transition, and manual or timezone jumps and long suspend yield one net transition on the next evaluation with no replayed triggers. First declared matching rule wins, else the default. Cooldowns use `MonoTime` only and saturate at zero if the reading goes backwards. Playlist shuffle is SplitMix64 + Fisher-Yates from the seed; each selection examines at most `max_attempts` local entries and skips missing/incompatible ones. When no entry is valid the playlist returns the retained last scene (or static fallback) and makes no further attempts until `library_changed()`; it only queries a local resolver and never imports or downloads. Known limitation: the host adapter supplies civil time and owns the timezone database; no OS adapter is included in this change.

## Audio policy

File-based amplitude/spectrum analysis can be computed locally from an explicitly selected file in a later phase. System-loopback audio and microphone capture require separate platform research, permissions, and UI. They are not hidden dependencies of a music-reactive package. Audio playback defaults muted, with per-output duplication avoided.

Signal levels are normalized, smoothed, and clamped. Missing samples decay to neutral rather than producing maximum brightness. Cap work and ensure a paused/locked wallpaper does not keep capture active without a separately stated user policy.

## Rule editing and export

Package rules are visual suggestions operating only inside the scene. Machine-specific schedules/app matches belong to user settings and are excluded from portable exports. App matching uses locally selected identifiers, not titles or typed content.

A rule inspector shows last evaluation, active conditions, chosen action, and the constraint that overrode it. This makes full customization explainable instead of a collection of switches with hidden precedence.

## Current implementation status

`ascii-config::interaction_descriptors` exposes the 15 v1 portable reaction requests and their exact defaults, types, bounds, capability labels, and invalidation classes. The resolver can retain a package request while reporting an unavailable-capability fallback. These descriptors do not authorize or start input/window observation.

This is settings metadata and resolver behavior only. There is no settings editor binding or runtime pointer/click/window reaction consumer in the current implementation, and no native observer is installed by these portable settings. Consent remains separately owned by local application policy. Window-rectangle reactions require geometry; a window list alone is insufficient. Native feed availability, click cooldown/capacity behavior, reduced-motion enforcement, stale-rectangle decay, and clear-on-lock behavior remain unimplemented/unverified integrations.

Focused unit coverage lives in `crates/ascii-config/src/interaction.rs` and exercises exact descriptor values plus package request resolution with capability denial. It is not evidence of native feed, UI, or reaction behavior.

## Implementation status (INT-003)

`ascii_runtime::rules` implements the rule contract as portable Rust with no OS dependency (source: `crates/ascii-runtime/src/rules.rs`, tests: `crates/ascii-runtime/tests/rules.rs`).

- Actions are a closed enum (parameter update, preset switch, named pause, playlist entry); `parse_rule` rejects any other action kind and unknown fields. Identifiers are lowercase `[a-z0-9._-]`, at most 64 bytes, so URLs, paths and shell text cannot be carried.
- Ranking: user-origin rules before package-origin, then higher priority, then lower stable ID. Hard safety suppresses all rule actions, then explicit user pause, and manual parameter locks beat every rule. Missing, unsupported or conflicting signals are `Unknown` and never match.
- Per-step budgets (`RuleLimits`): rules, conditions per rule, feedback passes, condition evaluations, emitted actions, cooldown. A rule fires at most once per step.
- Package rules are limited to parameter updates conditioned on pointer/button signals; `RuleSet::portable_export` returns package rules only, so schedules and application matches stay local. The inspector snapshot lists signal kinds and outcomes, never application identifiers.
- Limits: the host adapters that feed signals and apply intents (INT-001, PWR-001 integration, UIX-006 inspector) are separate tickets. Verified on Windows only by unit/integration tests; macOS/Linux are deferred by user decision. No benchmark or native-support claim is made.
