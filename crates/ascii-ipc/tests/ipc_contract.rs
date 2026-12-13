use std::time::{Duration, Instant};

use ascii_core::{
    AlphaMode, AssignmentId, Budget, CancellationToken, ColorDescription, PixelFormat,
    RasterOrientation,
};
use ascii_ipc::{
    Envelope, Error, FrameError, FrameSlots, FrameTimestampRange, MAX_CONTROL_BYTES,
    MAX_JSON_DEPTH, RestartDecision, RestartPolicy, checked_body_len, decode_body, encode_frame,
};
use ascii_runtime::FrameDescriptor;
use serde_json::{Value, json};

#[test]
fn length_and_json_depth_are_bounded() {
    assert_eq!(
        checked_body_len((MAX_CONTROL_BYTES as u32).to_le_bytes()).unwrap(),
        MAX_CONTROL_BYTES
    );
    assert!(matches!(
        checked_body_len((MAX_CONTROL_BYTES as u32 + 1).to_le_bytes()),
        Err(Error::MessageTooLarge)
    ));
    assert!(matches!(checked_body_len([0; 4]), Err(Error::InvalidFrame)));
    let mut frame = Vec::new();
    let longest = "a".repeat(MAX_CONTROL_BYTES - 2);
    encode_frame(&longest, &mut frame).unwrap();
    assert_eq!(frame.len(), MAX_CONTROL_BYTES + 4);
    assert_eq!(decode_body::<String>(&frame[4..]).unwrap(), longest);
    assert!(encode_frame(&(longest + "a"), &mut frame).is_err());

    let nested = format!(
        "{}0{}",
        "[".repeat(MAX_JSON_DEPTH),
        "]".repeat(MAX_JSON_DEPTH)
    );
    decode_body::<Value>(nested.as_bytes()).unwrap();
    assert!(matches!(
        decode_body::<Value>(format!("[{nested}]").as_bytes()),
        Err(Error::Nesting)
    ));
    let text = json!("[[]{{{\"\\");
    encode_frame(&text, &mut frame).unwrap();
    assert_eq!(decode_body::<Value>(&frame[4..]).unwrap(), text);
}

#[test]
fn envelope_rejects_duplicate_fields_and_second_length() {
    let good = br#"{"protocol_version":4,"session_id":"test","request_id":"one","generation":0,"operation":"wallpaper.status","payload":null}"#;
    decode_body::<Envelope>(good).unwrap();
    let prefix = std::str::from_utf8(&good[..good.len() - 1]).unwrap();
    for field in [",\"generation\":1}", ",\"payload_length\":1}"] {
        assert!(decode_body::<Envelope>(format!("{prefix}{field}").as_bytes()).is_err());
    }
}

#[test]
fn revision_conflict_has_a_stable_safe_wire_value() {
    use ascii_ipc::{Acknowledgement, Rejection, Response};

    let response = Response::Ack {
        request_id: "request-1".into(),
        acknowledgement: Acknowledgement::Rejected {
            reason: Rejection::RevisionConflict {
                current_revision: 52,
            },
        },
    };
    let mut frame = Vec::new();
    encode_frame(&response, &mut frame).unwrap();
    assert_eq!(
        decode_body::<Value>(&frame[4..]).unwrap(),
        json!({
            "event": "ack",
            "request_id": "request-1",
            "acknowledgement": {
                "status": "rejected",
                "reason": { "code": "revision_conflict", "current_revision": 52 }
            }
        })
    );
    assert_eq!(decode_body::<Response>(&frame[4..]).unwrap(), response);
}

fn descriptor() -> FrameDescriptor {
    FrameDescriptor {
        slot_id: 1,
        pool_identity: 18,
        generation: 7,
        width: 2,
        height: 2,
        row_stride: 8,
        format: PixelFormat::rgb8(),
        color: ColorDescription::srgb(AlphaMode::Opaque),
        orientation: RasterOrientation::TopDown,
        byte_length: 14,
        mapped_offset: 32,
        media_timestamp_ns: 15,
        publication_id: 1,
    }
}

fn frame_slots() -> FrameSlots {
    FrameSlots::new(
        18,
        7,
        2,
        32,
        64,
        FrameTimestampRange {
            first_ns: 10,
            last_ns: 40,
        },
    )
    .unwrap()
}

#[test]
fn slot_extent_timestamp_and_publication_are_checked() {
    let mut slots = frame_slots();
    let frame = descriptor();
    for (invalid, expected) in [
        (
            FrameDescriptor {
                slot_id: 2,
                ..frame
            },
            "slot",
        ),
        (
            FrameDescriptor {
                generation: 6,
                ..frame
            },
            "owner",
        ),
        (
            FrameDescriptor {
                pool_identity: 17,
                ..frame
            },
            "owner",
        ),
        (
            FrameDescriptor {
                mapped_offset: u64::MAX,
                ..frame
            },
            "extent",
        ),
        (
            FrameDescriptor {
                byte_length: u64::MAX,
                ..frame
            },
            "extent",
        ),
        (
            FrameDescriptor {
                media_timestamp_ns: 9,
                ..frame
            },
            "timestamp",
        ),
    ] {
        let actual = match slots.publish(invalid).unwrap_err() {
            FrameError::InvalidSlot => "slot",
            FrameError::StaleOwner => "owner",
            FrameError::InvalidExtent => "extent",
            FrameError::InvalidTimestamp => "timestamp",
            error => panic!("unexpected error: {error:?}"),
        };
        assert_eq!(actual, expected);
    }
    let budget = Budget::new(64, 64, 64);
    let cancel = CancellationToken::new();
    let bytes = [0; 64];
    for malformed in [
        FrameDescriptor { height: 0, ..frame },
        FrameDescriptor {
            row_stride: 2,
            ..frame
        },
        FrameDescriptor {
            format: PixelFormat::rgba8(),
            ..frame
        },
    ] {
        let mut bad = frame_slots();
        bad.publish(malformed).unwrap();
        assert!(matches!(
            bad.consume(&malformed, &bytes, &budget, &cancel),
            Err(FrameError::Raster(_))
        ));
    }
    slots.publish(frame).unwrap();
    assert!(matches!(
        slots.consume(&frame, &bytes[..40], &budget, &cancel),
        Err(FrameError::InvalidExtent)
    ));
    let view = slots.consume(&frame, &bytes, &budget, &cancel).unwrap();
    assert_eq!(view.view().pixels(), &[0; 14]);
    let next = FrameDescriptor {
        publication_id: 2,
        ..frame
    };
    assert!(matches!(
        slots.acknowledge_release(&frame),
        Err(FrameError::InvalidState)
    ));
    slots.release(&frame).unwrap();
    assert!(matches!(slots.publish(next), Err(FrameError::InvalidState)));
    slots.acknowledge_release(&frame).unwrap();
    assert!(matches!(
        slots.publish(frame),
        Err(FrameError::InvalidState)
    ));
    slots.publish(next).unwrap();
    assert!(matches!(
        slots.consume(&frame, &bytes, &budget, &cancel),
        Err(FrameError::InvalidState)
    ));
    slots.disconnect();
    assert!(matches!(
        slots.consume(&next, &bytes, &budget, &cancel),
        Err(FrameError::Disconnected)
    ));
}

