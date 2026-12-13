use std::ffi::OsString;
use std::os::windows::io::AsRawHandle;
use std::thread;
use std::time::Instant;

use ascii_core::AssignmentId;
use ascii_runtime::ResourceLimits;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

use super::*;
use crate::rendezvous::BOOTSTRAP_PREFIX;
use crate::{ControllerPipe, ControllerRendezvous};

const FIXTURE: &str = "section::tests::frame_host_fixture";
const FIXTURE_MARKER: &str = "frame-host-args-";
const GENERATION: u64 = 7;
const OLD: [u8; 6] = [1, 2, 3, 4, 5, 6];
const NEXT: [u8; 6] = [7, 8, 9, 10, 11, 12];

fn namespace(parent: u32, mode: &str) -> String {
    format!("ascii-section-{mode}-{parent}")
}

fn preset() -> FrameLayout {
    FrameLayout::new(
        19,
        GENERATION,
        2,
        4096,
        FrameTimestampRange {
            first_ns: 10,
            last_ns: 40,
        },
    )
    .unwrap()
}

fn budget() -> Budget {
    Budget::new(4096, 4096, 4096)
}

fn resources() -> ResourceBudget {
    ResourceBudget::new(ResourceLimits::new(1, 0, 3, 1 << 20, 0))
}

fn launch(controller: &ControllerPipe, mode: &str) -> OwnedHost {
    // libtest consumes the fixture selector and final inherited bootstrap as nonmatching
    // --skip filters. The fixture never discovers the parent or opens a PID from arguments.
    let marker = format!("{FIXTURE_MARKER}{mode}");
    let args = [
        "--ignored",
        "--exact",
        FIXTURE,
        "--skip",
        marker.as_str(),
        "--skip",
    ]
    .map(OsString::from);
    controller
        .spawn_host(
            AssignmentId::new([1; 16]).unwrap(),
            &std::env::current_exe().unwrap(),
            &args,
        )
        .unwrap()
}

fn frame(publication_id: u64) -> FrameDescriptor {
    FrameDescriptor {
        slot_id: 1,
        pool_identity: 19,
        generation: GENERATION,
        width: 2,
        height: 1,
        row_stride: 6,
        format: PixelFormat::rgb8(),
        color: ColorDescription::srgb(AlphaMode::Opaque),
        orientation: RasterOrientation::TopDown,
        byte_length: 6,
        mapped_offset: 4096,
        media_timestamp_ns: 15,
        publication_id,
    }
}

fn wait_for_success(process: &OwnedHandle) {
    let mut exit_code = u32::MAX;
    // SAFETY: This handle pins the explicitly test-owned child across a finite wait/query.
    unsafe {
        assert_eq!(
            WaitForSingleObject(process.as_raw_handle(), 5_000),
            WAIT_OBJECT_0
        );
        assert_ne!(
            GetExitCodeProcess(process.as_raw_handle(), &mut exit_code),
            0
        );
    }
    assert_eq!(
        exit_code, 0,
        "frame host asserts its private copy and lease resources before exit"
    );
}

