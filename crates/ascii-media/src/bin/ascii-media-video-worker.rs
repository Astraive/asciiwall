#![windows_subsystem = "windows"]

fn main() {
    // SAFETY: the packaged launcher provides the private pipe and duplicates its read-only
    // section into this worker. The worker checks its job limits before mapping any media.
    std::process::exit(unsafe { ascii_media::video::__run_worker() });
}
