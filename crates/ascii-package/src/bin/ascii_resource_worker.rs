//! Restricted resource-worker process (PKG-007).
//!
//! Reads one request frame from standard input, validates the resource with the bounded
//! decoders inside this process, writes one reply frame to standard output and exits. It
//! opens no file, takes no arguments and reads no environment. The controller starts it in an
//! AppContainer with no capabilities inside a restrictive Job Object (Windows).

// GUI subsystem: a console-subsystem child fails console initialization inside the
// AppContainer (STATUS_DLL_INIT_FAILED). Standard handles still come from STARTUPINFO.
#![windows_subsystem = "windows"]

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let exit = ascii_package::worker_protocol::serve_resource_request(
        &mut io::stdin().lock(),
        &mut io::stdout().lock(),
    );
    ExitCode::from(exit as u8)
}
