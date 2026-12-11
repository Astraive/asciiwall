#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    // SAFETY: the packaged worker's contract is to be launched with the parent-owned
    // immutable section. The worker independently requires the hardened job limits
    // before accessing any media bytes.
    unsafe { ascii_media::video::__run_worker() }
}
