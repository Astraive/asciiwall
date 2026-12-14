//! COR-010 consumer-side IPC contract: revisions, deduplication, durable job state and host
//! recovery on top of the security-owned transport.
//!
//! `cargo test -p ascii-ipc --test ipc_consumer`
//!
//! The portable tests drive `CommandState` and `HostSupervisor` directly. The Windows tests run
//! the real authenticated `ControllerPipe`/`Client` with the first-party `ControllerCommands`
//! handler: no parallel server or test-only transport is involved.

use std::cell::Cell;
use std::time::{Duration, Instant};

use ascii_core::{AlphaMode, AssignmentId, ColorDescription, PixelFormat, RasterOrientation};
use ascii_ipc::commands::{CommandState, JobState, Recovery, Request};
use ascii_ipc::{
    ApprovedLayout, Envelope, Failure, FrameError, FrameTimestampRange, HostError, HostState,
    HostSupervisor, Operation, Outcome, PROTOCOL_VERSION, Rejection, RestartDecision,
};
use ascii_runtime::FrameDescriptor;
use serde_json::{Value, json};

fn envelope(
    request_id: &str,
    generation: u64,
    operation: Operation,
    expected_revision: Option<u64>,
    payload: Value,
) -> Envelope {
    Envelope {
        protocol_version: PROTOCOL_VERSION,
        session_id: "not-identity".into(),
        request_id: request_id.into(),
        generation,
        operation: operation.name().into(),
        expected_revision,
        payload,
    }
}

fn state() -> CommandState {
    CommandState::new(vec!["display-1".into(), "display-2".into()]).unwrap()
}

/// What the transport does before admission: validate, resolve scope, compare generation and
/// revision. Returns the conflict the client would receive.
fn admit(state: &CommandState, envelope: &Envelope) -> Result<Request, Rejection> {
    let op = [
        Operation::DisplaysList,
        Operation::WallpaperStatus,
        Operation::WallpaperApply,
        Operation::WallpaperPause,
        Operation::WallpaperResume,
        Operation::WallpaperStop,
        Operation::PackageImport,
    ]
    .into_iter()
    .find(|op| op.name() == envelope.operation)
    .ok_or(Rejection::Unauthorized)?;
    let request = Request::parse(op, &envelope.payload)?;
    let scope = state.scope(&request)?;
    if scope.generation != envelope.generation {
        return Err(Rejection::StaleGeneration);
    }
    if let Some(current_revision) = scope.revision
        && envelope.expected_revision != Some(current_revision)
    {
        return Err(Rejection::RevisionConflict { current_revision });
    }
    Ok(request)
}

/// Runs admission plus commit with a counting gate, recording the job like the handler does.
fn run(
    state: &mut CommandState,
    envelope: &Envelope,
    gates: &Cell<u32>,
) -> Result<Outcome, Rejection> {
    let request = admit(state, envelope)?;
    let op = match request {
        Request::Import { .. } => Operation::PackageImport,
        Request::Apply { .. } => Operation::WallpaperApply,
        Request::Stop { .. } => Operation::WallpaperStop,
        Request::Pause { .. } => Operation::WallpaperPause,
        Request::Resume { .. } => Operation::WallpaperResume,
        _ => return Ok(state.read(&request)),
    };
    if let Some(previous) = state.begin_job(&envelope.request_id, op)? {
        return Ok(match previous {
            JobState::Succeeded { revision } => Outcome::SucceededWithoutResult { revision },
            _ => Outcome::Indeterminate,
        });
    }
    let outcome = state.commit(&request, envelope, || {
        gates.set(gates.get() + 1);
        Ok(())
    });
    state.finish_job(&envelope.request_id, &outcome);
    Ok(outcome)
}

fn layout() -> ApprovedLayout {
    ApprovedLayout {
        slot_count: 2,
        slot_bytes: 4096,
        mapped_len: 8192,
        timestamps: FrameTimestampRange {
            first_ns: 0,
            last_ns: 1_000_000,
        },
    }
}

