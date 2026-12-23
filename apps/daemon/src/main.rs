#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod font_geometry;

#[cfg(windows)]
mod desktop_control;

#[cfg(windows)]
mod install_windows;

#[cfg(windows)]
mod package_open;

#[cfg(windows)]
mod library_scenes;

#[cfg(windows)]
mod shell_state;

#[cfg(windows)]
mod desktop_shell;

#[cfg(windows)]
mod tray;

#[cfg(windows)]
mod shutdown;

#[cfg(windows)]
mod startup;

#[cfg(windows)]
mod pacing;

#[cfg(windows)]
mod measure;

#[cfg(windows)]
mod visibility;

#[cfg(windows)]
mod daemon_settings;

#[cfg(windows)]
mod desktop {
    use std::{
        error::Error,
        ffi::c_void,
        io::{self, Read},
        path::{Path, PathBuf},
        ptr::{null, null_mut},
        sync::Arc,
        time::{Duration, Instant},
    };

    use ascii_convert::{GlyphRepertoire, GlyphTable, build_glyph_table};
    use ascii_core::{
        AsciiCell, AsciiFrame, Budget, CancellationToken, FrameMetadata, Generation, GlyphTableId,
        MonitorId,
        coordinates::{DisplayRoutingMode, OutputRotation, TopologySnapshot},
    };
    use ascii_platform::{
        CapabilityFeature, CapabilityReason, CapabilityScope, Confidence, FeedEvent, HostAdapter,
        HostEvent, HostEventBatch, HostHealth, HostStateSnapshot, MAX_WINDOWS_HOST_DISPLAYS,
        ObservationReason, PointerInputSource, PointerInteraction, ProbeStatus,
        StaticWallpaperConsent, SurfaceLease, SurfaceLeaseError, WindowsDisplayError, WindowsHost,
        WindowsHostConfig, WindowsHostError, WindowsObserver, WindowsObserverConsent,
        WindowsOutputBounds, WindowsOutputDescriptor, build_windows_topology,
        capture_static_wallpaper, restore_static_wallpaper,
    };
    use ascii_render::{PresentOutcome, RecoverableReason, SkippedReason};
    use ascii_runtime::{
        cancel::{CancelLevel, CancelScope},
        refresh::RefreshScope,
        startup::{LaunchDecision, LaunchRequest, SafeModeReason, StartupGuard},
    };
    use ascii_scene::{ApprovedSnapshots, SceneParameters, SceneResourceBudget};
    use windows_sys::Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
            MonitorFromPoint,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                GWLP_USERDATA, GetWindowLongPtrW, IDNO, IDYES, MB_ICONERROR, MB_ICONINFORMATION,
                MB_ICONWARNING, MB_OK, MB_YESNOCANCEL, MSG, MessageBoxW, PM_REMOVE, PeekMessageW,
                RegisterClassExW, SetWindowLongPtrW, TranslateMessage, WM_CLOSE, WM_DESTROY,
                WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_NCCREATE, WM_NCDESTROY,
                WM_QUERYENDSESSION, WM_SETTINGCHANGE, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    };

    include!("desktop_scenes.rs");
    include!("desktop_input.rs");
    include!("daemon_window.rs");

    const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
    // Bounds the glyph raster and each display's software surface (4 bytes per pixel): one
    // 8K output (7680 x 4320) fits. It is a ceiling checked before allocation, not a reservation.
    const MAX_RASTER_BYTES: u64 = 128 * 1024 * 1024;
    // MON-004: frames are sized per display by the quality profile; the presenter keeps three
    // copies of a frame's cell records, so the largest profile's frame bytes bound every frame.
    const LIVE_PROFILE: ascii_runtime::quality::QualityProfile =
        ascii_runtime::quality::QualityProfile::Performance;
    const MAX_ASCII_FRAME_BYTES: u64 = ascii_runtime::responsive::tier_frame_bytes(LIVE_PROFILE);
    const MAX_WORK_UNITS: u64 = 1_000_000_000;
    // Pointer routing uses normalized per-output positions; this grid only labels transforms.
    const SCENE_COLUMNS: u32 = 120;
    const SCENE_ROWS: u32 = 68;
    // Display metrics (size, DPI, work area) are re-read this often, or at once on a
    // display/DPI/setting message; re-layout itself is debounced per output.
    const DISPLAY_METRICS_INTERVAL: Duration = Duration::from_secs(5);
    const DISPLAY_COVERAGE_CHECK_INTERVAL: Duration = Duration::from_millis(500);
    // WND-004: a display that has not published its first lease keeps retrying with a capped
    // backoff. Giving up used to end the run loop and leave the system wallpaper on screen.
    const MAX_NEW_OUTPUT_ATTACH_BACKOFF_STEPS: u8 = 8;
    // WND-004: delays between attempts to rebuild the host after a GPU device loss.
    const HOST_REBUILD_BASE_DELAY: Duration = Duration::from_millis(500);
    const HOST_REBUILD_MAX_DELAY: Duration = Duration::from_secs(5);

    /// Daemon entry point with opt-in per-user autostart and crash-loop protection (PWR-004).
    /// When `run` started, for the E8 first-frame measurement.
    static PROCESS_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

    fn process_uptime() -> Duration {
        PROCESS_START.get().map_or(Duration::ZERO, Instant::elapsed)
    }

    pub fn run() -> Result<(), Box<dyn Error>> {
        use super::startup as launch;
        PROCESS_START.get_or_init(Instant::now);

        let options = launch::LaunchOptions::parse(std::env::args_os().skip(1))?;
        // REL-003: a portable copy (marker next to the executable, or --data-root) keeps every
        // storage class under its explicit writable root and changes no system-wide setting.
        let executable = std::env::current_exe()?;
        let location = launch::resolve_storage(&executable, options.data_root.as_deref())?;
        // Autostart management never loads the font, scene, decoder, or host, so it works even
        // when the current wallpaper is broken.
        if let Some(command) = options.command {
            let report = launch::run_command_for_current_user(command, &location)?;
            show_info(&report.to_string());
            return Ok(());
        }
        // The `.asciiwall` association: inspect, optionally import, never activate.
        if let Some(package) = &options.inspect_package {
            return super::package_open::run_inspection(package, &location.roots.library);
        }
        let measure = options.measure;
        // CFG-014: startup and recovery behaviour comes from the user's settings, read once
        // here (bounded and validated, never migrated on disk); the run loop re-reads the
        // runtime keys on every change. An unreadable file keeps the documented defaults.
        let settings_path = location.roots.config.join("settings.toml");
        let startup_settings =
            match super::daemon_settings::SettingsReader::new(settings_path.clone()).reload(None) {
                super::daemon_settings::Reload::Applied(settings) => settings,
                _ => super::daemon_settings::DaemonSettings::default(),
            };
        // APP-001: a sign-in entry this installation registered as `asciiwall-desktop.exe`
        // now starts the renamed daemon. Only that exact command is rewritten; a measurement
        // run never reads or writes sign-in startup.
        if measure.is_none() {
            launch::migrate_legacy_autostart(&executable, &location);
        }
        if options.autostart
            && !launch::wait_for_desktop_ready(
                startup_settings.startup_delay,
                launch::desktop_ready_backoff(),
                launch::shell_desktop_ready,
                std::thread::sleep,
            )
        {
            // The shell never became ready within the bounded backoff: exit quietly instead of
            // retrying at sign-in.
            return Ok(());
        }

        // UIX-001: persisted shell preferences (last scene, first run).
        let mut daemon_shell = super::desktop_shell::DaemonShell::load(
            super::shell_state::ShellStateFile::in_data_root(&location.roots.data),
        );
        // INT-007: installed library scenes that verify, are compatible with this host's engine
        // profile and activate into a generator. Safe mode loads none: a package may be the
        // cause of the crash loop.
        let library = if options.safe_mode {
            super::library_scenes::LibraryScan::default()
        } else {
            super::library_scenes::scan(
                &location.roots.library,
                &super::library_scenes::desktop_host_profile(),
            )
        };
        install_library_scan(library);
        let packages: Vec<String> = offered_scenes()
            .into_iter()
            .map(|choice| scene_package(choice).to_owned())
            .collect();
        let restored_scene = match measure
            .as_ref()
            .and_then(|measure| measure.scene.as_deref())
        {
            Some(scene) => scene.to_owned(),
            // `startup.restore-last = false` starts with the default scene, as safe mode does.
            None => daemon_shell.startup_scene(
                options.safe_mode || !startup_settings.restore_last,
                |package| scene_from_package(package).is_some(),
            ),
        };
        let mut initial_scene =
            scene_from_package(&restored_scene).unwrap_or(SceneChoice::Particles);
        // SEC-001: one authenticated controller endpoint per user, logon session and integrity
        // level. It also makes the daemon single-instance and lets `asciiwall` and the settings
        // app discover it. A measurement run uses a private namespace so it never collides with
        // (or is mistaken for) the user's running wallpaper.
        let application = match &measure {
            Some(_) => format!(
                "{}-measure-{}",
                super::desktop_control::CONTROLLER_APPLICATION,
                std::process::id()
            ),
            None => super::desktop_control::CONTROLLER_APPLICATION.to_owned(),
        };
        let mut control = match super::desktop_control::DesktopControl::start_in(
            &application,
            &packages,
            scene_package(initial_scene),
        ) {
            Ok(control) => control,
            Err(super::desktop_control::StartError::AlreadyRunning) => {
                // A relaunch asks the running daemon to open the settings app, with or without
                // a notification-area icon.
                if !super::tray::reopen_running_daemon() {
                    show_info(
                        "AsciiWall is already running for this user. Open AsciiWall from the \
                         Start menu, or run `asciiwall quit` to stop the wallpaper.",
                    );
                }
                return Ok(());
            }
        };

        // QA-001: per-user data root for the runtime crash history and the rotating event log.
        // Portable copies keep both under their explicit root.
        control.set_event_log_dir(&location.roots.logs);
        let mut crashes = launch::HostCrashRecord::open(
            Some(location.roots.data.as_path()),
            super::desktop_control::unix_ms(),
            startup_settings.crash_policy(),
        );
        if crashes.previous_run_crashed() {
            control.record(
                ascii_runtime::diagnostics::EventId::HostCrash,
                ascii_runtime::diagnostics::ErrorCategory::Host,
                None,
            );
        }

        let guard_file = Some(launch::GuardFile::for_storage(&location));
        let mut guard = guard_file
            .as_ref()
            .map_or_else(StartupGuard::new, launch::GuardFile::load);
        let policy = startup_settings.crash_loop_policy();
        let assignment = launch::default_assignment();
        let request = if options.safe_mode {
            LaunchRequest::SafeMode
        } else {
            LaunchRequest::Normal
        };
        let crash_decision = crashes.decision(options.safe_mode);
        let why = match guard.decide(request, Some(&assignment), policy) {
            LaunchDecision::SafeMode(reason) => Some(safe_mode_reason_text(reason)),
            _ if crash_decision.safe_mode.is_some() => Some(format!(
                "AsciiWall stopped unexpectedly {} times in a short period.",
                crashes.recent_crashes().max(1)
            )),
            _ => None,
        };
        if let Some(why) = why {
            // Safe mode loads no wallpaper; this prompt is the controller, so it needs no tray.
            match safe_mode_prompt(&why) {
                SafeModeChoice::StartWallpaper => {
                    // Never restore the scene that may have caused the crash loop.
                    initial_scene = SceneChoice::Particles;
                    control.scene_applied(scene_package(initial_scene));
                    guard.user_repaired();
                    guard.decide(LaunchRequest::Normal, Some(&assignment), policy);
                    crashes.repair();
                }
                SafeModeChoice::DisableAutostart => {
                    save_guard(guard_file.as_ref(), &guard);
                    let report = launch::run_command_for_current_user(
                        launch::StartupCommand::Disable,
                        &location,
                    )?;
                    show_info(&report.to_string());
                    return Ok(());
                }
                SafeModeChoice::Exit => {
                    save_guard(guard_file.as_ref(), &guard);
                    return Ok(());
                }
            }
        }
        // Persist the in-progress attempt before loading, so a crash or forced kill during restore
        // counts as a failure on the next launch.
        save_guard(guard_file.as_ref(), &guard);
        let font_path = options.font.clone().unwrap_or_else(default_font_path);
        let mut attached = false;
        let restore = if options.restore_static_wallpaper {
            StaticWallpaperConsent::Granted
        } else {
            StaticWallpaperConsent::Denied
        };
        control.set_static_wallpaper_restore(restore == StaticWallpaperConsent::Granted);
        // The run marker stays on disk until the shutdown path below, so a crash or forced kill
        // after attaching counts against the crash history on the next launch.
        crashes.begin_run(super::desktop_control::unix_ms());
        control.record(
            ascii_runtime::diagnostics::EventId::HostStarted,
            ascii_runtime::diagnostics::ErrorCategory::None,
            None,
        );
        control.flush_events();
        let launch_facts = DaemonLaunch {
            font_path: &font_path,
            restore,
            settings_path,
            install_directory: executable
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
            autostart: options.autostart,
            tray: !options.no_tray && measure.is_none(),
            measure,
            stats_path: location.roots.data.join(MEASURE_STATS_FILE),
            library_root: location.roots.library.clone(),
        };
        let result = run_wallpaper(
            &launch_facts,
            &mut control,
            &mut daemon_shell,
            initial_scene,
            &mut || {
                attached = true;
                guard.record_success();
                save_guard(guard_file.as_ref(), &guard);
            },
        );
        if !attached {
            guard.record_failure(policy);
            save_guard(guard_file.as_ref(), &guard);
        }
        control.record(
            ascii_runtime::diagnostics::EventId::HostStopped,
            if result.is_ok() {
                ascii_runtime::diagnostics::ErrorCategory::None
            } else {
                ascii_runtime::diagnostics::ErrorCategory::Host
            },
            None,
        );
        control.flush_events();
        crashes.end_run();
        result
    }

    /// Counters file a measurement run writes into its isolated data root.
    const MEASURE_STATS_FILE: &str = "measure-stats.json";

    /// Loop facts a measurement run reports besides its counters: why displays are hidden or
    /// paused (so the harness can tell a measured state from one the session imposed, a lock for
    /// example) and how late frames ran.
    #[derive(Default)]
    struct MeasureReasons {
        hidden: std::collections::BTreeSet<&'static str>,
        pause: std::collections::BTreeSet<&'static str>,
        /// Frame slots skipped because a frame came more than one period late.
        slots_skipped: u64,
        /// Displays with a live surface.
        displays: usize,
        /// The longest single loop pass that produced a frame, from its slot to housekeeping.
        slowest_frame: Duration,
    }

    /// What `run` resolved for the wallpaper loop.
    struct DaemonLaunch<'a> {
        font_path: &'a Path,
        restore: StaticWallpaperConsent,
        settings_path: PathBuf,
        /// The daemon's own directory: `asciiwall-app.exe` is launched from here only.
        install_directory: PathBuf,
        autostart: bool,
        /// Show the notification-area icon (off with `--no-tray` and in measurement runs).
        tray: bool,
        measure: Option<super::startup::MeasureOptions>,
        stats_path: PathBuf,
        library_root: PathBuf,
    }

    fn save_guard(file: Option<&super::startup::GuardFile>, guard: &StartupGuard) {
        // Best effort: an unwritable profile loses crash-loop history but must not block startup.
        if let Some(file) = file {
            let _ = file.save(guard);
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum SafeModeChoice {
        StartWallpaper,
        DisableAutostart,
        Exit,
    }

    fn safe_mode_reason_text(reason: SafeModeReason) -> String {
        match reason {
            SafeModeReason::Requested => "Safe mode was requested.".to_owned(),
            SafeModeReason::CrashLoopSuppressed { failures } => format!(
                "The wallpaper failed to start {failures} times in a row, so automatic loading \
                 is paused until you choose to try again."
            ),
            SafeModeReason::GuardStateUnreadable => {
                "AsciiWall could not read its startup state.".to_owned()
            }
            SafeModeReason::NoAssignment => "There is no wallpaper to restore.".to_owned(),
        }
    }

    fn safe_mode_message(why: &str) -> String {
        format!(
            "AsciiWall started in safe mode. {why} The last wallpaper was not loaded.\n\n\
             Yes: start the wallpaper now (clears the failure history).\n\
             No: stop starting AsciiWall when you sign in, then exit.\n\
             Cancel: exit without changing anything."
        )
    }

    fn safe_mode_prompt(why: &str) -> SafeModeChoice {
        let title = wide("AsciiWall - Safe mode");
        let message = wide(&safe_mode_message(why));
        match unsafe {
            MessageBoxW(
                null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_YESNOCANCEL | MB_ICONWARNING,
            )
        } {
            IDYES => SafeModeChoice::StartWallpaper,
            IDNO => SafeModeChoice::DisableAutostart,
            _ => SafeModeChoice::Exit,
        }
    }

    fn run_wallpaper(
        launch: &DaemonLaunch<'_>,
        control: &mut super::desktop_control::DesktopControl,
        daemon_shell: &mut super::desktop_shell::DaemonShell,
        initial_scene: SceneChoice,
        on_attached: &mut dyn FnMut(),
    ) -> Result<(), Box<dyn Error>> {
        // WND-002: capture the user's static wallpaper before any surface attaches, and only
        // when the user opted in to restoration. Without consent the setting is never read.
        let restore = launch.restore;
        let captured_wallpaper = (restore == StaticWallpaperConsent::Granted)
            .then(capture_static_wallpaper)
            .flatten();
        // APP-001: the one font load of this process. The bytes are dropped once the glyph table
        // is built; every output on the adapter shares that table and the renderer's one atlas.
        let font_bytes = read_bounded_font(launch.font_path)?;
        let frame_budget = Budget::new(MAX_ASCII_FRAME_BYTES, MAX_RASTER_BYTES, MAX_WORK_UNITS);
        // MON-004: every live scene draws from the preview glyph ramp. Grids are planned from the
        // 96-DPI cell (font advance x line height) scaled per monitor; the atlas itself is
        // rasterized at the system DPI so high-DPI monitors sample a sharp glyph.
        let glyph_repertoire = GlyphRepertoire::new(ascii_scene::LIVE_REPERTOIRE)?;
        let base_config = super::font_geometry::default_glyph_config(
            &font_bytes,
            &glyph_repertoire,
            &frame_budget,
            &CancellationToken::new(),
        )?;
        let font_cell = ascii_runtime::responsive::FontCell::new(
            base_config.cell_width(),
            base_config.cell_height(),
        );
        let glyph_config = super::font_geometry::scaled_glyph_config(
            &font_bytes,
            &glyph_repertoire,
            system_scale_percent(),
            &frame_budget,
            &CancellationToken::new(),
        )?;
        let glyph_table = Arc::new(build_glyph_table(
            &font_bytes,
            &glyph_repertoire,
            &glyph_config,
            &frame_budget,
            &CancellationToken::new(),
        )?);
        drop(font_bytes);
        // Application -> assignment cancellation hierarchy (COR-006). The renderer and the native
        // host share the assignment token, so shutdown cancels both before detaching surfaces.
        let root_scope = CancelScope::application();
        let assignment_scope = root_scope.child(CancelLevel::Assignment)?;
        let cancellation = Arc::clone(assignment_scope.token());
        let frame_context = FrameContext {
            glyph_table: &glyph_table,
            budget: frame_budget,
            cancellation: &cancellation,
        };
        let outputs = DesktopOutputs::new(&glyph_table, font_cell, LIVE_PROFILE, initial_scene)?;
        let next_frame_id = 0_u64;
        // Surfaces attach hidden with a blank frame; each display then gets its own planned grid.
        let initial_frame = blank_frame(&frame_context)?;
        // A measurement run presents into its own cloaked windows: it never attaches to the
        // shell's WorkerW and never changes the real desktop.
        let placement = if launch.measure.is_some() {
            ascii_platform::SurfacePlacement::CloakedMeasurement
        } else {
            ascii_platform::SurfacePlacement::Wallpaper
        };
        let measurement_outputs = launch
            .measure
            .as_ref()
            .and_then(|measure| measure.outputs)
            .unwrap_or(0);
        let host_config = || {
            WindowsHostConfig::new(
                Arc::clone(&glyph_table),
                Arc::clone(&initial_frame),
                frame_budget,
                Arc::clone(&cancellation),
            )
            .with_placement(placement)
            .with_measurement_outputs(measurement_outputs)
            // APP-001: the resident wallpaper draws on the CPU into GDI surfaces; a GPU
            // swapchain alone exceeds the daemon's memory budget (daemon-efficiency.md).
            .with_presentation(ascii_platform::WallpaperPresentation::Software)
        };

        let mut host = pollster::block_on(WindowsHost::new(host_config()))?;
        // The host attached its surfaces: the restore reached steady state.
        on_attached();
        let mut window = DaemonWindow::new()?;
        control.set_waker(window.waker());
        let settings_reader =
            super::daemon_settings::SettingsReader::new(launch.settings_path.clone());
        let settings_watch = launch
            .settings_path
            .parent()
            .and_then(super::daemon_settings::SettingsWatch::new);
        let mut settings = match settings_reader.reload(None) {
            super::daemon_settings::Reload::Applied(settings) => settings,
            _ => super::daemon_settings::DaemonSettings::default(),
        };
        let measure_state = launch.measure.as_ref().map(|measure| measure.state);
        if measure_state == Some(super::startup::MeasureState::Static) {
            settings.on_battery = super::daemon_settings::BatteryPolicy::Static;
        }
        control.settings_reloaded(settings.revision, true, None, settings.summary());
        control.publish_scenes(scene_catalogue());
        // UIX-001: the notification-area icon with the brand icon.
        let tray = launch
            .tray
            .then(|| super::tray::NotifyIcon::add(window.hwnd(), "AsciiWall"))
            .flatten();
        daemon_shell.set_tray_available(tray.is_some());
        if let Some(notice) = daemon_shell.first_run_notice() {
            // Offline first run: explain local operation once, without any prompt.
            if let Some(tray) = tray.as_ref() {
                tray.notify("AsciiWall runs on this computer", notice);
            }
        } else if let Some(issue) = daemon_shell.issue().and_then(shell_record_notice) {
            window.set_notice(issue);
        } else if let Some(notice) = library_notice() {
            window.set_notice(&notice);
        }
        let startup_commands =
            daemon_shell.startup_commands(launch.autostart, settings.open_settings);
        // A measurement run installs the same hooks: what they cost is part of what E1 measures,
        // although the visibility they report is not applied (see `refresh_visibility`).
        let foreground =
            super::visibility::ForegroundWatch::install(window.hwnd(), VISIBILITY_MESSAGE);
        let mut shell = ShellRuntime {
            desktop: daemon_shell,
            tray,
            initial: initial_scene,
            install_directory: launch.install_directory.clone(),
            pending: startup_commands,
            foreground,
            visibility: super::visibility::VisibilityInputs {
                force_hidden: measure_state == Some(super::startup::MeasureState::Covered),
                ..super::visibility::VisibilityInputs::default()
            },
            settings_reader,
            settings_watch,
            settings_signalled: false,
            measure: launch.measure.clone(),
            stats_path: launch.stats_path.clone(),
            library_root: launch.library_root.clone(),
            started: Instant::now(),
            frames_presented: 0,
            frames_evaluated: 0,
            first_frame: None,
            idle_trim: if measure_state == Some(super::startup::MeasureState::Resuming) {
                super::pacing::IdleTrim::after(super::measure::RESUMING_TRIM_AFTER)
            } else {
                super::pacing::IdleTrim::default()
            },
            driver: launch
                .measure
                .as_ref()
                .map(|measure| super::measure::MeasureDriver::new(measure.state, measure.cycle)),
            animating: false,
            visibility_debounce: super::visibility::VisibilityDebounce::default(),
        };
        if measure_state == Some(super::startup::MeasureState::Paused) {
            window.set_paused(true);
            control.set_user_paused(true);
        }
        shell.refresh_visibility(&window);
        let mut frames = DesktopFrameState {
            context: frame_context,
            next_frame_id,
            blank: Arc::clone(&initial_frame),
            outputs,
            leases: new_lease_set()?,
        };
        let mut pointer = PointerRuntime {
            interaction: PointerInteraction::new(),
            observer: None,
            topology: None,
            policy: InputPolicy::new(),
        };

        let mut rebuild_attempts = 0_u32;
        let run_result = loop {
            let result = animate_loop(
                &mut host,
                &mut window,
                &mut frames,
                &mut pointer,
                control,
                &mut shell,
                &mut settings,
            );
            match result {
                // WND-004: a lost GPU device (driver update, TDR) rebuilds the host and resumes
                // the same scenes instead of ending the wallpaper.
                Err(error) if is_host_device_loss(error.as_ref()) && !window.is_stopped() => {
                    frames.leases.clear();
                    let rebuilt = loop {
                        if window.is_stopped() {
                            break None;
                        }
                        rebuild_attempts = rebuild_attempts.saturating_add(1);
                        if let Ok(rebuilt) = pollster::block_on(WindowsHost::new(host_config())) {
                            break Some(rebuilt);
                        }
                        // Wait out the backoff on the message queue, never in a sleep: a quit
                        // or session end still arrives at once.
                        let resume_at = Instant::now() + host_rebuild_delay(rebuild_attempts);
                        loop {
                            window.pump_messages();
                            let now = Instant::now();
                            if window.is_stopped() || now >= resume_at {
                                break;
                            }
                            window.wait(None, Some(resume_at - now), &[]);
                        }
                    };
                    match rebuilt {
                        Some(rebuilt) => host = rebuilt,
                        None => break Ok(()),
                    }
                }
                other => break other,
            }
        };
        // Remove the notification-area icon while its window still exists.
        drop(shell.tray.take());
        shell.write_stats(&window, &settings, "stopped", &MeasureReasons::default());
        let mode = super::shutdown::desktop_shutdown_mode(window.is_session_ending());
        let shutdown_result = super::shutdown::run_desktop_shutdown(
            mode,
            &root_scope,
            &mut DesktopTeardownState {
                host: &mut host,
                window: &mut window,
                leases: &mut frames.leases,
                pointer: &mut pointer,
            },
        );
        // Repaint stale desktop pixels only after every owned surface detached cleanly, only
        // with consent, and never over a selection the user changed while AsciiWall ran.
        if shutdown_result.is_ok() {
            let _ = restore_static_wallpaper(restore, captured_wallpaper.as_ref());
        }
        run_result?;
        shutdown_result?;
        Ok(())
    }

    /// UI-thread resources released by the COR-006 shutdown sequence.
    struct DesktopTeardownState<'a> {
        host: &'a mut WindowsHost,
        window: &'a mut DaemonWindow,
        leases: &'a mut Vec<SurfaceLease>,
        pointer: &'a mut PointerRuntime,
    }

    impl super::shutdown::DesktopTeardown for DesktopTeardownState<'_> {
        fn stop_controls(&mut self) {
            self.window.request_stop();
        }

        fn revoke_observers(&mut self) -> Result<(), Box<dyn Error>> {
            if let Some(mut active) = self.pointer.observer.take() {
                self.pointer
                    .interaction
                    .set_global_enabled(false, active.now_ms());
                self.pointer
                    .policy
                    .set_pointer_reactions(false, active.now_ms());
                self.pointer.policy.observer_stopped();
                active.revoke().map_err(observer_error_to_io)?;
            }
            Ok(())
        }

        fn detach_surfaces(&mut self) -> Result<usize, Box<dyn Error>> {
            detach_current_leases(self.host, self.leases)?;
            let snapshot = self.host.reconciliation_snapshot();
            replace_leases_from_snapshot(self.leases, &snapshot, snapshot.revision())?;
            Ok(self.leases.len())
        }
    }

    fn build_pointer_topology(
        displays: &ascii_platform::DisplaySnapshot,
    ) -> Result<TopologySnapshot<MAX_WINDOWS_HOST_DISPLAYS>, Box<dyn Error>> {
        let generation = Generation::from_value(displays.revision());
        let mut records = displays.iter();
        let first = records.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Windows reported no displays")
        })?;
        let descriptor = |display: &ascii_platform::DisplayInfo| {
            WindowsOutputDescriptor::new(
                *display.identity().id().as_bytes(),
                WindowsOutputBounds::new(
                    display.left_px(),
                    display.top_px(),
                    display.width_px(),
                    display.height_px(),
                ),
                100,
                OutputRotation::None,
                SCENE_COLUMNS,
                SCENE_ROWS,
            )
        };
        let mut outputs = [descriptor(first); MAX_WINDOWS_HOST_DISPLAYS];
        let mut count = 1;
        for display in records {
            if count == MAX_WINDOWS_HOST_DISPLAYS {
                return Err(io::Error::other("Windows display capacity exceeded").into());
            }
            outputs[count] = descriptor(display);
            count += 1;
        }
        build_windows_topology(
            generation,
            DisplayRoutingMode::PerDisplay,
            &outputs[..count],
        )
        .map_err(|error: WindowsDisplayError| {
            io::Error::other(format!("invalid output topology: {error:?}")).into()
        })
    }

    /// MON-004: physical size, effective DPI scale and work-area insets of one display.
    ///
    /// The host keeps its per-monitor-v1 thread context to match Explorer; DPI and work area are
    /// read under a temporary per-monitor-v2 context so neither is virtualized, then restored.
    fn output_metrics(
        display: &ascii_platform::DisplayInfo,
    ) -> ascii_runtime::responsive::OutputMetrics {
        let width = display.width_px();
        let height = display.height_px();
        let base = ascii_runtime::responsive::OutputMetrics::new(width, height, 100);
        let center = POINT {
            x: display.left_px().saturating_add((width / 2) as i32),
            y: display.top_px().saturating_add((height / 2) as i32),
        };
        // SAFETY: plain Win32 queries on the calling thread; the previous DPI context is restored
        // before returning and every out-pointer refers to a live local.
        unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let monitor = MonitorFromPoint(center, MONITOR_DEFAULTTONULL);
            let mut metrics = base;
            if !monitor.is_null() {
                let (mut dpi_x, mut dpi_y) = (0_u32, 0_u32);
                if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0
                    && dpi_y > 0
                {
                    metrics.scale_percent = scale_from_dpi(dpi_y);
                }
                let mut info: MONITORINFO = std::mem::zeroed();
                info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if GetMonitorInfoW(monitor, &mut info) != 0 {
                    metrics = metrics.with_insets(work_area_insets(
                        (
                            info.rcMonitor.left,
                            info.rcMonitor.top,
                            info.rcMonitor.right,
                            info.rcMonitor.bottom,
                        ),
                        (
                            info.rcWork.left,
                            info.rcWork.top,
                            info.rcWork.right,
                            info.rcWork.bottom,
                        ),
                    ));
                }
            }
            if !previous.is_null() {
                SetThreadDpiAwarenessContext(previous);
            }
            metrics
        }
    }

    /// The system DPI scale (primary monitor at sign-in), used to raster the glyph atlas.
    fn system_scale_percent() -> u16 {
        // SAFETY: as in `output_metrics`; the previous thread DPI context is restored.
        unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let (mut dpi_x, mut dpi_y) = (0_u32, 0_u32);
            let scale = if !monitor.is_null()
                && GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0
                && dpi_y > 0
            {
                scale_from_dpi(dpi_y)
            } else {
                100
            };
            if !previous.is_null() {
                SetThreadDpiAwarenessContext(previous);
            }
            scale
        }
    }

    fn scale_from_dpi(dpi: u32) -> u16 {
        let percent = (u64::from(dpi) * 100 + 48) / 96;
        percent.clamp(
            u64::from(ascii_scene::MIN_SCALE_PERCENT),
            u64::from(ascii_scene::MAX_SCALE_PERCENT),
        ) as u16
    }

    /// Insets of the work area (taskbar, docked app bars) inside the monitor rectangle.
    fn work_area_insets(
        monitor: (i32, i32, i32, i32),
        work: (i32, i32, i32, i32),
    ) -> ascii_runtime::responsive::SafeInsets {
        let inset =
            |outer: i32, inner: i32| u32::try_from(inner.saturating_sub(outer)).unwrap_or(0);
        ascii_runtime::responsive::SafeInsets {
            left: inset(monitor.0, work.0),
            top: inset(monitor.1, work.1),
            right: inset(work.2, monitor.2),
            bottom: inset(work.3, monitor.3),
        }
    }

    fn default_font_path() -> PathBuf {
        let windows_directory = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        windows_directory.join("Fonts").join("consola.ttf")
    }

    fn read_bounded_font(path: &Path) -> io::Result<Vec<u8>> {
        let file = std::fs::File::open(path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "unable to open font {}; pass a licensed TTF/OTF path if Consolas is unavailable: {error}",
                    path.display()
                ),
            )
        })?;
        let maximum_plus_one = MAX_FONT_BYTES
            .checked_add(1)
            .ok_or_else(|| io::Error::other("font size limit overflow"))?;
        let read_limit = u64::try_from(maximum_plus_one)
            .map_err(|_| io::Error::other("font size limit exceeds u64"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(maximum_plus_one)
            .map_err(|_| io::Error::other("unable to reserve bounded font input"))?;
        file.take(read_limit).read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FONT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "font exceeds the 16 MiB input limit",
            ));
        }
        Ok(bytes)
    }

    struct FrameContext<'a> {
        glyph_table: &'a GlyphTable,
        budget: Budget,
        cancellation: &'a CancellationToken,
    }

    struct DesktopFrameState<'a> {
        context: FrameContext<'a>,
        next_frame_id: u64,
        /// Shown on a lease whose display has no planned output yet.
        blank: Arc<AsciiFrame>,
        outputs: DesktopOutputs<'a>,
        leases: Vec<SurfaceLease>,
    }

    struct PointerRuntime {
        interaction: PointerInteraction,
        observer: Option<WindowsObserver>,
        topology: Option<TopologySnapshot<MAX_WINDOWS_HOST_DISPLAYS>>,
        /// INT-005/INT-002: consent gate and click-scope policy for every observation.
        policy: InputPolicy,
    }

    #[derive(Default)]
    struct NewOutputAttachRetry {
        failures: u8,
        retry_at: Option<Instant>,
    }

    impl NewOutputAttachRetry {
        fn waiting_at(&self, now: Instant) -> bool {
            self.retry_at.is_some_and(|deadline| now < deadline)
        }

        fn waiting_coverage_at(&self, now: Instant) -> Option<Coverage> {
            self.waiting_at(now).then_some(Coverage::Retry)
        }

        /// Every attach failure is retried: an interrupted host recovers on its own, and any
        /// other failure (Explorer still starting, a WorkerW mid-transition, a placement race)
        /// waits a growing, capped delay. Existing leases keep animating meanwhile.
        fn attach_failure(
            &mut self,
            error: &WindowsHostError,
            interrupted: bool,
            now: Instant,
        ) -> Coverage {
            if interrupted {
                return Coverage::Interrupted;
            }
            self.defer(error, now);
            Coverage::Retry
        }

        fn defer(&mut self, error: &WindowsHostError, now: Instant) {
            self.failures = self.failures.saturating_add(1);
            // An absent shell is usually back within a second (Explorer restart); other
            // failures back off further so a persistent fault does not spin.
            let shell_absent = matches!(
                error,
                WindowsHostError::ShellUnavailable
                    | WindowsHostError::ProbeRejectedHierarchy {
                        status: ProbeStatus::Unavailable,
                        reason: ObservationReason::ShellWindowUnavailable
                            | ObservationReason::DesktopViewNotFound,
                        ..
                    }
            );
            let steps = if shell_absent {
                1
            } else {
                self.failures.min(MAX_NEW_OUTPUT_ATTACH_BACKOFF_STEPS)
            };
            self.retry_at = Some(now + DISPLAY_COVERAGE_CHECK_INTERVAL * u32::from(steps));
        }

        fn clear(&mut self) {
            *self = Self::default();
        }
    }

    /// WND-004: a scene the user or a client asked for, applied as soon as it can be.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct PendingScene {
        choice: SceneChoice,
        from_client: bool,
    }

    /// Coalesces scene requests; the newest wins and a UI request beats a client's.
    fn queue_scene_request(
        pending: &mut Option<PendingScene>,
        ui: Option<SceneChoice>,
        client: Option<SceneChoice>,
    ) {
        if let Some(choice) = ui {
            *pending = Some(PendingScene {
                choice,
                from_client: false,
            });
        } else if let Some(choice) = client {
            *pending = Some(PendingScene {
                choice,
                from_client: true,
            });
        }
    }

    /// Whether a queued scene may switch now. Scenes live in per-display outputs that survive a
    /// re-attach, so a switch while the wallpaper is being rebuilt is applied immediately and
    /// shown by the new surface. A live wallpaper only waits for its previous transition to be
    /// presented and for coverage to settle.
    fn scene_switch_ready(
        wallpaper_available: bool,
        coverage: Coverage,
        presentation_pending: bool,
    ) -> bool {
        !wallpaper_available || (coverage == Coverage::Complete && !presentation_pending)
    }

    /// The host's GPU device is gone; the loop rebuilds the host instead of exiting.
    fn is_host_device_loss(error: &(dyn Error + 'static)) -> bool {
        matches!(
            error.downcast_ref::<WindowsHostError>(),
            Some(WindowsHostError::RecoveryUnavailable | WindowsHostError::DeviceLost)
        )
    }

    fn host_rebuild_delay(attempt: u32) -> Duration {
        HOST_REBUILD_BASE_DELAY
            .saturating_mul(attempt.max(1))
            .min(HOST_REBUILD_MAX_DELAY)
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Coverage {
        Complete,
        Retry,
        Interrupted,
    }

    impl Coverage {
        fn wallpaper_available(self, health: HostHealth, has_leases: bool) -> bool {
            self != Self::Interrupted
                && matches!(health, HostHealth::Healthy | HostHealth::Degraded)
                && has_leases
        }
    }

    /// How far the scene moves in the first frame after a hidden or paused stretch: one step of
    /// the slowest built-in scene (matrix rain changes at about 10 Hz).
    const RESUME_ADVANCE: Duration = Duration::from_millis(100);

    /// E8: gives a resumed scene time to advance by. Without it the first frame only restarts the
    /// clock and shows the retained picture for another frame period, 100 ms at the battery cap.
    fn resume_clock(last_update: &mut Option<Instant>, now: Instant) {
        if last_update.is_none() {
            *last_update = now.checked_sub(RESUME_ADVANCE);
        }
    }

    fn playback_elapsed(
        last_update: &mut Option<Instant>,
        now: Instant,
        paused: bool,
        wallpaper_available: bool,
        leases_changed: bool,
        topology_changed: bool,
    ) -> Option<Duration> {
        if paused || !wallpaper_available {
            *last_update = None;
            return None;
        }
        let previous = last_update.replace(now)?;
        if leases_changed || topology_changed {
            return None;
        }
        Some(now.saturating_duration_since(previous))
    }

    fn cover_connected_displays(
        host: &mut WindowsHost,
        controls: &mut DaemonWindow,
        leases: &mut Vec<SurfaceLease>,
        covered_topology: &mut Option<u64>,
        attach_retry: &mut NewOutputAttachRetry,
        excluded: &[MonitorId],
    ) -> Result<Coverage, Box<dyn Error>> {
        if let Some(coverage) = attach_retry.waiting_coverage_at(Instant::now()) {
            return Ok(coverage);
        }
        let displays = host.display_snapshot();
        if *covered_topology == Some(displays.revision()) {
            return Ok(Coverage::Complete);
        }
        // This app has one shared scene, not persistent per-monitor assignments.
        // Use the adapter's current identities; do not guess which monitor was replugged.
        for display in displays.iter() {
            // A display a client stopped (or whose restart breaker opened) stays uncovered.
            if excluded.contains(&display.identity().id())
                || leases
                    .iter()
                    .any(|lease| lease.display() == display.identity())
            {
                continue;
            }
            controls.pump_messages();
            if controls.is_stopped() {
                return Ok(Coverage::Interrupted);
            }
            let lease = match host.attach(display) {
                Ok(lease) => lease,
                Err(error) => {
                    // A retry leaves existing leases usable; an interruption does not.
                    return Ok(attach_retry.attach_failure(
                        &error,
                        host_interrupted(host, &error),
                        Instant::now(),
                    ));
                }
            };
            upsert_lease(leases, lease)?;
        }
        *covered_topology = Some(displays.revision());
        attach_retry.clear();
        Ok(Coverage::Complete)
    }

    fn new_lease_set() -> io::Result<Vec<SurfaceLease>> {
        let mut leases = Vec::new();
        leases
            .try_reserve_exact(MAX_WINDOWS_HOST_DISPLAYS)
            .map_err(|_| io::Error::other("unable to reserve display leases"))?;
        Ok(leases)
    }

    #[derive(Clone, Copy)]
    struct LeaseBaseline {
        leases: [Option<SurfaceLease>; MAX_WINDOWS_HOST_DISPLAYS],
        length: usize,
    }

    impl LeaseBaseline {
        fn capture(leases: &[SurfaceLease]) -> io::Result<Self> {
            if leases.len() > MAX_WINDOWS_HOST_DISPLAYS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "active lease set exceeds Windows host capacity",
                ));
            }
            let mut captured = [None; MAX_WINDOWS_HOST_DISPLAYS];
            for (slot, lease) in captured.iter_mut().zip(leases) {
                *slot = Some(*lease);
            }
            Ok(Self {
                leases: captured,
                length: leases.len(),
            })
        }

        fn contains(&self, lease: SurfaceLease) -> bool {
            self.leases[..self.length].contains(&Some(lease))
        }
    }

    fn reduce_lease_events(
        leases: &mut Vec<SurfaceLease>,
        batch: &HostEventBatch,
    ) -> io::Result<LeaseBaseline> {
        if batch.reconciliation_revision().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "event batch requires authoritative lease reconciliation",
            ));
        }
        let baseline = LeaseBaseline::capture(leases)?;
        for event in batch.iter() {
            match event {
                HostEvent::SurfaceRetired { lease, .. } => {
                    if let Some(index) = leases.iter().position(|active| active == lease) {
                        leases.remove(index);
                    }
                }
                HostEvent::SurfaceAttached(lease) => upsert_lease(leases, *lease)?,
                HostEvent::CapabilityChanged(_)
                | HostEvent::HealthChanged { .. }
                | HostEvent::Feed(_) => {}
            }
        }
        Ok(baseline)
    }

    fn upsert_lease(leases: &mut Vec<SurfaceLease>, lease: SurfaceLease) -> io::Result<()> {
        if let Some(active) = leases
            .iter_mut()
            .find(|active| active.display() == lease.display())
        {
            *active = lease;
            return Ok(());
        }
        if leases.len() == MAX_WINDOWS_HOST_DISPLAYS || leases.len() == leases.capacity() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "host attached more leases than the bounded active set can own",
            ));
        }
        leases.push(lease);
        Ok(())
    }

    fn replace_leases_from_snapshot(
        leases: &mut Vec<SurfaceLease>,
        snapshot: &HostStateSnapshot,
        minimum_revision: u64,
    ) -> io::Result<LeaseBaseline> {
        if snapshot.revision() < minimum_revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "host reconciliation snapshot is behind the requested revision",
            ));
        }
        if !snapshot.is_complete() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "host reconciliation snapshot is truncated",
            ));
        }
        if snapshot.lease_count() > MAX_WINDOWS_HOST_DISPLAYS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "host reconciliation snapshot exceeds Windows lease capacity",
            ));
        }
        let baseline = LeaseBaseline::capture(leases)?;
        let mut authoritative = [None; MAX_WINDOWS_HOST_DISPLAYS];
        let mut length = 0;
        for lease in snapshot.leases() {
            if lease.owner() != snapshot.host()
                || authoritative[..length]
                    .iter()
                    .flatten()
                    .any(|current: &SurfaceLease| current.display() == lease.display())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "host reconciliation snapshot contains invalid lease ownership",
                ));
            }
            authoritative[length] = Some(*lease);
            length += 1;
        }
        leases.clear();
        for lease in authoritative[..length].iter().flatten() {
            leases.push(*lease);
        }
        Ok(baseline)
    }

    fn update_host_leases(
        host: &WindowsHost,
        leases: &mut Vec<SurfaceLease>,
        batch: &HostEventBatch,
    ) -> Result<bool, Box<dyn Error>> {
        let baseline = if let Some(minimum_revision) = batch.reconciliation_revision() {
            let snapshot = host.reconcile(minimum_revision).map_err(|error| {
                io::Error::other(format!("host lease reconciliation failed: {error:?}"))
            })?;
            replace_leases_from_snapshot(leases, &snapshot, minimum_revision)?
        } else if batch.iter().any(|event| {
            matches!(
                event,
                HostEvent::SurfaceAttached(_) | HostEvent::SurfaceRetired { .. }
            )
        }) {
            reduce_lease_events(leases, batch)?
        } else {
            return Ok(false);
        };
        Ok(
            leases.len() != baseline.length
                || leases.iter().any(|&lease| !baseline.contains(lease)),
        )
    }

    type SubmittedFrames = [Option<SubmittedFrame>; MAX_WINDOWS_HOST_DISPLAYS];

    #[derive(Clone, Copy, Eq, PartialEq)]
    struct SubmittedFrame {
        lease: SurfaceLease,
        id: u64,
        overlay: bool,
    }

    enum LeaseSubmission {
        Current,
        Deferred,
        Interrupted,
    }

    /// MON-004: each lease presents its own display's frame, planned for that display's size,
    /// DPI and work area; nothing is shared or stretched across outputs.
    fn present_frame(
        host: &mut WindowsHost,
        leases: &[SurfaceLease],
        outputs: &DesktopOutputs<'_>,
        blank: &Arc<AsciiFrame>,
        submitted: &mut SubmittedFrames,
        presented: &mut u64,
    ) -> Result<bool, WindowsHostError> {
        let frame_for = |lease: SurfaceLease| outputs.frame_for(lease.display()).unwrap_or(blank);
        present_leases(
            leases,
            |lease| frame_for(lease).frame_id(),
            None,
            submitted,
            |lease, _| match host.present_with_overlay(lease, Arc::clone(frame_for(lease)), None) {
                Ok(PresentOutcome::Presented { suboptimal: false }) => {
                    *presented = presented.saturating_add(1);
                    Ok(LeaseSubmission::Current)
                }
                Ok(PresentOutcome::Skipped(SkippedReason::Unchanged)) => {
                    Ok(LeaseSubmission::Current)
                }
                Ok(
                    PresentOutcome::Recoverable(RecoverableReason::SurfaceTimeout)
                    | PresentOutcome::Skipped(SkippedReason::ZeroSized),
                ) => Ok(LeaseSubmission::Deferred),
                Ok(PresentOutcome::Recoverable(RecoverableReason::DeviceLost)) => {
                    Err((WindowsHostError::DeviceLost, host.capabilities().health()))
                }
                Ok(
                    PresentOutcome::Presented { suboptimal: true }
                    | PresentOutcome::Recoverable(
                        RecoverableReason::SurfaceLost | RecoverableReason::SurfaceOutdated,
                    ),
                ) => Ok(LeaseSubmission::Interrupted),
                Err(error) => Err((error, host.capabilities().health())),
            },
        )
    }

    fn present_leases(
        leases: &[SurfaceLease],
        base: impl Fn(SurfaceLease) -> u64,
        overlay: Option<(MonitorId, u64)>,
        submitted: &mut SubmittedFrames,
        mut present: impl FnMut(
            SurfaceLease,
            bool,
        ) -> Result<LeaseSubmission, (WindowsHostError, HostHealth)>,
    ) -> Result<bool, WindowsHostError> {
        for slot in submitted.iter_mut() {
            if slot.is_some_and(|frame| !leases.contains(&frame.lease)) {
                *slot = None;
            }
        }
        let overlay_lease = overlay.and_then(|(monitor, frame)| {
            leases
                .iter()
                .find(|lease| lease.display().id() == monitor)
                .map(|&lease| (lease, frame))
        });
        let mut complete = true;
        let mut clearing_previous_overlay = false;
        let base_leases = leases
            .iter()
            .filter(|&&lease| !overlay_lease.is_some_and(|(target, _)| target == lease))
            .map(|&lease| (lease, base(lease), false));
        let overlay_leases = overlay_lease.map(|(lease, frame)| (lease, frame, true));
        for (lease, frame, use_overlay) in base_leases.chain(overlay_leases) {
            // Do not draw on a new output until the previous output has lost its overlay.
            if use_overlay && clearing_previous_overlay {
                return Ok(false);
            }
            let cached = submitted
                .iter()
                .position(|slot| slot.is_some_and(|frame| frame.lease == lease));
            let previous = cached.and_then(|index| submitted[index]);
            let next = SubmittedFrame {
                lease,
                id: frame,
                overlay: use_overlay,
            };
            if previous == Some(next) {
                continue;
            }
            match present(lease, use_overlay) {
                Ok(LeaseSubmission::Current) => {
                    let index = cached
                        .or_else(|| submitted.iter().position(Option::is_none))
                        .ok_or(WindowsHostError::CapacityExhausted)?;
                    submitted[index] = Some(next);
                }
                Ok(LeaseSubmission::Deferred) => {
                    complete = false;
                    clearing_previous_overlay |=
                        !use_overlay && previous.is_some_and(|frame| frame.overlay);
                }
                Ok(LeaseSubmission::Interrupted) => return Ok(false),
                Err((error, health)) if interrupted_at_health(&error, health) => {
                    // The adapter invalidated presentation and owns bounded recovery.
                    // Leave any other leases alone until the next event batch.
                    return Ok(false);
                }
                Err((error, _)) => return Err(error),
            }
        }
        Ok(complete)
    }

    fn host_interrupted(host: &WindowsHost, error: &WindowsHostError) -> bool {
        interrupted_at_health(error, host.capabilities().health())
    }

    fn interrupted_at_health(error: &WindowsHostError, health: HostHealth) -> bool {
        matches!(
            error,
            WindowsHostError::SessionUnavailable | WindowsHostError::SecureDesktop
        ) || (matches!(
            error,
            WindowsHostError::PlacementVerificationFailed
                | WindowsHostError::Win32 { .. }
                | WindowsHostError::Lease(
                    SurfaceLeaseError::RetiredLease | SurfaceLeaseError::HostNotPresentable
                )
        ) && health == HostHealth::Unavailable)
    }

    const POINTER_SAMPLE_MAX_AGE_MS: u64 = 2_000;

    fn topology_revision_changed(current_generation: Generation, display_revision: u64) -> bool {
        current_generation.value() != display_revision
    }

    fn topology_refresh_required(
        surface_lifecycle_changed: bool,
        reconciliation_required: bool,
    ) -> bool {
        surface_lifecycle_changed || reconciliation_required
    }

    fn pointer_sample_is_fresh(observed_at_ms: u64, now_ms: u64) -> bool {
        observed_at_ms <= now_ms && now_ms - observed_at_ms <= POINTER_SAMPLE_MAX_AGE_MS
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum ObserverStop {
        SessionUnavailable,
        AdapterFault,
    }

    fn observer_stop(snapshot: &HostStateSnapshot) -> Option<ObserverStop> {
        let reason = snapshot
            .capabilities()
            .record(CapabilityFeature::PointerPosition, CapabilityScope::Desktop)?
            .reason();
        match reason {
            Some(CapabilityReason::SessionUnavailable) => Some(ObserverStop::SessionUnavailable),
            Some(CapabilityReason::AdapterFault) => Some(ObserverStop::AdapterFault),
            _ => None,
        }
    }

    fn poll_pointer_feed(
        observer: &mut WindowsObserver,
        policy: &mut InputPolicy,
        pointer: &mut PointerInteraction,
        topology: &TopologySnapshot<MAX_WINDOWS_HOST_DISPLAYS>,
        current_generation: Generation,
    ) -> Option<ObserverStop> {
        // INT-005: only events the consent gate admits are ever read; disabled or stale private
        // events are dropped inside the gate without being recorded.
        let (events, _) = observer.poll_consented(policy.gate_mut());
        policy.record_clicks(&observer.drain_desktop_clicks_consented(policy.gate()));
        let snapshot = observer.reconciliation_snapshot();
        if let Some(stop) = observer_stop(&snapshot) {
            return Some(stop);
        }
        let capabilities = *snapshot.capabilities();
        let now_ms = observer.now_ms();
        let position_available = capabilities
            .effective_at(
                CapabilityFeature::PointerPosition,
                CapabilityScope::Desktop,
                now_ms,
            )
            .is_available();
        let buttons_available = capabilities
            .effective_at(
                CapabilityFeature::PointerButtons,
                CapabilityScope::Desktop,
                now_ms,
            )
            .is_available();
        if !buttons_available {
            pointer.forget_buttons();
        }
        let position_confidence = capabilities
            .record(CapabilityFeature::PointerPosition, CapabilityScope::Desktop)
            .map_or(Confidence::Unknown, |record| record.confidence());
        let button_confidence = capabilities
            .record(CapabilityFeature::PointerButtons, CapabilityScope::Desktop)
            .map_or(Confidence::Unknown, |record| record.confidence());
        if events.reconciliation_revision().is_none() {
            let mut position_seen = false;
            for event in events.iter() {
                if let HostEvent::Feed(feed) = event {
                    match feed {
                        FeedEvent::PointerPosition(position) if position_available => {
                            if pointer_sample_is_fresh(position.observed_at_ms, now_ms) {
                                position_seen |= pointer.observe_global_position(
                                    position.observed_at_ms,
                                    position.x,
                                    position.y,
                                    position_confidence,
                                    topology,
                                    current_generation,
                                );
                            } else {
                                pointer.unavailable(now_ms, PointerInputSource::GlobalObserver);
                            }
                        }
                        FeedEvent::PointerButtons(update) if buttons_available => {
                            if pointer_sample_is_fresh(update.observed_at_ms, now_ms) {
                                let _ = pointer.observe_buttons(
                                    update.observed_at_ms,
                                    update.buttons.bits(),
                                    button_confidence,
                                    PointerInputSource::GlobalObserver,
                                );
                            }
                        }
                        FeedEvent::SessionLock {
                            state: ascii_platform::SessionLockState::Locked,
                            ..
                        } => pointer.unavailable(now_ms, PointerInputSource::GlobalObserver),
                        _ => {}
                    }
                }
            }
            if position_available && !position_seen && pointer.pending_step().position.is_some() {
                let position_age = capabilities
                    .record(CapabilityFeature::PointerPosition, CapabilityScope::Desktop)
                    .map_or(u64::MAX, |record| {
                        now_ms.saturating_sub(record.freshness().observed_at_ms().unwrap_or(0))
                    });
                if position_age > POINTER_SAMPLE_MAX_AGE_MS {
                    pointer.unavailable(now_ms, PointerInputSource::GlobalObserver);
                }
            }
        } else {
            let mut position_seen = false;
            let mut buttons_seen = false;
            if snapshot.is_complete() {
                // Reconciliation snapshots bypass the queue, so apply the same consent epochs.
                let gate = policy.gate();
                let admitted = |feed: &&FeedEvent| match feed {
                    FeedEvent::PointerPosition(position) => gate.admits_at(
                        ascii_platform::ConsentFeature::PointerPosition,
                        position.observed_at_ms,
                    ),
                    FeedEvent::PointerButtons(update) => gate.admits_at(
                        ascii_platform::ConsentFeature::PointerButtons,
                        update.observed_at_ms,
                    ),
                    _ => false,
                };
                for feed in snapshot.feeds().filter(admitted) {
                    match feed {
                        FeedEvent::PointerPosition(position)
                            if position_available
                                && pointer_sample_is_fresh(position.observed_at_ms, now_ms) =>
                        {
                            position_seen |= pointer.observe_global_position(
                                position.observed_at_ms,
                                position.x,
                                position.y,
                                position_confidence,
                                topology,
                                current_generation,
                            );
                        }
                        FeedEvent::PointerButtons(update)
                            if buttons_available
                                && pointer_sample_is_fresh(update.observed_at_ms, now_ms) =>
                        {
                            buttons_seen |= pointer.observe_buttons(
                                update.observed_at_ms,
                                update.buttons.bits(),
                                button_confidence,
                                PointerInputSource::GlobalObserver,
                            );
                        }
                        _ => {}
                    }
                }
            }
            if !buttons_seen {
                pointer.forget_buttons();
            }
            if !position_seen {
                pointer.unavailable(now_ms, PointerInputSource::GlobalObserver);
            }
        }
        if !position_available {
            pointer.unavailable(now_ms, PointerInputSource::GlobalObserver);
        }
        None
    }

    fn observer_error_to_io(error: ascii_platform::WindowsObserverError) -> io::Error {
        io::Error::other(format!("Windows observer operation failed: {error:?}"))
    }

    /// UIX-001 shell state the loop drives: preferences, tray icon, visibility inputs, settings
    /// watcher and the measurement counters.
    struct ShellRuntime<'a> {
        desktop: &'a mut super::desktop_shell::DaemonShell,
        tray: Option<super::tray::NotifyIcon>,
        initial: SceneChoice,
        install_directory: PathBuf,
        /// Commands queued for the next iteration (startup `open-settings`).
        pending: Vec<super::desktop_shell::DaemonCommand>,
        /// Foreground, minimize and location hooks.
        foreground: super::visibility::ForegroundWatch,
        visibility: super::visibility::VisibilityInputs,
        settings_reader: super::daemon_settings::SettingsReader,
        settings_watch: Option<super::daemon_settings::SettingsWatch>,
        /// The settings directory changed since the last iteration.
        settings_signalled: bool,
        measure: Option<super::startup::MeasureOptions>,
        stats_path: PathBuf,
        library_root: PathBuf,
        started: Instant,
        frames_presented: u64,
        /// Frames the scenes were evaluated for on a slot of the fps cap; a frame whose cells did
        /// not change is evaluated but not presented.
        frames_evaluated: u64,
        /// E8: time from process start to the first presented frame.
        first_frame: Option<Duration>,
        idle_trim: super::pacing::IdleTrim,
        /// Steps of a measurement run whose state changes while it runs.
        driver: Option<super::measure::MeasureDriver>,
        /// The last iteration animated at least one visible display.
        animating: bool,
        /// CFG-011 `visibility.pause-delay-ms` / `resume-delay-ms` per display.
        visibility_debounce: super::visibility::VisibilityDebounce<MonitorId>,
    }

    impl ShellRuntime<'_> {
        /// Re-reads the foreground window and the shell's fullscreen state after an event.
        ///
        /// A measurement run keeps its launch-time visibility: its cloaked surfaces are not on
        /// the desktop, so whatever the person at the machine does (maximizing a window, a
        /// fullscreen app, the display timing out) must not change the state being measured.
        /// Session lock still pauses it through the controller, and the stats say so.
        fn refresh_visibility(&mut self, window: &DaemonWindow) {
            self.foreground.follow_foreground();
            if self.measure.is_some() {
                return;
            }
            self.visibility.foreground = super::visibility::read_foreground();
            self.visibility.fullscreen_app = super::visibility::fullscreen_app_running();
            self.visibility.display_on = window.power().display_on;
        }

        /// Whether the battery policy applies: the real power source, or a measurement run that
        /// simulates battery power.
        ///
        /// Like visibility, a measurement run fixes the power source at launch: the battery
        /// state simulates battery power and every other state measures AC behaviour (the
        /// reference setup), so unplugging the measuring laptop does not change the state under
        /// test. The harness records the real power source with the machine facts.
        fn on_battery(&self, window: &DaemonWindow) -> bool {
            match self.measure.as_ref() {
                Some(measure) => matches!(
                    measure.state,
                    super::startup::MeasureState::Battery | super::startup::MeasureState::Static
                ),
                None => window.power().on_battery || window.power().battery_saver,
            }
        }

        /// The measurement counters, written once per housekeeping tick of a measurement run.
        fn write_stats(
            &self,
            window: &DaemonWindow,
            settings: &super::daemon_settings::DaemonSettings,
            state: &str,
            reasons: &MeasureReasons,
        ) {
            if self.measure.is_none() {
                return;
            }
            let stats = serde_json::json!({
                "pid": std::process::id(),
                "uptime_ms": u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "frames_presented": self.frames_presented,
                "frames_evaluated": self.frames_evaluated,
                "first_frame_ms": self
                    .first_frame
                    .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)),
                "wakeups": window.wakeups(),
                "idle_trims": self.idle_trim.trims(),
                "fps_cap": settings.fps_cap(self.on_battery(window)),
                "state": state,
                "hidden_reasons": reasons.hidden,
                "pause_reasons": reasons.pause,
                "slots_skipped": reasons.slots_skipped,
                "displays": reasons.displays,
                "resumes": self.driver.as_ref().map(super::measure::MeasureDriver::resumes),
                "slowest_resume_ms": self
                    .driver
                    .as_ref()
                    .map(|driver| driver.slowest_resume().as_secs_f64() * 1000.0),
                "scene_switches": self.driver.as_ref().map(super::measure::MeasureDriver::switches),
                "last_switch_uptime_ms": self
                    .driver
                    .as_ref()
                    .and_then(super::measure::MeasureDriver::last_switch)
                    .map(|at| {
                        u64::try_from(at.saturating_duration_since(self.started).as_millis())
                            .unwrap_or(u64::MAX)
                    }),
                "slowest_frame_ms": u64::try_from(reasons.slowest_frame.as_millis())
                    .unwrap_or(u64::MAX),
            });
            // Replace atomically so the harness never reads a torn file.
            let temporary = self.stats_path.with_extension("json.tmp");
            if std::fs::write(&temporary, stats.to_string()).is_ok() {
                let _ = std::fs::rename(&temporary, &self.stats_path);
            }
        }

        fn notify(&self, text: &str) {
            if let Some(tray) = self.tray.as_ref() {
                tray.notify("AsciiWall", text);
            }
        }
    }

    /// What the loop must do after the shell handled this iteration's window events.
    #[derive(Debug, Default)]
    struct ShellOutcome {
        quit: bool,
        next: bool,
        refreshes: Vec<RefreshScope>,
    }

    /// Runs the shell controller for the window events recorded since the last iteration:
    /// relaunch, tray clicks and menu, Explorer restarts, power and foreground changes.
    fn handle_shell_events(
        window: &mut DaemonWindow,
        shell: &mut ShellRuntime<'_>,
        status: &super::tray::TrayStatus,
    ) -> ShellOutcome {
        use super::desktop_shell::DaemonCommand;
        let events = window.take_shell_events();
        let mut commands = std::mem::take(&mut shell.pending);
        if events.taskbar_recreated
            && let Some(tray) = shell.tray.as_mut()
        {
            tray.readd();
        }
        // APP-001: a busy foreground app must not keep waking the loop through its location events.
        let rest = if shell.animating {
            super::visibility::LOCATION_REST_ANIMATING
        } else {
            super::visibility::LOCATION_REST_IDLE
        };
        let listening_again = shell.foreground.settle(Instant::now(), rest);
        if events.foreground_changed || events.power_changed || listening_again {
            shell.refresh_visibility(window);
        }
        if events.show_requested {
            commands.push(shell.desktop.relaunched());
        }
        match events.tray {
            Some(super::tray::TrayEvent::Activate) => {
                commands.extend(
                    shell
                        .desktop
                        .tray_action(super::tray::TrayAction::Open, status),
                );
            }
            Some(super::tray::TrayEvent::Menu { x, y }) => {
                let menu = super::tray::tray_menu(status);
                let (entries, scenes) = super::tray::menu_entries(&menu);
                let command = super::tray::show_menu(window.hwnd(), &entries, &scenes, x, y);
                if let Some(action) = super::tray::action_for_command(&menu, command) {
                    commands.extend(shell.desktop.tray_action(action, status));
                }
            }
            Some(super::tray::TrayEvent::Ignored) | None => {}
        }
        let mut outcome = ShellOutcome::default();
        for command in commands {
            match command {
                DaemonCommand::OpenSettings => {
                    let opened = super::tray::open_settings_app(
                        &shell.install_directory,
                        &super::tray::ProcessLauncher,
                    );
                    if let Some(notice) = opened.notice() {
                        shell.notify(&notice);
                    }
                }
                DaemonCommand::SetUserPaused(paused) => window.set_paused(paused),
                DaemonCommand::Next => outcome.next = true,
                DaemonCommand::ApplyScene(package) => match scene_from_package(&package) {
                    Some(choice) => window.request_scene(choice),
                    None => window.set_notice("That scene is no longer installed."),
                },
                DaemonCommand::Quit => {
                    window.request_stop();
                    outcome.quit = true;
                }
            }
        }
        while let Some(notice) = window.take_notice() {
            shell.notify(&notice);
        }
        if let Some(tray) = shell.tray.as_mut() {
            tray.set_tooltip(&super::tray::tooltip_text(status));
        }
        outcome
    }

    /// The tray's view of host truth.
    fn tray_status(
        live: bool,
        user_paused: bool,
        playlist_active: bool,
        current: SceneChoice,
        hidden_reason: Option<&'static str>,
    ) -> super::tray::TrayStatus {
        super::tray::TrayStatus {
            live,
            user_paused,
            playlist_active,
            scene: scene_display_name(current).to_owned(),
            active_package: scene_package(current).to_owned(),
            scenes: offered_scenes()
                .into_iter()
                .take(super::tray::MAX_TRAY_SCENES)
                .map(|choice| super::tray::TrayScene {
                    package: scene_package(choice).to_owned(),
                    title: scene_display_name(choice).to_owned(),
                })
                .collect(),
            hidden_reason,
        }
    }

    /// Fastest rate at which presented frames are mirrored for `wallpaper.snapshot`.
    const SNAPSHOT_MIRROR_INTERVAL: Duration = Duration::from_millis(250);

    /// A presented frame as a bounded snapshot: characters from the glyph table, sRGB colours.
    fn snapshot_of(
        frame: &AsciiFrame,
        table: &GlyphTable,
        visible: bool,
    ) -> Option<ascii_ipc::app_feed::CellSnapshot> {
        let size = frame.size();
        let columns = size.columns();
        let cells = frame.cells();
        let glyphs = table.glyphs();
        ascii_ipc::app_feed::CellSnapshot::sample(
            columns,
            size.rows(),
            frame.frame_id(),
            visible,
            |column, row| {
                let index =
                    usize::try_from(u64::from(row) * u64::from(columns) + u64::from(column))
                        .unwrap_or(usize::MAX);
                cells.get(index).map_or((' ', [0; 3], [0; 3]), |cell| {
                    let glyph = usize::try_from(cell.glyph())
                        .ok()
                        .and_then(|glyph| glyphs.get(glyph))
                        .map_or(' ', |glyph| glyph.character());
                    let [fr, fg, fb, _] = cell.fg_srgba8();
                    let [br, bg, bb, _] = cell.bg_srgba8();
                    (glyph, [fr, fg, fb], [br, bg, bb])
                })
            },
        )
    }

    /// `scenes.list`: every scene this run can apply, with the interactions it implements.
    fn scene_catalogue() -> Vec<ascii_ipc::app_feed::SceneEntry> {
        offered_scenes()
            .into_iter()
            .map(|choice| ascii_ipc::app_feed::SceneEntry {
                package_id: scene_package(choice).to_owned(),
                title: scene_display_name(choice).to_owned(),
                features: scene_reactions(choice)
                    .iter()
                    .filter(|(_, mode)| *mode != "none")
                    .map(|(kind, mode)| format!("{kind}:{mode}"))
                    .collect(),
            })
            .collect()
    }

    /// The reactions each scene really implements (MON-004), in the portable interaction
    /// vocabulary. They run only while pointer observation consent is on; no scene reacts to
    /// other windows.
    fn scene_reactions(choice: SceneChoice) -> [(&'static str, &'static str); 3] {
        // A library scene runs the generator of its kind, so it has that generator's reactions.
        let choice = match choice.source().kind() {
            ascii_scene::LiveSceneKind::Matrix => SceneChoice::Matrix,
            ascii_scene::LiveSceneKind::Starfield => SceneChoice::Starfield,
            ascii_scene::LiveSceneKind::Waves => SceneChoice::Wave,
            ascii_scene::LiveSceneKind::Noise => SceneChoice::Noise,
            ascii_scene::LiveSceneKind::EventHorizon
            | ascii_scene::LiveSceneKind::EventHorizonClassic => SceneChoice::EventHorizon,
            ascii_scene::LiveSceneKind::Particles | ascii_scene::LiveSceneKind::Fire => {
                SceneChoice::Particles
            }
        };
        let (pointer, click) = match choice {
            // A press pushes the particles away from the cursor.
            SceneChoice::Particles => ("none", "burst"),
            // The rain parts around the cursor.
            SceneChoice::Matrix => ("repel", "none"),
            // The vanishing point eases toward the cursor.
            SceneChoice::Starfield => ("parallax", "none"),
            // Clicks start ripples.
            SceneChoice::Wave => ("none", "ripple"),
            // The field is magnified under the cursor.
            SceneChoice::Noise => ("reveal", "none"),
            // The cursor is a small lensing mass that bends the disk toward it.
            SceneChoice::EventHorizon => ("attract", "none"),
            SceneChoice::Library(_) => ("none", "none"),
        };
        [("pointer", pointer), ("click", click), ("window", "none")]
    }

    /// `LibraryChanged` payload after a `rescan-library` refresh.
    fn library_report(library_root: &Path) -> serde_json::Value {
        let scan = super::library_scenes::scan(
            library_root,
            &super::library_scenes::desktop_host_profile(),
        );
        let offered: Vec<&str> = library_scenes()
            .iter()
            .map(|scene| scene.package_id.as_str())
            .collect();
        let applicable: Vec<&str> = scan
            .scenes
            .iter()
            .map(|scene| scene.package_id.as_str())
            .collect();
        let after_restart: Vec<&str> = applicable
            .iter()
            .copied()
            .filter(|package| !offered.contains(package))
            .collect();
        let not_offered: Vec<serde_json::Value> = scan
            .skipped
            .iter()
            .map(|(label, reason)| serde_json::json!({ "package": label, "reason": reason.describe() }))
            .collect();
        serde_json::json!({
            "offered": offered,
            "applicable": applicable,
            "applies_after_restart": after_restart,
            "not_offered": not_offered,
        })
    }

    /// APP-001 idle trim: after 30 s hidden, return every page the process can rebuild to the
    /// OS. Scene state stays; the next frame after a resume faults its pages back in.
    fn trim_working_set() {
        use windows_sys::Win32::System::{
            Memory::SetProcessWorkingSetSizeEx, Threading::GetCurrentProcess,
        };
        // SAFETY: the pseudo handle of the current process; (-1, -1) asks the memory manager
        // to remove as many pages as possible from the working set and changes no limit.
        unsafe { SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0) };
    }

    /// The live displays the controller publishes: the host's outputs and their coverage.
    fn live_displays(
        host: &WindowsHost,
        leases: &[SurfaceLease],
    ) -> Vec<super::desktop_control::LiveDisplay> {
        host.display_snapshot()
            .iter()
            .map(|display| super::desktop_control::LiveDisplay {
                monitor: display.identity().id(),
                left: display.left_px(),
                top: display.top_px(),
                width: display.width_px(),
                height: display.height_px(),
                covered: leases
                    .iter()
                    .any(|lease| lease.display() == display.identity()),
            })
            .collect()
    }

    const fn health_name(health: HostHealth) -> &'static str {
        match health {
            HostHealth::Unknown => "unknown",
            HostHealth::Starting => "starting",
            HostHealth::Healthy => "healthy",
            HostHealth::Degraded => "degraded",
            HostHealth::Unavailable => "unavailable",
            HostHealth::Faulted => "faulted",
        }
    }

    /// Detaches surfaces of displays the controller excludes (stopped by a client, or disabled
    /// by the restart circuit breaker). Returns whether any lease was removed.
    fn detach_excluded(
        host: &mut WindowsHost,
        leases: &mut Vec<SurfaceLease>,
        excluded: &[MonitorId],
    ) -> Result<bool, Box<dyn Error>> {
        let mut removed = false;
        while let Some(index) = leases
            .iter()
            .position(|lease| excluded.contains(&lease.display().id()))
        {
            let lease = leases.remove(index);
            removed = true;
            match host.detach(lease) {
                Ok(()) => {}
                Err(error) if host_interrupted(host, &error) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(removed)
    }

    fn animate_loop(
        host: &mut WindowsHost,
        window: &mut DaemonWindow,
        frames: &mut DesktopFrameState<'_>,
        pointer_runtime: &mut PointerRuntime,
        control: &mut super::desktop_control::DesktopControl,
        shell: &mut ShellRuntime<'_>,
        settings: &mut super::daemon_settings::DaemonSettings,
    ) -> Result<(), Box<dyn Error>> {
        let DesktopFrameState {
            context,
            next_frame_id,
            blank,
            outputs,
            leases,
        } = frames;
        let PointerRuntime {
            interaction: pointer,
            observer,
            topology,
            policy,
        } = pointer_runtime;
        let mut last_update = None;
        let mut covered_topology = None;
        let mut last_topology_check = None;
        let mut attach_retry = NewOutputAttachRetry::default();
        let mut pointer_revision = None;
        // True once the pointer topology came from the native MON-001 capture.
        let mut topology_is_native = false;
        let mut last_pointer_topology_check = None;
        let mut last_paused = window.is_paused();
        let mut last_metrics_check: Option<Instant> = None;
        let started = Instant::now();
        let mut submitted = [None; MAX_WINDOWS_HOST_DISPLAYS];
        let mut presentation_pending = false;
        let mut pending_scene: Option<PendingScene> = None;
        let mut current_choice = shell.initial;
        let mut excluded: Vec<MonitorId> = Vec::new();
        let mut last_ui_paused = window.is_paused();
        // E8: the wallpaper just became visible; its next frame must move at once.
        let mut resumed = false;
        let mut last_assignments = 0_usize;
        let mut last_report: Option<Instant> = None;
        // Host truth the tray reads; refreshed every iteration once coverage is known.
        let mut host_status = tray_status(false, window.is_paused(), false, current_choice, None);
        // APP-001: frames are produced at most at the fps cap of the current power source, on a
        // fixed slot grid, and only while a display is visible.
        let mut pacer = super::pacing::FramePacer::new(settings.fps_cap(shell.on_battery(window)));
        let mut last_stats: Option<Instant> = None;
        let mut slowest_frame = Duration::ZERO;
        let mut last_mirror: Option<Instant> = None;
        let mut mirrored = false;
        let mut mirror_dirty = true;
        window.set_pointer_observation_enabled(settings.pointer_observation);
        window.set_click_scope(ClickScope::from_setting(settings.clicks_everywhere));
        // The scene on screen was persisted (and a first run completed) once it went live.
        let mut live_scene_recorded = false;
        while !window.is_stopped() {
            window.pump_messages();
            if window.is_stopped() {
                break;
            }
            // APP-001: the settings directory changed. One reload per new revision; a file that
            // does not validate keeps the last good settings and is reported to clients.
            if std::mem::take(&mut shell.settings_signalled) {
                if let Some(watch) = shell.settings_watch.as_ref() {
                    watch.rearm();
                }
                match shell.settings_reader.reload(Some(settings.revision)) {
                    super::daemon_settings::Reload::Unchanged => {}
                    super::daemon_settings::Reload::Applied(applied) => {
                        if applied.pointer_observation != settings.pointer_observation {
                            window.set_pointer_observation_enabled(applied.pointer_observation);
                        }
                        if applied.clicks_everywhere != settings.clicks_everywhere {
                            window.set_click_scope(ClickScope::from_setting(
                                applied.clicks_everywhere,
                            ));
                        }
                        *settings = applied;
                        control.settings_reloaded(
                            settings.revision,
                            true,
                            None,
                            settings.summary(),
                        );
                    }
                    super::daemon_settings::Reload::Rejected { reason } => {
                        control.settings_reloaded(
                            settings.revision,
                            false,
                            Some(&reason),
                            settings.summary(),
                        );
                    }
                }
            }
            // APP-001 measurement states that change while they run (E7 to E9).
            let first_frame_presented = shell.first_frame.is_some();
            match shell
                .driver
                .as_mut()
                .and_then(|driver| driver.step(Instant::now(), first_frame_presented))
            {
                Some(super::measure::MeasureStep::Hide) => shell.visibility.force_hidden = true,
                Some(super::measure::MeasureStep::Show) => shell.visibility.force_hidden = false,
                Some(super::measure::MeasureStep::SwitchScene) => {
                    window.request_scene(next_built_in_scene(current_choice));
                }
                None => {}
            }
            // UIX-001: tray menu, relaunch requests, power and foreground notifications.
            let shell_outcome = handle_shell_events(window, shell, &host_status);
            if shell_outcome.quit || window.is_stopped() {
                break;
            }
            if shell_outcome.next && !control.request_next() {
                window.set_notice("No playlist is active.");
            }
            pacer.set_fps(settings.fps_cap(shell.on_battery(window)));
            // SEC-001/QA-001: execute what authenticated CLI clients asked for.
            let mut directives = control.poll();
            if directives.quit {
                window.request_stop();
                break;
            }
            directives.refreshes.extend(shell_outcome.refreshes);
            for refresh in &directives.refreshes {
                match refresh {
                    RefreshScope::Redraw => {
                        submitted.fill(None);
                        presentation_pending = true;
                    }
                    RefreshScope::RestartScene => {
                        window.request_scene(current_choice);
                    }
                    RefreshScope::ReattachDesktop => {
                        if host.recovery_retry_required() {
                            window.request_recovery();
                        }
                        covered_topology = None;
                        last_topology_check = None;
                        attach_retry.clear();
                    }
                    // Built-in scenes have no external source or library to re-read.
                    // Built-in scenes have no external source to re-read.
                    RefreshScope::ReloadSource => {}
                    // APP-001: report what the library holds now. Scenes offered by this run
                    // stay fixed (their indexes back live outputs); new packages apply after a
                    // restart of the daemon, and the notification says so.
                    RefreshScope::RescanLibrary => {
                        control.library_changed(library_report(&shell.library_root));
                    }
                }
            }
            let mut client_scene = None;
            if let Some(package) = directives.scene {
                match scene_from_package(&package) {
                    Some(choice) => client_scene = Some(choice),
                    None => control.scene_rejected(),
                }
            }
            // A pause chosen before a display had an assignment (or a display added while
            // paused) applies to the new assignments too, instead of being lost to them.
            let assignments = control.assignment_count();
            if window.is_paused() != last_ui_paused || assignments != last_assignments {
                control.set_user_paused(window.is_paused());
                last_assignments = assignments;
            }
            // Without assignments the controller has no pause to report; the window keeps its own.
            let user_paused = control.user_paused();
            if assignments > 0 && user_paused != window.is_paused() {
                window.set_paused(user_paused);
            }
            last_ui_paused = window.is_paused();
            let now_excluded = control.excluded();
            if now_excluded != excluded {
                // A client stopped or re-applied a display: re-run coverage for the new set.
                excluded = now_excluded;
                covered_topology = None;
                last_topology_check = None;
            }
            let events = host.poll();
            if window.take_recovery_request() {
                match host.retry_recovery() {
                    Ok(()) => {}
                    Err(WindowsHostError::SessionUnavailable | WindowsHostError::SecureDesktop) => {
                        window.update_status(PlaybackStatus::RetryOnInteractiveDesktop)?;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            let health = host.capabilities().health();
            let recovery_required = host.recovery_retry_required();
            if health == HostHealth::Faulted && !recovery_required {
                return Err(WindowsHostError::RecoveryUnavailable.into());
            }
            // WND-004: a lease bookkeeping fault re-reads the host's authoritative lease set
            // instead of ending the wallpaper.
            let leases_changed = update_host_leases(host, leases, &events)
                .unwrap_or_else(|_| resync_leases(host, leases))
                | detach_excluded(host, leases, &excluded).unwrap_or(true);
            let previous_topology = covered_topology;
            let mut coverage = Coverage::Complete;
            if !matches!(health, HostHealth::Healthy | HostHealth::Degraded) {
                last_topology_check = None;
            } else if leases_changed
                || last_topology_check
                    .is_none_or(|last: Instant| last.elapsed() >= DISPLAY_COVERAGE_CHECK_INTERVAL)
            {
                coverage = cover_connected_displays(
                    host,
                    window,
                    leases,
                    &mut covered_topology,
                    &mut attach_retry,
                    &excluded,
                )?;
                last_topology_check = (coverage == Coverage::Complete).then(Instant::now);
            }
            if window.is_stopped() {
                break;
            }
            let live = live_displays(host, leases);
            control.sync_displays(&live, Instant::now());
            let wallpaper_available =
                coverage.wallpaper_available(host.capabilities().health(), !leases.is_empty());
            window.update_status(PlaybackStatus::for_host(
                recovery_required,
                window.status == PlaybackStatus::RetryOnInteractiveDesktop,
                wallpaper_available,
                window.is_paused(),
            ))?;
            // APP-001: which displays can be seen. Display power, a fullscreen app and the
            // foreground window come from notifications; nothing here polls.
            let visibility = super::visibility::VisibilityInputs {
                display_on: shell.visibility.display_on || !settings.pause_on_display_sleep,
                ..shell.visibility
            };
            // CFG-011: the user's visibility rules decide which coverage pauses a display, and
            // the pause and resume delays keep a window being dragged from flapping it.
            let decisions: Vec<(MonitorId, Option<super::visibility::HiddenReason>)> = live
                .iter()
                .map(|display| {
                    let rect = super::visibility::ScreenRect::new(
                        display.left,
                        display.top,
                        display.left.saturating_add_unsigned(display.width),
                        display.top.saturating_add_unsigned(display.height),
                    );
                    let was_covered = shell.visibility_debounce.was_covered(display.monitor);
                    (
                        display.monitor,
                        super::visibility::display_hidden(
                            &visibility,
                            rect,
                            &settings.visibility,
                            was_covered,
                        ),
                    )
                })
                .collect();
            let hidden: Vec<(MonitorId, super::visibility::HiddenReason)> = shell
                .visibility_debounce
                .update(&decisions, &settings.visibility, Instant::now());
            let battery_paused = shell.on_battery(window)
                && settings.on_battery == super::daemon_settings::BatteryPolicy::Pause;
            host_status = tray_status(
                wallpaper_available,
                window.is_paused(),
                control.playlist_active(),
                current_choice,
                hidden.first().map(|(_, reason)| reason.label()),
            );
            if wallpaper_available && !live_scene_recorded {
                // The first live assignment of this run: a first run is complete, and the scene
                // on screen is what the next launch restores.
                live_scene_recorded = true;
                let _ = shell.desktop.scene_applied(scene_package(current_choice));
            }

            let topology_lifecycle_changed = topology_refresh_required(
                leases_changed,
                events.reconciliation_revision().is_some(),
            );
            let now = Instant::now();
            let mut topology_changed = false;
            if topology_lifecycle_changed
                || covered_topology != previous_topology
                || last_pointer_topology_check.is_none_or(|last: Instant| {
                    now.saturating_duration_since(last) >= DISPLAY_COVERAGE_CHECK_INTERVAL
                })
            {
                let displays = host.display_snapshot();
                last_pointer_topology_check = Some(now);
                let revision_changed = pointer_revision.is_none_or(|generation| {
                    topology_revision_changed(generation, displays.revision())
                });
                // Prefer the native MON-001 capture (rotation, mirror groups and DPI evidence
                // from the leased HWNDs) once every display is leased; keep the host's physical
                // bounds while coverage is incomplete or the native capture is unavailable. A
                // failed native retry never resets pointer state on its own.
                let native = ((revision_changed || !topology_is_native)
                    && coverage == Coverage::Complete
                    && displays.iter().next().is_some())
                .then(|| {
                    host.output_topology(DisplayRoutingMode::PerDisplay, SCENE_COLUMNS, SCENE_ROWS)
                        .ok()
                })
                .flatten()
                .filter(|native| {
                    native.generation() == Generation::from_value(displays.revision())
                });
                topology_changed = revision_changed || native.is_some();
                if topology_changed {
                    topology_is_native = native.is_some();
                    *topology = match native {
                        Some(native) => Some(native),
                        None if displays.iter().next().is_some() => {
                            build_pointer_topology(&displays).ok()
                        }
                        None => None,
                    };
                    pointer_revision = Some(Generation::from_value(displays.revision()));
                }
            }
            if topology_changed || topology_lifecycle_changed || !wallpaper_available {
                let barrier = observer.as_ref().map_or(0, WindowsObserver::now_ms);
                pointer.unavailable(barrier, PointerInputSource::GlobalObserver);
            }

            let mut last_session_lock_state = None;
            let mut session_locked = false;
            for event in events.iter() {
                if let HostEvent::Feed(FeedEvent::SessionLock { state, .. }) = event {
                    last_session_lock_state = Some(*state);
                    session_locked |= *state == ascii_platform::SessionLockState::Locked;
                }
            }
            // INT-005: consent inputs (user switch, click scope, session lock, host health) feed
            // one gate, in the running observer's clock domain.
            let gate_now = observer.as_ref().map_or(0, WindowsObserver::now_ms);
            if session_locked {
                control.set_session_locked(true);
                let was_enabled = window.pointer_observation_enabled() || observer.is_some();
                window.set_pointer_observation_enabled(false);
                window.set_session_lock_notice(true, last_session_lock_state, was_enabled);
                policy.set_session_locked(true, gate_now);
            } else if last_session_lock_state == Some(ascii_platform::SessionLockState::Unlocked) {
                control.set_session_locked(false);
                window.set_session_lock_notice(false, last_session_lock_state, false);
                policy.set_session_locked(false, gate_now);
                let barrier = observer.as_ref().map_or(0, WindowsObserver::now_ms);
                pointer.unavailable(barrier, PointerInputSource::GlobalObserver);
            }
            policy.set_host_healthy(
                matches!(health, HostHealth::Healthy | HostHealth::Degraded),
                gate_now,
            );
            if let Some(scope) = window.take_click_scope_request() {
                policy.set_click_scope(scope, gate_now);
            }
            policy.set_pointer_reactions(window.pointer_observation_enabled(), gate_now);
            // The observer runs with exactly the native grants the gate makes effective: a
            // narrower or wider consent replaces it, and nothing effective means no observer.
            let wanted = policy.observer_consent();
            if observer
                .as_ref()
                .is_some_and(|active| active.consent() != wanted)
                && let Some(mut active) = observer.take()
            {
                pointer.set_global_enabled(false, active.now_ms());
                policy.observer_stopped();
                // The observer is dropped either way; a failed revoke never ends the wallpaper.
                let _ = active.revoke();
            }
            if observer.is_none() && !wanted.is_disabled() {
                match WindowsObserver::start(wanted) {
                    Ok(started) => {
                        policy.observer_started(started.now_ms());
                        pointer.set_global_enabled(true, started.now_ms());
                        *observer = Some(started);
                    }
                    // Pointer reactions are optional: turn them off with a notice and keep
                    // the wallpaper running.
                    Err(_) => {
                        window.revoke_pointer_observation(ObserverStop::AdapterFault);
                        policy.set_pointer_reactions(false, gate_now);
                    }
                }
            }

            // Per-display pause (CLI `wallpaper pause --display`, session lock) gates only that
            // display's presentation; the scene stops advancing once every surface is paused.
            let paused_monitors = control.paused();
            let active: Vec<SurfaceLease> = leases
                .iter()
                .filter(|lease| !paused_monitors.contains(&lease.display().id()))
                .copied()
                .collect();
            let visible = active
                .iter()
                .filter(|lease| {
                    !hidden
                        .iter()
                        .any(|(monitor, _)| *monitor == lease.display().id())
                })
                .count();
            let paused = window.is_paused()
                || battery_paused
                || pacer.period().is_none()
                || (!leases.is_empty() && visible == 0);
            if paused != last_paused {
                pointer.clear(observer.as_ref().map_or(0, WindowsObserver::now_ms));
                last_paused = paused;
                resumed = !paused;
            }
            let observer_stopped = observer.as_mut().and_then(|active| {
                if wallpaper_available && let Some(topology) = topology.as_ref() {
                    poll_pointer_feed(active, policy, pointer, topology, topology.generation())
                } else {
                    let _ = active.poll();
                    observer_stop(&active.reconciliation_snapshot())
                }
            });
            if let Some(stop) = observer_stopped
                && let Some(mut active) = observer.take()
            {
                window.revoke_pointer_observation(stop);
                pointer.set_global_enabled(false, active.now_ms());
                policy.set_pointer_reactions(false, active.now_ms());
                policy.observer_stopped();
                let _ = active.revoke();
            }

            // MON-004: re-plan each display's grid when its size, DPI or work area changes. The
            // check is cheap; it runs on lease changes, on display/DPI/setting messages, and
            // at least every DISPLAY_METRICS_INTERVAL. Re-layout itself is debounced per output.
            let now_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let mut outputs_changed = false;
            if wallpaper_available
                && (leases_changed
                    || window.take_display_change()
                    || last_metrics_check
                        .is_none_or(|last: Instant| last.elapsed() >= DISPLAY_METRICS_INTERVAL))
            {
                last_metrics_check = Some(Instant::now());
                let displays = host.display_snapshot();
                let mut metrics = Vec::new();
                metrics
                    .try_reserve_exact(leases.len())
                    .map_err(|_| io::Error::other("unable to reserve display metrics"))?;
                for lease in leases.iter() {
                    if let Some(display) = displays
                        .iter()
                        .find(|display| display.identity() == lease.display())
                    {
                        metrics.push((lease.display(), output_metrics(display)));
                    }
                }
                // A scene that cannot re-plan keeps its previous grid on screen.
                outputs_changed |= outputs
                    .sync(&metrics, context, next_frame_id, now_ms)
                    .unwrap_or(false);
            }
            outputs_changed |= outputs
                .poll_relayouts(context, next_frame_id, now_ms)
                .unwrap_or(false);
            if outputs_changed {
                submitted.fill(None);
            }

            let mut scene_changed = false;
            // WND-004: scene requests are queued, never rejected because the wallpaper is being
            // re-attached; the newest request wins.
            queue_scene_request(
                &mut pending_scene,
                window.take_scene_request(),
                client_scene,
            );
            if let Some(PendingScene {
                choice,
                from_client,
            }) = pending_scene
                && scene_switch_ready(wallpaper_available, coverage, presentation_pending)
            {
                pending_scene = None;
                // A transition never inherits transient pointer content.
                submitted.fill(None);
                presentation_pending = true;
                match outputs.switch(choice, context, next_frame_id) {
                    Ok(()) => {
                        scene_changed = true;
                        last_update = None;
                        pointer.clear(observer.as_ref().map_or(0, WindowsObserver::now_ms));
                        current_choice = choice;
                        // A host rebuild re-enters this loop with the scene on screen.
                        shell.initial = choice;
                        control.scene_applied(scene_package(choice));
                        if let Some(driver) = shell.driver.as_mut() {
                            driver.switched(Instant::now());
                        }
                        window.scene_selection_result(choice, true);
                        // UIX-001: the next launch restores the scene the user applied.
                        if shell.desktop.scene_applied(scene_package(choice)).is_err() {
                            window.set_notice(
                                "Scene applied, but it could not be saved for next launch.",
                            );
                        }
                    }
                    Err(_) => {
                        if from_client {
                            control.scene_rejected();
                        }
                        window.scene_selection_result(choice, false);
                        last_update = None;
                    }
                }
            }

            // A frame is produced only on its slot of the fps cap; between slots the loop waits
            // below and the scene clock keeps running from the last frame.
            let frame_now = Instant::now();
            let frame_due = pacer.due(frame_now) || scene_changed;
            if frame_due && !paused && wallpaper_available && std::mem::take(&mut resumed) {
                resume_clock(&mut last_update, frame_now);
            }
            let elapsed = if frame_due || paused || !wallpaper_available {
                playback_elapsed(
                    &mut last_update,
                    frame_now,
                    paused,
                    wallpaper_available,
                    leases_changed,
                    covered_topology != previous_topology,
                )
            } else {
                None
            };
            if !paused && wallpaper_available && frame_due {
                pacer.frame_done(frame_now);
                shell.frames_evaluated += 1;
            } else if paused || !wallpaper_available {
                pacer.reset();
            }
            let mut base_changed = scene_changed || outputs_changed;
            if let Some(elapsed) = elapsed {
                if elapsed > Duration::from_millis(250) {
                    pointer.clear(observer.as_ref().map_or(0, WindowsObserver::now_ms));
                }
                // Consent gate: pointer data reaches a scene only while the user-approved
                // observer runs, and only the display under the pointer receives it. INT-002:
                // button transitions additionally pass the reaction-scope policy.
                let observer_state = policy.observer_state(observer.is_some());
                let step = policy.qualify_step(
                    &pointer.pending_step(),
                    observer_state,
                    observer.as_ref().map_or(0, WindowsObserver::now_ms),
                );
                let routed = observer
                    .is_some()
                    .then(|| RoutedPointer::from_step(&step))
                    .flatten()
                    .filter(|routed| {
                        leases
                            .iter()
                            .any(|lease| lease.display().id() == routed.monitor)
                    });
                // A failed step keeps the last frame on screen and retries on the next tick.
                let (stepped, changed) = outputs
                    .advance(elapsed, routed.as_ref(), context, next_frame_id)
                    .unwrap_or((false, false));
                if stepped {
                    pointer.consume_step();
                    policy.commit_step();
                }
                base_changed |= changed;
            }
            if wallpaper_available {
                if base_changed || leases_changed || presentation_pending {
                    let presented_before = shell.frames_presented;
                    presentation_pending = match present_frame(
                        host,
                        leases,
                        outputs,
                        blank,
                        &mut submitted,
                        &mut shell.frames_presented,
                    ) {
                        Ok(complete) => {
                            if shell.first_frame.is_none() && shell.frames_presented > 0 {
                                shell.first_frame = Some(process_uptime());
                            }
                            !complete
                        }
                        // WND-004: an unexpected present error re-reads the host's lease set
                        // and retries; device loss surfaces through host health.
                        Err(_) => {
                            resync_leases(host, leases);
                            submitted.fill(None);
                            covered_topology = None;
                            true
                        }
                    };
                    if shell.frames_presented > presented_before
                        && let Some(driver) = shell.driver.as_mut()
                    {
                        driver.presented(Instant::now());
                    }
                }
            } else {
                presentation_pending = true;
            }
            // APP-001 live-frame mirror for `wallpaper.snapshot`: only while a client asked for
            // one recently, at most four times a second, and only from frames already presented.
            mirror_dirty |= base_changed;
            if control.snapshot_wanted() {
                let now = Instant::now();
                if (mirror_dirty || !mirrored)
                    && last_mirror.is_none_or(|last: Instant| {
                        now.saturating_duration_since(last) >= SNAPSHOT_MIRROR_INTERVAL
                    })
                {
                    for lease in leases.iter() {
                        let monitor = lease.display().id();
                        let visible = wallpaper_available
                            && !paused
                            && !hidden.iter().any(|(hidden, _)| *hidden == monitor);
                        if let Some(snapshot) = outputs
                            .frame_for(lease.display())
                            .and_then(|frame| snapshot_of(frame, context.glyph_table, visible))
                        {
                            control.publish_snapshot(monitor, snapshot);
                        }
                    }
                    mirrored = true;
                    mirror_dirty = false;
                    last_mirror = Some(now);
                }
            } else if mirrored {
                control.release_snapshots();
                mirrored = false;
            }
            if last_report
                .is_none_or(|last: Instant| last.elapsed() >= DISPLAY_COVERAGE_CHECK_INTERVAL)
            {
                control.publish_report(
                    &live,
                    &super::desktop_control::LiveFacts {
                        health: health_name(host.capabilities().health()),
                        scene: scene_name(current_choice),
                        pointer_observation: window.pointer_observation_enabled(),
                        observer_running: observer.is_some(),
                        reaction_scope: policy.click_scope().report_name(),
                        consent: policy.consent_report(),
                    },
                );
                last_report = Some(Instant::now());
            }
            // APP-001 idle trim: once nothing has been visible (or everything was paused) for
            // 30 s, give the working set back.
            let now = Instant::now();
            if frame_due && shell.measure.is_some() {
                slowest_frame = slowest_frame.max(now.saturating_duration_since(frame_now));
            }
            if shell.idle_trim.observe(wallpaper_available && paused, now) {
                trim_working_set();
            }
            if shell.measure.as_ref().is_some_and(|measure| {
                measure
                    .seconds
                    .is_some_and(|seconds| shell.started.elapsed() >= Duration::from_secs(seconds))
            }) {
                window.request_stop();
                break;
            }
            if shell.measure.is_some()
                && last_stats.is_none_or(|last: Instant| last.elapsed() >= Duration::from_secs(1))
            {
                let idle = !wallpaper_available || paused;
                let reasons = MeasureReasons {
                    hidden: hidden.iter().map(|(_, reason)| reason.name()).collect(),
                    pause: control.pause_reasons(),
                    slots_skipped: pacer.skipped(),
                    displays: leases.len(),
                    slowest_frame: std::mem::take(&mut slowest_frame),
                };
                shell.write_stats(
                    window,
                    settings,
                    if idle { "idle" } else { "animating" },
                    &reasons,
                );
                last_stats = Some(now);
            }
            // Block until the next frame slot, a message, a client request, a settings change
            // or the coalesced housekeeping tick. Nothing here sleeps or spins.
            let mirroring = control.snapshot_wanted() && !paused;
            let recovering = !wallpaper_available
                || control.notifications_pending()
                || mirroring
                || presentation_pending
                || pending_scene.is_some()
                || recovery_required
                || attach_retry.waiting_at(now)
                || outputs.relayout_pending()
                || coverage != Coverage::Complete;
            let state = if recovering {
                super::pacing::LoopState::Recovering
            } else if paused {
                super::pacing::LoopState::Idle
            } else {
                super::pacing::LoopState::Animating
            };
            shell.animating = state == super::pacing::LoopState::Animating;
            // Wake for the idle trim, a delayed visibility change, the end of the location
            // hook's rest or a measurement step, whichever is first.
            let deadline = [
                shell.idle_trim.deadline(),
                shell.visibility_debounce.deadline(),
                shell.foreground.deadline(),
                shell
                    .driver
                    .as_ref()
                    .and_then(super::measure::MeasureDriver::deadline),
            ]
            .into_iter()
            .flatten()
            .min();
            let timeout = super::pacing::wait_timeout(state, &pacer, now, deadline);
            let frame = (state == super::pacing::LoopState::Animating)
                .then(|| pacer.until_next(now))
                .flatten();
            window.pump_messages();
            if window.is_stopped() || window.has_pending_events() || shell.foreground.unsettled() {
                continue;
            }
            let handles: Vec<HANDLE> = shell
                .settings_watch
                .as_ref()
                .map(super::daemon_settings::SettingsWatch::handle)
                .into_iter()
                .collect();
            if let Woke::Handle(0) = window.wait(frame, timeout, &handles) {
                shell.settings_signalled = true;
            }
        }
        Ok(())
    }

    /// Replaces the loop's lease set with the host's authoritative one. Returns true (changed).
    fn resync_leases(host: &WindowsHost, leases: &mut Vec<SurfaceLease>) -> bool {
        let snapshot = host.reconciliation_snapshot();
        if replace_leases_from_snapshot(leases, &snapshot, snapshot.revision()).is_err() {
            leases.clear();
        }
        true
    }

    fn detach_current_leases(
        host: &mut WindowsHost,
        leases: &mut Vec<SurfaceLease>,
    ) -> Result<(), Box<dyn Error>> {
        // Present can retire leases after the last poll. Read ownership without pumping
        // the host again, so stopping cannot trigger a new attachment.
        let snapshot = host.reconciliation_snapshot();
        replace_leases_from_snapshot(leases, &snapshot, snapshot.revision())?;
        detach_all(leases, |lease| host.detach(lease))?;
        Ok(())
    }

    fn detach_all<L, E>(
        leases: &mut Vec<L>,
        mut detach: impl FnMut(L) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut first_error = None;
        for lease in leases.drain(..) {
            match detach(lease) {
                Err(error) if first_error.is_none() => first_error = Some(error),
                _ => {}
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    #[derive(Default)]
    struct PlaybackState {
        paused: bool,
        stopped: bool,
        session_ending: bool,
        pointer_observation_enabled: bool,
        recovery_requested: bool,
        scene_request: Option<SceneChoice>,
        /// MON-004: a display, DPI or work-area message arrived; re-read output metrics.
        display_changed: bool,
        /// INT-002: the click scope shown on the scope button.
        click_scope: ClickScope,
        /// A scope change the event loop has not applied yet.
        click_scope_request: Option<ClickScope>,
    }

    impl PlaybackState {
        #[cfg(test)]
        fn toggle_pause(&mut self) -> bool {
            if !self.stopped {
                self.paused = !self.paused;
            }
            self.paused
        }

        #[cfg(test)]
        fn toggle_pointer_observation(&mut self) -> bool {
            if !self.stopped {
                self.pointer_observation_enabled = !self.pointer_observation_enabled;
            }
            self.pointer_observation_enabled
        }

        fn request_recovery(&mut self, available: bool) {
            self.recovery_requested |= available && !self.stopped;
        }

        fn take_recovery_request(&mut self) -> bool {
            std::mem::take(&mut self.recovery_requested)
        }

        fn request_stop(&mut self) {
            self.stopped = true;
            self.pointer_observation_enabled = false;
            self.recovery_requested = false;
            self.scene_request = None;
        }
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum ObserverNoticeState {
        #[default]
        Default,
        LockedWhileDisabled,
        ObserverRevokedByLock,
        ObserverStopped(ObserverStop),
    }

    impl ObserverNoticeState {
        fn current_message(&self) -> &'static str {
            match self {
                Self::Default => privacy_label_text(),
                Self::LockedWhileDisabled => observer_suspension_message(true, false),
                Self::ObserverRevokedByLock => observer_suspension_message(true, true),
                Self::ObserverStopped(ObserverStop::SessionUnavailable) => {
                    observer_suspension_message(false, true)
                }
                Self::ObserverStopped(ObserverStop::AdapterFault) => {
                    "Global observation stopped because the observer failed. Turn pointer reactions back on in AsciiWall settings to consent again."
                }
            }
        }

        fn session_locked(&mut self, was_enabled: bool) -> &'static str {
            if was_enabled {
                *self = Self::ObserverRevokedByLock;
            } else if *self == Self::Default {
                *self = Self::LockedWhileDisabled;
            }
            self.current_message()
        }

        fn session_events(
            &mut self,
            saw_locked: bool,
            last_state: Option<ascii_platform::SessionLockState>,
            was_enabled: bool,
        ) -> &'static str {
            if saw_locked {
                self.session_locked(was_enabled);
            }
            if last_state == Some(ascii_platform::SessionLockState::Unlocked) {
                self.session_unlocked();
            }
            self.current_message()
        }

        fn observer_stopped(
            &mut self,
            stop: ObserverStop,
            playback: &mut PlaybackState,
        ) -> &'static str {
            playback.pointer_observation_enabled = false;
            *self = Self::ObserverStopped(stop);
            self.current_message()
        }

        fn session_unlocked(&mut self) -> Option<&'static str> {
            if *self == Self::LockedWhileDisabled {
                *self = Self::Default;
                Some(privacy_label_text())
            } else {
                None
            }
        }

        #[cfg(test)]
        fn reset(&mut self) {
            *self = Self::Default;
        }
    }

    #[derive(Clone, Copy, Eq, PartialEq)]
    enum PlaybackStatus {
        WaitingForHost,
        RecoveryRequired,
        RetryOnInteractiveDesktop,
        Playing,
        Paused,
    }

    impl PlaybackStatus {
        fn for_host(
            recovery_required: bool,
            retry_blocked: bool,
            wallpaper_available: bool,
            paused: bool,
        ) -> Self {
            if recovery_required {
                if retry_blocked {
                    Self::RetryOnInteractiveDesktop
                } else {
                    Self::RecoveryRequired
                }
            } else if !wallpaper_available {
                Self::WaitingForHost
            } else if paused {
                Self::Paused
            } else {
                Self::Playing
            }
        }

        fn offers_retry(self) -> bool {
            matches!(
                self,
                Self::RecoveryRequired | Self::RetryOnInteractiveDesktop
            )
        }

        fn label(self) -> &'static str {
            match self {
                Self::WaitingForHost => "Waiting for Windows wallpaper surfaces.",
                // Either display enumeration or Explorer placement can exhaust recovery.
                Self::RecoveryRequired => {
                    "Wallpaper recovery stopped. Open AsciiWall and select Retry, or run `asciiwall refresh reattach-desktop`."
                }
                Self::RetryOnInteractiveDesktop => "Return to your unlocked desktop, then retry.",
                Self::Playing => "Playback enabled.",
                Self::Paused => "Playback paused.",
            }
        }
    }
    fn privacy_label_text() -> &'static str {
        "Global pointer and mouse-button observation is optional.\r\nNo keyboard capture or screenshots.\r\nNo input injection or replay."
    }

    fn observer_suspension_message(session_locked: bool, was_enabled: bool) -> &'static str {
        match (session_locked, was_enabled) {
            (true, true) => {
                "Global observation stopped because Windows session is locked. Turn pointer reactions back on in AsciiWall settings after unlocking."
            }
            (true, false) => "Windows session is locked. Global observation remains disabled.",
            (false, _) => {
                "Global observation stopped because Windows session is unavailable. Turn pointer reactions back on in AsciiWall settings to consent again."
            }
        }
    }

    #[cfg(test)]
    fn pointer_observation_label(enabled: bool) -> &'static str {
        if enabled {
            "Disable global pointer and mouse buttons"
        } else {
            "Enable global pointer and mouse buttons"
        }
    }

    /// Built-in scene packages the desktop controller installs and accepts in
    /// `wallpaper apply <package>`.
    const SCENE_PACKAGES: [(SceneChoice, &str); 6] = [
        (SceneChoice::Particles, "scene.particles"),
        (SceneChoice::Matrix, "scene.matrix"),
        (SceneChoice::Starfield, "scene.starfield"),
        (SceneChoice::Wave, "scene.wave"),
        (SceneChoice::Noise, "scene.noise"),
        (SceneChoice::EventHorizon, "scene.event-horizon"),
    ];

    fn scene_package(choice: SceneChoice) -> &'static str {
        if let SceneChoice::Library(index) = choice {
            return library_scenes()
                .get(usize::from(index))
                .map_or("scene.particles", |scene| scene.package_id.as_str());
        }
        SCENE_PACKAGES
            .iter()
            .find(|(candidate, _)| *candidate == choice)
            .map_or("scene.particles", |(_, package)| package)
    }

    /// Built-in packages, then the installed library scenes this run offers. Anything else
    /// (incompatible, not activatable, damaged or unknown) has no choice and is never played.
    fn scene_from_package(package: &str) -> Option<SceneChoice> {
        SCENE_PACKAGES
            .iter()
            .find(|(_, candidate)| *candidate == package)
            .map(|(choice, _)| *choice)
            .or_else(|| {
                library_scenes()
                    .iter()
                    .position(|scene| scene.package_id == package)
                    .and_then(|index| u8::try_from(index).ok())
                    .map(SceneChoice::Library)
            })
    }

    /// Why the last scene was not restored, when the shell record could not be trusted.
    fn shell_record_notice(issue: super::shell_state::ShellStateIssue) -> Option<&'static str> {
        use super::shell_state::ShellStateIssue;
        match issue {
            ShellStateIssue::Missing => None,
            ShellStateIssue::NewerVersion => Some(
                "Preferences were saved by a newer AsciiWall; the safe built-in scene is used.",
            ),
            ShellStateIssue::Unreadable
            | ShellStateIssue::TooLarge
            | ShellStateIssue::Malformed => {
                Some("Saved preferences could not be read; the safe built-in scene is used.")
            }
        }
    }

    /// Every choice the controller publishes: built-ins first, then library scenes.
    fn offered_scenes() -> Vec<SceneChoice> {
        SCENE_PACKAGES
            .iter()
            .map(|(choice, _)| *choice)
            .chain(
                (0..library_scenes().len())
                    .filter_map(|index| u8::try_from(index).ok())
                    .map(SceneChoice::Library),
            )
            .collect()
    }

    /// The built-in scene after `choice`, in tray order (E7 and E9 measurement).
    fn next_built_in_scene(choice: SceneChoice) -> SceneChoice {
        let next = SCENE_PACKAGES
            .iter()
            .position(|(built_in, _)| *built_in == choice)
            .map_or(0, |index| (index + 1) % SCENE_PACKAGES.len());
        SCENE_PACKAGES[next].0
    }

    fn scene_name(choice: SceneChoice) -> &'static str {
        scene_package(choice)
            .strip_prefix(super::desktop_control::SCENE_PACKAGE_PREFIX)
            .unwrap_or("unknown")
    }

    /// Display name: the built-in title, or the library package's bounded, display-safe name.
    fn scene_display_name(choice: SceneChoice) -> &'static str {
        match choice {
            SceneChoice::Particles => "Particles",
            SceneChoice::Matrix => "Matrix",
            SceneChoice::Starfield => "Starfield",
            SceneChoice::Wave => "Wave",
            SceneChoice::Noise => "Noise",
            SceneChoice::EventHorizon => "Event Horizon",
            SceneChoice::Library(index) => library_scenes()
                .get(usize::from(index))
                .map_or("Unknown", |scene| scene.name.as_str()),
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn show_info(message: &str) {
        let title = wide("AsciiWall");
        let message = wide(message);
        unsafe {
            MessageBoxW(
                null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    pub fn show_error(message: &str) {
        let title = wide("AsciiWall");
        let message = wide(message);
        unsafe {
            MessageBoxW(
                null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    #[cfg(test)]
    mod tests {
        include!("scene_picker_tests.rs");
        use super::{
            Coverage, DISPLAY_COVERAGE_CHECK_INTERVAL, HOST_REBUILD_BASE_DELAY,
            HOST_REBUILD_MAX_DELAY, LeaseSubmission, MAX_NEW_OUTPUT_ATTACH_BACKOFF_STEPS,
            NewOutputAttachRetry, ObserverNoticeState, ObserverStop, PendingScene, PlaybackState,
            PlaybackStatus, RESUME_ADVANCE, SceneChoice, SceneParameters, SceneResourceBudget,
            detach_all, host_rebuild_delay, is_host_device_loss, new_lease_set, observer_stop,
            observer_suspension_message, offered_scenes, playback_elapsed,
            pointer_observation_label, present_leases, privacy_label_text, queue_scene_request,
            reduce_lease_events, replace_leases_from_snapshot, resume_clock, scale_from_dpi,
            scene_switch_ready, work_area_insets,
        };
        use ascii_core::{MonitorFallbackMatch, MonitorId, MonitorIdentity};
        use ascii_platform::{
            AdapterVersion, CapabilityAvailability, CapabilityFeature, CapabilityRecord,
            CapabilityScope, CapabilitySet, Confidence, Freshness, HostEvent, HostEventQueue,
            HostHealth, HostIdentity, HostRestrictions, HostStateSnapshot,
            MAX_WINDOWS_HOST_DISPLAYS, ObservationReason, ProbeStatus, SurfaceLeaseError,
            SurfaceLeaseRegistry, SurfaceRetirementReason, WindowsHostError,
        };
        use ascii_scene::ApprovedSnapshots;
        use ascii_scene::{ParticleFieldGenerator, SceneDimensions, SceneRuntime};
        use std::time::{Duration, Instant};

        fn fixture_host() -> HostIdentity {
            HostIdentity::new(
                "asciiwall.desktop-test",
                AdapterVersion {
                    major: 1,
                    minor: 0,
                    patch: 0,
                },
                1,
            )
            .unwrap()
        }

        fn fixture_display(id: u8) -> MonitorIdentity {
            MonitorIdentity::new(
                MonitorId::new([id; 16]).unwrap(),
                MonitorFallbackMatch::new(0, 0, 1920, 1080).unwrap(),
            )
        }

        fn pointer_snapshot(
            availability: CapabilityAvailability,
            reason: Option<ascii_platform::CapabilityReason>,
        ) -> HostStateSnapshot {
            let mut capabilities = ascii_platform::CapabilitySnapshot::unknown(
                fixture_host(),
                HostRestrictions::empty(),
            );
            let pointer_record = CapabilityRecord::new(
                CapabilityFeature::PointerPosition,
                CapabilityScope::Desktop,
                availability,
                reason,
                Freshness::observed_at(10, 2_000),
                Confidence::Unknown,
                CapabilitySet::empty(),
            )
            .unwrap();
            capabilities.replace(pointer_record).unwrap();
            HostStateSnapshot::new(capabilities)
        }

        #[test]
        fn terminal_observer_capabilities_are_distinct_from_missing_position() {
            let secure_desktop = pointer_snapshot(
                CapabilityAvailability::Unavailable,
                Some(ascii_platform::CapabilityReason::SessionUnavailable),
            );
            assert!(secure_desktop.feeds().next().is_none());
            assert_eq!(
                observer_stop(&secure_desktop),
                Some(ObserverStop::SessionUnavailable)
            );

            let faulted = pointer_snapshot(
                CapabilityAvailability::Faulted,
                Some(ascii_platform::CapabilityReason::AdapterFault),
            );
            assert!(faulted.feeds().next().is_none());
            assert_eq!(observer_stop(&faulted), Some(ObserverStop::AdapterFault));

            let transient_absence = pointer_snapshot(
                CapabilityAvailability::Unavailable,
                Some(ascii_platform::CapabilityReason::FeedUnavailable),
            );
            assert!(transient_absence.feeds().next().is_none());
            assert_eq!(observer_stop(&transient_absence), None);
        }

        #[test]
        fn observer_fault_clears_consent_and_preserves_the_reason_until_user_reenables() {
            let mut playback = PlaybackState::default();
            let mut notice = ObserverNoticeState::default();
            assert!(playback.toggle_pointer_observation());
            let message = notice.observer_stopped(ObserverStop::AdapterFault, &mut playback);
            assert!(!playback.pointer_observation_enabled);
            assert!(message.contains("observer failed"));
            assert!(
                message.contains(
                    "Turn pointer reactions back on in AsciiWall settings to consent again"
                )
            );

            assert_eq!(notice.session_locked(false), message);
            assert_eq!(notice.session_unlocked(), None);
            assert_eq!(notice.current_message(), message);
            assert!(!playback.pointer_observation_enabled);
            assert!(playback.toggle_pointer_observation());
            notice.reset();
            assert_eq!(notice.current_message(), privacy_label_text());
        }

        #[test]
        fn suspended_observer_notice_is_contextual_and_requires_explicit_re_enable() {
            let locked_while_enabled = observer_suspension_message(true, true);
            assert!(locked_while_enabled.contains("observation stopped"));
            assert!(locked_while_enabled.contains("back on in AsciiWall settings after unlocking"));

            let locked_while_disabled = observer_suspension_message(true, false);
            assert!(locked_while_disabled.contains("remains disabled"));
            assert!(!locked_while_disabled.contains("observation stopped"));

            let unavailable = observer_suspension_message(false, true);
            assert!(unavailable.contains("observation stopped"));
            assert!(
                unavailable.contains(
                    "Turn pointer reactions back on in AsciiWall settings to consent again"
                )
            );
        }

        #[test]
        fn locked_notice_persists_through_empty_polls_until_unlock_event() {
            let mut disabled = ObserverNoticeState::default();
            let locked_notice = disabled.session_locked(false);
            assert!(locked_notice.contains("remains disabled"));

            for _ in 0..3 {
                assert_eq!(disabled.current_message(), locked_notice);
            }
            assert_eq!(disabled.session_unlocked(), Some(privacy_label_text()));

            let mut revoked = ObserverNoticeState::default();
            let revoked_notice = revoked.session_locked(true);
            for _ in 0..3 {
                assert_eq!(revoked.current_message(), revoked_notice);
            }
            assert_eq!(revoked.session_unlocked(), None);
            assert_eq!(revoked.current_message(), revoked_notice);
        }

        #[test]
        fn mixed_session_lock_events_follow_last_state_while_revoking_any_lock() {
            let unlocked = Some(ascii_platform::SessionLockState::Unlocked);
            let locked = Some(ascii_platform::SessionLockState::Locked);

            let mut locked_then_unlocked = ObserverNoticeState::default();
            assert_eq!(
                locked_then_unlocked.session_events(true, unlocked, false),
                privacy_label_text()
            );

            let mut unlocked_then_locked = ObserverNoticeState::default();
            assert!(
                unlocked_then_locked
                    .session_events(true, locked, false)
                    .contains("remains disabled")
            );

            let mut active_locked_then_unlocked = ObserverNoticeState::default();
            let revoked_notice = active_locked_then_unlocked.session_events(true, unlocked, true);
            assert!(revoked_notice.contains("observation stopped"));
            assert_eq!(
                active_locked_then_unlocked.current_message(),
                revoked_notice
            );
        }

        #[test]
        fn session_unavailable_revokes_consent_until_one_explicit_enable() {
            let mut notice = ObserverNoticeState::default();
            let mut playback = PlaybackState::default();
            assert!(playback.toggle_pointer_observation());
            let snapshot = pointer_snapshot(
                CapabilityAvailability::Unavailable,
                Some(ascii_platform::CapabilityReason::SessionUnavailable),
            );
            let stop = observer_stop(&snapshot).unwrap();
            let unavailable_notice = notice.observer_stopped(stop, &mut playback);
            assert!(!playback.pointer_observation_enabled);
            assert!(unavailable_notice.contains("session is unavailable"));
            assert!(
                unavailable_notice.contains(
                    "Turn pointer reactions back on in AsciiWall settings to consent again"
                )
            );
            assert!(
                pointer_observation_label(playback.pointer_observation_enabled)
                    .starts_with("Enable ")
            );

            for _ in 0..3 {
                assert_eq!(notice.current_message(), unavailable_notice);
            }
            assert_eq!(
                notice.session_events(true, Some(ascii_platform::SessionLockState::Locked), false,),
                unavailable_notice
            );
            assert_eq!(
                notice.session_events(
                    false,
                    Some(ascii_platform::SessionLockState::Unlocked),
                    false,
                ),
                unavailable_notice
            );
            assert!(!playback.pointer_observation_enabled);
            assert!(playback.toggle_pointer_observation());
            notice.reset();
            assert_eq!(notice.current_message(), privacy_label_text());
            assert!(
                pointer_observation_label(playback.pointer_observation_enabled)
                    .starts_with("Disable ")
            );
        }

        #[test]
        fn new_output_attach_retry_waits_resets_and_never_gives_up() {
            let mut retry = NewOutputAttachRetry::default();
            let start = Instant::now();
            let shell_gone = WindowsHostError::ShellUnavailable;
            let view_missing = WindowsHostError::ProbeRejectedHierarchy {
                status: ProbeStatus::Unavailable,
                reason: ObservationReason::DesktopViewNotFound,
                summary: Default::default(),
            };
            let bad_hierarchy = WindowsHostError::ProbeRejectedHierarchy {
                status: ProbeStatus::Experimental,
                reason: ObservationReason::UnexpectedHierarchy,
                summary: Default::default(),
            };
            assert!(!retry.waiting_at(start));

            // An absent shell retries at the base interval, however often it repeats.
            let mut now = start;
            for _ in 0..20 {
                assert_eq!(
                    retry.attach_failure(&view_missing, false, now),
                    Coverage::Retry
                );
                assert!(retry.waiting_at(now + DISPLAY_COVERAGE_CHECK_INTERVAL / 2));
                now += DISPLAY_COVERAGE_CHECK_INTERVAL;
                assert!(!retry.waiting_at(now));
            }
            retry.clear();
            assert!(!retry.waiting_at(start));

            // Any other failure (a WorkerW mid-transition, a placement race) backs off further
            // but is still retried; the delay is capped.
            for error in [
                bad_hierarchy,
                WindowsHostError::PlacementVerificationFailed,
                WindowsHostError::AmbiguousHierarchy,
            ] {
                retry.clear();
                let mut now = start;
                for failure in 1..=u32::from(MAX_NEW_OUTPUT_ATTACH_BACKOFF_STEPS) + 4 {
                    assert_eq!(retry.attach_failure(&error, false, now), Coverage::Retry);
                    let steps = failure.min(u32::from(MAX_NEW_OUTPUT_ATTACH_BACKOFF_STEPS));
                    let delay = DISPLAY_COVERAGE_CHECK_INTERVAL * steps;
                    assert!(retry.waiting_at(now + delay - Duration::from_millis(1)));
                    now += delay;
                    assert!(!retry.waiting_at(now));
                }
            }
            assert_eq!(
                retry.attach_failure(&shell_gone, true, start),
                Coverage::Interrupted
            );
        }

        #[test]
        fn scene_switch_during_reattach_is_applied_not_rejected() {
            // The wallpaper is being rebuilt: the switch applies to the surviving outputs and the
            // new surface shows it.
            assert!(scene_switch_ready(false, Coverage::Complete, true));
            assert!(scene_switch_ready(false, Coverage::Interrupted, false));
            assert!(scene_switch_ready(false, Coverage::Retry, true));
            // A live wallpaper waits only for the previous transition and for coverage.
            assert!(scene_switch_ready(true, Coverage::Complete, false));
            assert!(!scene_switch_ready(true, Coverage::Complete, true));
            assert!(!scene_switch_ready(true, Coverage::Retry, false));

            let mut pending = None;
            queue_scene_request(&mut pending, None, Some(SceneChoice::Particles));
            assert_eq!(
                pending,
                Some(PendingScene {
                    choice: SceneChoice::Particles,
                    from_client: true
                })
            );
            // The newest request wins and a UI click beats a client in the same tick.
            let ui = *offered_scenes().last().unwrap();
            queue_scene_request(&mut pending, Some(ui), Some(SceneChoice::Particles));
            assert_eq!(
                pending,
                Some(PendingScene {
                    choice: ui,
                    from_client: false
                })
            );
            // No new request keeps the queued one until it can be applied.
            queue_scene_request(&mut pending, None, None);
            assert_eq!(pending.map(|scene| scene.choice), Some(ui));
        }

        #[test]
        fn device_loss_rebuilds_the_host_instead_of_ending_the_loop() {
            let lost: Box<dyn std::error::Error> = WindowsHostError::RecoveryUnavailable.into();
            assert!(is_host_device_loss(lost.as_ref()));
            let lost: Box<dyn std::error::Error> = WindowsHostError::DeviceLost.into();
            assert!(is_host_device_loss(lost.as_ref()));
            let other: Box<dyn std::error::Error> = std::io::Error::other("unrelated").into();
            assert!(!is_host_device_loss(other.as_ref()));
            assert_eq!(host_rebuild_delay(1), HOST_REBUILD_BASE_DELAY);
            assert!(host_rebuild_delay(3) > host_rebuild_delay(2));
            assert_eq!(host_rebuild_delay(1_000), HOST_REBUILD_MAX_DELAY);
        }

        #[test]
        fn a_resumed_scene_advances_in_its_first_frame() {
            let now = Instant::now() + Duration::from_secs(60);
            let mut last_update = None;
            // Without a resume the first frame only starts the clock.
            assert_eq!(
                playback_elapsed(&mut last_update, now, false, true, false, false),
                None
            );
            assert_eq!(
                playback_elapsed(&mut last_update, now, true, true, false, false),
                None
            );
            resume_clock(&mut last_update, now);
            assert_eq!(
                playback_elapsed(&mut last_update, now, false, true, false, false),
                Some(RESUME_ADVANCE)
            );
            // A running clock is never moved back.
            resume_clock(&mut last_update, now);
            assert_eq!(
                playback_elapsed(&mut last_update, now, false, true, false, false),
                Some(Duration::ZERO)
            );
        }

        #[test]
        fn missing_output_retry_keeps_existing_lease_animating() {
            let mut registry = SurfaceLeaseRegistry::<MAX_WINDOWS_HOST_DISPLAYS>::new(
                fixture_host(),
                HostRestrictions::empty(),
            )
            .unwrap();
            registry.update_host_health(HostHealth::Healthy).unwrap();
            let old_lease = registry.attach(fixture_display(1)).unwrap();
            let mut leases = new_lease_set().unwrap();
            leases.push(old_lease);
            let mut retry = NewOutputAttachRetry::default();
            let start = Instant::now();
            let shell_gone = WindowsHostError::ShellUnavailable;
            let coverage = retry.attach_failure(&shell_gone, false, start);
            assert_eq!(coverage, Coverage::Retry);
            assert!(!coverage.wallpaper_available(HostHealth::Healthy, false));

            let budget = SceneResourceBudget::new(1_048_576);
            let parameters = SceneParameters::new(0xA51C_2026, 1.0, 128, 60, true).unwrap();
            let mut scene = SceneRuntime::try_new(
                parameters,
                SceneDimensions::new(64, 36).unwrap(),
                ParticleFieldGenerator::default(),
                &budget,
            )
            .unwrap();
            let initial = scene.frame().to_vec();
            let mut last_update = None;
            let mut eligible_frames = 0;
            for tick in 0..29 {
                let now = start + Duration::from_millis(tick * 17);
                let waiting = retry.waiting_coverage_at(now).unwrap();
                let available =
                    waiting.wallpaper_available(HostHealth::Healthy, !leases.is_empty());
                if let Some(elapsed) =
                    playback_elapsed(&mut last_update, now, false, available, false, false)
                {
                    let report = scene.advance(elapsed, &ApprovedSnapshots::empty()).unwrap();
                    if report.output_refreshed() && scene.frame() != initial {
                        assert_eq!(leases.as_slice(), &[old_lease]);
                        eligible_frames += 1;
                    }
                }
            }
            assert!(
                eligible_frames > 0,
                "existing display must remain eligible for advancing frames"
            );

            let paused_at = start + Duration::from_millis(493);
            assert!(
                playback_elapsed(&mut last_update, paused_at, true, true, false, false).is_none()
            );
            assert!(
                playback_elapsed(&mut last_update, paused_at, false, true, false, false).is_none()
            );
            assert!(!Coverage::Interrupted.wallpaper_available(HostHealth::Healthy, true));
            assert!(!Coverage::Retry.wallpaper_available(HostHealth::Unavailable, true));
            assert!(
                playback_elapsed(&mut last_update, paused_at, false, false, false, false).is_none()
            );
            assert_eq!(
                retry.attach_failure(&WindowsHostError::SessionUnavailable, true, paused_at),
                Coverage::Interrupted
            );

            registry.retire(old_lease).unwrap();
            let replacement = registry.attach(fixture_display(1)).unwrap();
            let mut queue = HostEventQueue::new();
            assert!(queue.push(
                HostEvent::SurfaceRetired {
                    lease: old_lease,
                    reason: SurfaceRetirementReason::SurfaceRecreated,
                },
                1,
            ));
            assert!(queue.push(HostEvent::SurfaceAttached(replacement), 2));
            reduce_lease_events(&mut leases, &queue.drain()).unwrap();
            assert_eq!(leases.as_slice(), &[replacement]);
            assert!(
                playback_elapsed(&mut last_update, paused_at, false, true, false, false).is_none()
            );
            assert!(
                playback_elapsed(&mut last_update, paused_at, false, true, true, false).is_none()
            );
            assert!(
                playback_elapsed(
                    &mut last_update,
                    paused_at + Duration::from_millis(17),
                    false,
                    true,
                    false,
                    false,
                )
                .is_some()
            );

            let mut now = start + DISPLAY_COVERAGE_CHECK_INTERVAL;
            for _ in 0..12 {
                assert_eq!(retry.waiting_coverage_at(now), None);
                assert_eq!(
                    retry.attach_failure(&shell_gone, false, now),
                    Coverage::Retry
                );
                now += DISPLAY_COVERAGE_CHECK_INTERVAL;
            }
            retry.clear();
            assert_eq!(retry.waiting_coverage_at(now), None);
        }

        #[test]
        fn multi_display_present_stops_on_unavailable_host_but_preserves_errors() {
            let mut registry = SurfaceLeaseRegistry::<MAX_WINDOWS_HOST_DISPLAYS>::new(
                fixture_host(),
                HostRestrictions::empty(),
            )
            .unwrap();
            registry.update_host_health(HostHealth::Healthy).unwrap();
            let leases = [
                registry.attach(fixture_display(1)).unwrap(),
                registry.attach(fixture_display(2)).unwrap(),
                registry.attach(fixture_display(3)).unwrap(),
            ];
            for interruption in [
                WindowsHostError::Lease(SurfaceLeaseError::HostNotPresentable),
                WindowsHostError::PlacementVerificationFailed,
            ] {
                let mut submitted = [None; MAX_WINDOWS_HOST_DISPLAYS];
                let mut calls = Vec::new();
                let complete = present_leases(
                    &leases,
                    |_| 1,
                    None,
                    &mut submitted,
                    |lease, _| {
                        calls.push(lease);
                        if lease == leases[0] {
                            Ok(LeaseSubmission::Current)
                        } else {
                            Err((interruption.clone(), HostHealth::Unavailable))
                        }
                    },
                )
                .unwrap();
                assert!(!complete);
                assert_eq!(calls, leases[..2]);
                assert!(submitted[0].is_some_and(|frame| {
                    frame.lease == leases[0] && frame.id == 1 && !frame.overlay
                }));
                assert!(submitted[1..].iter().all(Option::is_none));
            }

            let mut calls = 0;
            let mut submitted = [None; MAX_WINDOWS_HOST_DISPLAYS];
            let result = present_leases(
                &leases,
                |_| 1,
                None,
                &mut submitted,
                |_, _| {
                    calls += 1;
                    Err((
                        WindowsHostError::Lease(SurfaceLeaseError::HostNotPresentable),
                        HostHealth::Faulted,
                    ))
                },
            );
            assert!(matches!(
                result,
                Err(WindowsHostError::Lease(
                    SurfaceLeaseError::HostNotPresentable
                ))
            ));
            assert_eq!(calls, 1);

            let result = present_leases(
                &leases,
                |_| 1,
                None,
                &mut submitted,
                |_, _| {
                    Err((
                        WindowsHostError::Lease(SurfaceLeaseError::StaleGeneration),
                        HostHealth::Unavailable,
                    ))
                },
            );
            assert!(matches!(
                result,
                Err(WindowsHostError::Lease(SurfaceLeaseError::StaleGeneration))
            ));

            let result = present_leases(
                &leases,
                |_| 1,
                None,
                &mut submitted,
                |_, _| {
                    Err((
                        WindowsHostError::PlacementVerificationFailed,
                        HostHealth::Healthy,
                    ))
                },
            );
            assert!(matches!(
                result,
                Err(WindowsHostError::PlacementVerificationFailed)
            ));
        }

        #[test]
        fn monitor_overlay_is_cleared_before_moving_and_replacements_need_fresh_frames() {
            let mut registry = SurfaceLeaseRegistry::<MAX_WINDOWS_HOST_DISPLAYS>::new(
                fixture_host(),
                HostRestrictions::empty(),
            )
            .unwrap();
            registry.update_host_health(HostHealth::Healthy).unwrap();
            let first = registry.attach(fixture_display(1)).unwrap();
            let second = registry.attach(fixture_display(2)).unwrap();
            let mut submitted = [None; MAX_WINDOWS_HOST_DISPLAYS];
            let mut calls = Vec::new();
            assert!(
                present_leases(
                    &[first, second],
                    |_| 1,
                    Some((first.display().id(), 2)),
                    &mut submitted,
                    |lease, overlay| {
                        calls.push((lease, overlay));
                        Ok(LeaseSubmission::Current)
                    },
                )
                .unwrap()
            );
            assert_eq!(calls, [(second, false), (first, true)]);

            calls.clear();
            assert!(
                !present_leases(
                    &[second, first],
                    |_| 1,
                    Some((second.display().id(), 3)),
                    &mut submitted,
                    |lease, overlay| {
                        calls.push((lease, overlay));
                        Ok(LeaseSubmission::Deferred)
                    },
                )
                .unwrap()
            );
            assert_eq!(calls, [(first, false)]);

            calls.clear();
            assert!(
                present_leases(
                    &[second, first],
                    |_| 1,
                    Some((second.display().id(), 3)),
                    &mut submitted,
                    |lease, overlay| {
                        calls.push((lease, overlay));
                        Ok(LeaseSubmission::Current)
                    },
                )
                .unwrap()
            );
            assert_eq!(calls, [(first, false), (second, true)]);

            calls.clear();
            assert!(
                present_leases(
                    &[first, second],
                    |_| 1,
                    None,
                    &mut submitted,
                    |lease, overlay| {
                        calls.push((lease, overlay));
                        Ok(LeaseSubmission::Current)
                    }
                )
                .unwrap()
            );
            assert_eq!(calls, [(second, false)]);

            registry.retire(second).unwrap();
            let replacement = registry.attach(second.display()).unwrap();
            calls.clear();
            assert!(
                present_leases(
                    &[first, replacement],
                    |_| 1,
                    None,
                    &mut submitted,
                    |lease, overlay| {
                        calls.push((lease, overlay));
                        Ok(LeaseSubmission::Current)
                    }
                )
                .unwrap()
            );
            assert_eq!(calls, [(replacement, false)]);
        }

        #[test]
        fn fixed_scene_inputs_produce_visible_frame_progression() {
            let budget = SceneResourceBudget::new(1_048_576);
            let parameters = SceneParameters::new(0xA51C_2026, 1.0, 128, 60, true).unwrap();
            let mut scene = SceneRuntime::try_new(
                parameters,
                SceneDimensions::new(64, 36).unwrap(),
                ParticleFieldGenerator::default(),
                &budget,
            )
            .unwrap();
            let initial = scene.frame().to_vec();
            let mut progressed = false;
            for _ in 0..720 {
                scene
                    .advance(Duration::from_millis(17), &ApprovedSnapshots::empty())
                    .unwrap();
                if scene.frame() != initial {
                    progressed = true;
                    break;
                }
            }
            assert!(
                progressed,
                "fixed scene steps should change visible characters"
            );
        }

        #[test]
        fn lifecycle_events_and_reconciliation_replace_retired_leases() {
            let host = fixture_host();
            let mut registry = SurfaceLeaseRegistry::<MAX_WINDOWS_HOST_DISPLAYS>::new(
                host,
                HostRestrictions::empty(),
            )
            .unwrap();
            registry.update_host_health(HostHealth::Healthy).unwrap();
            let retired = registry.attach(fixture_display(1)).unwrap();
            registry.retire(retired).unwrap();
            let replacement = registry.attach(fixture_display(1)).unwrap();

            let mut queue = HostEventQueue::new();
            assert!(queue.push(
                HostEvent::SurfaceRetired {
                    lease: retired,
                    reason: SurfaceRetirementReason::SurfaceRecreated,
                },
                1,
            ));
            assert!(queue.push(HostEvent::SurfaceAttached(replacement), 2));
            let batch = queue.drain();
            let mut active = new_lease_set().unwrap();
            active.push(retired);
            let baseline = reduce_lease_events(&mut active, &batch).unwrap();
            assert!(baseline.contains(retired));
            assert!(!baseline.contains(replacement));
            assert_eq!(active.as_slice(), &[replacement]);

            registry.retire(replacement).unwrap();
            let restored = registry.attach(fixture_display(2)).unwrap();
            let mut snapshot = HostStateSnapshot::new(*registry.capabilities());
            snapshot.set_lease(restored).unwrap();
            let revision = snapshot.revision();
            let baseline = replace_leases_from_snapshot(&mut active, &snapshot, revision).unwrap();
            assert!(baseline.contains(replacement));
            assert!(!baseline.contains(restored));
            assert_eq!(active.as_slice(), &[restored]);

            let unchanged = active.clone();
            assert!(replace_leases_from_snapshot(&mut active, &snapshot, revision + 1).is_err());
            assert_eq!(
                active, unchanged,
                "behind snapshots must not mutate active leases"
            );
        }

        #[test]
        fn exhausted_recovery_copy_does_not_guess_which_phase_failed() {
            let status = PlaybackStatus::for_host(true, false, false, false);
            assert!(status.offers_retry());
            assert_eq!(
                status.label(),
                "Wallpaper recovery stopped. Open AsciiWall and select Retry, or run `asciiwall refresh reattach-desktop`."
            );
        }

        #[test]
        fn recovery_requires_an_explicit_request_without_altering_playback_or_consent() {
            let status = PlaybackStatus::for_host(true, false, false, true);
            assert!(status.offers_retry());
            assert!(matches!(status, PlaybackStatus::RecoveryRequired));
            assert!(PlaybackStatus::for_host(true, true, false, true).offers_retry());
            assert!(!PlaybackStatus::for_host(false, true, false, true).offers_retry());

            let mut state = PlaybackState::default();
            assert!(state.toggle_pause());
            state.request_recovery(false);
            assert!(!state.take_recovery_request());
            state.request_recovery(status.offers_retry());
            state.request_recovery(status.offers_retry());
            assert!(state.take_recovery_request());
            assert!(!state.take_recovery_request());
            assert!(state.paused);
            assert!(!state.pointer_observation_enabled);
            state.request_recovery(true);
            state.request_stop();
            assert!(!state.take_recovery_request());
            state.request_recovery(true);
            assert!(!state.take_recovery_request());
        }

        #[test]
        fn pointer_observation_is_opt_in_and_independent_of_pause() {
            let mut state = PlaybackState::default();
            assert!(!state.pointer_observation_enabled);
            assert!(state.toggle_pointer_observation());
            assert!(state.pointer_observation_enabled);
            assert!(state.toggle_pause());
            assert!(state.pointer_observation_enabled);
            assert!(!state.toggle_pause());
            assert!(state.pointer_observation_enabled);
            assert!(!state.toggle_pointer_observation());
            assert!(!state.pointer_observation_enabled);
        }

        #[test]
        fn monitor_dpi_and_work_area_become_output_metrics() {
            assert_eq!(scale_from_dpi(96), 100);
            assert_eq!(scale_from_dpi(120), 125);
            assert_eq!(scale_from_dpi(144), 150);
            assert_eq!(scale_from_dpi(192), 200);
            assert_eq!(scale_from_dpi(0), ascii_scene::MIN_SCALE_PERCENT);
            assert_eq!(
                scale_from_dpi(u32::MAX / 200),
                ascii_scene::MAX_SCALE_PERCENT
            );
            // A bottom taskbar on a secondary monitor left of the primary.
            let insets = work_area_insets((-1920, 0, 0, 1080), (-1920, 0, 0, 1032));
            assert_eq!(
                (insets.left, insets.top, insets.right, insets.bottom),
                (0, 0, 0, 48)
            );
            // A work area reported outside the monitor never yields negative insets.
            let insets = work_area_insets((0, 0, 1920, 1080), (-10, -10, 1930, 1090));
            assert_eq!(
                (insets.left, insets.top, insets.right, insets.bottom),
                (0, 0, 0, 0)
            );
        }

        #[test]
        fn pause_resume_stop_and_lease_cleanup_are_owned() {
            let mut state = PlaybackState::default();
            assert!(!state.paused);
            assert!(!state.stopped);
            assert!(state.toggle_pause());
            assert!(!state.toggle_pause());
            state.request_stop();
            assert!(state.stopped);
            assert!(!state.toggle_pause(), "stopping is terminal");

            let mut leases = vec![10_u8, 11, 12];
            let mut detached = Vec::new();
            detach_all(&mut leases, |lease| {
                detached.push(lease);
                Ok::<(), ()>(())
            })
            .unwrap();
            assert!(leases.is_empty());
            assert_eq!(detached, [10, 11, 12]);
        }
    }
}

#[cfg(windows)]
fn main() {
    if let Err(error) = desktop::run() {
        desktop::show_error(&error.to_string());
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("asciiwall-daemon is a Windows-only application");
}