#[test]
fn three_retries_are_default_and_only_the_failing_assignment_is_disabled() {
    let mut first = RestartPolicy::new(AssignmentId::new([1; 16]).unwrap());
    let mut other = RestartPolicy::new(AssignmentId::new([2; 16]).unwrap());
    let start = Instant::now();
    let mut now = start;
    for millis in [250, 500, 1_000] {
        let due = now + Duration::from_millis(millis);
        assert_eq!(first.failed(now), RestartDecision::RetryAt(due));
        assert_eq!(
            first.failed(now + Duration::from_millis(1)),
            RestartDecision::RetryAt(due)
        );
        assert!(!first.take_retry(now));
        assert!(first.take_retry(due));
        assert!(!first.take_retry(due));
        now = due;
    }
    assert_eq!(first.failed(now), RestartDecision::Disabled);
    assert!(!first.take_retry(now + Duration::from_secs(300)));
    assert_eq!(
        other.failed(now),
        RestartDecision::RetryAt(now + Duration::from_millis(250))
    );

    let mut recovered = RestartPolicy::new(first.assignment());
    recovered.failed(start);
    assert!(recovered.take_retry(start + Duration::from_millis(250)));
    let later = start + Duration::from_secs(301);
    assert_eq!(
        recovered.failed(later),
        RestartDecision::RetryAt(later + Duration::from_millis(250))
    );
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader, Write, stdout};
    use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
    use std::{sync::mpsc, thread};

    use ascii_ipc::{
        AuthorizedScope, Client, ControllerPipe, ControllerRendezvous, Failure, Handler,
        JobContext, Operation, Outcome, OwnedHost, PeerIdentity, Rejection,
    };
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, GetExitCodeProcess, GetProcessId, OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
    };

    fn process(id: u32) -> OwnedHandle {
        // SAFETY: The query/synchronize handle is created afresh and is owned by the caller.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, id) };
        assert!(!raw.is_null(), "{}", std::io::Error::last_os_error());
        // SAFETY: OpenProcess returned a unique handle to close.
        unsafe { OwnedHandle::from_raw_handle(raw) }
    }

    struct Counter<'a> {
        executions: AtomicU32,
        revoked: &'a AtomicBool,
    }

    impl Handler for Counter<'_> {
        fn authorize(
            &self,
            peer: &PeerIdentity,
            operation: Operation,
            payload: &Value,
        ) -> Result<(), Rejection> {
            // SAFETY: The borrowed handle pins the actual peer process for this call.
            let pid = unsafe { GetProcessId(peer.as_handle().as_raw_handle()) };
            if pid != std::process::id()
                || operation != Operation::WallpaperStop
                || self.revoked.load(Ordering::Acquire)
            {
                return Err(Rejection::Unauthorized);
            }
            if payload.get("display_id").and_then(Value::as_str).is_none() {
                return Err(Rejection::InvalidPayload);
            }
            Ok(())
        }

        fn resolve_scope(
            &self,
            operation: Operation,
            _: &Value,
        ) -> Result<AuthorizedScope, Rejection> {
            assert_eq!(operation, Operation::WallpaperStop);
            if self.executions.load(Ordering::Acquire) != 0 {
                return Err(Rejection::StaleGeneration);
            }
            Ok(AuthorizedScope {
                generation: 12,
                revision: Some(5),
            })
        }

        fn execute(&self, operation: Operation, _: &Envelope, job: &JobContext) -> Outcome {
            assert_eq!(operation, Operation::WallpaperStop);
            for percent in 0..100 {
                job.report_progress(percent).unwrap();
            }
            assert!(matches!(
                job.report_progress(99),
                Err(Error::InvalidProgress)
            ));
            assert!(matches!(
                job.report_progress(100),
                Err(Error::InvalidProgress)
            ));
            job.begin_commit().unwrap();
            let executions = self.executions.fetch_add(1, Ordering::AcqRel) + 1;
            Outcome::Succeeded {
                revision: Some(6),
                result: json!(executions),
            }
        }
    }

    #[test]
    fn real_pipe_authenticates_rejects_and_deduplicates_across_reconnect() {
        let namespace = format!("ascii-ipc-fixture-{}", std::process::id());
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        assert!(ControllerPipe::bind(&namespace).is_err());
        let rendezvous = controller.rendezvous().unwrap();
        let (disconnected, reconnect) = mpsc::sync_channel(1);
        let revoked = AtomicBool::new(false);
        thread::scope(|scope| {
            let revocation_policy = &revoked;
            let server = scope.spawn(move || {
                let handler = Counter {
                    executions: AtomicU32::new(0),
                    revoked: revocation_policy,
                };
                {
                    let mut conn = controller.accept().unwrap();
                    for _ in 0..6 {
                        conn.serve_next(&handler).unwrap();
                    }
                    assert!(conn.serve_next(&handler).is_err());
                }
                disconnected.send(()).unwrap();
                {
                    let mut conn = controller.accept().unwrap();
                    for _ in 0..4 {
                        conn.serve_next(&handler).unwrap();
                    }
                    assert!(conn.serve_next(&handler).is_err());
                }
                handler.executions.load(Ordering::Acquire)
            });
            let mut client = Client::connect(&rendezvous).unwrap();
            let mut request = client.session().request(
                "request-1".into(),
                12,
                Operation::WallpaperStop,
                Some(5),
                json!({"display_id":"synthetic"}),
            );
            request.protocol_version += 1;
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::Version)
            );
            request.protocol_version -= 1;
            request.session_id = "fake".into();
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::Session)
            );
            request.session_id = client.session().id().into();
            request.generation = 11;
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::StaleGeneration)
            );
            request.generation = 12;
            request.operation = "exec.shell".into();
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::Unauthorized)
            );
            request.operation = Operation::WallpaperStop.name().into();
            request.expected_revision = Some(4);
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::RevisionConflict {
                    current_revision: 5
                })
            );
            request.expected_revision = Some(5);
            let mut progress = Vec::new();
            let first = client
                .execute(&request, |percent| progress.push(percent))
                .unwrap()
                .unwrap();
            assert_eq!(progress.last().copied(), Some(99));
            assert!(progress.windows(2).all(|pair| pair[0] < pair[1]));
            drop(client);
            reconnect.recv_timeout(Duration::from_secs(4)).unwrap();
            let mut client = Client::connect(&rendezvous).unwrap();
            assert_ne!(request.session_id, client.session().id());
            request.session_id = client.session().id().into();
            revoked.store(true, Ordering::Release);
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::Unauthorized)
            );
            revoked.store(false, Ordering::Release);
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Ok(first)
            );
            // The applied Stop retired this assignment. Only the identical authorized request
            // can replay; a changed payload or new ID must not execute via the replay path.
            request.payload = json!({"display_id":"other"});
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::IdempotencyConflict)
            );
            request.request_id = "request-2".into();
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Err(Rejection::StaleGeneration)
            );
            drop(client);
            assert_eq!(server.join().unwrap(), 1);
        });
    }

    #[derive(Default)]
    struct LongJob {
        executions: AtomicU32,
        received: AtomicU8,
        cleaned: AtomicBool,
    }

    impl Handler for LongJob {
        fn authorize(
            &self,
            _: &PeerIdentity,
            operation: Operation,
            _: &Value,
        ) -> Result<(), Rejection> {
            match operation {
                Operation::PackageImport | Operation::JobCancel => Ok(()),
                _ => Err(Rejection::Unauthorized),
            }
        }

        fn resolve_scope(
            &self,
            operation: Operation,
            _: &Value,
        ) -> Result<AuthorizedScope, Rejection> {
            assert_eq!(operation, Operation::PackageImport);
            Ok(AuthorizedScope {
                generation: 0,
                revision: Some(1),
            })
        }

        fn execute(&self, operation: Operation, _: &Envelope, job: &JobContext) -> Outcome {
            assert_eq!(operation, Operation::PackageImport);
            self.executions.fetch_add(1, Ordering::AcqRel);
            // Allow each progress point to be observed before publishing the next one. Then
            // go silent until cancellation or disconnect. The fixture always has a finite exit.
            let limit = Instant::now() + Duration::from_secs(15);
            let mut sent = 0;
            loop {
                if let Err(reason) = job.checkpoint() {
                    assert_eq!(job.begin_commit(), Err(reason));
                    self.cleaned.store(true, Ordering::Release);
                    return Outcome::Failed { reason };
                }
                if sent < 20 && self.received.load(Ordering::Acquire) == sent {
                    job.report_progress(sent).unwrap();
                    sent += 1;
                }
                if Instant::now() >= limit {
                    return Outcome::Failed {
                        reason: Failure::OperationFailed,
                    };
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn quiet_job_remains_cancellable_after_a_full_io_timeout_and_replays_once() {
        let namespace = format!("ascii-ipc-long-{}", std::process::id());
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let rendezvous = controller.rendezvous().unwrap();
        let job = LongJob::default();
        let signal = CancellationToken::new();
        let (quiet, wait_quiet) = mpsc::sync_channel(1);
        let (disconnected, reconnect) = mpsc::sync_channel(1);
        thread::scope(|scope| {
            let handler = &job;
            let server = scope.spawn(move || {
                {
                    let mut conn = controller.accept().unwrap();
                    conn.serve_next(handler).unwrap(); // original and its in-flight cancel
                    conn.serve_next(handler).unwrap(); // exact cancel replay
                    assert!(conn.serve_next(handler).is_err());
                }
                disconnected.send(()).unwrap();
                let mut conn = controller.accept().unwrap();
                conn.serve_next(handler).unwrap(); // original replay
                assert!(conn.serve_next(handler).is_err());
            });
            let mut client = Client::connect(&rendezvous).unwrap();
            let cancellation = &signal;
            let requester = scope.spawn(move || {
                wait_quiet.recv_timeout(Duration::from_secs(4)).unwrap();
                // The worker and client are synchronised at a known quiet point. This is
                // intentionally longer than the five-second deadline for an individual frame.
                thread::sleep(Duration::from_millis(5_200));
                cancellation.cancel();
            });
            let mut request = client.session().request(
                "long".into(),
                0,
                Operation::PackageImport,
                Some(1),
                Value::Null,
            );
            let outcome = client
                .execute_cancellable(&request, "cancel-long", &signal, |percent| {
                    assert_eq!(percent, job.received.fetch_add(1, Ordering::AcqRel));
                    if percent == 19 {
                        quiet.send(()).unwrap();
                    }
                })
                .unwrap()
                .unwrap();
            requester.join().unwrap();
            assert_eq!(
                outcome,
                Outcome::Failed {
                    reason: Failure::Cancelled
                }
            );
            assert!(job.cleaned.load(Ordering::Acquire));
            let receipt = client.session().request(
                "cancel-long".into(),
                0,
                Operation::JobCancel,
                None,
                json!({"request_id":"long"}),
            );
            assert_eq!(
                client.execute(&receipt, |_| unreachable!()).unwrap(),
                Ok(Outcome::Succeeded {
                    revision: None,
                    result: Value::Null
                }),
            );
            drop(client);
            reconnect.recv_timeout(Duration::from_secs(4)).unwrap();
            let mut client = Client::connect(&rendezvous).unwrap();
            request.session_id = client.session().id().into();
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Ok(outcome)
            );
            drop(client);
            server.join().unwrap();
            assert_eq!(job.executions.load(Ordering::Acquire), 1);
        });
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CancellationMode {
        BlockUntilCancelled,
        DenyCancel,
        CommitBeforeCancel,
    }

    struct CancellationGate {
        mode: CancellationMode,
        started: mpsc::SyncSender<()>,
        cancel_seen: mpsc::SyncSender<()>,
        cancel_notified: AtomicBool,
        release: std::sync::Mutex<mpsc::Receiver<()>>,
        _release_guard: mpsc::SyncSender<()>,
        executions: AtomicU32,
        cleaned: AtomicBool,
    }

    impl Handler for CancellationGate {
        fn authorize(
            &self,
            _: &PeerIdentity,
            operation: Operation,
            _: &Value,
        ) -> Result<(), Rejection> {
            match operation {
                Operation::PackageImport => Ok(()),
                Operation::JobCancel => {
                    if !self.cancel_notified.swap(true, Ordering::AcqRel) {
                        self.cancel_seen.send(()).unwrap();
                    }
                    if self.mode == CancellationMode::DenyCancel {
                        Err(Rejection::Unauthorized)
                    } else {
                        Ok(())
                    }
                }
                _ => Err(Rejection::Unauthorized),
            }
        }

        fn resolve_scope(
            &self,
            operation: Operation,
            _: &Value,
        ) -> Result<AuthorizedScope, Rejection> {
            assert_eq!(operation, Operation::PackageImport);
            Ok(AuthorizedScope {
                generation: 0,
                revision: Some(1),
            })
        }

        fn execute(&self, operation: Operation, _: &Envelope, job: &JobContext) -> Outcome {
            assert_eq!(operation, Operation::PackageImport);
            self.executions.fetch_add(1, Ordering::AcqRel);
            if self.mode == CancellationMode::CommitBeforeCancel {
                job.begin_commit().unwrap();
            }
            self.started.send(()).unwrap();

            if self.mode == CancellationMode::BlockUntilCancelled {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    match self
                        .release
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_millis(10))
                    {
                        Ok(()) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Err(reason) = job.checkpoint() {
                                self.cleaned.store(true, Ordering::Release);
                                return Outcome::Failed { reason };
                            }
                            if Instant::now() >= deadline {
                                return Outcome::Failed {
                                    reason: Failure::OperationFailed,
                                };
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Outcome::Failed {
                                reason: Failure::OperationFailed,
                            };
                        }
                    }
                }
            } else if !matches!(
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5)),
                Ok(())
            ) {
                return Outcome::Failed {
                    reason: Failure::OperationFailed,
                };
            }

            if self.mode != CancellationMode::CommitBeforeCancel {
                job.begin_commit().unwrap();
            }
            Outcome::Succeeded {
                revision: Some(2),
                result: json!(1),
            }
        }
    }

    fn exercise_cancellation_race(mode: CancellationMode) {
        let label = match mode {
            CancellationMode::BlockUntilCancelled => "blocked",
            CancellationMode::DenyCancel => "denied",
            CancellationMode::CommitBeforeCancel => "committed",
        };
        let namespace = format!("ascii-ipc-cancel-{label}-{}", std::process::id());
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let rendezvous = controller.rendezvous().unwrap();
        let (started, wait_started) = mpsc::sync_channel(1);
        let (cancel_seen, wait_cancel) = mpsc::sync_channel(2);
        let (release, wait_release) = mpsc::sync_channel(1);
        let job = CancellationGate {
            mode,
            started,
            cancel_seen,
            cancel_notified: AtomicBool::new(false),
            _release_guard: release.clone(),
            release: std::sync::Mutex::new(wait_release),
            executions: AtomicU32::new(0),
            cleaned: AtomicBool::new(false),
        };
        let replays_cancel = mode == CancellationMode::BlockUntilCancelled;

        let signal = CancellationToken::new();
        thread::scope(|scope| {
            let handler = &job;
            let server = scope.spawn(move || {
                let mut connection = controller.accept().unwrap();
                connection.serve_next(handler).unwrap();
                if replays_cancel {
                    connection.serve_next(handler).unwrap();
                }
                // Keep the pipe connected until the client consumes its last final outcome.
                assert!(connection.serve_next(handler).is_err());
            });
            let mut client = Client::connect(&rendezvous).unwrap();
            let signal_ref = &signal;
            let trigger = scope.spawn(move || {
                wait_started.recv_timeout(Duration::from_secs(5)).unwrap();
                signal_ref.cancel();
                wait_cancel.recv_timeout(Duration::from_secs(5)).unwrap();
                if mode != CancellationMode::BlockUntilCancelled {
                    release.send(()).unwrap();
                }
            });

            let request = client.session().request(
                "gate-job".into(),
                0,
                Operation::PackageImport,
                Some(1),
                Value::Null,
            );
            let outcome = client
                .execute_cancellable(&request, "gate-cancel", &signal, |_| {})
                .unwrap()
                .unwrap();
            let expected = if mode == CancellationMode::BlockUntilCancelled {
                Outcome::Failed {
                    reason: Failure::Cancelled,
                }
            } else {
                Outcome::Succeeded {
                    revision: Some(2),
                    result: json!(1),
                }
            };
            assert_eq!(outcome, expected);
            trigger.join().unwrap();

            if replays_cancel {
                let cancellation = client.session().request(
                    "gate-cancel".into(),
                    0,
                    Operation::JobCancel,
                    None,
                    json!({"request_id":"gate-job"}),
                );
                assert_eq!(
                    client.execute(&cancellation, |_| {}).unwrap(),
                    Ok(Outcome::Succeeded {
                        revision: None,
                        result: Value::Null
                    }),
                );
            }
            drop(client);
            server.join().unwrap();
        });

        assert_eq!(job.executions.load(Ordering::Acquire), 1);
        assert_eq!(
            job.cleaned.load(Ordering::Acquire),
            mode == CancellationMode::BlockUntilCancelled
        );
    }

    #[test]
    fn authenticated_cancel_is_serviced_during_a_blocked_operation_and_loses_cleanly_to_policy_or_commit()
     {
        exercise_cancellation_race(CancellationMode::BlockUntilCancelled);
        exercise_cancellation_race(CancellationMode::DenyCancel);
        exercise_cancellation_race(CancellationMode::CommitBeforeCancel);
    }

    #[test]
    fn disconnect_stops_staging_and_journals_the_terminal_outcome_before_reconnect() {
        let namespace = format!("ascii-ipc-job-drop-{}", std::process::id());
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let rendezvous = controller.rendezvous().unwrap();
        let job = LongJob::default();
        let (disconnected, reconnect) = mpsc::sync_channel(1);
        thread::scope(|scope| {
            let handler = &job;
            let server = scope.spawn(move || {
                {
                    let mut conn = controller.accept().unwrap();
                    assert!(conn.serve_next(handler).is_err());
                    assert!(handler.cleaned.load(Ordering::Acquire));
                }
                disconnected.send(()).unwrap();
                let mut conn = controller.accept().unwrap();
                conn.serve_next(handler).unwrap();
                assert!(conn.serve_next(handler).is_err());
            });
            let mut client = Client::connect(&rendezvous).unwrap();
            let mut request = client.session().request(
                "disconnect".into(),
                0,
                Operation::PackageImport,
                Some(1),
                Value::Null,
            );
            let delivered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                client.execute(&request, |_| std::panic::resume_unwind(Box::new(())))
            }));
            assert!(delivered.is_err()); // dropping the exchange closes the pipe, without freeing the Client
            reconnect.recv_timeout(Duration::from_secs(4)).unwrap();
            let mut client = Client::connect(&rendezvous).unwrap();
            request.session_id = client.session().id().into();
            assert_eq!(
                client.execute(&request, |_| unreachable!()).unwrap(),
                Ok(Outcome::Failed {
                    reason: Failure::Disconnected
                }),
            );
            drop(client);
            server.join().unwrap();
            assert_eq!(job.executions.load(Ordering::Acquire), 1);
        });
    }

    struct PublishResult {
        revision: AtomicU32,
        executions: AtomicU32,
    }

    impl Handler for PublishResult {
        fn authorize(
            &self,
            _: &PeerIdentity,
            operation: Operation,
            payload: &Value,
        ) -> Result<(), Rejection> {
            match operation {
                Operation::PackageImport
                    if matches!(
                        payload.as_str(),
                        Some("large" | "nested" | "before" | "after")
                    ) =>
                {
                    Ok(())
                }
                Operation::WallpaperStatus if payload.is_null() => Ok(()),
                _ => Err(Rejection::Unauthorized),
            }
        }

        fn resolve_scope(
            &self,
            operation: Operation,
            _: &Value,
        ) -> Result<AuthorizedScope, Rejection> {
            let revision = (operation == Operation::PackageImport)
                .then(|| u64::from(self.revision.load(Ordering::Acquire)));
            Ok(AuthorizedScope {
                generation: 0,
                revision,
            })
        }

        fn execute(&self, operation: Operation, envelope: &Envelope, job: &JobContext) -> Outcome {
            if operation == Operation::WallpaperStatus {
                let revision = u64::from(self.revision.load(Ordering::Acquire));
                return Outcome::Succeeded {
                    revision: Some(revision),
                    result: Value::Null,
                };
            }
            self.executions.fetch_add(1, Ordering::AcqRel);
            let mode = envelope.payload.as_str().unwrap();
            if mode == "before" {
                std::panic::resume_unwind(Box::new(()));
            }
            assert_eq!(
                envelope.expected_revision,
                Some(u64::from(self.revision.load(Ordering::Acquire)))
            );
            job.begin_commit().unwrap();
            let revision = u64::from(self.revision.fetch_add(1, Ordering::AcqRel)) + 1;
            let result = match mode {
                "after" => std::panic::resume_unwind(Box::new(())),
                "large" => Value::String("x".repeat(16 << 10)),
                "nested" => {
                    (0..MAX_JSON_DEPTH).fold(Value::Null, |value, _| Value::Array(vec![value]))
                }
                _ => unreachable!(),
            };
            Outcome::Succeeded {
                revision: Some(revision),
                result,
            }
        }
    }

    #[test]
    fn publication_outcomes_preserve_revision_or_require_recovery_and_replay_without_rerun() {
        let namespace = format!("ascii-ipc-publish-final-{}", std::process::id());
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let rendezvous = controller.rendezvous().unwrap();
        let handler = PublishResult {
            revision: AtomicU32::new(1),
            executions: AtomicU32::new(0),
        };
        let (disconnected, reconnect) = mpsc::sync_channel(1);
        thread::scope(|scope| {
            let policy = &handler;
            let server = scope.spawn(move || {
                for connection in 0..2 {
                    {
                        let mut conn = controller.accept().unwrap();
                        for _ in 0..5 {
                            conn.serve_next(policy).unwrap();
                        }
                        assert!(conn.serve_next(policy).is_err());
                    }
                    if connection == 0 {
                        disconnected.send(()).unwrap();
                    }
                }
            });
            let mut client = Client::connect(&rendezvous).unwrap();
            let cases = [
                (
                    "large",
                    1,
                    Outcome::SucceededWithoutResult { revision: Some(2) },
                ),
                (
                    "nested",
                    2,
                    Outcome::SucceededWithoutResult { revision: Some(3) },
                ),
                (
                    "before",
                    3,
                    Outcome::Failed {
                        reason: Failure::OperationFailed,
                    },
                ),
                ("after", 3, Outcome::Indeterminate),
            ];
            for (mode, revision, expected) in &cases {
                let request = client.session().request(
                    (*mode).into(),
                    0,
                    Operation::PackageImport,
                    Some(*revision),
                    json!(mode),
                );
                let actual = client
                    .execute(&request, |_| unreachable!())
                    .unwrap()
                    .unwrap();
                assert_eq!(&actual, expected);
            }
            let status = client.session().request(
                "recover".into(),
                0,
                Operation::WallpaperStatus,
                None,
                Value::Null,
            );
            assert_eq!(
                client.execute(&status, |_| unreachable!()).unwrap(),
                Ok(Outcome::Succeeded {
                    revision: Some(4),
                    result: Value::Null
                }),
            );
            drop(client);
            reconnect.recv_timeout(Duration::from_secs(4)).unwrap();
            let mut client = Client::connect(&rendezvous).unwrap();
            for (mode, revision, expected) in cases {
                let request = client.session().request(
                    mode.into(),
                    0,
                    Operation::PackageImport,
                    Some(revision),
                    json!(mode),
                );
                assert_eq!(
                    client.execute(&request, |_| unreachable!()).unwrap(),
                    Ok(expected)
                );
            }
            let status = client.session().request(
                "recover-again".into(),
                0,
                Operation::WallpaperStatus,
                None,
                Value::Null,
            );
            assert_eq!(
                client.execute(&status, |_| unreachable!()).unwrap(),
                Ok(Outcome::Succeeded {
                    revision: Some(4),
                    result: Value::Null
                }),
            );
            drop(client);
            server.join().unwrap();
            assert_eq!(handler.executions.load(Ordering::Acquire), 4);
        });
    }

    fn helper(test: &str) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--ignored", "--exact", test, "--nocapture"])
            .creation_flags(CREATE_NO_WINDOW);
        cmd
    }

    #[test]
    fn trusted_controller_handle_rejects_another_live_process() {
        let namespace = format!("ascii-ipc-wrong-owner-{}", std::process::id());
        let pipe = ControllerPipe::bind(&namespace).unwrap();
        let mut unrelated = helper("windows::child_wait_fixture").spawn().unwrap();
        let rendezvous = ControllerRendezvous::from_launcher(
            pipe.endpoint_token(),
            unrelated.as_handle().try_clone_to_owned().unwrap(),
        )
        .unwrap();
        let denied = Client::connect(&rendezvous);
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
        assert!(matches!(denied, Err(Error::UnauthorizedPeer)));
    }

    fn fixture_report_path(label: &str) -> PathBuf {
        let label: String = label
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '-'
                }
            })
            .collect();
        let path = std::env::temp_dir().join(format!(
            "ascii-ipc-child-{}-{label}.log",
            std::process::id()
        ));
        remove_fixture_report(&path);
        path
    }

    fn remove_fixture_report(path: &PathBuf) {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!(
                "cannot remove fixture diagnostic {}: {error}",
                path.display()
            ),
        }
    }

    fn host_test_args(test: &str, report: &Path) -> Vec<OsString> {
        [
            OsString::from("--ignored"),
            OsString::from("--exact"),
            OsString::from(test),
            OsString::from("--nocapture"),
            OsString::from("--skip"),
            OsString::from(format!("ipc-child-report={}", report.display())),
            // spawn_host appends the inherited bootstrap as this final --skip value.
            OsString::from("--skip"),
        ]
        .into_iter()
        .collect()
    }

    fn child_report_path() -> PathBuf {
        std::env::args()
            .find_map(|argument| {
                argument
                    .strip_prefix("ipc-child-report=")
                    .map(PathBuf::from)
            })
            .expect("fixture diagnostic path argument")
    }

    fn with_fixture_diagnostics(run: impl FnOnce()) {
        let report = child_report_path();
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
            let detail = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| {
                    payload
                        .downcast_ref::<&str>()
                        .map(|message| (*message).to_owned())
                })
                .unwrap_or_else(|| "fixture panicked with a non-string payload".to_owned());
            std::fs::write(&report, detail).expect("write fixture diagnostic");
            std::panic::resume_unwind(payload);
        }
    }

    fn assert_host_succeeded(host: &OwnedHost, report: &PathBuf) {
        assert!(
            host.wait(Duration::from_secs(10)).unwrap(),
            "owned fixture timed out"
        );
        let process = process(host.process_id());
        let mut exit_code = u32::MAX;
        // SAFETY: The owned process handle is live and the exit-code output is writable.
        assert_ne!(
            unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut exit_code) },
            0
        );
        if exit_code != 0 {
            let detail = std::fs::read_to_string(report)
                .unwrap_or_else(|error| format!("no child panic detail was recorded: {error}"));
            remove_fixture_report(report);
            panic!(
                "owned fixture {} exited with code {exit_code}: {detail}",
                host.process_id()
            );
        }
        remove_fixture_report(report);
    }

    fn inherited_rendezvous() -> ControllerRendezvous {
        let argument = std::env::args()
            .find(|argument| argument.starts_with("asciiwall-controller-v1:"))
            .expect("owned-host bootstrap argument");
        // SAFETY: ControllerPipe::spawn_host appended this one live, allow-listed inherited handle.
        unsafe { ControllerRendezvous::from_inherited_argument(&argument).unwrap() }
    }

    struct ChildCancellation {
        child_pid: u32,
        executions: AtomicU32,
        cleaned: AtomicBool,
    }

    impl Handler for ChildCancellation {
        fn authorize(
            &self,
            peer: &PeerIdentity,
            operation: Operation,
            _: &Value,
        ) -> Result<(), Rejection> {
            // SAFETY: The authenticated process handle is pinned by PeerIdentity.
            let pid = unsafe { GetProcessId(peer.as_handle().as_raw_handle()) };
            if pid != self.child_pid {
                return Err(Rejection::Unauthorized);
            }
            match operation {
                Operation::PackageImport | Operation::JobCancel => Ok(()),
                _ => Err(Rejection::Unauthorized),
            }
        }

        fn resolve_scope(
            &self,
            operation: Operation,
            _: &Value,
        ) -> Result<AuthorizedScope, Rejection> {
            assert_eq!(operation, Operation::PackageImport);
            Ok(AuthorizedScope {
                generation: 0,
                revision: Some(1),
            })
        }

        fn execute(&self, operation: Operation, _: &Envelope, job: &JobContext) -> Outcome {
            assert_eq!(operation, Operation::PackageImport);
            self.executions.fetch_add(1, Ordering::AcqRel);
            job.report_progress(0).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Err(reason) = job.checkpoint() {
                    self.cleaned.store(true, Ordering::Release);
                    return Outcome::Failed { reason };
                }
                if Instant::now() >= deadline {
                    return Outcome::Failed {
                        reason: Failure::OperationFailed,
                    };
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    #[test]
    fn owned_headless_child_cancels_and_replays_its_blocked_job_once() {
        let namespace = format!("ascii-ipc-child-cancel-{}", std::process::id());
        let report = fixture_report_path("cancel");
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let child = controller
            .spawn_host(
                AssignmentId::new([0xC1; 16]).unwrap(),
                &std::env::current_exe().unwrap(),
                &host_test_args("windows::cancel_client_fixture", &report),
            )
            .unwrap();
        let handler = ChildCancellation {
            child_pid: child.process_id(),
            executions: AtomicU32::new(0),
            cleaned: AtomicBool::new(false),
        };
        thread::scope(|scope| {
            let server_handler = &handler;
            let server = scope.spawn(move || {
                let mut connection = controller.accept().unwrap();
                connection.serve_next(server_handler).unwrap();
                connection.serve_next(server_handler).unwrap();
                // Keep the server instance until the child consumes the replay final and closes its pipe.
                assert!(connection.serve_next(server_handler).is_err());
            });
            assert_host_succeeded(&child, &report);
            server.join().unwrap();
        });
        assert_eq!(handler.executions.load(Ordering::Acquire), 1);
        assert!(handler.cleaned.load(Ordering::Acquire));
    }

    #[test]
    #[ignore = "private headless cancellation client fixture"]
    fn cancel_client_fixture() {
        with_fixture_diagnostics(|| {
            let rendezvous = inherited_rendezvous();
            let mut client = Client::connect(&rendezvous).unwrap();
            let signal = CancellationToken::new();
            let request = client.session().request(
                "child-job".into(),
                0,
                Operation::PackageImport,
                Some(1),
                Value::Null,
            );
            assert_eq!(
                client
                    .execute_cancellable(&request, "child-cancel", &signal, |percent| {
                        assert_eq!(percent, 0);
                        signal.cancel();
                    })
                    .unwrap(),
                Ok(Outcome::Failed {
                    reason: Failure::Cancelled
                }),
            );
            let replay = client.session().request(
                "child-cancel".into(),
                0,
                Operation::JobCancel,
                None,
                json!({"request_id":"child-job"}),
            );
            assert_eq!(
                client.execute(&replay, |_| {}).unwrap(),
                Ok(Outcome::Succeeded {
                    revision: None,
                    result: Value::Null
                }),
            );
        });
    }

    struct ParentOnlyPeer {
        parent_pid: u32,
    }

    impl Handler for ParentOnlyPeer {
        fn authorize(
            &self,
            peer: &PeerIdentity,
            operation: Operation,
            _: &Value,
        ) -> Result<(), Rejection> {
            // SAFETY: The authenticated process handle is pinned by PeerIdentity.
            let pid = unsafe { GetProcessId(peer.as_handle().as_raw_handle()) };
            if pid == self.parent_pid && operation == Operation::JobCancel {
                Ok(())
            } else {
                Err(Rejection::Unauthorized)
            }
        }

        fn resolve_scope(&self, _: Operation, _: &Value) -> Result<AuthorizedScope, Rejection> {
            Err(Rejection::Unauthorized)
        }

        fn execute(&self, _: Operation, _: &Envelope, _: &JobContext) -> Outcome {
            Outcome::Failed {
                reason: Failure::OperationFailed,
            }
        }
    }

    #[test]
    fn authenticated_same_logon_child_is_denied_unauthorized_cancel_control() {
        let namespace = format!("ascii-ipc-child-denied-{}", std::process::id());
        let report = fixture_report_path("unauthorized");
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        let child = controller
            .spawn_host(
                AssignmentId::new([0xC2; 16]).unwrap(),
                &std::env::current_exe().unwrap(),
                &host_test_args("windows::unauthorized_cancel_fixture", &report),
            )
            .unwrap();
        let handler = ParentOnlyPeer {
            parent_pid: std::process::id(),
        };
        thread::scope(|scope| {
            let server_handler = &handler;
            let server = scope.spawn(move || {
                let mut connection = controller.accept().unwrap();
                connection.serve_next(server_handler).unwrap();
                // Do not disconnect before the child reads its rejection acknowledgement.
                assert!(connection.serve_next(server_handler).is_err());
            });
            assert_host_succeeded(&child, &report);
            server.join().unwrap();
        });
    }

    #[test]
    #[ignore = "private headless unauthorized-peer fixture"]
    fn unauthorized_cancel_fixture() {
        with_fixture_diagnostics(|| {
            let rendezvous = inherited_rendezvous();
            let mut client = Client::connect(&rendezvous).unwrap();
            let request = client.session().request(
                "child-forbidden-cancel".into(),
                0,
                Operation::JobCancel,
                None,
                json!({"request_id":"unowned-job"}),
            );
            assert_eq!(
                client.execute(&request, |_| {}).unwrap(),
                Err(Rejection::Unauthorized)
            );
        });
    }

    #[test]
    fn forced_controller_death_terminates_the_owned_process() {
        let mut controller = helper("windows::controller_fixture")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = controller.stdout.take().unwrap();
        let (report, receive) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Some(id) = line.strip_prefix("IPC_HOST_PID=") {
                    report.send(id.parse::<u32>().unwrap()).unwrap();
                    break;
                }
            }
        });
        let id = receive.recv_timeout(Duration::from_secs(5));
        let child = id.as_ref().ok().map(|id| process(*id));
        controller.kill().unwrap();
        controller.wait().unwrap();
        reader.join().unwrap();
        let child = child.expect("fixture must report the live job child");
        // SAFETY: The owned handle pins the original native child; this is a finite wait.
        assert_eq!(
            unsafe { WaitForSingleObject(child.as_raw_handle(), 5_000) },
            WAIT_OBJECT_0
        );
    }

    #[test]
    #[ignore = "private process fixture invoked by forced_controller_death_terminates_the_owned_process"]
    fn controller_fixture() {
        let args = ["--ignored", "--exact", "windows::child_wait_fixture"].map(OsString::from);
        let child = OwnedHost::spawn(
            AssignmentId::new([1; 16]).unwrap(),
            &std::env::current_exe().unwrap(),
            &args,
        )
        .unwrap();
        println!("IPC_HOST_PID={}", child.process_id());
        stdout().flush().unwrap();
        assert!(!child.wait(Duration::from_secs(15)).unwrap());
    }

    const SURFACE_TOKEN_VARIABLE: &str = "ASCII_IPC_SURFACE_OWNER_TOKEN";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn surface_names(token: &str) -> (Vec<u16>, Vec<u16>) {
        (
            wide(&format!("AsciiWall.IpcSurfaceOwner.{token}")),
            wide(&format!("AsciiWall owned surface {token}")),
        )
    }

    fn find_surface(token: &str) -> Option<(usize, u32)> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId};
        let (class, title) = surface_names(token);
        // SAFETY: both strings are NUL-terminated and outlive the call; FindWindowW only reads.
        let window = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
        if window.is_null() {
            return None;
        }
        let mut owner = 0u32;
        // SAFETY: `owner` is a valid out pointer; a stale handle only yields zero.
        unsafe { GetWindowThreadProcessId(window, &raw mut owner) };
        Some((window as usize, owner))
    }

    /// SEC-001 "owner death removes surfaces": the host child owns a native top-level surface
    /// window (created hidden and never shown, so the test cannot disturb the desktop). Killing
    /// the controller closes the last kill-on-close job handle, Windows terminates the host, and
    /// the surface window disappears with its owner thread.
    #[test]
    fn forced_controller_death_removes_host_owned_surface_windows() {
        let token = format!("{}-{}", std::process::id(), line!());
        let mut controller = helper("windows::surface_controller_fixture")
            .env(SURFACE_TOKEN_VARIABLE, &token)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = controller.stdout.take().unwrap();
        let (report, receive) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Some(id) = line.strip_prefix("IPC_HOST_PID=") {
                    report.send(id.parse::<u32>().unwrap()).unwrap();
                    break;
                }
            }
        });
        let host_id = receive.recv_timeout(Duration::from_secs(10));
        let host = host_id.as_ref().ok().map(|id| process(*id));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut surface = None;
        while let Ok(id) = host_id.as_ref() {
            surface = find_surface(&token).filter(|(_, owner)| owner == id);
            if surface.is_some() || Instant::now() > deadline {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        controller.kill().unwrap();
        controller.wait().unwrap();
        reader.join().unwrap();
        let host = host.expect("fixture must report the live job child");
        let (window, owner) = surface.expect("host must own a live surface before owner death");
        // SAFETY: The owned handle pins the original native child; this is a finite wait.
        assert_eq!(
            unsafe { WaitForSingleObject(host.as_raw_handle(), 5_000) },
            WAIT_OBJECT_0
        );
        // SAFETY: IsWindow only validates the handle value; it never dereferences it.
        let still_valid =
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(window as _) } != 0;
        let reused_by_owner = still_valid
            && find_surface(&token)
                .is_some_and(|(found, found_owner)| found == window && found_owner == owner);
        assert!(!reused_by_owner, "owner death must remove the host surface");
        assert_eq!(find_surface(&token), None, "no surface survives its owner");
    }

    #[test]
    #[ignore = "private process fixture invoked by forced_controller_death_removes_host_owned_surface_windows"]
    fn surface_controller_fixture() {
        let args = ["--ignored", "--exact", "windows::surface_owner_fixture"].map(OsString::from);
        let child = OwnedHost::spawn(
            AssignmentId::new([2; 16]).unwrap(),
            &std::env::current_exe().unwrap(),
            &args,
        )
        .unwrap();
        println!("IPC_HOST_PID={}", child.process_id());
        stdout().flush().unwrap();
        assert!(!child.wait(Duration::from_secs(15)).unwrap());
    }

    #[test]
    #[ignore = "private headless surface-owning subprocess fixture"]
    fn surface_owner_fixture() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, RegisterClassW, WNDCLASSW, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_POPUP,
        };
        let token = std::env::var(SURFACE_TOKEN_VARIABLE).expect("token is inherited");
        let (class, title) = surface_names(&token);
        // SAFETY: a null module name returns this executable's module handle without ownership.
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class_info = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: the class descriptor and its name outlive registration.
        assert_ne!(unsafe { RegisterClassW(&raw const class_info) }, 0);
        // SAFETY: the class is registered and both strings outlive the call. WS_VISIBLE is not
        // set and ShowWindow is never called, so the window is never displayed.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            )
        };
        assert!(!window.is_null(), "{}", std::io::Error::last_os_error());
        // Never destroyed here: only owner death may remove it.
        thread::sleep(Duration::from_secs(20));
    }

    #[test]
    #[ignore = "private headless subprocess fixture"]
    fn child_wait_fixture() {
        thread::sleep(Duration::from_secs(20));
    }
}