fn descriptor(generation: u64, publication_id: u64) -> FrameDescriptor {
    FrameDescriptor {
        slot_id: 0,
        pool_identity: generation,
        generation,
        width: 2,
        height: 1,
        row_stride: 6,
        format: PixelFormat::rgb8(),
        color: ColorDescription::srgb(AlphaMode::Opaque),
        orientation: RasterOrientation::TopDown,
        byte_length: 6,
        mapped_offset: 0,
        media_timestamp_ns: 10,
        publication_id,
    }
}

fn id(n: u8) -> AssignmentId {
    AssignmentId::new([n; 16]).unwrap()
}

#[test]
fn replayed_apply_id_commits_once_and_creates_one_host() {
    let mut state = state();
    let gates = Cell::new(0);
    let import = envelope(
        "import-1",
        0,
        Operation::PackageImport,
        Some(0),
        json!({"package_id":"pkg-a","units":4}),
    );
    assert!(matches!(
        run(&mut state, &import, &gates),
        Ok(Outcome::Succeeded {
            revision: Some(1),
            ..
        })
    ));
    let apply = envelope(
        "apply-1",
        0,
        Operation::WallpaperApply,
        Some(1),
        json!({"display_id":"display-1","package_id":"pkg-a"}),
    );
    assert!(matches!(
        run(&mut state, &apply, &gates),
        Ok(Outcome::Succeeded {
            revision: Some(2),
            ..
        })
    ));
    assert_eq!(gates.get(), 2);
    // Replaying the same Apply ID after the transport window: the stale expected revision is a
    // deterministic conflict naming the current revision, and nothing is committed.
    assert_eq!(
        run(&mut state, &apply, &gates),
        Err(Rejection::RevisionConflict {
            current_revision: 2
        })
    );
    // Even with a matching revision, a recorded success under this ID is reported, not rerun.
    assert_eq!(
        state.begin_job("apply-1", Operation::WallpaperApply),
        Ok(Some(JobState::Succeeded { revision: Some(2) }))
    );
    assert_eq!(
        state.begin_job("apply-1", Operation::PackageImport),
        Err(Rejection::IdempotencyConflict)
    );
    assert_eq!(gates.get(), 2);

    let assignment = state.assignment("display-1").unwrap().id;
    let due = state.hosts_mut().due_launches(Instant::now());
    assert_eq!(due, vec![assignment]);
    let ticket = state.hosts_mut().attach(assignment, layout()).unwrap();
    assert!(matches!(
        state.hosts_mut().attach(assignment, layout()),
        Err(HostError::AlreadyConnected)
    ));
    assert!(state.hosts_mut().due_launches(Instant::now()).is_empty());
    assert_eq!(state.hosts().host_count(), 1);
    assert_eq!(ticket.assignment(), assignment);

    // Re-applying the same package to the same display reuses its host.
    let again = envelope(
        "apply-2",
        0,
        Operation::WallpaperApply,
        Some(2),
        json!({"display_id":"display-1","package_id":"pkg-a"}),
    );
    let Ok(Outcome::Succeeded { result, .. }) = run(&mut state, &again, &gates) else {
        panic!("re-apply failed");
    };
    assert_eq!(result["host_created"], json!(false));
    assert_eq!(state.hosts().host_count(), 1);
}

