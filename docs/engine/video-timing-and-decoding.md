# Video decoding, timing, and animated image behavior

## Decoder boundary

A decoder presents stream metadata and frames with presentation timestamps, durations, color metadata, orientation, and buffer ownership. Encapsulate all FFmpeg FFI types. A media worker accepts only approved local handles or sandboxed package assets, not arbitrary URL strings.

Correct FFmpeg use requires handling send/receive backpressure, zero-or-many frames per packet, end-of-stream draining, and decoder reset. A sleep loop around an incorrect EAGAIN sequence is not a fix. [S31](../research/source-register.md#s31)

The current `ascii-media` reference implementation is Windows x64/MSVC only and admits IVF streams containing VP8 or VP9. It snapshots caller-approved seekable bytes before starting a CPU-only worker; it does not accept paths or URLs and does not support playlist, nested-file, or network protocols. FFmpeg types remain private to the media crate. Frames own their pixel buffers and carry the stream time base, available PTS/duration, source color and orientation metadata. EOF remains stable until seek or reset; cancellation and terminal decode failures release the decoder's active resources while previously returned frames remain owned.
The worker retains a compressed packet when `avcodec_send_packet` reports EAGAIN, receives and publishes pending output before retrying that same packet, and advances its IVF cursor only after acceptance. Drain similarly retries the null packet only after receiving available frames. A send/receive pair that makes no progress is terminal rather than a busy retry. Reset flushes packet, frame, demuxer, and codec state before rewinding. The checked-in synthetic VP8/VP9 solid fixtures use independent keyframes; a synthetic two-pass VP9 profile-0 IVF fixture with inter-frame references and alt-ref superframes adds full-frame PTS/EOF/reset coverage, but neither fixture evidences B-frame reordering or delayed-tail behavior.

The normal Session loop receives until the codec requests input before every send, so it does not deliberately queue packets until native send-side EAGAIN. A unit regression instead sends bounded synthetic VP8 records over the real worker IPC without intervening receives, then restores the corresponding Session accounting and pending-record state. Consumer calls exercise drain, reset and cancellation with the actual retained native packet; this is an injected protocol interleaving, not evidence that ordinary Session operation naturally reaches EAGAIN. The regression requires the restricted worker executable and FFmpeg DLLs staged beside the unit test executable as described in the dependency policy; run `cargo test --locked -p ascii-media --features video-ffmpeg --lib --target x86_64-pc-windows-msvc native_worker_pending_packet_survives_drain_and_is_discarded_by_reset_and_cancel`. It does not establish delayed or reordered EOF output.

No delayed/reordered fixture is checked in. The staged FFmpeg profile is decoder-only. A local, non-runtime generator was found at `C:\Users\gskne\AppData\Local\Programs\Python\Python312\Lib\site-packages\imageio_ffmpeg\binaries\ffmpeg-win-x86_64-v7.1.exe` (FFmpeg `7.1-essentials_build-www.gyan.dev`, SHA-256 `2ce797a0f88d7f067180338fb227f7b1928ea727bd9a4d7a1d022f7c52af71a3`; libvpx encoder `v1.14.1-371-g32de9c2be`). The isolated synthetic source command was:

```text
ffmpeg -hide_banner -y -f lavfi -i "testsrc2=size=64x48:rate=30:duration=3.2" -frames:v 96 -pix_fmt yuv420p -f yuv4mpegpipe source.y4m
```
The video content comes only from FFmpeg's synthetic `testsrc2` pattern; no external third-party media was used. The generated IVF fixture is licensed under the repository's MIT License (`LICENSE` and the `ascii-media` package manifest). This applies to the generated fixture only and makes no claim about licensing the FFmpeg/libvpx encoder software or binary.

The source Y4M SHA-256 is `d5fb1f7c5ba58cba511d04e59444424c379b0ec8a1bc558393c3d280ffebb144`. Two-pass encoding used the same options in both passes:

```text
ffmpeg -hide_banner -y -i source.y4m -an -c:v libvpx-vp9 -profile:v 0 -deadline good -cpu-used 0 -lag-in-frames 25 -auto-alt-ref 1 -row-mt 0 -threads 1 -tile-columns 0 -tile-rows 0 -frame-parallel 0 -g 96 -keyint_min 96 -b:v 0 -crf 30 -pass 1 -passlogfile vp9pass -f null NUL
ffmpeg -hide_banner -y -i source.y4m -an -c:v libvpx-vp9 -profile:v 0 -deadline good -cpu-used 0 -lag-in-frames 25 -auto-alt-ref 1 -row-mt 0 -threads 1 -tile-columns 0 -tile-rows 0 -frame-parallel 0 -g 96 -keyint_min 96 -b:v 0 -crf 30 -pass 2 -passlogfile vp9pass -f ivf candidate.ivf
```

The checked-in 5,038-byte VP9 fixture SHA-256 is `4d42da05e2041b44635d0773959f3625fb31d94568eb8eea0b31e9bb90a340c1`: 96 IVF packets with PTS 0..95; packets at PTS 37, 47, and 72 have valid two-subframe VP9 superframe indexes (99 coded subframes total). FFmpeg 7.1 `showinfo` decoded 96 display frames with PTS 0..95. The integration regression asserts the full PTS sequence through EOF, stable EOF, then reset/replay through EOF. A single-pass lag/alt-ref encode was byte-identical to the lag=0/alt-ref=0 baseline. Streaming-CLI probing left 15 frames until pipe EOF for both two-pass and baseline streams, so this fixture does not demonstrate delayed-tail output or codec reordering; hidden alt-ref subframes are not B-frame evidence.
The integration test caps encoded input at the fixture's exact 5,038 bytes and packet size at the measured 1,333-byte maximum; packet/frame/work limits allow one full decode and reset/replay without changing shared defaults.
The two-pass encoding command was rerun with a separate pass-log prefix; its IVF SHA-256 matched exactly.

The unit regression `video::worker::tests::vp9_packet_oracle_matches_consumer_eof_reset_and_cancel` drives the worker's native `Decoder` implementation **in the test process**, independently of Session: it receives until input is needed after each IVF packet and until native EOF after the null packet. It compares every consumer frame's pixels and complete metadata against that trace through EOF, partial reset, replay, and cancellation with an independently retained frame. The consumer uses a separately launched worker, but both paths share FFmpeg, `Decoder`, and `copy_frame`; this is a state-transition and transport comparison, not an independent pixel-fidelity oracle. On Windows x64/MSVC with the restricted worker and DLLs staged beside the unit test executable, `cargo test --locked -p ascii-media --features video-ffmpeg --lib vp9_packet_oracle_matches_consumer_eof_reset_and_cancel -- --nocapture` passed: each of the 96 packets produced one display frame and the EOF tail contained zero frames. This result does not establish delayed or reordered B-frame coverage; hidden VP9 references do not qualify.

The remaining B-frame acceptance depends on the VID-001 codec/build-profile owner supplying an admitted, rights-cleared stream that genuinely exhibits delayed reordered B-frame output, or separately approving a codec/container and security-profile change that can decode one; VID-002 cannot add such an allowlist or confinement change on its own. Until native trace and consumer evidence demonstrate that tail and its metadata, PR #425 does not meet the full B-frame acceptance criteria.

Admission charges snapshot storage, worker memory capacity, IPC allowance, and retained frame pixels to the shared job ledger. A synchronous caller-provided `ReadSeek` cannot be preempted during a blocking read; cancellation is checked before and after that call and during worker operations. This implementation is not SEC-005 filesystem/network confinement, desktop playback, or a claim that MP4, MOV, or WebM decode is available. The exact worker build and staging profile is documented in [dependency policy](../tech-stack/dependency-selection-and-version-policy.md#vid-001-windows-ffmpeg-source-build).

## Presentation clock

Choose a monotonic playback clock with a media epoch. Convert rational stream timestamps carefully with overflow-safe rescaling. Present the newest due frame while respecting variable frame durations. Do not derive the whole stream from a nominal FPS when timestamps are available. Missing, negative, repeated, or nonmonotonic timestamps need a documented repair policy and diagnostics.

Playback speed maps media time to runtime time; pause freezes that mapping. After resume, rebase the epoch instead of accumulating scheduling drift. A maximum output FPS controls presentation/conversion work, not necessarily all compressed-stream decode work: dependent video frames may still need decoding before a later frame is usable.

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
