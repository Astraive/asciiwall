# Video decoding, timing, and animated image behavior

## Decoder boundary

A decoder presents stream metadata and frames with presentation timestamps, durations, color metadata, orientation, and buffer ownership. Encapsulate all FFmpeg FFI types. A media worker accepts only approved local handles or sandboxed package assets, not arbitrary URL strings.

Correct FFmpeg use requires handling send/receive backpressure, zero-or-many frames per packet, end-of-stream draining, and decoder reset. A sleep loop around an incorrect EAGAIN sequence is not a fix. [S31](../research/source-register.md#s31)

The current `ascii-media` reference implementation is Windows x64/MSVC only and admits IVF streams containing VP8 or VP9. It snapshots caller-approved seekable bytes before starting a CPU-only worker; it does not accept paths or URLs and does not support playlist, nested-file, or network protocols. FFmpeg types remain private to the media crate. Frames own their pixel buffers and carry the stream time base, available PTS/duration, source color and orientation metadata. EOF remains stable until seek or reset; cancellation and terminal decode failures release the decoder's active resources while previously returned frames remain owned.

Admission charges snapshot storage, worker memory capacity, IPC allowance, and retained frame pixels to the shared job ledger. A synchronous caller-provided `ReadSeek` cannot be preempted during a blocking read; cancellation is checked before and after that call and during worker operations. This implementation is not SEC-005 filesystem/network confinement, desktop playback, or a claim that MP4, MOV, or WebM decode is available. The exact worker build and staging profile is documented in [dependency policy](../tech-stack/dependency-selection-and-version-policy.md#vid-001-windows-ffmpeg-source-build).

## Presentation clock

The portable `ascii-runtime::clock` contract stores media time in signed microseconds and runtime time in monotonic nanoseconds. Stream time bases are positive rationals; timestamp rescaling uses checked integer arithmetic and nearest-microsecond rounding (ties away from zero), while positive durations round upward so they are not shortened. Playback rate is a reduced rational restricted to 1/16x–16x. Overflow, zero rational components, negative source PTS, invalid media seeks, and reversed monotonic samples return typed errors rather than wrapping.

While paused, a seek or discontinuity rebase must not precede the current runtime epoch. A rejected rebase leaves the paused position and epoch unchanged.

For an already-due timestamp whose calculated deadline precedes the monotonic origin, `is_due` returns true even though `deadline_for` cannot represent that deadline and returns overflow. Deadlines beyond the representable monotonic range still return overflow.

Timestamp normalization retains the source PTS/duration ticks separately from the scheduled microsecond values and diagnostic flags. Missing PTS is scheduled at zero for the first frame or at the preceding scheduled end. Repeated or backward source PTS are repaired to that end and distinguished against the prior source PTS, not inferred from frame-duration overlap. A strictly increasing source PTS is preserved even when it overlaps the preceding duration; that condition has a separate overlap diagnostic. If intervening missing-PTS repairs have already placed a frame later than a subsequently increasing source PTS, the scheduler moves that source PTS to the preceding end and diagnoses the overlap to keep scheduling order. Negative PTS is rejected. Missing or nonpositive durations use the positive caller-supplied fallback and are diagnosed. A discontinuity explicitly rebases the media/runtime epoch. Seek and rate changes preserve the selected media position; pause freezes media time and resume rebases at the new monotonic instant.

Frame selection uses actual scheduled PTS, selecting the newest frame whose PTS is due. The rational `OutputRateLimiter` caps presentation/conversion calls with a ceiling-rounded interval and does not control decoder advancement or permit dropping compressed reference frames. Wall-clock scene signals are not inputs to the clock. These portable contracts do not provide an FFmpeg/video decoder, seek/flush consumer, or application playback loop; those remain dependent on the unimplemented VID-002 decoder boundary.

## Queues and dropping

Use small bounded queues, initially 2-3 completed frames per active stream. Drop obsolete presentation/conversion work by generation, never randomly discard compressed reference packets. Backpressure should limit decoder advance. Seek cancels pending work, seeks to an appropriate decode point, flushes decoder state, decodes to the target, and clears temporal conversion history.

`ascii_runtime::scheduler::Scheduler::tick(now, &RuntimeInputs) -> RuntimeActions` (VID-004, extended by VID-005) implements this policy as a portable, I/O-free state machine; callers execute its `Decode`, `Convert`, `Present`, `Simulate`, and `Cancel` actions and acknowledge them with `RuntimeEvent`s. The decoded queue is configurable from 2 to 3 (default 2) frames per decoder group, with in-flight decodes counted toward that depth, so backpressure stops decode requests instead of dropping packets. Every queued frame, in-flight decode, in-flight conversion (scratch plus frame copy), consumer-retained presented frame, and staged transition reservation holds a `ResourceBudget` memory permit, and decode/conversion also hold concurrency permits, so totals are aggregate across displays, exports, and transitions; an exhausted budget produces no action. Only the newest due frame is converted, older queued frames are discarded, and a conversion not newer than the presented frame never publishes. Source, seek-epoch, settings-epoch, and topology changes advance generations; cancelled jobs keep their permits charged until the worker acknowledges the ticket, and late acknowledgements never publish. A decoder group is shared only by streams with identical source, timeline, seek epoch, rate, and content class; a pause or resume is a content-class change whose position the caller supplies in `start_us`. Elapsed time is clamped by `ResumeClock` (default 250 ms): a longer gap freezes media clocks at the last-tick position, simulation streams run at most four steps per tick, and static or paused streams decode and convert once per generation then emit no actions. A decode or conversion failure fails only the affected streams and releases their ownership. This is a scheduling contract, not a performance measurement; no worker threads, FFmpeg integration, or application playback loop are wired to it yet.

Evidence (Windows 11 x64, Rust 1.100): `cargo test -p ascii-runtime --test scheduler -- --nocapture` (cases `bounded_queue_*`, `aggregate_ownership_*`, `catchup_and_idle_*`, plus generation, sharing, and topology cases). Fixtures are inline synthetic frames at 33,333 us spacing with 1 KiB frame cost; the committed (LF) test file SHA-256 is `14ed17630af7f0561279e47c96e801da91668ddd2930cb39b8b4468471e904e3`. macOS and Linux are deferred by user decision.

Looping drains correctly and returns to the chosen loop start. A seamless-loop option cannot make discontinuous source content inherently seamless; optional crossfade uses two prepared segments and a memory budget.

VID-005 implements these portable behaviors. `ascii_runtime::pause::PauseCoordinator` wraps one `MediaClock` and holds it paused while either its own manual pause (`set_manual`) or the authoritative `PauseDecision` from `PauseArbiter` (`apply_decision`; static, paused, and suspended modes freeze, throttled does not) requires it. The decision already carries fullscreen, session, power, and application-rule reasons as a set; applying one never overwrites the manual pause, clearing one never clears another, and resume rebases only the runtime epoch so repeated pause/resume accumulates no drift. The caller feeds the coordinator's position into `StreamSpec::start_us` and selects `StreamContent::Paused`, which decodes and converts at most one frame per generation. A seek (seek-epoch change) advances the stream generation, cancels in-flight decode/convert work, drops queued frames, emits `RuntimeAction::ResetHistory` so temporal conversion history is cleared before the next publication, and issues the first decode with `seek_us` set to the target; `scheduler::plan_seek` selects the latest keyframe at or before the target as the decode point, and the decoder owns preroll from that keyframe (frames before the target are never delivered). Late results from the old generation are acknowledged and dropped.

Looping is configured per stream with `Scheduler::set_loop_policy` (`Once`, `Finite(n)` total plays, or `Infinite`, matching `AnimationLoops`). The decoder reports end of stream with `RuntimeEvent::DecodeEof { end_us }`, where `end_us` must come from a positive normalized frame duration (`scheduler::frame_end_us`; a nonpositive or non-advancing end fails the stream instead of spinning). The scheduler then drains: it waits until media time reaches `end_us` and every delayed tail frame has been converted and presented, before returning the media clock to the selected start, clearing history (`ResetHistory`), and issuing a fresh seek decode. A finished finite or non-looping stream emits `PlaybackEnded` once and requests no further decodes. A loop restarts at most once per tick and the existing catch-up clamp freezes media time across a long suspend, so a suspend cannot replay an uncontrolled number of loops. `Scheduler::request_loop_crossfade` is an explicit opt-in that reserves two prepared segments against the shared memory budget all-or-nothing (an over-budget request returns `CrossfadeError::OverBudget` and leaves nothing reserved); segments are released on request, on source/seek/settings/topology reset, on failure, and on shutdown. It reserves memory only; the actual blend is a renderer concern and discontinuous source content is not made seamless.

Evidence (Windows 11 x64, Rust 1.100): `cargo test -p ascii-runtime --test scheduler -- --nocapture` (cases `pause_reason_set*`, `seek_and_loop*`, `loop_budget`), fixtures are inline synthetic frames (0, 33333, 66666 us with a 100000 us end) in `crates/ascii-runtime/tests/scheduler.rs` (SHA-256 `517571329aa1989268303c2524f4eb42c52c64555dcfd06bc05fdb910d0c7c21` of the committed LF blob); no external media or configuration files are used.

## Animated images

`ascii-media::decode_animation` supports 8- and 16-bit APNG, including a separate default PNG image,
plus GIF89a/GIF87a animations. A separate default image is validated but does not seed the
animation canvas. APNG partial rectangles are checked against the canvas; source/source-over
blending and none/background/previous disposal are composed before publication, with PNG orientation
applied once to the full canvas. OVER blending uses linear-light RGB and linear alpha; 16-bit
composition and disposal history retain their precision before final 8-bit output rounding. GIF uses
the pinned `gif` 0.14.0 low-level decoder, checks every frame rectangle, preserves palette transparency,
and composes keep/any, background-color, and previous disposal onto the logical-screen canvas.
Both formats publish straight-alpha sRGB `DecodedFrame`s, never subframes.
The initial GIF canvas and restore-to-background use the logical-screen global background color,
regardless of frame transparency or local palette. When no valid global background is available,
the library uses transparent black. Transparent frame pixels leave the canvas unchanged.
GIF ICC-profile, XMP, plain-text graphics, user-input-dependent, and reserved-disposal variants
return typed unsupported errors.

The shared `Animation` timeline floors every frame at 10 ms and rejects a normalized loop longer
than 24 hours or over 256 frames. APNG denominator zero is 100 and positive `num_plays` is total
plays. GIF delays use 10 ms units; a finite GIF repeat count is repetitions after the initial play,
while no repeat extension means one play and repeat zero means infinite. `Animation::frame_at` is
the common preview/export selection primitive and holds the last frame after finite playback.
Encoded input, GIF per-frame decoder scratch, canvas, previous-rectangle restore, and retained
full-canvas history are bounded by `DecodeLimits`, `Budget`, and `DecodeResources`; cancellation is
checked between frames, compressed-input refills, and composition/normalization rows.
GIF canvas initialization is charged against the work budget before allocation and filling.

GIF still-image decoding, animated WebP, and all WebP pixel decoding remain disabled;
WebP's pinned lossless meta-code can allocate unbounded Huffman groups outside the memory ledger.
The container is classified and a typed `Unsupported` error is returned; no frame is published.
Do not infer support from a file extension or still-image capability.

`asciiwall doctor` (human text, or `--json` with schema version 1) reports the exact capability
set of the build through `ImageCapabilities::doctor_lines()`: per-variant PNG/APNG/JPEG/GIF/WebP
support, the reason each gated variant is disabled, and the timeline policy (10 ms floor, 256
frames, 24 h loop). It reads no input and never claims a variant the decoder does not decode.
`Animation::frame_at` is the single selection primitive for local preview and export; tests
sample both a 16.6 ms wall-clock cadence and 30 fps export steps against an independent interval
table and require identical frames (pointer-identical) including loop wrap and finite-play hold.

Evidence for the three test-plan groups lives in `ascii-media/tests/animation_decode.rs` as
`canvas_semantics` (64 seeded partial-rectangle GIF animations with transparency and every
disposal, each composed canvas compared pixel-for-pixel with an independent reference model, plus a
retained-history cap), `normalized_timeline` (floor, positive total, wrap/hold, preview/export
equality, accumulated-duration cap) and `bounds_and_cancel` (every truncation length of a valid
animation fails, pre-cancelled jobs, out-of-canvas rectangles). Cancellation inside previous-canvas
restore is covered for APNG and GIF by unit tests in `image.rs`; each asserts all reservations are
released and a valid decode succeeds afterwards.

### Reproducible animation fixtures

The generated fixture inputs and generator settings are pinned by SHA-256 assertions in
`ascii-media/tests/animation_decode.rs`:

- GIF settings `dc797df0c1e556719cea89374be0017617b45ac9abb97cd7acb4ca71f65b1092`;
  fixture `d5a5dc5f85f99530aab8862e84a9c5b4c8536dec155cda61bc1bb013edf8be29`.
- APNG settings `4960c500b02bfa20654df299568b29dea2554e0ace6299284b8e9e175e82f28f`;
  fixture `9a2efd0e082adadd8e166d92a8dd2724bf27484378375c9fac7fa91d5bd5e079`.
- First-frame `Previous` disposal mutation settings
  `a17c43ba4d9d5d33e02c1eb270db702f96a3a2ac4a3c8dedee9ae4ddef9644aa`;
  fixture `90446459a823e11715c4e128960ece9b97cb820e7876aa92e31e7b7dfa85f5ca`.
- Original synthetic 16-bit PNG chunks, generated with Python zlib level 9; parameters and
  big-endian sample values are recorded beside the fixtures in the test:
  RGBA with precision-sensitive over and previous/background disposal
  `93ed1a60f5cf71acbb75e89ad75c9326d2b11973b8194702b6d4294f88845665`;
  grayscale with tRNS `f0937c535bb507cd3b4c66e5fbd52943cd35f8971de8f40c8a779ff6eca972db`;
  grayscale-alpha `975b8054dd912e44850f7290309cae7ff7103e3ec06f39c1b00a7a7115cf2a14`.
- Synthetic 16-bit Adam7 RGBA, 3x3 gradient with a 2x2 subframe
  `1e3b598849b77fa6505f9bfcb40f48f3bba4a763278958bbe22a6dbecccb2436`;
  16-bit RGB/tRNS with a separate default image
  `6ea50bf55a8fde0d63dd0283b5270dc191a0be7efc20afc9ed7c27ba243bea7b`.
  Both are original synthetic chunks generated with Python zlib level 9.

### Reported capabilities (VID-006)

`ascii_media::video_capabilities()` returns the decode combinations, encoders, hardware backend
status, audio modes and build identity of the exact `ascii-media` build; `doctor_lines()` renders
them for doctor/CLI/UI use and `check_video_stream()` returns a typed, actionable
`VideoCapabilityError` for a described stream. A container never implies a codec: the only listed
combinations are IVF with VP8 (profiles 0-3) or VP9 (profile 0), 8-bit planar 4:2:0, SDR, and only
when the `video-ffmpeg` worker is built on x86-64 Windows MSVC. A build without it reports no
decoder (`DecoderNotBuilt`). MP4/MOV/MKV/WebM/AVI, H.264/HEVC/AV1, other pixel formats/profiles
and HDR are refused explicitly (HDR is never tone-mapped). Decoding and encoding are separate: the
only encoders are the pure-Rust GIF and APNG writers described in
[pre-rendering and export](pre-rendering-and-export.md#video-export-pipeline-ascii_renderexport_video).

The build identity carries the crate version, the pinned `ffmpeg-sys-next =9.1.1` binding, FFmpeg
release 9.1 and the documented configure recipe. These are the supported-package recipe, not
values queried from a loaded library, and they are not a licensing conclusion (REL-002 owns that).

Decoding is CPU-only. D3D11VA, DXVA2 and CUDA/NVDEC are listed as not implemented with no readback
evidence; none may be reported enabled until backend-specific decode-plus-readback timings and
output comparison against the CPU reference exist. No performance gain is claimed. FFmpeg/wgpu
zero-copy interop is a future optimization, not version-one behavior.

Audio playback, audio analysis and microphone/system capture are three separate, unimplemented
modes, none enabled by default, each needing its own explicit permission. Export omits audio with
a notice.

Evidence: `cargo test -p ascii-media --test codec_capabilities -- --nocapture` (Windows 11 x64,
default features) checks that the report matches `check_video_stream` for every container/codec
pair, the error variants, and the unavailable-hardware/audio claims. The `actual_open` module
(feature `video-ffmpeg`) compares header-level `VideoDecoder::open` refusals of AV1/H.264/HEVC
IVF and MP4/MKV/AVI inputs with the report; it requires the staged FFmpeg package and was not run
on the machine that wrote this section. Not yet done: a CLI/doctor command that prints the report
(no CLI doctor surface exists), hardware backend measurements, and macOS/Linux (out of scope).

## Hardware decoding

Begin with a well-tested CPU decode path and downsample to the needed analysis resolution. Evaluate hardware decode separately on each backend. Hardware-to-CPU readback can erase a speed gain when conversion remains CPU-based. Zero-copy interop across FFmpeg and wgpu is a future platform-specific optimization, not a version-one guarantee.

## Audio and format support

Wallpaper video is muted by default. Enabling audio playback, audio analysis, and microphone/system-audio capture are three distinct features. Initial video export can omit audio with a clear notice. Codec support comes from the exact shipped build and is reported by `doctor`; MP4/MKV/WebM are containers, not proof that every contained codec is supported.

## Security

Restrict protocol access at the FFmpeg boundary and disallow playlists/manifests that resolve extra files or network resources unless a future explicit format supports them. Protocol allowlisting alone does not constrain every local file path; use approved handles, bounded custom I/O, and worker confinement. [S32](../research/source-register.md#s32)
