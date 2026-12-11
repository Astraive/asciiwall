use std::time::{Duration, Instant};

use ascii_core::{AlphaMode, AssignmentId, Budget, CancellationToken, ColorDescription, PixelFormat, RasterOrientation};
use ascii_ipc::{
    Envelope, Error, FrameError, FrameSlots, FrameTimestampRange, MAX_CONTROL_BYTES, MAX_JSON_DEPTH,
    RestartDecision, RestartPolicy, checked_body_len, decode_body, encode_frame,
};
use ascii_runtime::FrameDescriptor;
use serde_json::{Value, json};

#[test]
fn length_and_json_depth_are_bounded() {
    assert_eq!(checked_body_len((MAX_CONTROL_BYTES as u32).to_le_bytes()).unwrap(), MAX_CONTROL_BYTES);
    assert!(matches!(checked_body_len((MAX_CONTROL_BYTES as u32 + 1).to_le_bytes()), Err(Error::MessageTooLarge)));
    assert!(matches!(checked_body_len([0; 4]), Err(Error::InvalidFrame)));
    let mut frame = Vec::new();
    let longest = "a".repeat(MAX_CONTROL_BYTES - 2);
    encode_frame(&longest, &mut frame).unwrap();
    assert_eq!(frame.len(), MAX_CONTROL_BYTES + 4);
    assert_eq!(decode_body::<String>(&frame[4..]).unwrap(), longest);
    assert!(encode_frame(&(longest + "a"), &mut frame).is_err());

    let nested = format!("{}0{}", "[".repeat(MAX_JSON_DEPTH), "]".repeat(MAX_JSON_DEPTH));
    decode_body::<Value>(nested.as_bytes()).unwrap();
    assert!(matches!(decode_body::<Value>(format!("[{nested}]").as_bytes()), Err(Error::Nesting)));
    let text = json!("[[]{{{\"\\");
    encode_frame(&text, &mut frame).unwrap();
    assert_eq!(decode_body::<Value>(&frame[4..]).unwrap(), text);
}

#[test]
fn envelope_rejects_duplicate_fields_and_second_length() {
    let good = br#"{"protocol_version":1,"session_id":"test","request_id":"one","generation":0,"operation":"wallpaper.status","payload":null}"#;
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
            reason: Rejection::RevisionConflict { current_revision: 52 },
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
    FrameDescriptor { slot_id: 1, pool_identity: 18, generation: 7, width: 2, height: 2,
        row_stride: 8, format: PixelFormat::rgb8(), color: ColorDescription::srgb(AlphaMode::Opaque),
        orientation: RasterOrientation::TopDown, byte_length: 14, mapped_offset: 32,
        media_timestamp_ns: 15, publication_id: 1 }
}

fn frame_slots() -> FrameSlots {
    FrameSlots::new(18, 7, 2, 32, 64, FrameTimestampRange { first_ns: 10, last_ns: 40 }).unwrap()
}

