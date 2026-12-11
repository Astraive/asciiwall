# Processes, threads, and local IPC

## Production topology

The controller owns configuration, install transactions, the tray/menu UI, and child supervision. A host process owns native windows/surfaces on the required main thread and a GPU device for a compatible adapter/display group. Media workers own untrusted decoding. The CLI performs standalone conversion in its own process or sends a bounded control request to the controller.

Do not create one process per effect, nor automatically one decoder per monitor. Share an immutable decoded stream when source, playback epoch, and timing are identical; independent playback positions need independent decode state. Separate GPUs may require separate hosts. Resource budgets apply to the whole application, not only to each child.

## Thread ownership

Native event loops and AppKit objects stay on the required owning thread. Conversion runs in a bounded CPU pool; media I/O/decode runs outside the UI loop; the renderer only receives completed frames. Mouse and window callbacks copy minimal metadata into bounded queues and return. No expensive conversion, filesystem hashing, or blocking RPC occurs in an OS callback. [S04](../research/source-register.md#s04) [S52](../research/source-register.md#s52)

## Transport contract

Use Unix-domain sockets with restrictive directory/socket permissions and peer checks, or Windows named pipes restricted to the current user/session. Never open a TCP/HTTP control port. The endpoint is per interactive user and session; elevated and ordinary sessions must not accidentally share unrestricted control.

The canonical control envelope carries `protocol_version`, `session_id`, `request_id`, `generation`, `operation`, optional `expected_revision`, and `payload`, matching the [CLI IPC contract](../cli/automation-and-ipc.md). A four-byte unsigned little-endian transport prefix carries the JSON body length; `payload_length` is not a second independently trusted JSON field. Reject a length over 1 MiB before allocating the body. Generation zero denotes controller-wide commands; assignment-scoped messages carry the applicable generation.

The session ID is issued by the authenticated handshake and is not proof of identity by itself. JSON is acceptable for bounded control messages; large image buffers use a bounded shared-memory pool or explicit chunked transfer, not base64 JSON.

Frame descriptors carry slot id, generation, dimensions, stride, format, byte length, media timestamp, and ownership state. The receiver validates multiplication/offset bounds against the mapped region. A producer cannot reuse a slot until release is acknowledged. A crash invalidates the connection generation and all outstanding descriptors.

The current `ascii-runtime` implementation is a process-local `Vec`-backed model. It includes a bounded raster-to-ASCII consumer that copies into charged reusable scratch and calls the real `ascii-convert` implementation outside the pool lock. It does not implement OS shared memory, named pipes, a production transport owner, producer-disconnect/crash recovery, or native/GPU completion evidence; platform adapters and production lifecycle owners remain required.

## Reliability

Commands are acknowledged with accepted/rejected status and a request id. Long operations produce progress and an explicit final result. Applying the same idempotency key twice must not install two copies or create two wallpaper hosts. A newly launched CLI cannot make a stale controller process appear current merely because an old socket file exists.

Host restart uses exponential backoff and a circuit breaker, for example at most three automatic retries in five minutes. Crash loops disable the failing assignment while preserving other displays. These numbers are policy defaults, not measured reliability thresholds.

## Security boundary

Process isolation improves crash containment, but an unrestricted child still inherits user privileges. Production worker confinement must restrict handles, filesystem roots, network access, and resource use using each OS's available facilities. A portable fallback without equivalent confinement must be labeled reduced isolation and may disable untrusted community video import until reviewed.

## SEC-001 Windows implementation boundary

`ascii-ipc` binds a local-only `\\.\pipe\…` name derived from the primary token's user SID, logon SID, terminal session, integrity label, and elevation state. A protected DACL allows only the logon SID to open the client data path; it does not grant clients the `FILE_CREATE_PIPE_INSTANCE` right. The server owns a non-inheritable first/sole pipe instance across clients. It neither adopts a preexisting endpoint nor recovers one by killing a recorded PID. The client must receive a trusted query/synchronize process handle from its launcher: it checks the pipe's kernel server PID/session against that live process and checks its primary token before writing a hello. In particular, the pipe name, PID in an untrusted discovery record, and issued session ID are not credentials.

For an incoming Windows message, the I/O owner reads only the four-byte prefix first, checks the upper bound, and obtains the kernel-reported client PID and terminal session. A handle pins the actual client process, whose primary token must match the controller's principal. Per message, `ImpersonateNamedPipeClient` and a query-only thread token verify the actual writer's security context, including user/logon SID, integrity and elevation. The client requests identification-only SQOS. An unqueryable or mismatched token, an AppContainer/restricted token, or session zero cannot establish a session. The I/O thread never invokes app code while impersonating and aborts if it cannot revert. Only then is the bounded body allocated, decoded and checked. One Windows message carries one prefixed request; the authenticated client can read replies as a byte stream.

The I/O owner cancels a locally pending overlapped operation at its deadline and drains completion before dropping the buffer, event or pipe. Accept and each framed I/O have a five-second bound, and one connection can submit up to 32 envelopes. Requests without a valid envelope/ID close the connection. A well-formed request gets an accepted or rejected acknowledgement; an accepted operation can emit up to 16 increasing progress percentages and produces one terminal outcome. The journal keeps at most 256 encoded final outcomes (16 KiB body maximum apiece) for 60 seconds within one controller principal, including across reconnect. An exact duplicate replays the stored result with a replay acknowledgement and no new execution or progress; a different operation/scope/payload with the same ID is rejected. The window is neither durable storage nor permission to retry automatically after controller death. The controller must authorize each recognized operation, validate its payload and resolve revisions/generations; any separate state owner rechecks these preconditions before committing.

`FrameSlots` consumes the existing `ascii-runtime` descriptor/state and `ascii-core` raster validator. Pool identity and generation are supplied by the trusted region owner. The validator checks exact slot offset, checked byte extent, the permitted media timestamp window, dimensions, stride, color/format, and publication identity before returning an immutable view. Only an acknowledged release allows reuse; disconnect invalidation is permanent. No parcel of raw Windows handles or native section mapping is exposed by this change. A future owner must transfer only the intended section capability to the authenticated endpoint, retain and close its local handles, validate actual view bounds, and revoke the connection before retiring that mapping. Never form a Rust reference into storage another process can mutate; a receiver-owned snapshot or another sound access discipline is required. GPU use must be complete before acknowledgment.

`OwnedHost` atomically places the trusted first-party executable in a private Windows job at process creation, avoiding a gap between launch and job assignment. The non-inherited job handle remains with the controller; launch thread handles close immediately and the original process handle is retained for waiting. The kernel terminates that process tree when the last job handle closes, even on controller termination. The proposed per-assignment retry policy is 250 ms, 500 ms, then 1 s, with at most three attempts in a rolling five-minute window; exhaustion disables only that assignment. Job termination is not a promise of undoing external/static wallpaper changes.

Pipe I/O, job supervision and app/native presentation have separate owners. UI and native HWND callbacks must enqueue bounded metadata only, never wait for the pipe, conversion, child termination, or renderer. No desktop controller executable, trusted CLI discovery/launcher, verified Windows surface owner, or shared-section transfer exists on the integration base. A Windows process-tree fixture does not demonstrate removal of actual attached wallpaper surfaces; Unix transport and cross-user/elevation/native surface acceptance remain outside the evidence of these focused fixtures. The original design references remain unchanged.
