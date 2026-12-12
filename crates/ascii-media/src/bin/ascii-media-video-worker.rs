#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    // SAFETY: the packaged launcher provides the private pipe and duplicates its read-only
    // section into this worker. The worker checks its job limits before mapping any media.
    unsafe { ascii_media::video::__run_worker() }
}