#[test]
fn slot_extent_timestamp_and_publication_are_checked() {
    let mut slots = frame_slots();
    let frame = descriptor();
    for (invalid, expected) in [
        (FrameDescriptor { slot_id: 2, ..frame }, "slot"),
        (FrameDescriptor { generation: 6, ..frame }, "owner"),
        (FrameDescriptor { pool_identity: 17, ..frame }, "owner"),
        (FrameDescriptor { mapped_offset: u64::MAX, ..frame }, "extent"),
        (FrameDescriptor { byte_length: u64::MAX, ..frame }, "extent"),
        (FrameDescriptor { media_timestamp_ns: 9, ..frame }, "timestamp"),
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
        FrameDescriptor { row_stride: 2, ..frame },
        FrameDescriptor { format: PixelFormat::rgba8(), ..frame },
    ] {
        let mut bad = frame_slots();
        bad.publish(malformed).unwrap();
        assert!(matches!(bad.consume(&malformed, &bytes, &budget, &cancel), Err(FrameError::Raster(_))));
    }
    slots.publish(frame).unwrap();
    assert!(matches!(slots.consume(&frame, &bytes[..40], &budget, &cancel), Err(FrameError::InvalidExtent)));
    let view = slots.consume(&frame, &bytes, &budget, &cancel).unwrap();
    assert_eq!(view.view().pixels(), &[0; 14]);
    let next = FrameDescriptor { publication_id: 2, ..frame };
    assert!(matches!(slots.acknowledge_release(&frame), Err(FrameError::InvalidState)));
    slots.release(&frame).unwrap();
    assert!(matches!(slots.publish(next), Err(FrameError::InvalidState)));
    slots.acknowledge_release(&frame).unwrap();
    assert!(matches!(slots.publish(frame), Err(FrameError::InvalidState)));
    slots.publish(next).unwrap();
    assert!(matches!(slots.consume(&frame, &bytes, &budget, &cancel), Err(FrameError::InvalidState)));
    slots.disconnect();
    assert!(matches!(slots.consume(&next, &bytes, &budget, &cancel), Err(FrameError::Disconnected)));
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
        assert_eq!(first.failed(now + Duration::from_millis(1)), RestartDecision::RetryAt(due));
        assert!(!first.take_retry(now));
        assert!(first.take_retry(due));
        assert!(!first.take_retry(due));
        now = due;
    }
    assert_eq!(first.failed(now), RestartDecision::Disabled);
    assert!(!first.take_retry(now + Duration::from_secs(300)));
    assert_eq!(other.failed(now), RestartDecision::RetryAt(now + Duration::from_millis(250)));

    let mut recovered = RestartPolicy::new(first.assignment());
    recovered.failed(start);
    assert!(recovered.take_retry(start + Duration::from_millis(250)));
    let later = start + Duration::from_secs(301);
    assert_eq!(recovered.failed(later), RestartDecision::RetryAt(later + Duration::from_millis(250)));
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader, Write, stdout};
    use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::{sync::mpsc, thread};

    use ascii_ipc::{AuthorizedScope, Client, ControllerPipe, ControllerProcess, Handler, Operation,
        Outcome, OwnedHost, PeerIdentity, Progress, Rejection};
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, GetProcessId, OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject};
    use std::os::windows::io::AsRawHandle;

    fn process(id: u32) -> OwnedHandle {
        // SAFETY: The query/synchronize handle is created afresh and is owned by the caller.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, id) };
        assert!(!raw.is_null(), "{}", std::io::Error::last_os_error());
        // SAFETY: OpenProcess returned a unique handle to close.
        unsafe { OwnedHandle::from_raw_handle(raw) }
    }

    struct Counter<'a> {
        executions: u32,
        revoked: &'a AtomicBool,
    }

    impl Handler for Counter<'_> {
        fn authorize(&mut self, peer: &PeerIdentity, operation: Operation, payload: &Value) -> Result<(), Rejection> {
            // SAFETY: The borrowed handle pins the actual peer process for this call.
            let pid = unsafe { GetProcessId(peer.as_handle().as_raw_handle()) };
            if pid != std::process::id() || operation != Operation::WallpaperStop
                || self.revoked.load(Ordering::Acquire)
            {
                return Err(Rejection::Unauthorized);
            }
            if payload.get("display_id").and_then(Value::as_str).is_none() {
                return Err(Rejection::InvalidPayload);
            }
            Ok(())
        }

        fn resolve_scope(&mut self, operation: Operation, _: &Value) -> Result<AuthorizedScope, Rejection> {
            assert_eq!(operation, Operation::WallpaperStop);
            if self.executions != 0 {
                return Err(Rejection::StaleGeneration);
            }
            Ok(AuthorizedScope { generation: 12, revision: Some(5) })
        }

        fn execute(&mut self, operation: Operation, _: &Envelope, progress: &mut Progress<'_>) -> Outcome {
            assert_eq!(operation, Operation::WallpaperStop);
            self.executions += 1;
            for percent in 0..16 { progress.report(percent).unwrap(); }
            assert!(matches!(progress.report(16), Err(Error::InvalidProgress)));
            Outcome::Succeeded { revision: Some(6), result: json!(self.executions) }
        }
    }

    #[test]
    fn real_pipe_authenticates_rejects_and_deduplicates_across_reconnect() {
        let namespace = format!("ascii-ipc-fixture-{}", std::process::id());
        let mut controller = ControllerPipe::bind(&namespace).unwrap();
        assert!(ControllerPipe::bind(&namespace).is_err());
        let owner = ControllerProcess::from_handle(process(std::process::id())).unwrap();
        let (disconnected, reconnect) = mpsc::sync_channel(1);
        let revoked = AtomicBool::new(false);
        thread::scope(|scope| {
            let revocation_policy = &revoked;
            let server = scope.spawn(move || {
                let mut handler = Counter { executions: 0, revoked: revocation_policy };
                {
                    let mut conn = controller.accept().unwrap();
                    for _ in 0..6 { conn.serve_next(&mut handler).unwrap(); }
                    assert!(conn.serve_next(&mut handler).is_err());
                }
                disconnected.send(()).unwrap();
                {
                    let mut conn = controller.accept().unwrap();
                    for _ in 0..4 { conn.serve_next(&mut handler).unwrap(); }
                    assert!(conn.serve_next(&mut handler).is_err());
                }
                handler.executions
            });
            let mut client = Client::connect(&namespace, &owner).unwrap();
            let mut request = client.session().request("request-1".into(), 12, Operation::WallpaperStop, Some(5), json!({"display_id":"synthetic"}));
            request.protocol_version += 1;
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Err(Rejection::Version));
            request.protocol_version -= 1;
            request.session_id = "fake".into();
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Err(Rejection::Session));
            request.session_id = client.session().id().into();
            request.generation = 11;
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Err(Rejection::StaleGeneration));
            request.generation = 12;
            request.operation = "exec.shell".into();
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Err(Rejection::Unauthorized));
            request.operation = Operation::WallpaperStop.name().into();
            request.expected_revision = Some(4);
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Err(Rejection::RevisionConflict { current_revision: 5 }));
            request.expected_revision = Some(5);
            let mut progress = Vec::new();
            let first = client.execute(&request, |percent| progress.push(percent)).unwrap().unwrap();
            assert_eq!(progress, (0..16).collect::<Vec<_>>());
            drop(client);
            reconnect.recv_timeout(Duration::from_secs(4)).unwrap();
            let mut client = Client::connect(&namespace, &owner).unwrap();
            assert_ne!(request.session_id, client.session().id());
            request.session_id = client.session().id().into();
            revoked.store(true, Ordering::Release);
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Err(Rejection::Unauthorized));
            revoked.store(false, Ordering::Release);
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Ok(first));
            // The applied Stop retired this assignment. Only the identical authorized request
            // can replay; a changed payload or new ID must not execute via the replay path.
            request.payload = json!({"display_id":"other"});
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Err(Rejection::IdempotencyConflict));
            request.request_id = "request-2".into();
            assert_eq!(client.execute(&request, |_| unreachable!()).unwrap(), Err(Rejection::StaleGeneration));
            drop(client);
            assert_eq!(server.join().unwrap(), 1);
        });
    }

    fn helper(test: &str) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--ignored", "--exact", test, "--nocapture"]).creation_flags(CREATE_NO_WINDOW);
        cmd
    }

    #[test]
    fn trusted_controller_handle_rejects_another_live_process() {
        let namespace = format!("ascii-ipc-wrong-owner-{}", std::process::id());
        let _pipe = ControllerPipe::bind(&namespace).unwrap();
        let mut unrelated = helper("windows::child_wait_fixture").spawn().unwrap();
        let owner = ControllerProcess::from_handle(unrelated.as_handle().try_clone_to_owned().unwrap()).unwrap();
        let denied = Client::connect(&namespace, &owner);
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
        assert!(matches!(denied, Err(Error::UnauthorizedPeer)));
    }

    #[test]
    fn forced_controller_death_terminates_the_owned_process() {
        let mut controller = helper("windows::controller_fixture").stdout(Stdio::piped()).spawn().unwrap();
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
        assert_eq!(unsafe { WaitForSingleObject(child.as_raw_handle(), 5_000) }, WAIT_OBJECT_0);
    }

    #[test]
    #[ignore = "private process fixture invoked by forced_controller_death_terminates_the_owned_process"]
    fn controller_fixture() {
        let args = ["--ignored", "--exact", "windows::child_wait_fixture"].map(OsString::from);
        let child = OwnedHost::spawn(AssignmentId::new([1; 16]).unwrap(), &std::env::current_exe().unwrap(), &args).unwrap();
        println!("IPC_HOST_PID={}", child.process_id());
        stdout().flush().unwrap();
        assert!(!child.wait(Duration::from_secs(15)).unwrap());
    }

    #[test]
    #[ignore = "private headless subprocess fixture"]
    fn child_wait_fixture() {
        thread::sleep(Duration::from_secs(20));
    }
}
