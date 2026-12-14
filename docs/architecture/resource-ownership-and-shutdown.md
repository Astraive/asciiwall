# Resource ownership, concurrency, and shutdown

## Ownership model

The controller owns saved configuration, package installs, permission policy, assignments, and supervision. A native host owns its event loop, surface leases, GPU device resources, and scene runtime. A restricted media worker owns decoder state and approved input handles. The UI owns drafts and preview requests, not active native handles.
`ascii-runtime::AssignmentController` owns the active assignment resource and replaces it only after validation, asynchronous preparation, hidden attachment, and a successful host switch. Preparation jobs carry `ascii-core::Generation`; a superseded completion is dropped, including its owned resources. Failed precommit stages leave the previous active resource owned. Native surface attachment, detachment, and actual presentation remain host responsibilities.


Core frames use owned/shared backing buffers with explicit lifetime. A borrowed raster view cannot outlive its buffer. A submitted GPU draw keeps its atlas/textures alive until the relevant GPU work completes. A Rust reference count alone does not prove the GPU has finished using a native allocation.

## Bounded handoff

Use bounded control/data queues and a fixed shared-buffer pool. Each slot follows `Free -> Filling -> Published -> Consumed -> Released -> Free`. Before exposing bytes, the consumer validates descriptor generation and publication identity, dimensions, row stride, format, byte length, and mapped offset against the local pool and core raster contract. The process-local `RasterToAsciiConsumer` copies within a fixed, budgeted scratch bound under the pixel callback, then validates and converts with `ascii-convert` outside the pool lock. Stale frames are released rather than accumulated for catch-up; when the only slot is occupied by a queued frame, a valid prechecked replacement may reclaim that stale queued frame. A consumed slot cannot be reused until completion is acknowledged and its lease is released or dropped; a Rust reference count or dropped unacknowledged lease does not establish device completion. A live completion token owns a strong pool handle, but the slot itself does not pin the pool after token drop; the caller MUST retain the token until external work completes. If an unacknowledged token is dropped while other pool handles remain, the slot stays quarantined until generation invalidation; dropping the final pool handle releases the region and permits. Generation invalidation may reclaim old slots only after the old mapped region is unavailable to its transport/native owner.

