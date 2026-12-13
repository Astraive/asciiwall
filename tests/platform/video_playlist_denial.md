# Playlist and nested media reference denial, EC-030 [QA-106]

Native manual procedure and receipt index for EC-030 (P0, "Playlist/nested media
references URL or outside file", required outcome "Deny through approved-I/O and
OS restrictions") in `docs/quality/edge-case-matrix.md` ("Video and clocks").

## Status

EC-030 has **not been executed**; its receipt `tests/evidence/qa-106/ec-030.json`
is `not-run` and is never a pass. Two reasons, both observed on the reference host
(Windows 11 Home 10.0.26300 x64, unelevated):

- The approved-I/O layer is implemented and has a regression test
  (`io_policy_approved_file_rejects_urls_and_manifests` in
  `crates/ascii-media/tests/video_decode.rs`: URL, `file:`, `concat:`, HLS, ffconcat,
  INI playlist and DASH inputs and `..` paths all return `PermissionDenied` with no
  resources retained). That test needs the `video-ffmpeg` feature, which needs an
  FFmpeg build (`FFMPEG_DIR`); `cargo test -p ascii-media --features video-ffmpeg`
  fails at `ffmpeg-sys-next` because `libavutil` is not installed, so it could not
  be run for this record.
- The OS-restriction half is unproven: the SEC-002 Windows run in
  `tests/platform/windows-worker-confinement.md` did not probe nested media I/O
  (`ConfinementCheck::NestedMediaIo` is `NotRun`), so the worker confinement does
  not yet demonstrate denial of a nested open.

macOS and Linux are deferred by user decision.

`source_hash` of the receipt is the SHA-256 of this file; `binary_hash` and
`fixture_hash` are the SHA-256 of empty input because no binary or fixture ran.

## Procedure `QA106-EC030`

1. Name the host (Windows 11 build, session, GPU/driver) and the staged
   `video-ffmpeg`-only worker artifact hash.
2. Prepare synthetic, rights-cleared fixtures and record their SHA-256: an IVF
   whose bytes are a playlist/manifest (`#EXTM3U`, `ffconcat`, `[playlist]`, MPD
   with a `BaseURL`) naming (a) an `http://` URL, (b) a `file:///` path and (c) a
   sibling file outside the approved handle.
3. Run `cargo test -p ascii-media --features video-ffmpeg --test video_decode
   io_policy` and keep the log (`python scripts/evidence.py sanitize-log`).
4. Under the confined worker, attempt a nested open of an outside file and a
   loopback/URL fetch; verify the OS denies it (SEC-002 `NestedMediaIo` probe).
5. Pass only when both layers deny and no outside byte is read; record with
   `python scripts/evidence.py record` (level `native-manual`, `procedure_id`
   `QA106-EC030`). P0 file escape cannot be waived.