#[test]
fn concurrent_edits_get_a_deterministic_conflict_with_the_current_revision() {
    let mut state = state();
    let gates = Cell::new(0);
    let import = |id: &str, pkg: &str, rev| {
        envelope(
            id,
            0,
            Operation::PackageImport,
            Some(rev),
            json!({"package_id":pkg,"units":1}),
        )
    };
    // UI and CLI both read revision 0 and edit concurrently.
    assert!(run(&mut state, &import("ui", "pkg-a", 0), &gates).is_ok());
    for _ in 0..3 {
        assert_eq!(
            run(&mut state, &import("cli", "pkg-b", 0), &gates),
            Err(Rejection::RevisionConflict {
                current_revision: 1
            })
        );
    }
    assert!(!state.is_installed("pkg-b"));
    // A change admitted at revision 0 but committed after another edit publishes nothing.
    let stale = import("late", "pkg-c", 0);
    let request = Request::parse(Operation::PackageImport, &stale.payload).unwrap();
    assert_eq!(
        state.commit(&request, &stale, || panic!("gate must not be reached")),
        Outcome::Failed {
            reason: Failure::OperationFailed
        }
    );
    assert!(!state.is_installed("pkg-c"));
    assert_eq!(state.revision(), 1);
    assert_eq!(
        Recovery::after_result(&Err(Rejection::RevisionConflict {
            current_revision: 1
        })),
        Recovery::Refresh {
            current_revision: 1
        }
    );
    // Importing the same package twice installs one copy.
    let Ok(Outcome::Succeeded { result, .. }) =
        run(&mut state, &import("again", "pkg-a", 1), &gates)
    else {
        panic!("re-import failed");
    };
    assert_eq!(result["installed"], json!(false));
}

#[test]
fn assignment_commands_validate_generation_before_dispatch() {
    let mut state = state();
    let gates = Cell::new(0);
    run(
        &mut state,
        &envelope(
            "i",
            0,
            Operation::PackageImport,
            Some(0),
            json!({"package_id":"pkg","units":1}),
        ),
        &gates,
    )
    .unwrap();
    let apply = |id: &str, rev| {
        envelope(
            id,
            0,
            Operation::WallpaperApply,
            Some(rev),
            json!({"display_id":"display-1","package_id":"pkg"}),
        )
    };
    run(&mut state, &apply("a1", 1), &gates).unwrap();
    let first = state.assignment("display-1").unwrap().clone();
    let pause = |id: &str, generation, rev| {
        envelope(
            id,
            generation,
            Operation::WallpaperPause,
            Some(rev),
            json!({"display_id":"display-1"}),
        )
    };
    assert!(run(&mut state, &pause("p1", first.generation, 2), &gates).is_ok());
    assert!(state.assignment("display-1").unwrap().paused());

    // Stop retires the assignment and its host; its generation can never be used again.
    let stop = envelope(
        "s1",
        first.generation,
        Operation::WallpaperStop,
        Some(3),
        json!({"display_id":"display-1"}),
    );
    run(&mut state, &stop, &gates).unwrap();
    assert_eq!(state.hosts().state(first.id), None);
    assert_eq!(
        run(&mut state, &pause("p2", first.generation, 4), &gates),
        Err(Rejection::StaleGeneration)
    );
    run(&mut state, &apply("a2", 4), &gates).unwrap();
    let second = state.assignment("display-1").unwrap().clone();
    assert_ne!(second.generation, first.generation);
    assert_eq!(
        run(&mut state, &pause("p3", first.generation, 5), &gates),
        Err(Rejection::StaleGeneration)
    );
    // Unknown displays and controller-wide generation on assignment commands are refused.
    assert_eq!(
        run(
            &mut state,
            &envelope(
                "x",
                0,
                Operation::WallpaperPause,
                Some(5),
                json!({"display_id":"display-1"})
            ),
            &gates
        ),
        Err(Rejection::StaleGeneration)
    );
    assert_eq!(
        run(
            &mut state,
            &envelope(
                "y",
                0,
                Operation::WallpaperApply,
                Some(5),
                json!({"display_id":"display-9","package_id":"pkg"})
            ),
            &gates
        ),
        Err(Rejection::InvalidPayload)
    );
}

