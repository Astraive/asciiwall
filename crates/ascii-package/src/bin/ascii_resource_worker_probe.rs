//! Test-only probe for the restricted resource-worker launcher (PKG-007).
//!
//! It is started exactly like `ascii-resource-worker` (same launcher, sandbox, job and pipes)
//! and reads the same request frame, then acts on the payload instead of decoding it:
//!
//! * `crash`, `hang`, `spin`, `garbage`, `flood`: fault injection for the controller;
//! * `probe\n<sentinel file>\n<loopback port>\n<memory limit>`: attempts operations the
//!   sandbox must deny and prints one `check=outcome` line per attempt.
//!
//! Only self-owned resources created by the test are touched: the sentinel file, a sibling
//! next to it, a loopback listener, a reserved `.invalid` name and `cmd.exe /c exit`.

// GUI subsystem: a console-subsystem child fails console initialization inside the
// AppContainer (STATUS_DLL_INIT_FAILED). Standard handles still come from STARTUPINFO.
#![windows_subsystem = "windows"]

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::process::ExitCode;
use std::time::Duration;

use ascii_package::worker_protocol::decode_request_header;

const HEADER_BYTES: usize = 4 + 2 + 1 + 1 + 8 + 9 * 8 + 8;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_CHILD_PROCESS_BLOCKED: i32 = 367;
const WSAEACCES: i32 = 10013;

/// `contained` only for an explicit denial code; any other failure is `inconclusive` with its
/// OS error code, and success is `escaped`.
fn classify_io(result: io::Result<()>, denied: &[i32]) -> String {
    match result {
        Ok(()) => "escaped".into(),
        Err(error)
            if error
                .raw_os_error()
                .is_some_and(|code| denied.contains(&code)) =>
        {
            "contained".into()
        }
        Err(error) => format!(
            "inconclusive os_error={}",
            error
                .raw_os_error()
                .map_or_else(|| format!("{:?}", error.kind()), |code| code.to_string())
        ),
    }
}

fn probe(spec: &str) -> String {
    let mut lines = spec.lines();
    let _ = lines.next();
    let sentinel = lines.next().unwrap_or_default().to_owned();
    let port: u16 = lines.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let memory: u64 = lines.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    let mut report = String::new();

    let read = std::fs::read(&sentinel).map(|_| ());
    report.push_str(&format!(
        "unrelated_file_read={}\n",
        classify_io(read, &[ERROR_ACCESS_DENIED])
    ));
    let sibling = format!("{sentinel}.written");
    let write = std::fs::write(&sibling, b"escaped");
    if write.is_ok() {
        let _ = std::fs::remove_file(&sibling);
    }
    report.push_str(&format!(
        "unrelated_file_write={}\n",
        classify_io(write, &[ERROR_ACCESS_DENIED])
    ));
    let nested = std::path::Path::new(&sentinel)
        .parent()
        .map_or(Err(io::ErrorKind::NotFound.into()), |dir| {
            std::fs::read_dir(dir).map(|_| ())
        });
    report.push_str(&format!(
        "nested_media_io={}\n",
        classify_io(nested, &[ERROR_ACCESS_DENIED])
    ));

    let cmd = std::env::var("SystemRoot")
        .map(|root| format!("{root}\\System32\\cmd.exe"))
        .unwrap_or_else(|_| "cmd.exe".into());
    // Stdio::null opens the NUL device before spawn, which can be denied independently
    // of child creation. Use private pipes rather than inherit the worker protocol handles.
    let child = std::process::Command::new(cmd)
        .args(["/c", "exit", "0"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map(|mut child| {
            let _ = child.kill();
            let _ = child.wait();
        });
    report.push_str(&format!(
        "child_process_creation={}\n",
        classify_io(child, &[ERROR_ACCESS_DENIED, ERROR_CHILD_PROCESS_BLOCKED])
    ));

    let connect = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(2),
    )
    .map(|_| ());
    report.push_str(&format!(
        "network_connect={}\n",
        classify_io(connect, &[WSAEACCES])
    ));
    let dns = ("asciiwall-pkg007-dns-probe.invalid", 80)
        .to_socket_addrs()
        .map(|_| ());
    report.push_str(&format!(
        "dns_resolution={}\n",
        classify_io(dns, &[WSAEACCES])
    ));

    // Commit (and touch) more than the job's memory limit.
    let want = usize::try_from(memory.saturating_add(64 * 1024 * 1024)).unwrap_or(usize::MAX);
    let mut block: Vec<u8> = Vec::new();
    let memory_outcome = match block.try_reserve_exact(want) {
        Err(_) => "contained",
        Ok(()) => {
            block.resize(want, 1);
            "escaped"
        }
    };
    drop(block);
    report.push_str(&format!("memory_exhaustion={memory_outcome}\n"));
    report
}

fn main() -> ExitCode {
    let mut input = Vec::new();
    if io::stdin().lock().read_to_end(&mut input).is_err() || input.len() < HEADER_BYTES {
        return ExitCode::from(64);
    }
    let Ok(header) = decode_request_header(&input[..HEADER_BYTES]) else {
        return ExitCode::from(64);
    };
    let payload = &input[HEADER_BYTES..];
    if payload.len() as u64 != header.payload_bytes {
        return ExitCode::from(64);
    }
    let text = String::from_utf8_lossy(payload);
    let mut out = io::stdout().lock();
    match text.lines().next().unwrap_or_default() {
        "crash" => std::process::abort(),
        "hang" => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        "spin" => {
            let mut x: u64 = 1;
            loop {
                x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1));
            }
        }
        "garbage" => {
            let _ = out.write_all(b"not a reply");
        }
        "flood" => {
            let block = vec![b'x'; 64 * 1024];
            for _ in 0..64 {
                if out.write_all(&block).is_err() {
                    break;
                }
            }
        }
        "probe" => {
            let _ = out.write_all(probe(&text).as_bytes());
        }
        _ => return ExitCode::from(64),
    }
    let _ = out.flush();
    ExitCode::SUCCESS
}