#[test]
fn readonly_cross_process_frames_cannot_reuse_a_slot_before_authenticated_release() {
    let mut controller = ControllerPipe::bind(&namespace(std::process::id(), "flow")).unwrap();
    let host = launch(&controller, "flow");
    let child = host.process_handle().try_clone_to_owned().unwrap();
    let mut host = Some(host);
    let resources = resources();
    let cancellation = CancellationToken::new();
    let mut sender = controller
        .accept()
        .unwrap()
        .attach_frames(&mut host, preset(), &resources, budget())
        .unwrap();
    assert!(host.is_none());
    assert_eq!(
        resources.snapshot().memory.cpu_bytes,
        section_extent(preset()).unwrap() as u64
    );
    let first = frame(1);
    let second = frame(2);
    assert!(matches!(
        sender.publish(
            FrameDescriptor {
                generation: GENERATION - 1,
                ..first
            },
            &OLD,
            &cancellation
        ),
        Err(SectionError::Frame(FrameError::StaleOwner))
    ));
    sender.publish(first, &OLD, &cancellation).unwrap();
    assert_eq!(resources.snapshot().outputs, 1);
    assert!(matches!(
        sender.publish(second, &NEXT, &cancellation),
        Err(SectionError::Frame(FrameError::InvalidState))
    ));
    assert_eq!(sender.receive_release().unwrap(), first);
    assert_eq!(resources.snapshot().outputs, 0);
    assert!(matches!(
        sender.publish(first, &OLD, &cancellation),
        Err(SectionError::Frame(FrameError::InvalidState))
    ));
    sender.publish(second, &NEXT, &cancellation).unwrap();
    assert_eq!(sender.receive_release().unwrap(), second);
    // The third snapshot is intentionally abandoned. The fixture verifies its local cleanup
    // and exits normally; the producer still must not treat abandonment as a release.
    sender.publish(frame(3), &OLD, &cancellation).unwrap();
    wait_for_success(&child);
    assert!(sender.receive_release().is_err());
    assert!(matches!(
        sender.publish(frame(4), &NEXT, &cancellation),
        Err(SectionError::Transport(Error::Disconnected))
    ));
    assert_eq!(resources.snapshot().memory, MemoryUsage::default());
    assert_eq!(resources.snapshot().outputs, 0);
}

#[test]
fn authenticated_same_logon_process_cannot_attach_another_owned_hosts_section() {
    let pid = std::process::id();
    let name = namespace(pid, "wrong");
    let mut controller = ControllerPipe::bind(&name).unwrap();
    let mut host = Some(launch(&controller, "wrong"));
    let rendezvous = controller.rendezvous().unwrap();
    thread::scope(|scope| {
        let producer = scope.spawn(move || {
            let resources = resources();
            let result = controller.accept().unwrap().attach_frames(
                &mut host,
                preset(),
                &resources,
                budget(),
            );
            assert!(matches!(
                result,
                Err(SectionError::Rejected(Rejection::Unauthorized))
            ));
            assert!(!host.as_ref().unwrap().wait(Duration::ZERO).unwrap());
            assert_eq!(resources.snapshot().memory, MemoryUsage::default());
        });
        let result = Client::connect(&rendezvous).unwrap().attach_frames(
            "attach".into(),
            preset(),
            &resources(),
            budget(),
        );
        assert!(matches!(
            result,
            Err(SectionError::Rejected(Rejection::Unauthorized))
        ));
        producer.join().unwrap();
    });
}

#[test]
fn consumer_rejects_stale_generation_and_extent_before_snapshot() {
    for mode in ["stale", "extent"] {
        let mut controller = ControllerPipe::bind(&namespace(std::process::id(), mode)).unwrap();
        let host = launch(&controller, mode);
        let child = host.process_handle().try_clone_to_owned().unwrap();
        let mut host = Some(host);
        let mut sender = controller
            .accept()
            .unwrap()
            .attach_frames(&mut host, preset(), &resources(), budget())
            .unwrap();
        // The real producer method rejects these; write only test-owned malformed metadata
        // to exercise the independent child validation. The section bytes remain untouched.
        let mut invalid = WireFrame::from_validated(frame(1));
        if mode == "stale" {
            invalid.key.generation -= 1;
        } else {
            invalid.byte_length = u64::MAX;
        }
        sender.conn.as_mut().unwrap().frame_send(&invalid).unwrap();
        wait_for_success(&child);
        sender.disconnect().unwrap();
    }
}