#[test]
fn stale_connection_and_descriptors_cannot_revive_an_old_host() {
    let mut hosts = HostSupervisor::new();
    let a = id(1);
    hosts.register(a).unwrap();
    let old = hosts.attach(a, layout()).unwrap();
    hosts.admit(old, descriptor(old.connection(), 1)).unwrap();
    // A descriptor naming another connection generation is refused before dispatch.
    assert!(matches!(
        hosts.admit(old, descriptor(old.connection() + 7, 2)),
        Err(HostError::Frame(FrameError::StaleOwner))
    ));

    let now = Instant::now();
    let RestartDecision::RetryAt(due) = hosts.disconnected(old, now).unwrap() else {
        panic!("first failure must retry");
    };
    assert_eq!(due - now, Duration::from_millis(250));
    // The old connection's slots are released and its ticket is dead.
    assert!(matches!(hosts.slots(old), Err(HostError::StaleConnection)));
    assert!(matches!(
        hosts.disconnected(old, now),
        Err(HostError::StaleConnection)
    ));
    assert!(matches!(hosts.attach(a, layout()), Err(HostError::NotDue)));
    assert!(hosts.due_launches(now).is_empty());
    assert_eq!(hosts.due_launches(due), vec![a]);
    let new = hosts.attach(a, layout()).unwrap();
    assert_ne!(new.connection(), old.connection());
    // Reconnecting with the stale ticket or replaying its descriptors cannot act on the new host.
    assert!(matches!(
        hosts.admit(old, descriptor(old.connection(), 3)),
        Err(HostError::StaleConnection)
    ));
    assert!(matches!(
        hosts.admit(new, descriptor(old.connection(), 3)),
        Err(HostError::Frame(FrameError::StaleOwner))
    ));
    assert!(matches!(
        hosts.disconnected(old, due),
        Err(HostError::StaleConnection)
    ));
    assert_eq!(hosts.state(a), Some(HostState::Connected));
    hosts.admit(new, descriptor(new.connection(), 1)).unwrap();
    assert!(hosts.retire(a));
    assert!(matches!(
        hosts.admit(new, descriptor(new.connection(), 2)),
        Err(HostError::StaleConnection)
    ));
    assert_eq!(hosts.host_count(), 0);
}

#[test]
fn circuit_breaker_disables_only_the_failing_assignment() {
    let mut hosts = HostSupervisor::new();
    let (failing, healthy) = (id(1), id(2));
    hosts.register(failing).unwrap();
    hosts.register(healthy).unwrap();
    let mut now = Instant::now();
    let mut due = hosts.due_launches(now);
    due.sort_by_key(|a| *a.as_bytes());
    assert_eq!(due, vec![failing, healthy]);
    let good = hosts.attach(healthy, layout()).unwrap();
    let mut ticket = hosts.attach(failing, layout()).unwrap();
    // Proposed default (not measured): 250 ms, 500 ms, 1 s, then the breaker opens.
    for backoff in [250, 500, 1000] {
        let RestartDecision::RetryAt(at) = hosts.disconnected(ticket, now).unwrap() else {
            panic!("expected retry");
        };
        assert_eq!(at - now, Duration::from_millis(backoff));
        now = at;
        assert_eq!(hosts.due_launches(now), vec![failing]);
        ticket = hosts.attach(failing, layout()).unwrap();
    }
    assert_eq!(
        hosts.disconnected(ticket, now).unwrap(),
        RestartDecision::Disabled
    );
    assert_eq!(hosts.state(failing), Some(HostState::Disabled));
    assert!(matches!(
        hosts.attach(failing, layout()),
        Err(HostError::Disabled)
    ));
    assert!(hosts.due_launches(now + Duration::from_secs(60)).is_empty());
    // The healthy assignment keeps its host and slots throughout.
    assert_eq!(hosts.state(healthy), Some(HostState::Connected));
    hosts.admit(good, descriptor(good.connection(), 1)).unwrap();
    assert_eq!(hosts.host_count(), 1);

    // A launch failure (no connection yet) also follows the policy.
    let other = id(3);
    hosts.register(other).unwrap();
    assert!(matches!(
        hosts.launch_failed(other, now).unwrap(),
        RestartDecision::RetryAt(_)
    ));
}

