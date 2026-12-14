#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "../font_geometry.rs"]
mod font_geometry;

#[cfg(windows)]
#[path = "../desktop_control.rs"]
mod desktop_control;

#[cfg(windows)]
#[path = "../desktop_ui/mod.rs"]
mod desktop_ui;

#[cfg(windows)]
#[path = "../install_windows.rs"]
mod install_windows;

#[cfg(windows)]
#[path = "../package_open.rs"]
mod package_open;

#[cfg(windows)]
#[path = "../shutdown.rs"]
mod shutdown;

#[cfg(windows)]
#[path = "../startup.rs"]
mod startup;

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
        startup::{CrashLoopPolicy, LaunchDecision, LaunchRequest, SafeModeReason, StartupGuard},
    };
    use ascii_scene::{ApprovedSnapshots, SceneParameters, SceneResourceBudget};
    use windows_sys::Win32::{
        Foundation::POINT,
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            COLOR_WINDOW, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
            MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::SetScrollInfo,
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{GetFocus, SetFocus},
            WindowsAndMessaging::{
                AdjustWindowRectEx, BN_CLICKED, BN_SETFOCUS, BS_NOTIFY, BS_PUSHBUTTON,
                CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                GWLP_USERDATA, GetClientRect, GetNextDlgTabItem, GetScrollInfo, GetWindowLongPtrW,
                GetWindowRect, IDNO, IDYES, IsDialogMessageW, IsIconic, MB_ICONERROR,
                MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNOCANCEL, MSG, MessageBoxW,
                PM_REMOVE, PeekMessageW, RegisterClassExW, SB_HORZ, SB_VERT, SCROLLINFO, SIF_ALL,
                SIF_PAGE, SIF_POS, SIF_RANGE, SW_HIDE, SW_SHOW, SW_SHOWNA, SWP_NOACTIVATE,
                SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
                TranslateMessage, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_DISPLAYCHANGE,
                WM_DPICHANGED, WM_ENDSESSION, WM_EXITSIZEMOVE, WM_HSCROLL, WM_MOUSEWHEEL,
                WM_NCCREATE, WM_NCDESTROY, WM_QUERYENDSESSION, WM_SETFOCUS, WM_SETTINGCHANGE,
                WM_SIZE, WM_VSCROLL, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW,
                WS_EX_NOPARENTNOTIFY, WS_HSCROLL, WS_MINIMIZEBOX, WS_SYSMENU, WS_TABSTOP,
                WS_VISIBLE, WS_VSCROLL,
            },
        },
    };

    include!("../desktop_scenes.rs");
    include!("../desktop_input.rs");

    const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
    const MAX_GLYPH_RASTER_BYTES: u64 = 32 * 1024 * 1024;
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
    const DISPLAY_METRICS_INTERVAL: Duration = Duration::from_millis(500);
    const CONTROL_STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_HSCROLL | WS_VSCROLL;
    const CONTROL_CLIENT_WIDTH: i32 = 452;
    const CONTROL_CLIENT_HEIGHT: i32 = 452;
    const PAUSE_CONTROL_ID: u16 = 1001;
    const STOP_CONTROL_ID: u16 = 1002;
    const POINTER_CONTROL_ID: u16 = 1003;
    const PRIVACY_LABEL_ID: u16 = 1004;
    const RETRY_CONTROL_ID: u16 = 1005;
    const PARTICLES_CONTROL_ID: u16 = 1006;
    const MATRIX_CONTROL_ID: u16 = 1007;
    const STARFIELD_CONTROL_ID: u16 = 1008;
    const WAVE_CONTROL_ID: u16 = 1009;
    const NOISE_CONTROL_ID: u16 = 1010;
    const EVENT_HORIZON_CONTROL_ID: u16 = 1011;
    // UIX-002, CFG-010, QA-124: the ascii-ui pages opened from the controls window.
    const SETTINGS_PAGE_CONTROL_ID: u16 = 1012;
    const EDITOR_PAGE_CONTROL_ID: u16 = 1013;
    const GALLERY_PAGE_CONTROL_ID: u16 = 1014;
    const PAGE_CONTROLS: [(u16, super::desktop_ui::PageKind); 3] = [
        (
            SETTINGS_PAGE_CONTROL_ID,
            super::desktop_ui::PageKind::Settings,
        ),
        (EDITOR_PAGE_CONTROL_ID, super::desktop_ui::PageKind::Editor),
        (
            GALLERY_PAGE_CONTROL_ID,
            super::desktop_ui::PageKind::Gallery,
        ),
    ];
    // INT-005: global click-capture scope toggle.
    const CLICK_SCOPE_CONTROL_ID: u16 = 1015;
    const RETRY_CONTROL_LABEL: &str = "Retry wallpaper";
    const DISPLAY_COVERAGE_CHECK_INTERVAL: Duration = Duration::from_millis(500);
    // Follow the host's bounded ceiling when a display has not published its first lease.
    const MAX_NEW_OUTPUT_SHELL_ATTACH_ATTEMPTS: u8 = 5;

    /// Desktop entry point with opt-in per-user autostart and crash-loop protection (PWR-004).
    pub fn run() -> Result<(), Box<dyn Error>> {
        use super::startup as launch;

        let options = launch::LaunchOptions::parse(std::env::args_os().skip(1))?;
        // REL-003: a portable copy (marker next to the executable, or --data-root) keeps every
        // storage class under its explicit writable root and changes no system-wide setting.
        let location =
            launch::resolve_storage(&std::env::current_exe()?, options.data_root.as_deref())?;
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
        if options.autostart
            && !launch::wait_for_desktop_ready(
                launch::desktop_ready_backoff(),
                launch::shell_desktop_ready,
                std::thread::sleep,
            )
        {
            // The shell never became ready within the bounded backoff: exit quietly instead of
            // retrying at sign-in.
            return Ok(());
        }

        // SEC-001: one authenticated controller endpoint per user, logon session and integrity
        // level. It also makes the desktop single-instance and lets `asciiwall` discover it.
        let packages: Vec<String> = SCENE_PACKAGES
            .iter()
            .map(|(_, package)| (*package).to_owned())
            .collect();
        let mut control = match super::desktop_control::DesktopControl::start(
            &packages,
            scene_package(SceneChoice::Particles),
        ) {
            Ok(control) => control,
            Err(super::desktop_control::StartError::AlreadyRunning) => {
                show_info(
                    "AsciiWall Desktop is already running for this user. Use its window, or run \
                     `asciiwall quit`, to stop it.",
                );
                return Ok(());
            }
        };

        // QA-001: per-user data root for the runtime crash history and the rotating event log.
        // Portable copies keep both under their explicit root.
        control.set_event_log_dir(&location.roots.logs);
        let mut crashes = launch::HostCrashRecord::open(
            Some(location.roots.data.as_path()),
            super::desktop_control::unix_ms(),
            ascii_runtime::recovery::CrashPolicy::default(),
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
        let policy = CrashLoopPolicy::DEFAULT;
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
                "AsciiWall Desktop stopped unexpectedly {} times in a short period.",
                crashes.recent_crashes().max(1)
            )),
            _ => None,
        };
        if let Some(why) = why {
            // Safe mode loads no wallpaper; this prompt is the controller.
            match safe_mode_prompt(&why) {
                SafeModeChoice::StartWallpaper => {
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
        let font_path = options.font.unwrap_or_else(default_font_path);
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
        let storage_summary = launch::storage_report(&location).summary();
        let result = run_wallpaper(
            &font_path,
            restore,
            &storage_summary,
            &location.roots.config.join("settings.toml"),
            &mut control,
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
        let title = wide("AsciiWall Desktop - Safe mode");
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
        font_path: &Path,
        restore: StaticWallpaperConsent,
        storage_summary: &str,
        settings_path: &Path,
        control: &mut super::desktop_control::DesktopControl,
        on_attached: &mut dyn FnMut(),
    ) -> Result<(), Box<dyn Error>> {
        // WND-002: capture the user's static wallpaper before any surface attaches, and only
        // when the user opted in to restoration. Without consent the setting is never read.
        let captured_wallpaper = (restore == StaticWallpaperConsent::Granted)
            .then(capture_static_wallpaper)
            .flatten();
        let font_bytes = read_bounded_font(font_path)?;
        let frame_budget = Budget::new(
            MAX_ASCII_FRAME_BYTES,
            MAX_GLYPH_RASTER_BYTES,
            MAX_WORK_UNITS,
        );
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
        let outputs = DesktopOutputs::new(
            &glyph_table,
            font_cell,
            LIVE_PROFILE,
            SceneChoice::Particles,
        )?;
        let next_frame_id = 0_u64;
        // Surfaces attach hidden with a blank frame; each display then gets its own planned grid.
        let initial_frame = blank_frame(&frame_context)?;

        let mut host = pollster::block_on(WindowsHost::new(WindowsHostConfig::new(
            Arc::clone(&glyph_table),
            Arc::clone(&initial_frame),
            frame_budget,
            Arc::clone(&cancellation),
        )))?;
        // The host attached its surfaces: the restore reached steady state.
        on_attached();
        let mut controls = ControlWindow::new(
            storage_summary,
            ui_context(settings_path, Arc::clone(&glyph_table), frame_budget),
        )?;
        let mut frames = DesktopFrameState {
            context: frame_context,
            next_frame_id,
            blank: initial_frame,
            outputs,
            leases: new_lease_set()?,
        };
        let mut pointer = PointerRuntime {
            interaction: PointerInteraction::new(),
            observer: None,
            topology: None,
            policy: InputPolicy::new(),
        };

        let run_result = animate(&mut host, &mut controls, &mut frames, &mut pointer, control);
        let mode = super::shutdown::desktop_shutdown_mode(controls.is_session_ending());
        let shutdown_result = super::shutdown::run_desktop_shutdown(
            mode,
            &root_scope,
            &mut DesktopTeardownState {
                host: &mut host,
                controls: &mut controls,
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
        controls: &'a mut ControlWindow,
        leases: &'a mut Vec<SurfaceLease>,
        pointer: &'a mut PointerRuntime,
    }

    impl super::shutdown::DesktopTeardown for DesktopTeardownState<'_> {
        fn stop_controls(&mut self) {
            self.controls.request_stop();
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
        shell_failures: u8,
        retry_at: Option<Instant>,
    }

    impl NewOutputAttachRetry {
        fn waiting_at(&self, now: Instant) -> bool {
            self.retry_at.is_some_and(|deadline| now < deadline)
        }

        fn waiting_coverage_at(&self, now: Instant) -> Option<Coverage> {
            self.waiting_at(now).then_some(Coverage::Retry)
        }

        fn attach_failure(
            &mut self,
            error: &WindowsHostError,
            interrupted: bool,
            now: Instant,
        ) -> Option<Coverage> {
            if interrupted {
                Some(Coverage::Interrupted)
            } else if self.defer_if_shell_absent(error, now) {
                Some(Coverage::Retry)
            } else {
                None
            }
        }

        fn defer_if_shell_absent(&mut self, error: &WindowsHostError, now: Instant) -> bool {
            if !matches!(
                error,
                WindowsHostError::ShellUnavailable
                    | WindowsHostError::ProbeRejectedHierarchy {
                        status: ProbeStatus::Unavailable,
                        reason: ObservationReason::ShellWindowUnavailable
                            | ObservationReason::DesktopViewNotFound,
                        ..
                    }
            ) {
                return false;
            }
            self.shell_failures += 1;
            if self.shell_failures >= MAX_NEW_OUTPUT_SHELL_ATTACH_ATTEMPTS {
                return false;
            }
            self.retry_at = Some(now + DISPLAY_COVERAGE_CHECK_INTERVAL);
            true
        }

        fn clear(&mut self) {
            *self = Self::default();
        }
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
        controls: &mut ControlWindow,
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
                    if let Some(coverage) = attach_retry.attach_failure(
                        &error,
                        host_interrupted(host, &error),
                        Instant::now(),
                    ) {
                        // A retry leaves existing leases usable; an interruption does not.
                        return Ok(coverage);
                    }
                    return Err(error.into());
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
    ) -> Result<bool, WindowsHostError> {
        let frame_for = |lease: SurfaceLease| outputs.frame_for(lease.display()).unwrap_or(blank);
        present_leases(
            leases,
            |lease| frame_for(lease).frame_id(),
            None,
            submitted,
            |lease, _| match host.present_with_overlay(lease, Arc::clone(frame_for(lease)), None) {
                Ok(
                    PresentOutcome::Presented { suboptimal: false }
                    | PresentOutcome::Skipped(SkippedReason::Unchanged),
                ) => Ok(LeaseSubmission::Current),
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

    fn animate(
        host: &mut WindowsHost,
        controls: &mut ControlWindow,
        frames: &mut DesktopFrameState<'_>,
        pointer: &mut PointerRuntime,
        control: &mut super::desktop_control::DesktopControl,
    ) -> Result<(), Box<dyn Error>> {
        // Observer revocation and surface detach run in the shutdown sequence after this returns.
        animate_loop(host, controls, frames, pointer, control)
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
        controls: &mut ControlWindow,
        frames: &mut DesktopFrameState<'_>,
        pointer_runtime: &mut PointerRuntime,
        control: &mut super::desktop_control::DesktopControl,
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
        let mut last_paused = controls.is_paused();
        let mut last_metrics_check: Option<Instant> = None;
        let started = Instant::now();
        let mut submitted = [None; MAX_WINDOWS_HOST_DISPLAYS];
        let mut presentation_pending = false;
        let mut current_choice = SceneChoice::Particles;
        let mut excluded: Vec<MonitorId> = Vec::new();
        let mut last_ui_paused = controls.is_paused();
        let mut last_report: Option<Instant> = None;
        while !controls.is_stopped() {
            controls.pump_messages();
            if controls.is_stopped() {
                break;
            }
            // SEC-001/QA-001: execute what authenticated CLI clients asked for.
            let directives = control.poll();
            if directives.quit {
                controls.request_stop();
                break;
            }
            for refresh in &directives.refreshes {
                match refresh {
                    RefreshScope::Redraw => {
                        submitted.fill(None);
                        presentation_pending = true;
                    }
                    RefreshScope::RestartScene => {
                        controls.request_scene(current_choice);
                    }
                    RefreshScope::ReattachDesktop => {
                        if host.recovery_retry_required() {
                            controls.request_recovery();
                        }
                        covered_topology = None;
                        last_topology_check = None;
                        attach_retry.clear();
                    }
                    // Built-in scenes have no external source or library to re-read.
                    RefreshScope::ReloadSource | RefreshScope::RescanLibrary => {}
                }
            }
            let mut client_scene = None;
            if let Some(package) = directives.scene {
                match scene_from_package(&package) {
                    Some(choice) => client_scene = Some(choice),
                    None => control.scene_rejected(),
                }
            }
            if controls.is_paused() != last_ui_paused {
                control.set_user_paused(controls.is_paused());
            }
            let user_paused = control.user_paused();
            if user_paused != controls.is_paused() {
                controls.set_paused(user_paused);
            }
            last_ui_paused = controls.is_paused();
            let now_excluded = control.excluded();
            if now_excluded != excluded {
                // A client stopped or re-applied a display: re-run coverage for the new set.
                excluded = now_excluded;
                covered_topology = None;
                last_topology_check = None;
            }
            let events = host.poll();
            if controls.take_recovery_request() {
                match host.retry_recovery() {
                    Ok(()) => {}
                    Err(WindowsHostError::SessionUnavailable | WindowsHostError::SecureDesktop) => {
                        controls.update_status(PlaybackStatus::RetryOnInteractiveDesktop)?;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            let health = host.capabilities().health();
            let recovery_required = host.recovery_retry_required();
            if health == HostHealth::Faulted && !recovery_required {
                return Err(WindowsHostError::RecoveryUnavailable.into());
            }
            let leases_changed = update_host_leases(host, leases, &events)?
                | detach_excluded(host, leases, &excluded)?;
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
                    controls,
                    leases,
                    &mut covered_topology,
                    &mut attach_retry,
                    &excluded,
                )?;
                last_topology_check = (coverage == Coverage::Complete).then(Instant::now);
            }
            if controls.is_stopped() {
                break;
            }
            let live = live_displays(host, leases);
            control.sync_displays(&live, Instant::now());
            controls.sync_ui_outputs(&live);
            let wallpaper_available =
                coverage.wallpaper_available(host.capabilities().health(), !leases.is_empty());
            controls.update_status(PlaybackStatus::for_host(
                recovery_required,
                controls.status == PlaybackStatus::RetryOnInteractiveDesktop,
                wallpaper_available,
                controls.is_paused(),
            ))?;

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
                            Some(build_pointer_topology(&displays)?)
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
                let was_enabled = controls.pointer_observation_enabled() || observer.is_some();
                controls.set_pointer_observation_enabled(false);
                controls.set_session_lock_notice(true, last_session_lock_state, was_enabled);
                policy.set_session_locked(true, gate_now);
            } else if last_session_lock_state == Some(ascii_platform::SessionLockState::Unlocked) {
                control.set_session_locked(false);
                controls.set_session_lock_notice(false, last_session_lock_state, false);
                policy.set_session_locked(false, gate_now);
                let barrier = observer.as_ref().map_or(0, WindowsObserver::now_ms);
                pointer.unavailable(barrier, PointerInputSource::GlobalObserver);
            }
            policy.set_host_healthy(
                matches!(health, HostHealth::Healthy | HostHealth::Degraded),
                gate_now,
            );
            if let Some(scope) = controls.take_click_scope_request() {
                policy.set_click_scope(scope, gate_now);
            }
            policy.set_pointer_reactions(controls.pointer_observation_enabled(), gate_now);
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
                active.revoke().map_err(observer_error_to_io)?;
            }
            if observer.is_none() && !wanted.is_disabled() {
                let started = WindowsObserver::start(wanted).map_err(observer_error_to_io)?;
                policy.observer_started(started.now_ms());
                pointer.set_global_enabled(true, started.now_ms());
                *observer = Some(started);
            }

            // Per-display pause (CLI `wallpaper pause --display`, session lock) gates only that
            // display's presentation; the scene stops advancing once every surface is paused.
            let paused_monitors = control.paused();
            let active: Vec<SurfaceLease> = leases
                .iter()
                .filter(|lease| !paused_monitors.contains(&lease.display().id()))
                .copied()
                .collect();
            let paused = controls.is_paused() || (!leases.is_empty() && active.is_empty());
            if paused != last_paused {
                pointer.clear(observer.as_ref().map_or(0, WindowsObserver::now_ms));
                last_paused = paused;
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
                controls.revoke_pointer_observation(stop);
                pointer.set_global_enabled(false, active.now_ms());
                policy.set_pointer_reactions(false, active.now_ms());
                policy.observer_stopped();
                active.revoke().map_err(observer_error_to_io)?;
            }

            // MON-004: re-plan each display's grid when its size, DPI or work area changes. The
            // check is cheap; it runs on lease changes, on display/DPI/setting messages, and
            // at least every DISPLAY_METRICS_INTERVAL. Re-layout itself is debounced per output.
            let now_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let mut outputs_changed = false;
            if wallpaper_available
                && (leases_changed
                    || controls.take_display_change()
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
                outputs_changed |= outputs.sync(&metrics, context, next_frame_id, now_ms)?;
            }
            outputs_changed |= outputs.poll_relayouts(context, next_frame_id, now_ms)?;
            if outputs_changed {
                submitted.fill(None);
            }

            let mut scene_changed = false;
            let ui_scene = controls.take_scene_request();
            let from_client = ui_scene.is_none() && client_scene.is_some();
            if let Some(choice) = ui_scene.or(client_scene) {
                if !wallpaper_available || coverage != Coverage::Complete || presentation_pending {
                    // A client's assignment stays pending and is retried on a later poll.
                    if !from_client {
                        controls.scene_selection_result(choice, false);
                    }
                } else {
                    // A transition never inherits transient pointer content.
                    submitted.fill(None);
                    presentation_pending = true;
                    match outputs.switch(choice, context, next_frame_id) {
                        Ok(()) => {
                            scene_changed = true;
                            last_update = None;
                            pointer.clear(observer.as_ref().map_or(0, WindowsObserver::now_ms));
                            current_choice = choice;
                            control.scene_applied(scene_package(choice));
                            controls.scene_selection_result(choice, true);
                        }
                        Err(_) => {
                            if from_client {
                                control.scene_rejected();
                            }
                            controls.scene_selection_result(choice, false);
                            last_update = None;
                        }
                    }
                }
            }

            let elapsed = playback_elapsed(
                &mut last_update,
                Instant::now(),
                paused,
                wallpaper_available,
                leases_changed,
                covered_topology != previous_topology,
            );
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
                let (stepped, changed) =
                    outputs.advance(elapsed, routed.as_ref(), context, next_frame_id)?;
                if stepped {
                    pointer.consume_step();
                    policy.commit_step();
                }
                base_changed |= changed;
            }
            if wallpaper_available {
                if base_changed || leases_changed || presentation_pending {
                    presentation_pending =
                        !present_frame(host, leases, outputs, blank, &mut submitted)?;
                }
            } else {
                presentation_pending = true;
            }
            if last_report
                .is_none_or(|last: Instant| last.elapsed() >= DISPLAY_COVERAGE_CHECK_INTERVAL)
            {
                control.publish_report(
                    &live,
                    &super::desktop_control::LiveFacts {
                        health: health_name(host.capabilities().health()),
                        scene: scene_name(current_choice),
                        pointer_observation: controls.pointer_observation_enabled(),
                        observer_running: observer.is_some(),
                        reaction_scope: policy.click_scope().report_name(),
                        consent: policy.consent_report(),
                    },
                );
                last_report = Some(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(())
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
        fn toggle_pause(&mut self) -> bool {
            if !self.stopped {
                self.paused = !self.paused;
            }
            self.paused
        }

        fn toggle_click_scope(&mut self) -> ClickScope {
            if !self.stopped {
                self.click_scope = self.click_scope.toggled();
                self.click_scope_request = Some(self.click_scope);
            }
            self.click_scope
        }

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
                    "Global observation stopped because the observer failed.\r\nClick Enable to consent again."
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
                Self::RecoveryRequired => "Wallpaper recovery stopped. Select Retry wallpaper.",
                Self::RetryOnInteractiveDesktop => "Return to your unlocked desktop, then retry.",
                Self::Playing => "Playback enabled.",
                Self::Paused => "Playback paused.",
            }
        }
    }

    #[derive(Clone, Copy)]
    struct ControlPlacement {
        hwnd: HWND,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    }

    const EMPTY_CONTROL: ControlPlacement = ControlPlacement {
        hwnd: null_mut(),
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };

    struct ControlWindowState {
        controls: [ControlPlacement; 19],
        /// A page button was pressed; opened on the next pump.
        page_request: Option<super::desktop_ui::PageKind>,
        scroll_x: i32,
        scroll_y: i32,
        playback: PlaybackState,
        status_label: HWND,
        pause_button: HWND,
        pointer_button: HWND,
        click_scope_button: HWND,
        retry_button: HWND,
        retry_available: bool,
        privacy_label: HWND,
        scene_label: HWND,
        scene_notice: HWND,
        /// REL-003: data root, media/cache usage against limits and free space.
        storage_text: Vec<u16>,
        notice: ObserverNoticeState,
        alive: bool,
    }

    struct WindowClass {
        name: Vec<u16>,
        instance: *mut c_void,
        registered: bool,
    }

    impl WindowClass {
        fn new() -> io::Result<Self> {
            let name = wide("AsciiWall.Desktop.Controls");
            let instance = unsafe { GetModuleHandleW(null()) };
            if instance.is_null() {
                return Err(io::Error::last_os_error());
            }
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(window_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: null_mut(),
                hCursor: null_mut(),
                hbrBackground: (COLOR_WINDOW + 1) as usize as HBRUSH,
                lpszMenuName: null(),
                lpszClassName: name.as_ptr(),
                hIconSm: null_mut(),
            };
            if unsafe { RegisterClassExW(&class) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                name,
                instance,
                registered: true,
            })
        }
    }

    impl Drop for WindowClass {
        fn drop(&mut self) {
            if self.registered {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::UnregisterClassW(
                        self.name.as_ptr(),
                        self.instance,
                    )
                };
                self.registered = false;
            }
        }
    }

    struct ControlWindow {
        class: WindowClass,
        hwnd: HWND,
        state: Box<ControlWindowState>,
        status: PlaybackStatus,
        /// Settings, editor and gallery pages (ascii-ui models rendered natively).
        pages: super::desktop_ui::UiPages,
    }

    // User32 virtualizes both window and monitor coordinates for this DPI-unaware window.
    fn fit_axis(start: i32, size: i32, work_start: i32, work_end: i32) -> (i32, i32) {
        let available = work_end.saturating_sub(work_start).max(1);
        let size = size.max(1).min(available);
        (
            start.clamp(work_start, work_end.saturating_sub(size).max(work_start)),
            size,
        )
    }

    fn visible_offset(offset: i32, viewport: i32, start: i32, length: i32, extent: i32) -> i32 {
        let viewport = viewport.max(0);
        let target = if start < offset {
            start
        } else if start.saturating_add(length) > offset.saturating_add(viewport) {
            start.saturating_add(length).saturating_sub(viewport)
        } else {
            offset
        };
        target.clamp(0, extent.saturating_sub(viewport).max(0))
    }

    unsafe fn fit_control_window(hwnd: HWND) {
        if unsafe { IsIconic(hwnd) } != 0 {
            return;
        }
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let mut bounds: RECT = unsafe { std::mem::zeroed() };
        let mut desired = RECT {
            left: 0,
            top: 0,
            right: CONTROL_CLIENT_WIDTH,
            bottom: CONTROL_CLIENT_HEIGHT,
        };
        if monitor.is_null()
            || unsafe { GetMonitorInfoW(monitor, &mut info) } == 0
            || unsafe { GetWindowRect(hwnd, &mut bounds) } == 0
            || unsafe { AdjustWindowRectEx(&mut desired, CONTROL_STYLE, 0, WS_EX_APPWINDOW) } == 0
        {
            return;
        }
        // The actual size may already have been reduced for a smaller monitor. Always
        // recompute the preferred size so moving back to a larger work area restores it.
        let (x, width) = fit_axis(
            bounds.left,
            desired.right - desired.left,
            info.rcWork.left,
            info.rcWork.right,
        );
        let (y, height) = fit_axis(
            bounds.top,
            desired.bottom - desired.top,
            info.rcWork.top,
            info.rcWork.bottom,
        );
        if x != bounds.left
            || y != bounds.top
            || width != bounds.right - bounds.left
            || height != bounds.bottom - bounds.top
        {
            unsafe {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )
            };
        }
    }

    unsafe fn layout_controls(hwnd: HWND, state: *mut ControlWindowState) {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(hwnd, &mut client) } == 0 {
            return;
        }
        let width = (client.right - client.left).max(0);
        let height = (client.bottom - client.top).max(0);
        let x = unsafe { (*state).scroll_x }
            .clamp(0, CONTROL_CLIENT_WIDTH.saturating_sub(width).max(0));
        let y = unsafe { (*state).scroll_y }
            .clamp(0, CONTROL_CLIENT_HEIGHT.saturating_sub(height).max(0));
        unsafe {
            (*state).scroll_x = x;
            (*state).scroll_y = y;
        }
        for (bar, extent, page, pos) in [
            (SB_HORZ, CONTROL_CLIENT_WIDTH, width, x),
            (SB_VERT, CONTROL_CLIENT_HEIGHT, height, y),
        ] {
            let info = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                nMin: 0,
                nMax: extent - 1,
                nPage: page as u32,
                nPos: pos,
                nTrackPos: 0,
            };
            unsafe { SetScrollInfo(hwnd, bar, &info, 1) };
        }
        for control in unsafe { (*state).controls } {
            if !control.hwnd.is_null() {
                unsafe {
                    SetWindowPos(
                        control.hwnd,
                        null_mut(),
                        control.x - x,
                        control.y - y,
                        control.width,
                        control.height,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
        }
    }

    unsafe fn reveal_focused_control(hwnd: HWND, state: *mut ControlWindowState, focused: HWND) {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        if focused.is_null() || unsafe { GetClientRect(hwnd, &mut client) } == 0 {
            return;
        }
        for control in unsafe { (*state).controls } {
            if control.hwnd == focused {
                unsafe {
                    (*state).scroll_x = visible_offset(
                        (*state).scroll_x,
                        client.right - client.left,
                        control.x,
                        control.width,
                        CONTROL_CLIENT_WIDTH,
                    );
                    (*state).scroll_y = visible_offset(
                        (*state).scroll_y,
                        client.bottom - client.top,
                        control.y,
                        control.height,
                        CONTROL_CLIENT_HEIGHT,
                    );
                    layout_controls(hwnd, state);
                }
                break;
            }
        }
    }

    unsafe fn scroll_control_window(
        hwnd: HWND,
        state: *mut ControlWindowState,
        bar: i32,
        request: u16,
    ) {
        let mut info = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL,
            nMin: 0,
            nMax: 0,
            nPage: 0,
            nPos: 0,
            nTrackPos: 0,
        };
        if unsafe { GetScrollInfo(hwnd, bar, &mut info) } == 0 {
            return;
        }
        let position = match request {
            0 => info.nPos - 24,
            1 => info.nPos + 24,
            2 => info.nPos - info.nPage as i32,
            3 => info.nPos + info.nPage as i32,
            4 | 5 => info.nTrackPos,
            6 => info.nMin,
            7 => info.nMax,
            _ => return,
        };
        unsafe {
            if bar == SB_HORZ {
                (*state).scroll_x = position;
            } else {
                (*state).scroll_y = position;
            }
            layout_controls(hwnd, state);
        }
    }

    fn privacy_label_text() -> &'static str {
        "Global pointer and mouse-button observation is optional.\r\nNo keyboard capture or screenshots.\r\nNo input injection or replay."
    }

    /// INT-002: what each click scope observes, shown when the user changes it.
    fn click_scope_notice(scope: ClickScope) -> &'static str {
        match scope {
            ClickScope::DesktopOnly => {
                "Clicks react only on empty desktop. With pointer observation on, AsciiWall checks\r\nthe window under each click (no titles or contents); unknown targets never react."
            }
            ClickScope::Everywhere => {
                "Clicks react everywhere, also over windows and the taskbar (global-observed).\r\nNo window check runs. Clicks still reach your apps unchanged."
            }
        }
    }

    fn observer_suspension_message(session_locked: bool, was_enabled: bool) -> &'static str {
        match (session_locked, was_enabled) {
            (true, true) => {
                "Global observation stopped because Windows session is locked.\r\nClick Enable after unlocking to consent again."
            }
            (true, false) => "Windows session is locked. Global observation remains disabled.",
            (false, _) => {
                "Global observation stopped because Windows session is unavailable.\r\nClick Enable to consent again."
            }
        }
    }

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
        SCENE_PACKAGES
            .iter()
            .find(|(candidate, _)| *candidate == choice)
            .map_or("scene.particles", |(_, package)| package)
    }

    fn scene_from_package(package: &str) -> Option<SceneChoice> {
        SCENE_PACKAGES
            .iter()
            .find(|(_, candidate)| *candidate == package)
            .map(|(choice, _)| *choice)
    }

    /// Display titles of the built-in scenes, in the order the controls window lists them.
    fn scene_title(choice: SceneChoice) -> &'static str {
        scene_label(choice)
            .strip_prefix("Current scene: ")
            .unwrap_or("Scene")
    }

    /// The reactions each built-in scene really implements (MON-004), in the portable
    /// interaction vocabulary. They run only while pointer observation consent is on; no scene
    /// reacts to other windows.
    fn scene_reactions(choice: SceneChoice) -> [(ascii_ui::reaction::Reaction, &'static str); 3] {
        use ascii_ui::reaction::Reaction;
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
        };
        [
            (Reaction::Pointer, pointer),
            (Reaction::Click, click),
            (Reaction::Window, "none"),
        ]
    }

    /// Pages context: the shared settings file, the built-in scenes with their declared
    /// reactions, and thumbnails rendered from the real scenes.
    fn ui_context(
        settings_path: &Path,
        glyph_table: Arc<GlyphTable>,
        budget: Budget,
    ) -> super::desktop_ui::UiContext {
        let scenes = SCENE_PACKAGES
            .iter()
            .map(|(choice, package)| super::desktop_ui::SceneEntry {
                package: (*package).to_owned(),
                title: scene_title(*choice).to_owned(),
                reactions: scene_reactions(*choice)
                    .into_iter()
                    .map(|(reaction, mode)| (reaction, mode.to_owned()))
                    .collect(),
            })
            .collect();
        super::desktop_ui::UiContext {
            settings_path: settings_path.to_path_buf(),
            scenes,
            thumbnails: Box::new(SceneThumbnails {
                table: glyph_table,
                budget,
            }),
            current_scene: scene_package(SceneChoice::Particles).to_owned(),
            visible: true,
        }
    }

    /// Stills of the built-in scenes, rendered by the same scene code the wallpaper runs.
    struct SceneThumbnails {
        table: Arc<GlyphTable>,
        budget: Budget,
    }

    impl super::desktop_ui::ThumbnailSource for SceneThumbnails {
        fn still(
            &self,
            package: &str,
            columns: usize,
            rows: usize,
            at: Duration,
        ) -> Result<super::desktop_ui::plan::AsciiThumbnail, String> {
            let choice =
                scene_from_package(package).ok_or_else(|| format!("unknown scene {package}"))?;
            let dimensions = ascii_scene::SceneDimensions::new(
                u32::try_from(columns).map_err(|error| error.to_string())?,
                u32::try_from(rows).map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            let scene_budget = SceneResourceBudget::new(OUTPUT_SCENE_BYTES);
            // Stills come from the same live scene the wallpaper runs, without pointer data.
            let mut scene = ascii_scene::LiveScene::new(
                choice.kind(),
                &self.table,
                dimensions,
                SceneParameters::DEFAULT,
                &scene_budget,
            )
            .map_err(|error| error.to_string())?;
            scene
                .advance(at, &ApprovedSnapshots::empty())
                .map_err(|error| error.to_string())?;
            let hz = u64::from(SceneParameters::DEFAULT.simulation_hz());
            let metadata = FrameMetadata::new(
                GlyphTableId::new(*self.table.fingerprint()),
                0,
                1,
                0,
                1_000_000 / hz,
            );
            let frame = scene
                .render_ascii_frame(metadata, &self.budget, &CancellationToken::new())
                .map_err(|error| error.to_string())?;
            let glyphs = self.table.glyphs();
            let (characters, colors) = frame
                .cells()
                .iter()
                .map(|cell| {
                    let character = glyphs
                        .get(cell.glyph() as usize)
                        .map_or(' ', |glyph| glyph.character());
                    let [red, green, blue, _] = cell.fg_srgba8();
                    (character, [red, green, blue])
                })
                .unzip();
            let size = frame.size();
            super::desktop_ui::plan::AsciiThumbnail::new(
                size.columns() as usize,
                size.rows() as usize,
                characters,
                colors,
            )
            .ok_or_else(|| "scene frame size does not match its cells".to_owned())
        }
    }

    fn scene_name(choice: SceneChoice) -> &'static str {
        scene_package(choice)
            .strip_prefix(super::desktop_control::SCENE_PACKAGE_PREFIX)
            .unwrap_or("unknown")
    }

    fn scene_label(choice: SceneChoice) -> &'static str {
        match choice {
            SceneChoice::Particles => "Current scene: Particles",
            SceneChoice::Matrix => "Current scene: Matrix",
            SceneChoice::Starfield => "Current scene: Starfield",
            SceneChoice::Wave => "Current scene: Wave",
            SceneChoice::Noise => "Current scene: Noise",
            SceneChoice::EventHorizon => "Current scene: Event Horizon",
        }
    }

    impl ControlWindow {
        fn new(storage_summary: &str, ui: super::desktop_ui::UiContext) -> io::Result<Self> {
            let class = WindowClass::new()?;
            let mut state = Box::new(ControlWindowState {
                controls: [EMPTY_CONTROL; 19],
                page_request: None,
                scroll_x: 0,
                scroll_y: 0,
                playback: PlaybackState::default(),
                status_label: null_mut(),
                pause_button: null_mut(),
                pointer_button: null_mut(),
                click_scope_button: null_mut(),
                retry_button: null_mut(),
                retry_available: false,
                privacy_label: null_mut(),
                scene_label: null_mut(),
                scene_notice: null_mut(),
                storage_text: wide(storage_summary),
                notice: ObserverNoticeState::default(),
                alive: false,
            });
            let title = wide("AsciiWall Desktop");
            let mut bounds = RECT {
                left: 0,
                top: 0,
                right: CONTROL_CLIENT_WIDTH,
                bottom: CONTROL_CLIENT_HEIGHT,
            };
            if unsafe { AdjustWindowRectEx(&mut bounds, CONTROL_STYLE, 0, WS_EX_APPWINDOW) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_APPWINDOW,
                    class.name.as_ptr(),
                    title.as_ptr(),
                    CONTROL_STYLE,
                    100,
                    100,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    null_mut(),
                    null_mut(),
                    class.instance,
                    (&mut *state as *mut ControlWindowState).cast(),
                )
            };
            if hwnd.is_null() {
                return Err(io::Error::last_os_error());
            }
            unsafe {
                fit_control_window(hwnd);
                layout_controls(hwnd, &mut *state);
                ShowWindow(hwnd, SW_SHOW);
            }
            Ok(Self {
                class,
                hwnd,
                state,
                status: PlaybackStatus::WaitingForHost,
                pages: super::desktop_ui::UiPages::new(ui),
            })
        }

        fn is_paused(&self) -> bool {
            self.state.playback.paused
        }

        fn is_stopped(&self) -> bool {
            self.state.playback.stopped
        }

        fn is_session_ending(&self) -> bool {
            self.state.playback.session_ending
        }

        fn request_stop(&mut self) {
            self.state.playback.request_stop();
        }

        fn take_recovery_request(&mut self) -> bool {
            self.state.playback.take_recovery_request()
        }

        fn take_scene_request(&mut self) -> Option<SceneChoice> {
            if let Some(choice) = self.state.playback.scene_request.take() {
                return Some(choice);
            }
            let package = self.pages.take_scene_request()?;
            match scene_from_package(&package) {
                Some(choice) if !self.state.playback.stopped => Some(choice),
                _ => {
                    // Unknown package or stopping: the page shows the failure and keeps its draft.
                    self.pages.scene_result(&package, false);
                    None
                }
            }
        }

        /// The displays the wallpaper host currently drives, for the editor's output tabs.
        fn sync_ui_outputs(&mut self, live: &[super::desktop_control::LiveDisplay]) {
            let outputs: Vec<_> = live.iter().map(|display| display.monitor).collect();
            self.pages.sync_outputs(&outputs);
        }

        fn take_display_change(&mut self) -> bool {
            std::mem::take(&mut self.state.playback.display_changed)
        }

        /// Queues a scene switch on behalf of the controller (refresh `restart-scene`).
        fn request_scene(&mut self, choice: SceneChoice) {
            if !self.state.playback.stopped {
                self.state.playback.scene_request = Some(choice);
            }
        }

        /// Queues a host recovery retry on behalf of the controller (`reattach-desktop`).
        fn request_recovery(&mut self) {
            self.state.playback.request_recovery(true);
        }

        /// Mirrors the controller's user pause state (a CLI pause/resume) in the Pause button.
        fn set_paused(&mut self, paused: bool) {
            if self.state.playback.stopped {
                return;
            }
            self.state.playback.paused = paused;
            let text = wide(if paused { "Resume" } else { "Pause" });
            unsafe { SetWindowTextW(self.state.pause_button, text.as_ptr()) };
        }

        fn scene_selection_result(&mut self, choice: SceneChoice, success: bool) {
            self.pages.scene_result(scene_package(choice), success);
            if success {
                let label = wide(scene_label(choice));
                unsafe { SetWindowTextW(self.state.scene_label, label.as_ptr()) };
            }
            let notice = wide(if success {
                ""
            } else {
                "Scene change failed. Previous scene retained; wallpaper may be unavailable."
            });
            unsafe { SetWindowTextW(self.state.scene_notice, notice.as_ptr()) };
        }

        fn pointer_observation_enabled(&self) -> bool {
            self.state.playback.pointer_observation_enabled
        }

        fn take_click_scope_request(&mut self) -> Option<ClickScope> {
            self.state.playback.click_scope_request.take()
        }

        fn set_pointer_observation_enabled(&mut self, enabled: bool) {
            self.state.playback.pointer_observation_enabled = enabled;
            let text = wide(pointer_observation_label(enabled));
            unsafe { SetWindowTextW(self.state.pointer_button, text.as_ptr()) };
        }

        fn set_session_lock_notice(
            &mut self,
            saw_locked: bool,
            last_state: Option<ascii_platform::SessionLockState>,
            was_enabled: bool,
        ) {
            let text = wide(
                self.state
                    .notice
                    .session_events(saw_locked, last_state, was_enabled),
            );
            unsafe { SetWindowTextW(self.state.privacy_label, text.as_ptr()) };
        }

        fn revoke_pointer_observation(&mut self, stop: ObserverStop) {
            let message = self
                .state
                .notice
                .observer_stopped(stop, &mut self.state.playback);
            let label = wide(pointer_observation_label(false));
            let notice = wide(message);
            unsafe {
                SetWindowTextW(self.state.pointer_button, label.as_ptr());
                SetWindowTextW(self.state.privacy_label, notice.as_ptr());
            }
        }

        fn update_status(&mut self, status: PlaybackStatus) -> io::Result<()> {
            if self.status != status {
                let label = wide(status.label());
                if unsafe { SetWindowTextW(self.state.status_label, label.as_ptr()) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                self.status = status;
                let retry_available = status.offers_retry();
                if self.state.retry_available != retry_available {
                    self.state.retry_available = retry_available;
                    unsafe {
                        if !retry_available && GetFocus() == self.state.retry_button {
                            SetFocus(self.state.pointer_button);
                        }
                        ShowWindow(
                            self.state.retry_button,
                            if retry_available { SW_SHOWNA } else { SW_HIDE },
                        );
                    }
                }
            }
            Ok(())
        }

        fn pump_messages(&mut self) {
            let mut remaining = 256;
            while remaining != 0 {
                let mut message = MSG::default();
                if unsafe { PeekMessageW(&mut message, self.hwnd, 0, 0, PM_REMOVE) } == 0 {
                    break;
                }
                remaining -= 1;
                unsafe {
                    // Standard dialog navigation for this modeless window's controls. A handled
                    // message has already been translated and dispatched by User32.
                    if IsDialogMessageW(self.hwnd, &message) != 0 {
                        continue;
                    }
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            if let Some(kind) = self.state.page_request.take() {
                self.pages.open(kind);
            }
            self.pages.pump();
            if self.pages.take_pointer_toggle() {
                // The gallery's grant goes through the same consent path as the button here.
                let wparam = POINTER_CONTROL_ID as usize | ((BN_CLICKED as usize) << 16);
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                        self.hwnd,
                        WM_COMMAND,
                        wparam,
                        self.state.pointer_button as isize,
                    );
                }
            }
            let enabled = self.pointer_observation_enabled();
            self.pages.set_pointer_observation(enabled);
        }
    }

    impl Drop for ControlWindow {
        fn drop(&mut self) {
            if self.state.alive && !self.hwnd.is_null() {
                unsafe { DestroyWindow(self.hwnd) };
            }
            let _ = &self.class;
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_NCCREATE {
            if lparam == 0 {
                return 0;
            }
            let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
            let state = create.lpCreateParams.cast::<ControlWindowState>();
            if state.is_null() {
                return 0;
            }
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
                (*state).alive = true;
            }
            return 1;
        }

        let state_pointer =
            unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ControlWindowState };
        if state_pointer.is_null() {
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }

        match message {
            WM_CREATE => {
                let instance = unsafe { GetModuleHandleW(null()) };
                let label_class = wide("STATIC");
                let privacy = wide(privacy_label_text());
                let status = wide(PlaybackStatus::WaitingForHost.label());
                let button_class = wide("BUTTON");
                let pause_text = wide("Pause");
                let stop_text = wide("Stop and exit");
                let pointer_text = wide(pointer_observation_label(false));
                let retry_text = wide(RETRY_CONTROL_LABEL);
                let status_label = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        label_class.as_ptr(),
                        status.as_ptr(),
                        WS_CHILD | WS_VISIBLE,
                        16,
                        16,
                        420,
                        24,
                        hwnd,
                        null_mut(),
                        instance,
                        null_mut(),
                    )
                };
                let privacy_label = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        label_class.as_ptr(),
                        privacy.as_ptr(),
                        WS_CHILD | WS_VISIBLE,
                        16,
                        44,
                        420,
                        66,
                        hwnd,
                        PRIVACY_LABEL_ID as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                let pointer_button = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        button_class.as_ptr(),
                        pointer_text.as_ptr(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_PUSHBUTTON | BS_NOTIFY) as u32,
                        16,
                        116,
                        420,
                        32,
                        hwnd,
                        POINTER_CONTROL_ID as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                let click_scope_text = wide(ClickScope::default().label());
                let click_scope_button = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        button_class.as_ptr(),
                        click_scope_text.as_ptr(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_PUSHBUTTON | BS_NOTIFY) as u32,
                        300,
                        160,
                        136,
                        32,
                        hwnd,
                        CLICK_SCOPE_CONTROL_ID as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                let pause_button = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        button_class.as_ptr(),
                        pause_text.as_ptr(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_PUSHBUTTON | BS_NOTIFY) as u32,
                        16,
                        160,
                        120,
                        32,
                        hwnd,
                        PAUSE_CONTROL_ID as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                let stop_button = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        button_class.as_ptr(),
                        stop_text.as_ptr(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_PUSHBUTTON | BS_NOTIFY) as u32,
                        152,
                        160,
                        140,
                        32,
                        hwnd,
                        STOP_CONTROL_ID as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                let retry_button = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        button_class.as_ptr(),
                        retry_text.as_ptr(),
                        WS_CHILD | WS_TABSTOP | (BS_PUSHBUTTON | BS_NOTIFY) as u32,
                        16,
                        204,
                        160,
                        32,
                        hwnd,
                        RETRY_CONTROL_ID as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                let current_scene = wide(scene_label(SceneChoice::Particles));
                let scene_label = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        label_class.as_ptr(),
                        current_scene.as_ptr(),
                        WS_CHILD | WS_VISIBLE,
                        16,
                        244,
                        420,
                        20,
                        hwnd,
                        null_mut(),
                        instance,
                        null_mut(),
                    )
                };
                let empty = wide("");
                let scene_notice = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        label_class.as_ptr(),
                        empty.as_ptr(),
                        WS_CHILD | WS_VISIBLE,
                        16,
                        312,
                        420,
                        24,
                        hwnd,
                        null_mut(),
                        instance,
                        null_mut(),
                    )
                };
                let storage_label = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        label_class.as_ptr(),
                        (*state_pointer).storage_text.as_ptr(),
                        WS_CHILD | WS_VISIBLE,
                        16,
                        344,
                        420,
                        56,
                        hwnd,
                        null_mut(),
                        instance,
                        null_mut(),
                    )
                };
                let mut scene_buttons_created = true;
                let mut scene_buttons = [null_mut(); 6];
                for (index, (id, text)) in [
                    (PARTICLES_CONTROL_ID, "Particles"),
                    (MATRIX_CONTROL_ID, "Matrix"),
                    (STARFIELD_CONTROL_ID, "Starfield"),
                    (WAVE_CONTROL_ID, "Wave"),
                    (NOISE_CONTROL_ID, "Noise"),
                    (EVENT_HORIZON_CONTROL_ID, "Horizon"),
                ]
                .into_iter()
                .enumerate()
                {
                    let text = wide(text);
                    let button = unsafe {
                        CreateWindowExW(
                            WS_EX_NOPARENTNOTIFY,
                            button_class.as_ptr(),
                            text.as_ptr(),
                            WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_PUSHBUTTON | BS_NOTIFY) as u32,
                            16 + index as i32 * 70,
                            272,
                            66,
                            32,
                            hwnd,
                            id as usize as _,
                            instance,
                            null_mut(),
                        )
                    };
                    scene_buttons_created &= !button.is_null();
                    scene_buttons[index] = button;
                }
                let mut page_buttons = [null_mut(); 3];
                for (index, (id, kind)) in PAGE_CONTROLS.into_iter().enumerate() {
                    let text = wide(kind.open_label());
                    let button = unsafe {
                        CreateWindowExW(
                            WS_EX_NOPARENTNOTIFY,
                            button_class.as_ptr(),
                            text.as_ptr(),
                            WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_PUSHBUTTON | BS_NOTIFY) as u32,
                            16 + index as i32 * 140,
                            408,
                            136,
                            32,
                            hwnd,
                            id as usize as _,
                            instance,
                            null_mut(),
                        )
                    };
                    scene_buttons_created &= !button.is_null();
                    page_buttons[index] = button;
                }
                if status_label.is_null()
                    || privacy_label.is_null()
                    || pointer_button.is_null()
                    || click_scope_button.is_null()
                    || pause_button.is_null()
                    || stop_button.is_null()
                    || retry_button.is_null()
                    || scene_label.is_null()
                    || scene_notice.is_null()
                    || storage_label.is_null()
                    || !scene_buttons_created
                {
                    return -1;
                }
                unsafe {
                    (*state_pointer).status_label = status_label;
                    (*state_pointer).pause_button = pause_button;
                    (*state_pointer).pointer_button = pointer_button;
                    (*state_pointer).click_scope_button = click_scope_button;
                    (*state_pointer).retry_button = retry_button;
                    (*state_pointer).privacy_label = privacy_label;
                    (*state_pointer).scene_label = scene_label;
                    (*state_pointer).scene_notice = scene_notice;
                    (*state_pointer).controls = [
                        ControlPlacement {
                            hwnd: status_label,
                            x: 16,
                            y: 16,
                            width: 420,
                            height: 24,
                        },
                        ControlPlacement {
                            hwnd: privacy_label,
                            x: 16,
                            y: 44,
                            width: 420,
                            height: 66,
                        },
                        ControlPlacement {
                            hwnd: pointer_button,
                            x: 16,
                            y: 116,
                            width: 420,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: pause_button,
                            x: 16,
                            y: 160,
                            width: 120,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: stop_button,
                            x: 152,
                            y: 160,
                            width: 140,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: click_scope_button,
                            x: 300,
                            y: 160,
                            width: 136,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: retry_button,
                            x: 16,
                            y: 204,
                            width: 160,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: scene_label,
                            x: 16,
                            y: 244,
                            width: 420,
                            height: 20,
                        },
                        ControlPlacement {
                            hwnd: scene_notice,
                            x: 16,
                            y: 312,
                            width: 420,
                            height: 24,
                        },
                        ControlPlacement {
                            hwnd: storage_label,
                            x: 16,
                            y: 344,
                            width: 420,
                            height: 56,
                        },
                        ControlPlacement {
                            hwnd: scene_buttons[0],
                            x: 16,
                            y: 272,
                            width: 66,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: scene_buttons[1],
                            x: 86,
                            y: 272,
                            width: 66,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: scene_buttons[2],
                            x: 156,
                            y: 272,
                            width: 66,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: scene_buttons[3],
                            x: 226,
                            y: 272,
                            width: 66,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: scene_buttons[4],
                            x: 296,
                            y: 272,
                            width: 66,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: scene_buttons[5],
                            x: 366,
                            y: 272,
                            width: 66,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: page_buttons[0],
                            x: 16,
                            y: 408,
                            width: 136,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: page_buttons[1],
                            x: 156,
                            y: 408,
                            width: 136,
                            height: 32,
                        },
                        ControlPlacement {
                            hwnd: page_buttons[2],
                            x: 296,
                            y: 408,
                            width: 136,
                            height: 32,
                        },
                    ];
                }
                0
            }
            WM_SIZE if wparam != 1 => {
                unsafe {
                    fit_control_window(hwnd);
                    layout_controls(hwnd, state_pointer);
                    reveal_focused_control(hwnd, state_pointer, GetFocus());
                }
                0
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE | WM_EXITSIZEMOVE => {
                unsafe { (*state_pointer).playback.display_changed = true };
                unsafe { fit_control_window(hwnd) };
                0
            }
            WM_HSCROLL | WM_VSCROLL => {
                let bar = if message == WM_HSCROLL {
                    SB_HORZ
                } else {
                    SB_VERT
                };
                unsafe {
                    scroll_control_window(hwnd, state_pointer, bar, (wparam & 0xffff) as u16)
                };
                0
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam >> 16) as u16) as i16;
                if delta != 0 {
                    unsafe {
                        scroll_control_window(
                            hwnd,
                            state_pointer,
                            SB_VERT,
                            if delta > 0 { 0 } else { 1 },
                        );
                    }
                }
                0
            }
            WM_COMMAND if ((wparam >> 16) & 0xffff) as u32 == BN_SETFOCUS => {
                unsafe { reveal_focused_control(hwnd, state_pointer, lparam as HWND) };
                0
            }
            WM_SETFOCUS => {
                let first = unsafe { GetNextDlgTabItem(hwnd, null_mut(), 0) };
                if !first.is_null() {
                    unsafe { SetFocus(first) };
                }
                0
            }
            WM_COMMAND if ((wparam >> 16) & 0xffff) as u32 == BN_CLICKED => {
                let control_id = (wparam & 0xffff) as u16;
                match control_id {
                    PARTICLES_CONTROL_ID
                    | MATRIX_CONTROL_ID
                    | STARFIELD_CONTROL_ID
                    | WAVE_CONTROL_ID
                    | NOISE_CONTROL_ID
                    | EVENT_HORIZON_CONTROL_ID => {
                        let choice = match control_id {
                            PARTICLES_CONTROL_ID => SceneChoice::Particles,
                            MATRIX_CONTROL_ID => SceneChoice::Matrix,
                            STARFIELD_CONTROL_ID => SceneChoice::Starfield,
                            WAVE_CONTROL_ID => SceneChoice::Wave,
                            NOISE_CONTROL_ID => SceneChoice::Noise,
                            EVENT_HORIZON_CONTROL_ID => SceneChoice::EventHorizon,
                            _ => unreachable!(),
                        };
                        let playback = unsafe { &mut (*state_pointer).playback };
                        if !playback.stopped {
                            playback.scene_request = Some(choice);
                        }
                        0
                    }
                    SETTINGS_PAGE_CONTROL_ID | EDITOR_PAGE_CONTROL_ID | GALLERY_PAGE_CONTROL_ID => {
                        if let Some((_, kind)) =
                            PAGE_CONTROLS.iter().find(|(id, _)| *id == control_id)
                        {
                            unsafe { (*state_pointer).page_request = Some(*kind) };
                        }
                        0
                    }
                    PAUSE_CONTROL_ID => {
                        let paused = unsafe { (*state_pointer).playback.toggle_pause() };
                        let text = wide(if paused { "Resume" } else { "Pause" });
                        let pause_button = unsafe { (*state_pointer).pause_button };
                        unsafe { SetWindowTextW(pause_button, text.as_ptr()) };
                        0
                    }
                    CLICK_SCOPE_CONTROL_ID => {
                        let scope = unsafe { (*state_pointer).playback.toggle_click_scope() };
                        let text = wide(scope.label());
                        let notice = wide(click_scope_notice(scope));
                        unsafe {
                            SetWindowTextW((*state_pointer).click_scope_button, text.as_ptr());
                            SetWindowTextW((*state_pointer).privacy_label, notice.as_ptr());
                        }
                        0
                    }
                    POINTER_CONTROL_ID => {
                        let enabled =
                            unsafe { (*state_pointer).playback.toggle_pointer_observation() };
                        let text = wide(pointer_observation_label(enabled));
                        let pointer_button = unsafe { (*state_pointer).pointer_button };
                        let privacy_label = unsafe { (*state_pointer).privacy_label };
                        let default_label = wide(privacy_label_text());
                        unsafe {
                            (*state_pointer).notice.reset();
                            SetWindowTextW(pointer_button, text.as_ptr());
                            SetWindowTextW(privacy_label, default_label.as_ptr());
                        }
                        0
                    }
                    RETRY_CONTROL_ID => {
                        unsafe {
                            let state = &mut *state_pointer;
                            if lparam as HWND == state.retry_button {
                                state.playback.request_recovery(state.retry_available);
                            }
                        }
                        0
                    }
                    STOP_CONTROL_ID => {
                        unsafe { (*state_pointer).playback.request_stop() };
                        unsafe { DestroyWindow(hwnd) };
                        0
                    }
                    _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
                }
            }
            WM_CLOSE => {
                unsafe { (*state_pointer).playback.request_stop() };
                unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_DESTROY => {
                unsafe { (*state_pointer).playback.request_stop() };
                0
            }
            WM_QUERYENDSESSION => 1,
            WM_ENDSESSION if wparam != 0 => {
                unsafe { (*state_pointer).playback.session_ending = true };
                unsafe { (*state_pointer).playback.request_stop() };
                unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_NCDESTROY => unsafe {
                (*state_pointer).alive = false;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DefWindowProcW(hwnd, message, wparam, lparam)
            },
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn show_info(message: &str) {
        let title = wide("AsciiWall Desktop");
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
        let title = wide("AsciiWall Desktop");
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
        include!("../scene_picker_tests.rs");
        use super::{
            Coverage, DISPLAY_COVERAGE_CHECK_INTERVAL, LeaseSubmission,
            MAX_NEW_OUTPUT_SHELL_ATTACH_ATTEMPTS, NewOutputAttachRetry, ObserverNoticeState,
            ObserverStop, PlaybackState, PlaybackStatus, RETRY_CONTROL_LABEL, SceneParameters,
            SceneResourceBudget, detach_all, new_lease_set, observer_stop,
            observer_suspension_message, playback_elapsed, pointer_observation_label,
            present_leases, privacy_label_text, reduce_lease_events, replace_leases_from_snapshot,
            scale_from_dpi, work_area_insets,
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

        #[test]
        fn control_bounds_fit_small_and_negative_origin_work_areas() {
            assert_eq!(super::fit_axis(100, 470, 0, 683), (100, 470));
            assert_eq!(super::fit_axis(100, 390, 0, 344), (0, 344));
            assert_eq!(super::fit_axis(100, 470, -1200, -800), (-1200, 400));
            assert_eq!(super::fit_axis(-1800, 300, -1600, -800), (-1600, 300));
            assert_eq!(super::fit_axis(-850, 300, -1600, -800), (-1100, 300));
        }

        #[test]
        fn control_bounds_restore_preferred_size_after_work_area_grows() {
            let desired_width = 470;
            let desired_height = 390;
            let (x, width) = super::fit_axis(100, desired_width, -400, 0);
            let (y, height) = super::fit_axis(100, desired_height, -300, 0);
            assert_eq!((x, y, width, height), (-400, -300, 400, 300));

            let (x, width) = super::fit_axis(x, desired_width, -1200, 0);
            let (y, height) = super::fit_axis(y, desired_height, -900, 0);
            assert_eq!((x, y, width, height), (-470, -390, 470, 390));
        }

        #[test]
        fn keyboard_focus_scrolls_controls_into_the_viewport() {
            assert_eq!(super::visible_offset(0, 120, 272, 32, 350), 184);
            assert_eq!(super::visible_offset(184, 120, 16, 32, 350), 16);
            assert_eq!(super::visible_offset(16, 120, 100, 32, 350), 16);
            assert_eq!(super::visible_offset(0, 100, 352, 80, 452), 332);
            assert_eq!(super::visible_offset(300, 500, 16, 32, 452), 0);
            assert_eq!(super::visible_offset(0, 20, 272, 32, 350), 284);
        }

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
            assert!(message.contains("Click Enable to consent again"));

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
            assert!(locked_while_enabled.contains("Click Enable after unlocking"));

            let locked_while_disabled = observer_suspension_message(true, false);
            assert!(locked_while_disabled.contains("remains disabled"));
            assert!(!locked_while_disabled.contains("observation stopped"));

            let unavailable = observer_suspension_message(false, true);
            assert!(unavailable.contains("observation stopped"));
            assert!(unavailable.contains("Click Enable to consent again"));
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
            assert!(unavailable_notice.contains("Click Enable to consent again"));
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
        fn new_output_shell_retry_waits_resets_and_exhausts() {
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
            assert!(!retry.defer_if_shell_absent(&bad_hierarchy, start));
            assert!(
                !retry
                    .defer_if_shell_absent(&WindowsHostError::PlacementVerificationFailed, start,)
            );
            assert!(!retry.waiting_at(start));

            assert!(retry.defer_if_shell_absent(&shell_gone, start));
            assert!(retry.waiting_at(start + DISPLAY_COVERAGE_CHECK_INTERVAL / 2));
            assert!(!retry.waiting_at(start + DISPLAY_COVERAGE_CHECK_INTERVAL));
            retry.clear();
            assert!(!retry.waiting_at(start));

            let mut now = start;
            for _ in 1..MAX_NEW_OUTPUT_SHELL_ATTACH_ATTEMPTS {
                assert!(retry.defer_if_shell_absent(&view_missing, now));
                assert!(retry.waiting_at(now));
                now += DISPLAY_COVERAGE_CHECK_INTERVAL;
                assert!(!retry.waiting_at(now));
            }
            assert!(!retry.defer_if_shell_absent(&shell_gone, now));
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
            let coverage = retry.attach_failure(&shell_gone, false, start).unwrap();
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
                Some(Coverage::Interrupted)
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
            for _ in 2..MAX_NEW_OUTPUT_SHELL_ATTACH_ATTEMPTS {
                assert_eq!(retry.waiting_coverage_at(now), None);
                assert_eq!(
                    retry.attach_failure(&shell_gone, false, now),
                    Some(Coverage::Retry)
                );
                now += DISPLAY_COVERAGE_CHECK_INTERVAL;
            }
            assert_eq!(retry.attach_failure(&shell_gone, false, now), None);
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
            assert_eq!(RETRY_CONTROL_LABEL, "Retry wallpaper");
            assert_eq!(
                status.label(),
                "Wallpaper recovery stopped. Select Retry wallpaper."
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
    eprintln!("asciiwall-desktop is a Windows-only GUI application");
}