#[test]
fn short_native_section_cannot_satisfy_the_expected_provisioned_extent() {
    let mode = "short";
    let layout = preset();
    let mut controller = ControllerPipe::bind(&namespace(std::process::id(), mode)).unwrap();
    let host = launch(&controller, mode);
    let child = host.process_handle().try_clone_to_owned().unwrap();
    let mut connection = controller.accept().unwrap();
    let request: Envelope = connection.frame_receive().unwrap();
    // SAFETY: Both handles pin the disposable test child. The partial section below has no
    // contents other than zeroes and can only be duplicated to that owned process.
    assert_ne!(
        unsafe {
            CompareObjectHandles(
                connection.frame_peer().as_handle().as_raw_handle(),
                host.process_handle().as_raw_handle(),
            )
        },
        0
    );
    let mut info = SYSTEM_INFO::default();
    // SAFETY: Writable local SYSTEM_INFO buffer.
    unsafe { GetSystemInfo(&mut info) };
    let mut remote = null_mut();
    // SAFETY: Disposable anonymous page-file mapping; offset zero and size exactly one page.
    let short = owned(unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            null(),
            PAGE_READWRITE | SEC_COMMIT,
            0,
            info.dwPageSize,
            null(),
        )
    })
    .unwrap();
    assert!(section_extent(layout).unwrap() > info.dwPageSize as usize);
    connection
        .accept_frames_request(&request.request_id)
        .unwrap();
    // SAFETY: Only the authenticated fixture process receives a read-only handle to our short section.
    require(unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            short.as_raw_handle(),
            host.process_handle().as_raw_handle(),
            &mut remote,
            FILE_MAP_READ,
            0,
            0,
        )
    })
    .unwrap();
    connection
        .frame_send(&Offer {
            layout,
            handle: remote as usize,
            nonce: [3; SECTION_HEADER_BYTES],
        })
        .unwrap();
    wait_for_success(&child);
}

#[test]
fn ambiguous_handoff_retires_only_the_verified_child_and_drops_the_charge() {
    let mode = "unready";
    let mut controller = ControllerPipe::bind(&namespace(std::process::id(), mode)).unwrap();
    let host = launch(&controller, mode);
    let child = host.process_handle().try_clone_to_owned().unwrap();
    let mut host = Some(host);
    let resources = resources();
    let result =
        controller
            .accept()
            .unwrap()
            .attach_frames(&mut host, preset(), &resources, budget());
    assert!(matches!(
        result,
        Err(SectionError::Transport(Error::InvalidFrame))
    ));
    assert!(host.is_none());
    // SAFETY: Zero-time probe on the originally spawned fixture child, pinned by its own handle.
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    assert_eq!(resources.snapshot().memory, MemoryUsage::default());
}

#[test]
fn wrong_publication_release_retires_the_channel_instead_of_freeing_its_slot() {
    let mode = "stale-release";
    let mut controller = ControllerPipe::bind(&namespace(std::process::id(), mode)).unwrap();
    let host = launch(&controller, mode);
    let child = host.process_handle().try_clone_to_owned().unwrap();
    let mut host = Some(host);
    let resources = resources();
    let mut sender = controller
        .accept()
        .unwrap()
        .attach_frames(&mut host, preset(), &resources, budget())
        .unwrap();
    let cancellation = CancellationToken::new();
    sender.publish(frame(1), &OLD, &cancellation).unwrap();
    assert!(matches!(
        sender.receive_release(),
        Err(SectionError::Frame(FrameError::StaleOwner))
    ));
    assert!(matches!(
        sender.publish(frame(2), &NEXT, &cancellation),
        Err(SectionError::Transport(Error::Disconnected))
    ));
    // SAFETY: The actual owned child was retained by the test; no process lookup or termination here.
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    assert_eq!(resources.snapshot().memory, MemoryUsage::default());
    assert_eq!(resources.snapshot().outputs, 0);
}