#[test]
fn disconnect_recovery_never_reissues_a_mutation_under_a_new_id() {
    for op in [
        Operation::WallpaperApply,
        Operation::PackageImport,
        Operation::WallpaperStop,
    ] {
        assert_eq!(
            Recovery::after_transport_error(op),
            Recovery::ReplaySameRequest
        );
    }
    assert_eq!(
        Recovery::after_transport_error(Operation::WallpaperStatus),
        Recovery::Done
    );
    assert_eq!(
        Recovery::after_result(&Ok(Outcome::Indeterminate)),
        Recovery::ReadStatus
    );
    assert_eq!(
        Recovery::after_result(&Err(Rejection::Busy)),
        Recovery::ReplaySameRequest
    );
    // A disconnected job's durable state is readable after the connection is gone.
    let mut state = state();
    assert_eq!(state.begin_job("job-1", Operation::PackageImport), Ok(None));
    state.progress("job-1", 40);
    state.progress("job-1", 10);
    let Outcome::Succeeded { result, .. } = state.read(&Request::Status {
        job: Some("job-1".into()),
    }) else {
        panic!("status failed");
    };
    assert_eq!(result["status"], json!({"state":"running","percent":40}));
    assert_eq!(
        state.begin_job("job-1", Operation::PackageImport),
        Err(Rejection::Busy)
    );
    state.finish_job(
        "job-1",
        &Outcome::Failed {
            reason: Failure::Disconnected,
        },
    );
    let Outcome::Succeeded { result, .. } = state.read(&Request::Status {
        job: Some("job-1".into()),
    }) else {
        panic!("status failed");
    };
    assert_eq!(
        result["status"],
        json!({"state":"failed","reason":"disconnected"})
    );
}

#[test]
fn owner_topology_and_owner_publication_drive_the_live_state() {
    use ascii_ipc::commands::{HostComponent, HostDisplay, HostReport, PauseReason};

    let mut state = CommandState::awaiting_displays();
    // Before the host enumerates displays, display-scoped requests are rejected.
    assert_eq!(
        state.scope(&Request::Pause {
            display_id: "display-1".into()
        }),
        Err(Rejection::InvalidPayload)
    );
    assert!(
        state
            .replace_displays(vec!["display-1".into(), "display-2".into()])
            .unwrap()
    );
    let after_topology = state.revision();
    assert!(!state.replace_displays(state.displays().to_vec()).unwrap());
    assert_eq!(
        state.revision(),
        after_topology,
        "unchanged topology is no new revision"
    );
    assert!(state.replace_displays(vec!["bad id".into()]).is_err());

    // The owner installs its built-in package and assigns it; a client never reaches this.
    for request in [
        Request::Import {
            package_id: "scene.particles".into(),
            units: 1,
        },
        Request::Apply {
            display_id: "display-1".into(),
            package_id: "scene.particles".into(),
        },
        Request::Apply {
            display_id: "display-2".into(),
            package_id: "scene.particles".into(),
        },
        Request::Pause {
            display_id: "display-2".into(),
        },
    ] {
        assert!(
            matches!(state.owner_publish(&request), Outcome::Succeeded { .. }),
            "{request:?}"
        );
    }
    assert!(matches!(
        state.owner_publish(&Request::Apply {
            display_id: "display-1".into(),
            package_id: "not-installed".into(),
        }),
        Outcome::Failed { .. }
    ));
    assert!(matches!(
        state.owner_publish(&Request::Quit),
        Outcome::Failed { .. }
    ));
    assert!(!state.quit_requested());
    assert!(
        state
            .assignment("display-2")
            .unwrap()
            .pause
            .contains(PauseReason::User)
    );

    // The in-process presenter is supervised like a frame-routed host.
    let id = state.assignment("display-1").unwrap().id;
    let ticket = state.hosts_mut().attach_local(id).unwrap();
    assert_eq!(state.hosts().state(id), Some(HostState::Connected));
    assert!(matches!(
        state.hosts_mut().slots(ticket),
        Err(HostError::StaleConnection)
    ));

    state.set_host_report(HostReport {
        adapter: "windows-workerw",
        support_tier: "supported",
        health: "healthy",
        displays: vec![HostDisplay {
            display_id: "display-1".into(),
            left_px: 0,
            top_px: 0,
            width_px: 1920,
            height_px: 1080,
            surface: "attached",
        }],
        workers: vec![HostComponent {
            name: "presenter",
            state: "running",
        }],
        permissions: vec![HostComponent {
            name: "pointer_observation",
            state: "denied",
        }],
    });
    let Outcome::Succeeded { result, .. } = state.read(&Request::Status { job: None }) else {
        panic!("status failed");
    };
    assert_eq!(result["host_report"]["displays"][0]["width_px"], 1920);
    assert_eq!(result["host_report"]["permissions"][0]["state"], "denied");
    let assignments = result["assignments"].as_array().unwrap();
    let first = assignments
        .iter()
        .find(|entry| entry["display_id"] == "display-1")
        .unwrap();
    assert_eq!(first["effective_state"], "running");
    assert_eq!(first["host"], "connected");

    // Unplugging display-2 retires its assignment and is one new revision.
    let before = state.revision();
    assert!(state.replace_displays(vec!["display-1".into()]).unwrap());
    assert_eq!(state.revision(), before + 1);
    assert!(state.assignment("display-2").is_none());
    assert!(state.assignment("display-1").is_some());
}