The current `ascii-runtime` pool is process-local `Vec` storage. Separately, the Windows `ascii-ipc` [controller-to-host frame section adapter](process-model-and-ipc.md#sec-001-windows-implementation-boundary) owns the charged native section and private CPU snapshot, with authenticated publication release and disconnect invalidation. It does not replace `BoundedHandoff`, wire a production frame path, or implement GPU completion fences or untrusted decoder upload.

**COR-005 status (Windows and portable scope):** The Windows `asciiwall` image CLI is the production caller: it holds a decode permit around `decode_image`, submits the decoded raster through a one-slot `BoundedHandoff`, converts it with `RasterToAsciiConsumer`, and gives `WindowsHost` a separately charged host-owned copy. Native and GPU presentation therefore never reference a pool slot, and the source lease is acknowledged only after CPU conversion finishes. The Windows `ascii-ipc` section adapter is the native shared-memory owner: it checks generation and exact mapped extent before copying, reuses a slot only after an authenticated release, and keeps the section charge until the host process exits after disconnect or a crash. `cargo test -p ascii-runtime --test bounded_handoff` floods frames while Stop and revocation bypass a full control queue. It then crashes the producer mid-fill while one consumer lease is unacknowledged and another consumer has crashed, and checks fixed bounds, stale/tampered descriptor rejection, and slot reclamation only after acknowledgement or generation invalidation. Still not provided here: a scene-transition manager that calls `try_begin_transition`, and GPU fence integration for a future renderer that reads pool memory directly. Such a renderer MUST acknowledge `CompletionToken` only after its fence signals. Those belong to their owning renderer/scene tickets. macOS and Linux transports are deferred by user decision.

Control events and frame data use separate queues so a flood of frames cannot block Stop or permission revocation. Stop is delivered before the coalesced revocation signal, and both urgent flags remain independent of frame traffic. High-rate motion events coalesce; important state changes remain ordered. Avoid holding a settings mutex while waiting for a decoder or presenting a GPU surface.

## Thread rules

Native APIs have platform thread constraints, especially AppKit and shell-hosted render loops. [S52](../research/source-register.md#s52) [S56](../research/source-register.md#s56) Keep those owners explicit rather than moving every resource into a generic async task. CPU conversion uses a bounded worker pool; additional decoders/outputs share a global concurrency budget.

Prefer message passing between owners. Any shared mutable cache has a documented locking order and cannot call back into UI/native code while locked. Callback handlers enqueue small messages and return quickly.

In `ascii-runtime`, the `BoundedHandoff` operation lock is outermost. Queue locks are released before pool operations, and queue and pool locks are never held simultaneously. Generation invalidation takes per-slot output permits under the pool lock and drops them after unlocking; budget code never acquires pool locks. Urgent control flags are atomic; completion acknowledgements update slot ownership under the pool lock. Submission, public slot writes, raster consumption, pixel copies, and the process-local conversion consumer acquire shared CPU permits; conversion retains its permit outside the pool lock for the full `convert_density` call. A consumed slot holds its shared output permit after acknowledgement until the lease is released or dropped. Decoder owners must hold `ResourceBudget::try_acquire_decode` for their active jobs; this portable crate has no decode operation. `FrameLease::with_pixels` callbacks run under the pool lock and MUST be short CPU-only work; they MUST NOT call UI/native APIs, re-enter the pool, or wait for decode/presentation. Never hold a settings lock while waiting for decode or presentation. `ResourceBudget` shares CPU, decode, output, and CPU/GPU-memory permits across clones; a staged transition borrows the active old-scene permit and reserves only the additional candidate charge. Completing the transition releases the old charge once and returns a permit for the candidate; dropping the staged transition releases only the candidate charge and leaves the old permit active.

## Cancellation hierarchy

Application -> assignment -> source/decode job -> frame/conversion/export job. Cancelling a parent invalidates descendant generations and prevents new work. A job may finish a small noninterruptible native operation, but its output is discarded when stale. A hung worker is terminated by the supervisor after a documented timeout.

Permission revocation cancels observer work immediately and clears sensitive history; it does not wait for a visual transition. Stop has higher priority than cosmetic scene events.

**COR-006 status (Windows and portable scope):** `ascii-runtime::cancel` implements the hierarchy. A `CancelScope` wraps the `ascii-core::CancellationToken` that conversion and the Windows host already accept, and only the documented nesting is allowed (application -> assignment -> source -> frame/conversion/export job, with observers below the application or an assignment). `cancel` records the first reason, cancels the scope's token, and then cancels every live descendant before it returns. A cancelled scope refuses new children. `invalidate_children` advances the child `Generation` and cancels the previous generation while the parent stays live. Output is published only through `CancelScope::commit`, whose short closure runs inside the token's commit gate after every ancestor's cancellation and generation are checked. A noninterruptible operation can therefore finish, but its stale output is dropped as `CommitOutcome::Discarded`, and no descendant commits once `cancel` returns. `ObserverRegistry::revoke` cancels the observers for one permission and clears their bounded `SensitiveHistory` before it returns, without consulting any transition. Cancelling an observer's parent clears its history the same way. `PriorityInbox` delivers Stop, then revocation, then state, then cosmetic events. An accepted Stop discards queued cosmetic events and refuses new ones. `Supervisor` reports a worker for termination after 2 s without a heartbeat, or 500 ms after its cancellation was first observed (`SupervisorPolicy::DEFAULT`), and cancels its scope so late output is discarded. The host performs the actual process or thread termination.

## Shutdown sequence

Stop accepting commands; mark assignments stopping; cancel nonessential jobs; unsubscribe observers; request host detach on the appropriate native thread; drain or abandon bounded in-flight buffers safely; terminate unresponsive workers; persist already validated state; close IPC and controller resources.

Normal exit may run a short transition if healthy, but shutdown/lock/crash paths do not guarantee one. Do not block logout waiting for media export or GPU completion indefinitely. A host detects controller-channel loss and leaves the desktop in a safe state.

**COR-006 status (Windows and portable scope):** `ascii-runtime::shutdown::ShutdownSequence` runs the phases above in this order: `StopCommands`, `MarkStopping`, `CancelJobs`, `UnsubscribeObservers`, `DetachNative`, `DrainSlots`, `TerminateWorkers`, `PersistState`, `CloseIpc`. It then cancels the application root. Each waiting phase gets a deadline from `GracePeriods`, clamped to the total budget, so an earlier overrun cannot extend later phases. A `ShutdownHost` must return by each deadline and must run detach on each surface's native owner thread. The report records any overrun instead of hiding it. Controller loss skips persistence because the controller owns saved state.

| Phase budget | Normal | Logout | Controller lost |
|---|---|---|---|
| Job cancellation | 500 ms | 200 ms | 200 ms |
| Export finalization | 1000 ms | 0 (abandoned) | 0 (abandoned) |
| Native detach | 1000 ms | 500 ms | 500 ms |
| Slot drain | 250 ms | 100 ms | 100 ms |
| GPU completion | 500 ms | 100 ms | 100 ms |
| Worker termination | 500 ms | 200 ms | 200 ms |
| Persist validated state | 1000 ms | 500 ms | skipped |
| Total sequence / resource baseline | 5000 ms | 2000 ms | 1500 ms |

The Windows `asciiwall-desktop` app (`apps/asciiwall/src/shutdown.rs`) runs this sequence on its UI thread, which owns its surfaces. It uses the logout periods after `WM_ENDSESSION`. Shutdown cancels the assignment token shared by the renderer and `WindowsHost`, revokes the pointer observer, and detaches every surface through `WindowsHost::detach`, which enforces the owner thread. It then fails if any surface lease remains. Remaining limitation: Windows may end the process as soon as `WM_ENDSESSION` returns, so the desktop's logout sequence is best effort. It is bounded, but it is not guaranteed to finish. macOS and Linux hosts are deferred by user decision.

## Leak and race tests

Repeated Apply/Stop, font changes during transition, output hotplug, media-worker crash, device loss, cancelled export, and controller death must return resource counts to baseline within the defined grace period. Track owned native windows, threads, decoder instances, shared buffers, atlas pages, and file handles in diagnostic builds.

`ascii-runtime::shutdown::ResourceLedger` counts native windows, threads, decoders, shared buffers, atlas pages, and file handles through RAII `TrackedGuard`s. `ShutdownReport::returned_to_baseline` compares the counts with a captured baseline at the end of the bounded sequence. `cargo test -p ascii-runtime --test cancellation_shutdown` covers these cases with a fake monotonic clock:

- a cancelled export whose noninterruptible write finishes late;
- generation supersession;
- concurrent commits racing cancellation;
- pointer revocation during an in-flight transition;
- concurrent records racing revocation;
- Stop ordering over cosmetic events;
- hung and cancellation-ignoring workers;
- normal and logout shutdown with an export that never finishes and a GPU slot that never completes;
- an overrunning host;
- controller death during an output hotplug;
- a deliberate leak.

Memory budgeting counts simultaneous old/new scenes during transitions and both CPU/GPU copies. An LRU cache entry with an active lease cannot be freed until consumers release it, but cache ownership must not keep a stopped wallpaper alive forever.