#[test]
fn timed_out_section_charge_survives_listener_replacement_until_its_host_exits() {
    let name = namespace(std::process::id(), "retire");
    let mut listener = ControllerPipe::bind(&name).unwrap();
    let host = launch(&listener, "retire");
    let pinned = host.process_handle().try_clone_to_owned().unwrap();
    // The extra handle belongs solely to this fixture. It delays kill-on-last-job-close
    // deterministically without delaying kernel scheduling or manipulating an unrelated process.
    let keep_child_alive = host.retain_job_for_fixture().unwrap();
    let mut host = Some(host);
    let extent = section_extent(preset()).unwrap() as u64;
    let ledger = ResourceBudget::new(ResourceLimits::new(1, 0, 3, extent, 0));
    {
        let mut sender = listener
            .accept()
            .unwrap()
            .attach_frames(&mut host, preset(), &ledger, budget())
            .unwrap();
        assert!(matches!(
            sender.disconnect_with_timeout(Duration::ZERO),
            Err(SectionError::Transport(Error::TimedOut))
        ));
    }
    assert!(matches!(listener.accept(), Err(Error::TimedOut)));
    drop(listener);
    assert_eq!(ledger.snapshot().memory.cpu_bytes, extent);

    let mut replacement = ControllerPipe::bind(&name).unwrap();
    let shared = ledger.clone();
    {
        let mut other_host = Some(launch(&replacement, "retire-denied"));
        let refused = replacement.accept().unwrap().attach_frames(
            &mut other_host,
            preset(),
            &shared,
            budget(),
        );
        assert!(matches!(
            refused,
            Err(SectionError::Resources(RuntimeError::MemoryBudgetExceeded))
        ));
    }
    // SAFETY: This is the exact earlier fixture process, retained through both listener lifetimes.
    assert_eq!(
        unsafe { WaitForSingleObject(pinned.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    assert_eq!(ledger.snapshot().memory.cpu_bytes, extent);
    drop(keep_child_alive);
    // SAFETY: Closing the last handle to the fixture's private job terminates its tree.
    assert_eq!(
        unsafe { WaitForSingleObject(pinned.as_raw_handle(), 5_000) },
        WAIT_OBJECT_0
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while ledger.snapshot().memory.cpu_bytes != 0 {
        assert!(
            Instant::now() < deadline,
            "the reaper must release the permit after pinned process exit"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let mut next_host = Some(launch(&replacement, "retire"));
    let mut sender = replacement
        .accept()
        .unwrap()
        .attach_frames(&mut next_host, preset(), &shared, budget())
        .unwrap();
    assert_eq!(ledger.snapshot().memory.cpu_bytes, extent);
    sender.disconnect().unwrap();
    assert_eq!(ledger.snapshot().memory.cpu_bytes, 0);
}

#[test]
#[ignore = "private test-owned host fixture launched with an explicit launcher and section case"]
fn frame_host_fixture() {
    let mode = std::env::args()
        .find_map(|arg| arg.strip_prefix(FIXTURE_MARKER).map(str::to_owned))
        .unwrap();
    let mode = mode.as_str();
    if mode == "wrong" {
        thread::sleep(Duration::from_secs(15));
        return;
    }
    let argument = std::env::args()
        .find(|arg| arg.starts_with(BOOTSTRAP_PREFIX))
        .unwrap();
    // SAFETY: This fixture is started by ControllerPipe::spawn_host. Its one bootstrap is
    // the query/wait handle placed on that launch's inherited handle allow-list.
    let rendezvous = unsafe { ControllerRendezvous::from_inherited_argument(&argument) }.unwrap();
    let client = Client::connect(&rendezvous).unwrap();
    let resources = resources();
    let cancellation = CancellationToken::new();
    if mode == "unready" {
        let (mut pipe, owner, session) = client.into_frame_parts().unwrap();
        pipe.send(&Envelope {
            protocol_version: PROTOCOL_VERSION,
            session_id: session.id().into(),
            request_id: "attach".into(),
            generation: GENERATION,
            operation: ATTACH.into(),
            expected_revision: None,
            payload: serde_json::to_value(preset()).unwrap(),
        })
        .unwrap();
        assert!(matches!(
            pipe.receive::<Response>(|_| owner.ensure_alive()).unwrap(),
            Response::Ack {
                acknowledgement: Acknowledgement::Accepted { replayed: false },
                ..
            }
        ));
        let mut offer: Offer = pipe.receive(|_| owner.ensure_alive()).unwrap();
        // SAFETY: This is the actual duplicated mapping handle in the test child. A writable
        // view must be denied by the kernel before any additional local policy validation.
        let writable = unsafe {
            MapViewOfFile(
                offer.handle as HANDLE,
                FILE_MAP_WRITE,
                0,
                0,
                section_extent(preset()).unwrap(),
            )
        };
        if !writable.Value.is_null() {
            // SAFETY: Release the unexpected view before failing the fixture.
            unsafe { UnmapViewOfFile(writable) };
            panic!("the duplicated access mask permitted a writable view");
        }
        offer.nonce[0] ^= 1;
        pipe.send(&Control {
            session: session.id(),
            message: ControlMessage::Ready { nonce: offer.nonce },
        })
        .unwrap();
        thread::sleep(Duration::from_secs(15)); // The controller closes this private job first.
        panic!("controller did not retire the host after the invalid receipt");
    }
    let attached = client.attach_frames("attach".into(), preset(), &resources, budget());
    if mode == "retire-denied" {
        assert!(matches!(
            attached,
            Err(SectionError::Transport(Error::Io(_) | Error::Disconnected))
        ));
        return;
    }
    if mode == "retire" {
        let receiver = attached.unwrap();
        // Hold the real mapping across the pipe close. Normally job close kills us
        // immediately; the timeout fixture controls when its last job handle is closed.
        thread::sleep(Duration::from_secs(15));
        drop(receiver);
        return;
    }
    if mode == "short" {
        assert!(matches!(
            attached,
            Err(SectionError::Transport(Error::Io(_))
                | SectionError::Frame(FrameError::InvalidExtent))
        ));
        assert_eq!(resources.snapshot().memory, MemoryUsage::default());
        return;
    }
    let mut receiver = attached.unwrap();
    if mode == "stale-release" {
        let lease = receiver.receive_frame(&cancellation).unwrap();
        let mut key = FrameKey::from(lease.descriptor());
        key.publication_id += 1;
        lease
            .owner
            .pipe
            .as_mut()
            .unwrap()
            .send(&Control {
                session: lease.owner.session.id(),
                message: ControlMessage::Release { key },
            })
            .unwrap();
        thread::sleep(Duration::from_secs(15));
        panic!("controller did not retire the host after the stale release");
    }
    if matches!(mode, "stale" | "extent") {
        let rejected = receiver.receive_frame(&cancellation);
        if mode == "stale" {
            assert!(matches!(
                rejected,
                Err(SectionError::Frame(FrameError::StaleOwner))
            ));
        } else {
            assert!(matches!(
                rejected,
                Err(SectionError::Frame(FrameError::InvalidExtent))
            ));
        }
        assert_eq!(resources.snapshot().memory, MemoryUsage::default());
        assert_eq!(resources.snapshot().outputs, 0);
        return;
    }
    assert_eq!(mode, "flow");
    assert_eq!(resources.snapshot().memory.cpu_bytes, 4096);
    for (publication, pixels) in [(1, OLD), (2, NEXT), (3, OLD)] {
        let mut lease = receiver.receive_frame(&cancellation).unwrap();
        assert_eq!(resources.snapshot().outputs, 1);
        assert_eq!(lease.descriptor(), frame(publication));
        assert_eq!(
            lease.raster(&cancellation).unwrap().readable_pixels(),
            &pixels
        );
        if publication < 3 {
            lease.release().unwrap();
        } else {
            drop(lease);
        }
        assert_eq!(resources.snapshot().outputs, 0);
    }
    assert!(matches!(
        receiver.receive_frame(&cancellation),
        Err(SectionError::Frame(FrameError::Disconnected))
    ));
    assert_eq!(resources.snapshot().memory, MemoryUsage::default());
}