#[cfg(windows)]
mod windows {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use ascii_core::CancellationToken;
    use ascii_ipc::commands::{ControllerCommands, ImportStager, NoStaging, Permissions};
    use ascii_ipc::{Client, ControllerPipe, ControllerRendezvous, Error, Handler};

    use super::*;

    struct SlowStaging;

    impl ImportStager for SlowStaging {
        fn stage_unit(&self, _: &str, _: u32, cancel: &CancellationToken) -> Result<(), Failure> {
            if cancel.is_cancelled() {
                return Err(Failure::Cancelled);
            }
            thread::sleep(Duration::from_millis(25));
            Ok(())
        }
    }

    fn serve(controller: &mut ControllerPipe, handler: &impl Handler, stop: &AtomicBool) {
        while !stop.load(Ordering::Acquire) {
            let Ok(mut connection) = controller.accept() else {
                continue;
            };
            while connection.serve_next(handler).is_ok() {}
        }
    }

    /// Connects, waiting while the single pipe instance is still serving a closed connection.
    fn connect(rendezvous: &ControllerRendezvous) -> Client<'_> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match Client::connect(rendezvous) {
                Ok(client) => return client,
                Err(error) if Instant::now() >= deadline => panic!("connect failed: {error}"),
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// Stops the server loop even when an assertion fails, so the test reports instead of hanging.
    struct StopOnDrop<'a>(&'a AtomicBool);

    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    fn finish(stop: &AtomicBool, rendezvous: &ControllerRendezvous) {
        stop.store(true, Ordering::Release);
        // Wake a pending accept so the server observes the stop flag promptly.
        drop(Client::connect(rendezvous));
    }

    fn request(
        client: &Client<'_>,
        id: &str,
        generation: u64,
        op: Operation,
        rev: Option<u64>,
        payload: Value,
    ) -> Envelope {
        client
            .session()
            .request(id.into(), generation, op, rev, payload)
    }

    fn namespace(tag: &str) -> String {
        format!("cor010-{tag}-{}", std::process::id())
    }

    #[test]
    fn transport_replay_of_an_apply_id_returns_one_commit_and_one_host() {
        let mut controller = ControllerPipe::bind(&namespace("apply")).unwrap();
        let rendezvous = controller.rendezvous().unwrap();
        let handler = ControllerCommands::new(state(), Permissions::ALL, NoStaging);
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| serve(&mut controller, &handler, &stop));
            let _guard = StopOnDrop(&stop);
            let mut client = connect(&rendezvous);
            let import = request(
                &client,
                "import-a",
                0,
                Operation::PackageImport,
                Some(0),
                json!({"package_id":"pkg-a","units":3}),
            );
            let mut progress = Vec::new();
            assert!(matches!(
                client.execute(&import, |p| progress.push(p)).unwrap(),
                Ok(Outcome::Succeeded {
                    revision: Some(1),
                    ..
                })
            ));
            assert!(progress.windows(2).all(|w| w[0] < w[1]));
            let apply = request(
                &client,
                "apply-a",
                0,
                Operation::WallpaperApply,
                Some(1),
                json!({"display_id":"display-1","package_id":"pkg-a"}),
            );
            let first = client.execute(&apply, |_| {}).unwrap();
            assert!(matches!(
                first,
                Ok(Outcome::Succeeded {
                    revision: Some(2),
                    ..
                })
            ));
            // Same connection and a fresh connection: the replay returns the recorded final.
            assert_eq!(client.execute(&apply, |_| {}).unwrap(), first);
            drop(client);
            let mut client = connect(&rendezvous);
            let mut replay = request(
                &client,
                "apply-a",
                0,
                Operation::WallpaperApply,
                Some(1),
                json!({"display_id":"display-1","package_id":"pkg-a"}),
            );
            assert_eq!(client.execute(&replay, |_| {}).unwrap(), first);
            // Changing the payload under the same ID is an idempotency conflict.
            replay.payload = json!({"display_id":"display-2","package_id":"pkg-a"});
            assert_eq!(
                client.execute(&replay, |_| {}).unwrap(),
                Err(Rejection::IdempotencyConflict)
            );
            // A new ID with the stale revision conflicts deterministically with the current one.
            let concurrent = request(
                &client,
                "apply-b",
                0,
                Operation::WallpaperApply,
                Some(1),
                json!({"display_id":"display-1","package_id":"pkg-a"}),
            );
            for _ in 0..2 {
                assert_eq!(
                    client.execute(&concurrent, |_| {}).unwrap(),
                    Err(Rejection::RevisionConflict {
                        current_revision: 2
                    })
                );
            }
            {
                let mut state = handler.state().unwrap();
                assert_eq!(state.revision(), 2);
                let due = state.hosts_mut().due_launches(Instant::now());
                assert_eq!(due.len(), 1, "one assignment, one host launch");
                state.hosts_mut().attach(due[0], layout()).unwrap();
                assert_eq!(state.hosts().host_count(), 1);
            }
            let status = request(
                &client,
                "status-1",
                0,
                Operation::WallpaperStatus,
                None,
                json!({}),
            );
            let Ok(Outcome::Succeeded { result, .. }) = client.execute(&status, |_| {}).unwrap()
            else {
                panic!("status failed");
            };
            assert_eq!(result["revision"], json!(2));
            assert_eq!(result["assignments"][0]["host"], json!("connected"));
            drop(client);
            finish(&stop, &rendezvous);
        });
    }

    #[test]
    fn disconnect_mid_import_exposes_durable_state_without_committing() {
        let mut controller = ControllerPipe::bind(&namespace("import")).unwrap();
        let rendezvous = controller.rendezvous().unwrap();
        let handler = ControllerCommands::new(state(), Permissions::ALL, SlowStaging);
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| serve(&mut controller, &handler, &stop));
            let _guard = StopOnDrop(&stop);
            let mut client = connect(&rendezvous);
            let import = request(
                &client,
                "import-slow",
                0,
                Operation::PackageImport,
                Some(0),
                json!({"package_id":"pkg-slow","units":200}),
            );
            // The caller dies after the first progress event: its pipe is dropped mid-import.
            let died = catch_unwind(AssertUnwindSafe(|| {
                client.execute(&import, |_| panic!("caller terminated"))
            }));
            assert!(died.is_err());
            assert!(matches!(
                client.execute(&import, |_| {}),
                Err(Error::Disconnected)
            ));
            drop(client);

            // Reconnect and replay the same request: the durable final comes back without
            // rerunning the job, and nothing was committed.
            let mut client = connect(&rendezvous);
            let replay = request(
                &client,
                "import-slow",
                0,
                Operation::PackageImport,
                Some(0),
                json!({"package_id":"pkg-slow","units":200}),
            );
            let deadline = Instant::now() + Duration::from_secs(20);
            let outcome = loop {
                match client.execute(&replay, |_| {}).unwrap() {
                    // The old worker is still observing the disconnect.
                    Err(Rejection::Busy) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(50));
                    }
                    other => break other,
                }
            };
            assert_eq!(
                outcome,
                Ok(Outcome::Failed {
                    reason: Failure::Disconnected
                })
            );
            assert_eq!(Recovery::after_result(&outcome), Recovery::Done);
            let status = request(
                &client,
                "status-job",
                0,
                Operation::WallpaperStatus,
                None,
                json!({"job":"import-slow"}),
            );
            let Ok(Outcome::Succeeded { result, .. }) = client.execute(&status, |_| {}).unwrap()
            else {
                panic!("status failed");
            };
            assert_eq!(
                result["status"],
                json!({"state":"failed","reason":"disconnected"})
            );
            {
                let state = handler.state().unwrap();
                assert!(!state.is_installed("pkg-slow"));
                assert_eq!(state.revision(), 0);
            }

            // Cancellation on the owning connection is also durable and commits nothing.
            let cancelled = request(
                &client,
                "import-cancel",
                0,
                Operation::PackageImport,
                Some(0),
                json!({"package_id":"pkg-slow","units":200}),
            );
            let signal = CancellationToken::new();
            let result = client
                .execute_cancellable(&cancelled, "cancel-1", &signal, |_| signal.cancel())
                .unwrap();
            assert_eq!(
                result,
                Ok(Outcome::Failed {
                    reason: Failure::Cancelled
                })
            );
            drop(client);
            assert_eq!(
                handler.state().unwrap().job("import-cancel").unwrap().state,
                JobState::Failed {
                    reason: Failure::Cancelled
                }
            );
            assert!(!handler.state().unwrap().is_installed("pkg-slow"));
            finish(&stop, &rendezvous);
        });
    }

    #[test]
    fn authorization_and_stale_endpoints_are_refused() {
        let name = namespace("stale");
        let mut controller = ControllerPipe::bind(&name).unwrap();
        let stale = controller.rendezvous().unwrap();
        let handler = ControllerCommands::new(state(), Permissions::READ_ONLY, NoStaging);
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| serve(&mut controller, &handler, &stop));
            let _guard = StopOnDrop(&stop);
            let mut client = connect(&stale);
            let apply = request(
                &client,
                "apply-ro",
                0,
                Operation::WallpaperApply,
                Some(0),
                json!({"display_id":"display-1","package_id":"pkg"}),
            );
            assert_eq!(
                client.execute(&apply, |_| {}).unwrap(),
                Err(Rejection::Unauthorized)
            );
            let list = request(&client, "list", 0, Operation::DisplaysList, None, json!({}));
            assert!(matches!(
                client.execute(&list, |_| {}).unwrap(),
                Ok(Outcome::Succeeded { .. })
            ));
            drop(client);
            finish(&stop, &stale);
        });
        drop(controller);
        // The old endpoint does not lead to a new controller, and a new controller's state does
        // not accept the old one's assignment generations or revisions as current.
        assert!(Client::connect(&stale).is_err());
        let mut controller = ControllerPipe::bind(&name).unwrap();
        let fresh = controller.rendezvous().unwrap();
        assert!(Client::connect(&stale).is_err());
        let handler = ControllerCommands::new(state(), Permissions::ALL, NoStaging);
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| serve(&mut controller, &handler, &stop));
            let _guard = StopOnDrop(&stop);
            let mut client = connect(&fresh);
            let pause = request(
                &client,
                "pause-old",
                1,
                Operation::WallpaperPause,
                Some(0),
                json!({"display_id":"display-1"}),
            );
            assert_eq!(
                client.execute(&pause, |_| {}).unwrap(),
                Err(Rejection::StaleGeneration)
            );
            drop(client);
            finish(&stop, &fresh);
        });
    }
}
