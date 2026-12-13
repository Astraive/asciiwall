# Optional local load and audio signals (INT-006)

Status: **research only. No adapter is implemented, enabled, or promised.** Evidence host: Windows 11 x64 only. macOS and Linux are deferred by user decision. API names below are candidates from platform knowledge, not measured here; every "measured" cell is **not-run** unless stated.

## Baseline independence

Core wallpaper playback has no dependency on any signal. The prototype in `crates/ascii-runtime/src/signals.rs` is pure, allocation-light fixture logic: it opens no device, adds no dependency, and starts nothing. Absent or denied adapters return an explicit `Unavailable` value and the baseline is unchanged (`availability` takes no rule input, so rules cannot escalate availability).

## Per-source candidates

| Source | Windows candidate API | Permission / consent | Status |
|---|---|---|---|
| Selected-file amplitude/spectrum | Decode via the existing media path, bounded sample window, local FFT | None beyond the user picking the file; analyze only that file | Later optional adapter; bounds not measured |
| CPU/system load | `GetSystemTimes` (kernel32) deltas, or PDH counters | No prompt; opt-in setting still required | Later optional adapter; polling cost not measured |
| System loopback audio | WASAPI loopback on a render endpoint (`AUDCLNT_STREAMFLAGS_LOOPBACK`) | Captures everything the user hears; needs its own consent UI and indicator; no OS prompt is guaranteed | Unavailable; separate research required |
| Microphone | WASAPI capture endpoint | Windows privacy setting "Microphone access" (desktop apps toggle) can deny; needs explicit UI | Unavailable; separate research required |

macOS (ScreenCaptureKit/CoreAudio, TCC prompts) and Linux (PipeWire/PulseAudio monitor sources, portals): **deferred by user decision, not researched.**

## Rules adopted (prototype-enforced)

- Nothing is enabled at startup; default `SignalPolicy` grants nothing (`NotEnabled`).
- Loopback and microphone always report `NotImplemented`; no hidden music-reactive dependency.
- Levels are sanitized (NaN/inf -> 0, clamp `[0,1]`), smoothed with attack/decay, and missing samples decay toward 0 (neutral), never to maximum brightness.
- Pause/lock yields `PausedOrLocked` unless a separately stated `allow_while_paused` policy exists.
- Playback is muted by default; one owner output at a time, so a second output cannot duplicate sound; muting releases ownership. Permission denial leaves visuals silent.

## Not run / open

| Item | Reason |
|---|---|
| Measured CPU/memory/latency of load polling and FFT bounds | No adapter exists; needs a named machine |
| Real WASAPI consent behavior, denial paths, two-output tracing | Needs an implemented adapter and audio hardware session |
| macOS/Linux APIs | Deferred by user decision |

Verification: `cargo test -p ascii-runtime --test optional_signals`.
