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

Looping drains correctly and returns to the chosen loop start. A seamless-loop option cannot make discontinuous source content inherently seamless; optional crossfade uses two prepared segments and a memory budget.

## Animated images

GIF/WebP/APNG support must honor frame durations, disposal, blend behavior, loop counts, and the composed canvas rather than treating each frame as a standalone image. Extremely short/zero durations require a documented floor to prevent a runaway loop. Local preview and export should use the same normalized animation timeline.

## Hardware decoding

Begin with a well-tested CPU decode path and downsample to the needed analysis resolution. Evaluate hardware decode separately on each backend. Hardware-to-CPU readback can erase a speed gain when conversion remains CPU-based. Zero-copy interop across FFmpeg and wgpu is a future platform-specific optimization, not a version-one guarantee.

## Audio and format support

Wallpaper video is muted by default. Enabling audio playback, audio analysis, and microphone/system-audio capture are three distinct features. Initial video export can omit audio with a clear notice. Codec support comes from the exact shipped build and is reported by `doctor`; MP4/MKV/WebM are containers, not proof that every contained codec is supported.

## Security

Restrict protocol access at the FFmpeg boundary and disallow playlists/manifests that resolve extra files or network resources unless a future explicit format supports them. Protocol allowlisting alone does not constrain every local file path; use approved handles, bounded custom I/O, and worker confinement. [S32](../research/source-register.md#s32)
