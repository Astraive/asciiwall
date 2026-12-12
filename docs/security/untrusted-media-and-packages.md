# Untrusted parser and worker confinement

## Worker responsibilities

The media worker owns untrusted codec parsing and frame extraction. It receives approved handles or a tightly controlled immutable package root, not arbitrary command strings. It returns bounded frame metadata/buffers validated again by the consumer. A process boundary alone is not a sandbox.

Set limits on address space where supported, committed memory, CPU time, concurrent threads, decoded dimensions, frame rate, queue depth, output bytes, and wall-clock job duration. Track global aggregate usage across workers. Kill and replace a nonresponsive worker without terminating the controller.

## Platform restriction plan

Windows: the existing `ascii-media` video worker now requests a Windows AppContainer with no capabilities and is atomically assigned to a one-process Job Object with memory and kill-on-close limits. The launcher disables child-process creation, inherits no controller handles, and provisions its private bootstrap pipe with the package SID DACL in the local pipe namespace. Approved media bytes still enter through the existing immutable snapshot handle; existing codec I/O and parent-side output validation remain in force. AppContainer setup, private pipe ACL creation, and restricted process creation fail closed; there is no full-trust fallback.

This is an unverified restricted-launch implementation, not a sandbox proof or Windows support claim. The ignored Windows denial test checks read/write against a self-owned file, connection to a self-owned loopback listener, and creation of a self-owned child process. It must run on a clean, supported Windows host after staging the AppContainer-readable test executable and pinned FFmpeg runtime with `tools/ffmpeg/stage-test-runtime.ps1`; the staging ACEs grant only traversal on each runtime directory and read/execute to the named worker/runtime binaries (plus the optional test executable), without inheritance. No installer/runtime distribution support or native denial result is included.

This worker still uses the VID-001 launch-local contract; it does not consume SEC-001's unpublished session/lease contract from draft PR #423 and is not integrated into an application binary. AppContainer access depends on the tested Windows build and runtime-directory ACLs. The launcher creates the worker suspended, arms one-shot startup and lifetime termination timers, then resumes it; a Job Object also limits per-process user CPU time. The defaults are 10 seconds through the initialization acknowledgement, 60 seconds of awake worker lifetime, and 20 seconds of user CPU. Timers use Windows thread-pool callbacks and can be delayed by scheduling, exclude sleep, and are not hard kernel wall-clock guarantees. Synchronous source reads and process creation are not preempted; timer termination does not itself release the owner's ledger reservations, which remain until failure is observed or the decoder is dropped and reaped. Completion-port limit notifications are best effort; unobserved CPU exhaustion is not mislabeled. These mechanisms and their native tests remain unverified. Do not describe this worker as sandboxed until the denial test passes on the exact shipped tuple and the package/installer access rules are verified.

macOS: design a signed restricted helper with the minimum entitlements and explicit file access. Avoid broad home-directory permissions. Validate the actual sandbox/signing behavior instead of assuming a child process inherits the intended restrictions automatically.

Linux: investigate namespaces, seccomp, and filesystem restriction mechanisms available on the supported kernel/package combination. A Flatpak package and a custom worker sandbox solve different boundaries. [S46](../research/source-register.md#s46) Absence of a required isolation primitive must be visible, not silently called secure.

macOS and Linux remain design spikes with pass/fail tests. Windows has a restricted-launch slice but no completed or verified sandbox.

## FFmpeg restriction

FFmpeg supports protocols and nested input mechanisms. [S32](../research/source-register.md#s32) Use a minimal build/feature allowlist and approved custom I/O where practical. Reject playlist/demuxer formats that can reference external files unless a carefully validated package-relative resolver exists. Deny network at the OS level as well as application protocol policy.

Never pass user metadata through a shell to an FFmpeg executable. A bundled helper invoked with argument vectors still needs path/protocol/resource restrictions. Prefer pinned library integration inside the restricted worker where lifecycle and error handling can be controlled.

## Images and fonts

Check dimensions, row strides, pixel-format products, animation frame counts/durations, and allocation overflow. Limits must cover GIF/WebP animated compositing and disposal, not just the first frame. [S27](../research/source-register.md#s27) [S28](../research/source-register.md#s28) Reject unsupported color/HDR features with clear fallback rather than misreading memory layout.

Font parsing is untrusted too. Limit file size, glyph count, raster dimensions, and atlas growth. Reject custom repertoire entries with unsupported width/control behavior. Do not scan all system fonts during package import.

## Defense in depth

Validate outputs even from a worker: width/height/stride consistency, shared-memory extent, pixel format, generation, timestamp, and buffer ownership. A compromised or buggy worker must not make the host read beyond a buffer. Cap error text and never trust decoder-provided filenames.

Fuzz parsers and IPC validators, run sanitizer builds where applicable, and isolate test media. Keep unsafe code small with written invariants and review. A worker crash reports a media failure and preserves the last valid wallpaper where safe.
