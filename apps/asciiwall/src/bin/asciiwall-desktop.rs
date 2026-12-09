#![cfg_attr(windows, windows_subsystem = "windows")]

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

    use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
    use ascii_core::{
        AsciiCell, AsciiFrame, Budget, CancellationToken, FrameMetadata, Generation, GlyphTableId,
        coordinates::{DisplayRoutingMode, OutputRotation, TopologySnapshot},
    };
    use ascii_platform::{
        CapabilityFeature, CapabilityScope, Confidence, FeedEvent, HostAdapter, HostEvent,
        HostEventBatch, HostStateSnapshot, MAX_POINTER_TRANSITIONS, MAX_WINDOWS_HOST_DISPLAYS,
        PointerInputSource, PointerInteraction, PointerStep, SurfaceLease, WindowsDisplayError,
        WindowsHost, WindowsHostConfig, WindowsObserver, WindowsObserverConsent,
        WindowsOutputBounds, WindowsOutputDescriptor, build_windows_topology,
    };
    use ascii_scene::{
        ApprovedSnapshots, NormalizedButtonEvent, NormalizedPoint, ParticleFieldGenerator,
        SceneDimensions, SceneParameters, SceneResourceBudget, SceneRuntime, SnapshotCandidates,
        SnapshotCapabilities,
    };
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{COLOR_WINDOW, HBRUSH},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            AdjustWindowRectEx, BN_CLICKED, BS_PUSHBUTTON, CREATESTRUCTW, CreateWindowExW,
            DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetWindowLongPtrW,
            MB_ICONERROR, MB_OK, MSG, MessageBoxW, PM_REMOVE, PeekMessageW, RegisterClassExW,
            SW_SHOW, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TranslateMessage, WM_CLOSE,
            WM_COMMAND, WM_CREATE, WM_DESTROY, WM_ENDSESSION, WM_NCCREATE, WM_NCDESTROY,
            WM_QUERYENDSESSION, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW,
            WS_EX_NOPARENTNOTIFY, WS_MINIMIZEBOX, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
        },
    };

    const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
    const MAX_GLYPH_RASTER_BYTES: u64 = 32 * 1024 * 1024;
    const MAX_ASCII_FRAME_BYTES: u64 = 512 * 1024;
    const MAX_SCENE_RUNTIME_BYTES: u64 = 1024 * 1024;
    const MAX_WORK_UNITS: u64 = 1_000_000_000;
    const SCENE_COLUMNS: u32 = 120;
    const SCENE_ROWS: u32 = 68;
    const CONTROL_STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    const CONTROL_CLIENT_WIDTH: i32 = 452;
    const CONTROL_CLIENT_HEIGHT: i32 = 184;
    const PAUSE_CONTROL_ID: u16 = 1001;
    const STOP_CONTROL_ID: u16 = 1002;
    const POINTER_CONTROL_ID: u16 = 1003;
    const PRIVACY_LABEL_ID: u16 = 1004;

    pub fn run() -> Result<(), Box<dyn Error>> {
        let font_path = match std::env::args_os().nth(1) {
            Some(path) if std::env::args_os().nth(2).is_none() => PathBuf::from(path),
            None => default_font_path(),
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "usage: asciiwall-desktop [licensed-font-file.ttf]",
                )
                .into());
            }
        };
        let font_bytes = read_bounded_font(&font_path)?;
        let frame_budget = Budget::new(
            MAX_ASCII_FRAME_BYTES,
            MAX_GLYPH_RASTER_BYTES,
            MAX_WORK_UNITS,
        );
        let glyph_repertoire = GlyphRepertoire::new(" .+*")?;
        let glyph_config = GlyphConfig::new(16.0, 8, 16, 13)?;
        let glyph_table = Arc::new(build_glyph_table(
            &font_bytes,
            &glyph_repertoire,
            &glyph_config,
            &frame_budget,
            &CancellationToken::new(),
        )?);
        drop(font_bytes);
        let scene_glyphs = SceneGlyphs::from_table(&glyph_table)?;
        let scene_dimensions = SceneDimensions::new(SCENE_COLUMNS, SCENE_ROWS)?;
        let scene_budget = SceneResourceBudget::new(MAX_SCENE_RUNTIME_BYTES);
        let mut scene = SceneRuntime::try_new(
            SceneParameters::DEFAULT,
            scene_dimensions,
            ParticleFieldGenerator::default(),
            &scene_budget,
        )?;
        let cancellation = Arc::new(CancellationToken::new());
        let frame_context = FrameContext {
            glyphs: scene_glyphs,
            glyph_table: &glyph_table,
            budget: frame_budget,
            cancellation: &cancellation,
        };
        let next_frame_id = 0_u64;
        let initial_frame = build_ascii_frame(
            scene.frame(),
            scene_dimensions,
            None,
            &frame_context,
            next_frame_id,
            scene.simulation_step_count(),
        )?;

        let mut controls = ControlWindow::new()?;
        unsafe { ShowWindow(controls.hwnd, SW_SHOW) };
        let mut host = pollster::block_on(WindowsHost::new(WindowsHostConfig::new(
            Arc::clone(&glyph_table),
            Arc::clone(&initial_frame),
            frame_budget,
            Arc::clone(&cancellation),
        )))?;
        let displays = host.displays()?;
        if displays.iter().next().is_none() {
            return Err(
                io::Error::new(io::ErrorKind::NotFound, "Windows reported no displays").into(),
            );
        }
        let leases = attach_displays(&mut host, &displays)?;
        let topology = build_pointer_topology(&displays)?;
        let mut frames = DesktopFrameState {
            context: frame_context,
            next_frame_id,
            current_frame: initial_frame,
            leases,
        };
        let mut pointer = PointerRuntime {
            interaction: PointerInteraction::new(),
            observer: None,
            topology,
        };

        let run_result = animate(
            &mut host,
            &mut controls,
            &mut scene,
            &mut frames,
            &mut pointer,
        );
        let detach_result = detach_all(&mut frames.leases, |lease| host.detach(lease));
        run_result?;
        detach_result?;
        Ok(())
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

    fn fill_pointer_button_events(
        step: &PointerStep,
        events: &mut [NormalizedButtonEvent; MAX_POINTER_TRANSITIONS],
    ) -> usize {
        let mut count = 0;
        for event in step.transitions[..step.transition_count].iter().flatten() {
            let pressed = match event.kind {
                ascii_platform::PointerEventKind::ButtonPressed => true,
                ascii_platform::PointerEventKind::ButtonReleased => false,
                _ => continue,
            };
            let Some(button) = event.button else {
                continue;
            };
            events[count] = NormalizedButtonEvent::new(button as u8, pressed);
            count += 1;
        }
        count
    }

    fn approved_pointer_snapshots<'a>(
        step: &PointerStep,
        buttons: &'a [NormalizedButtonEvent],
    ) -> ApprovedSnapshots<'a> {
        let point = step
            .position
            .map(|position| NormalizedPoint::new(position.x_q16(), position.y_q16()));
        ApprovedSnapshots::filter(
            SnapshotCapabilities::new(point.is_some(), !buttons.is_empty(), false, false),
            SnapshotCandidates::new(point, Some(buttons), None, None),
        )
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

    #[derive(Clone, Copy)]
    struct SceneGlyphs {
        space: u32,
        dot: u32,
        plus: u32,
        star: u32,
    }

    impl SceneGlyphs {
        fn from_table(table: &GlyphTable) -> io::Result<Self> {
            Ok(Self {
                space: glyph_position(table, ' ')?,
                dot: glyph_position(table, '.')?,
                plus: glyph_position(table, '+')?,
                star: glyph_position(table, '*')?,
            })
        }

        fn index(self, character: char) -> io::Result<u32> {
            match character {
                ' ' => Ok(self.space),
                '.' => Ok(self.dot),
                '+' => Ok(self.plus),
                '*' => Ok(self.star),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "scene emitted a character outside its declared glyph repertoire",
                )),
            }
        }
    }

    struct FrameContext<'a> {
        glyphs: SceneGlyphs,
        glyph_table: &'a GlyphTable,
        budget: Budget,
        cancellation: &'a CancellationToken,
    }

    struct DesktopFrameState<'a> {
        context: FrameContext<'a>,
        next_frame_id: u64,
        current_frame: Arc<AsciiFrame>,
        leases: Vec<SurfaceLease>,
    }

    struct PointerRuntime {
        interaction: PointerInteraction,
        observer: Option<WindowsObserver>,
        topology: TopologySnapshot<MAX_WINDOWS_HOST_DISPLAYS>,
    }
    fn glyph_position(table: &GlyphTable, character: char) -> io::Result<u32> {
        table
            .glyphs()
            .iter()
            .position(|glyph| glyph.character() == character)
            .and_then(|position| u32::try_from(position).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "scene glyph is missing"))
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct CursorHalo {
        column: usize,
        row: usize,
    }

    impl CursorHalo {
        fn at(point: NormalizedPoint, dimensions: SceneDimensions) -> Self {
            Self {
                column: ((u32::from(point.x_q16()) * dimensions.columns()) >> 16) as usize,
                row: ((u32::from(point.y_q16()) * dimensions.rows()) >> 16) as usize,
            }
        }

        fn covers(self, column: usize, row: usize) -> bool {
            let horizontal = self.column.abs_diff(column);
            match self.row.abs_diff(row) {
                0 | 1 => horizontal == 5,
                2 => horizontal == 4,
                3 => horizontal <= 3,
                _ => false,
            }
        }
    }

    fn styled_cells(
        characters: &[char],
        columns: usize,
        glyphs: SceneGlyphs,
        halo: Option<CursorHalo>,
    ) -> impl Iterator<Item = io::Result<AsciiCell>> + '_ {
        let accent = AsciiCell::new(glyphs.plus, [80, 255, 229, 255], [0, 50, 59, 255]);
        characters
            .chunks(columns)
            .enumerate()
            .flat_map(move |(row, line)| {
                line.iter().enumerate().map(move |(column, &character)| {
                    glyphs.index(character).map(|glyph| {
                        if halo.is_some_and(|halo| halo.covers(column, row)) {
                            accent
                        } else {
                            AsciiCell::new(glyph, [224, 238, 255, 255], [0, 0, 0, 255])
                        }
                    })
                })
            })
    }

    fn build_ascii_frame(
        characters: &[char],
        dimensions: SceneDimensions,
        halo: Option<CursorHalo>,
        context: &FrameContext<'_>,
        frame_id: u64,
        simulation_step: u64,
    ) -> Result<Arc<AsciiFrame>, Box<dyn Error>> {
        let cell_bytes = characters
            .len()
            .checked_mul(std::mem::size_of::<AsciiCell>())
            .ok_or(ascii_core::Error::SizeOverflow)?;
        let cell_bytes = u64::try_from(cell_bytes).map_err(|_| ascii_core::Error::SizeOverflow)?;
        if cell_bytes > context.budget.max_frame_bytes() {
            return Err(
                ascii_core::Error::BudgetExceeded(ascii_core::BudgetKind::FrameBytes).into(),
            );
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(characters.len())
            .map_err(|_| ascii_core::Error::AllocationFailed)?;
        for cell in styled_cells(
            characters,
            dimensions.columns() as usize,
            context.glyphs,
            halo,
        ) {
            cells.push(cell?);
        }
        let frame_id_duration = u64::from(SceneParameters::DEFAULT.simulation_hz());
        let pts_us = simulation_step
            .checked_mul(1_000_000)
            .and_then(|value| value.checked_div(frame_id_duration))
            .and_then(|value| i64::try_from(value).ok())
            .ok_or(ascii_core::Error::SizeOverflow)?;
        let duration_us = 1_000_000 / frame_id_duration;
        let frame = AsciiFrame::try_new(
            dimensions.grid_size(),
            FrameMetadata::new(
                GlyphTableId::new(*context.glyph_table.fingerprint()),
                frame_id,
                1,
                pts_us,
                duration_us,
            ),
            cells,
            u32::try_from(context.glyph_table.glyphs().len())
                .map_err(|_| ascii_core::Error::SizeOverflow)?,
            &context.budget,
            context.cancellation,
        )?;
        Ok(Arc::new(frame))
    }

    fn has_visible_change(
        characters: &[char],
        dimensions: SceneDimensions,
        halo: Option<CursorHalo>,
        previous: &AsciiFrame,
        glyphs: SceneGlyphs,
    ) -> io::Result<bool> {
        for (next, previous) in
            styled_cells(characters, dimensions.columns() as usize, glyphs, halo)
                .zip(previous.cells())
        {
            if next? != *previous {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn attach_displays(
        host: &mut WindowsHost,
        displays: &ascii_platform::DisplaySnapshot,
    ) -> Result<Vec<SurfaceLease>, Box<dyn Error>> {
        let mut leases = new_lease_set()?;
        let attached = (|| -> Result<(), ascii_platform::WindowsHostError> {
            for display in displays.iter() {
                let lease = host.attach(display)?;
                leases.push(lease);
            }
            Ok(())
        })();
        if let Err(error) = attached {
            let context = host_failure_context(host, "initial display attach", error);
            let _ = detach_all(&mut leases, |lease| host.detach(lease));
            return Err(context.into());
        }
        Ok(leases)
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

        fn contains(self, lease: SurfaceLease) -> bool {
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
        if let Some(index) = leases
            .iter()
            .position(|active| active.display() == lease.display())
        {
            if leases[index] == lease {
                return Ok(());
            }
            leases.remove(index);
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
        host: &mut WindowsHost,
        leases: &mut Vec<SurfaceLease>,
        batch: &HostEventBatch,
        current_frame: &Arc<AsciiFrame>,
    ) -> Result<(), Box<dyn Error>> {
        let baseline = if let Some(minimum_revision) = batch.reconciliation_revision() {
            let snapshot = host.reconcile(minimum_revision).map_err(|error| {
                io::Error::other(format!("host lease reconciliation failed: {error:?}"))
            })?;
            replace_leases_from_snapshot(leases, &snapshot, minimum_revision)?
        } else {
            reduce_lease_events(leases, batch)?
        };
        for &lease in leases.iter() {
            if !baseline.contains(lease)
                && let Err(error) = host.present(lease, Arc::clone(current_frame))
            {
                return Err(
                    host_failure_context(host, "wallpaper surface presentation", error).into(),
                );
            }
        }
        Ok(())
    }

    fn host_failure_context(
        host: &WindowsHost,
        operation: &str,
        error: impl std::fmt::Display,
    ) -> io::Error {
        let snapshot = host.capabilities();
        let executable = std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| String::from("<unavailable>"));
        io::Error::other(format!(
            "{operation} failed; host_health={:?}; capability_revision={}; executable={executable}; cause={error}",
            snapshot.health(),
            snapshot.revision()
        ))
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

    fn poll_pointer_feed(
        observer: &mut WindowsObserver,
        pointer: &mut PointerInteraction,
        topology: &TopologySnapshot<MAX_WINDOWS_HOST_DISPLAYS>,
        current_generation: Generation,
    ) {
        let events = observer.poll();
        let capabilities = observer.capabilities();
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
            for event in events.iter() {
                if let HostEvent::Feed(feed) = event {
                    match feed {
                        FeedEvent::PointerPosition(position) if position_available => {
                            let _ = pointer.observe_global_position(
                                position.observed_at_ms,
                                position.x,
                                position.y,
                                position_confidence,
                                topology,
                                current_generation,
                            );
                        }
                        FeedEvent::PointerButtons(update) if buttons_available => {
                            let _ = pointer.observe_buttons(
                                update.observed_at_ms,
                                update.buttons.bits(),
                                button_confidence,
                                PointerInputSource::GlobalObserver,
                            );
                        }
                        FeedEvent::SessionLock {
                            state: ascii_platform::SessionLockState::Locked,
                            ..
                        } => pointer
                            .unavailable(observer.now_ms(), PointerInputSource::GlobalObserver),
                        _ => {}
                    }
                }
            }
        } else {
            let snapshot = observer.reconciliation_snapshot();
            let mut position_seen = false;
            let mut buttons_seen = false;
            if snapshot.is_complete() {
                for feed in snapshot.feeds() {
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
    }

    fn observer_error_to_io(error: ascii_platform::WindowsObserverError) -> io::Error {
        io::Error::other(format!("Windows observer operation failed: {error:?}"))
    }

    fn animate(
        host: &mut WindowsHost,
        controls: &mut ControlWindow,
        scene: &mut SceneRuntime<ParticleFieldGenerator<'static>>,
        frames: &mut DesktopFrameState<'_>,
        pointer: &mut PointerRuntime,
    ) -> Result<(), Box<dyn Error>> {
        let result = animate_loop(host, controls, scene, frames, pointer);
        let revoke_result = if let Some(mut active) = pointer.observer.take() {
            let barrier = active.now_ms();
            pointer.interaction.set_global_enabled(false, barrier);
            active.revoke().map_err(observer_error_to_io)
        } else {
            Ok(())
        };
        result?;
        revoke_result?;
        Ok(())
    }

    fn animate_loop(
        host: &mut WindowsHost,
        controls: &mut ControlWindow,
        scene: &mut SceneRuntime<ParticleFieldGenerator<'static>>,
        frames: &mut DesktopFrameState<'_>,
        pointer_runtime: &mut PointerRuntime,
    ) -> Result<(), Box<dyn Error>> {
        let context = &frames.context;
        let next_frame_id = &mut frames.next_frame_id;
        let current_frame = &mut frames.current_frame;
        let leases = &mut frames.leases;
        let pointer = &mut pointer_runtime.interaction;
        let observer = &mut pointer_runtime.observer;
        let topology = &mut pointer_runtime.topology;
        let mut last_update = Instant::now();
        let mut last_topology_check = Instant::now();
        let mut current_generation = topology.generation();
        let mut last_paused = controls.is_paused();
        let mut presented_halo = None;
        while !controls.is_stopped() {
            controls.pump_messages();
            if controls.pointer_observation_enabled() != observer.is_some() {
                if controls.pointer_observation_enabled() {
                    let started = WindowsObserver::start(
                        WindowsObserverConsent::disabled().approve_pointer_buttons(),
                    )
                    .map_err(observer_error_to_io)?;
                    pointer.set_global_enabled(true, started.now_ms());
                    *observer = Some(started);
                } else if let Some(mut active) = observer.take() {
                    let barrier = active.now_ms();
                    pointer.set_global_enabled(false, barrier);
                    active.revoke().map_err(observer_error_to_io)?;
                } else {
                    pointer.set_global_enabled(false, 0);
                }
            }
            let events = host.poll();
            let surface_lifecycle_changed = events.iter().any(|event| {
                matches!(
                    event,
                    HostEvent::SurfaceRetired { .. } | HostEvent::SurfaceAttached(_)
                )
            });
            let topology_lifecycle_changed = topology_refresh_required(
                surface_lifecycle_changed,
                events.reconciliation_revision().is_some(),
            );
            let lock_boundary = events
                .iter()
                .any(|event| matches!(event, HostEvent::Feed(FeedEvent::SessionLock { .. })));
            let session_locked = events.iter().any(|event| {
                matches!(
                    event,
                    HostEvent::Feed(FeedEvent::SessionLock {
                        state: ascii_platform::SessionLockState::Locked,
                        ..
                    })
                )
            });
            update_host_leases(host, leases, &events, current_frame)?;
            let topology_check_due = Instant::now().saturating_duration_since(last_topology_check)
                >= Duration::from_secs(1);
            if topology_lifecycle_changed || topology_check_due {
                // Poll owns topology mutations. Reading the snapshot cannot retire the leases
                // just reconciled above before this iteration presents against them.
                let displays = host.display_snapshot();
                last_topology_check = Instant::now();
                let revision_changed =
                    topology_revision_changed(current_generation, displays.revision());
                if revision_changed {
                    *topology = build_pointer_topology(&displays)?;
                    current_generation = Generation::from_value(displays.revision());
                }
                if revision_changed || topology_lifecycle_changed {
                    let barrier = observer.as_ref().map_or(0, WindowsObserver::now_ms);
                    pointer.unavailable(barrier, PointerInputSource::GlobalObserver);
                }
            }
            if session_locked {
                controls.set_pointer_observation_enabled(false);
                if let Some(mut active) = observer.take() {
                    let barrier = active.now_ms();
                    pointer.set_global_enabled(false, barrier);
                    active.revoke().map_err(observer_error_to_io)?;
                } else {
                    pointer.set_global_enabled(false, 0);
                }
            } else if lock_boundary && !topology_lifecycle_changed {
                let barrier = observer.as_ref().map_or(0, WindowsObserver::now_ms);
                pointer.unavailable(barrier, PointerInputSource::GlobalObserver);
            }
            if controls.is_stopped() {
                break;
            }

            let paused = controls.is_paused();
            if paused != last_paused {
                let barrier = observer.as_ref().map_or(0, WindowsObserver::now_ms);
                pointer.clear(barrier);
                last_paused = paused;
            }
            if !paused && let Some(active) = observer.as_mut() {
                poll_pointer_feed(active, pointer, topology, current_generation);
            }
            let now = Instant::now();
            let (refreshed, halo) = if paused {
                last_update = now;
                (false, None)
            } else {
                let elapsed = now.saturating_duration_since(last_update);
                last_update = now;
                if elapsed > Duration::from_millis(250) {
                    let barrier = observer.as_ref().map_or(0, WindowsObserver::now_ms);
                    pointer.clear(barrier);
                }
                let step = pointer.pending_step();
                let mut button_events =
                    [NormalizedButtonEvent::new(0, false); MAX_POINTER_TRANSITIONS];
                let button_count = fill_pointer_button_events(&step, &mut button_events);
                let snapshots = approved_pointer_snapshots(&step, &button_events[..button_count]);
                let halo = snapshots
                    .pointer_position()
                    .map(|point| CursorHalo::at(point, scene.dimensions()));
                let report = scene.advance(elapsed, &snapshots)?;
                if report.simulation_steps() > 0 {
                    pointer.consume_step();
                }
                (report.output_refreshed(), halo)
            };
            if (refreshed || halo != presented_halo)
                && has_visible_change(
                    scene.frame(),
                    scene.dimensions(),
                    halo,
                    current_frame,
                    context.glyphs,
                )?
            {
                *next_frame_id = next_frame_id
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("frame identifier exhausted"))?;
                let next_frame = build_ascii_frame(
                    scene.frame(),
                    scene.dimensions(),
                    halo,
                    context,
                    *next_frame_id,
                    scene.simulation_step_count(),
                )?;
                for &lease in leases.iter() {
                    if let Err(error) = host.present(lease, Arc::clone(&next_frame)) {
                        return Err(host_failure_context(
                            host,
                            "animated-frame presentation",
                            error,
                        )
                        .into());
                    }
                }
                *current_frame = next_frame;
                presented_halo = halo;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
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
        pointer_observation_enabled: bool,
    }

    impl PlaybackState {
        fn toggle_pause(&mut self) -> bool {
            if !self.stopped {
                self.paused = !self.paused;
            }
            self.paused
        }

        fn toggle_pointer_observation(&mut self) -> bool {
            if !self.stopped {
                self.pointer_observation_enabled = !self.pointer_observation_enabled;
            }
            self.pointer_observation_enabled
        }

        fn request_stop(&mut self) {
            self.stopped = true;
            self.pointer_observation_enabled = false;
        }
    }

    struct ControlWindowState {
        playback: PlaybackState,
        pause_button: HWND,
        pointer_button: HWND,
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
    }

    fn pointer_observation_label(enabled: bool) -> &'static str {
        if enabled {
            "Disable global pointer and mouse buttons"
        } else {
            "Enable global pointer and mouse buttons"
        }
    }

    impl ControlWindow {
        fn new() -> io::Result<Self> {
            let class = WindowClass::new()?;
            let mut state = Box::new(ControlWindowState {
                playback: PlaybackState::default(),
                pause_button: null_mut(),
                pointer_button: null_mut(),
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
            Ok(Self { class, hwnd, state })
        }

        fn is_paused(&self) -> bool {
            self.state.playback.paused
        }

        fn is_stopped(&self) -> bool {
            self.state.playback.stopped
        }

        fn pointer_observation_enabled(&self) -> bool {
            self.state.playback.pointer_observation_enabled
        }

        fn set_pointer_observation_enabled(&mut self, enabled: bool) {
            self.state.playback.pointer_observation_enabled = enabled;
            let text = wide(pointer_observation_label(enabled));
            unsafe { SetWindowTextW(self.state.pointer_button, text.as_ptr()) };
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
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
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
                let label = wide(
                    "Global pointer and mouse-button observation is optional.\r\nNo keyboard capture or screenshots.\r\nNo input injection or replay.",
                );
                let button_class = wide("BUTTON");
                let pause_text = wide("Pause");
                let stop_text = wide("Stop and exit");
                let pointer_text = wide(pointer_observation_label(false));
                let label_window = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        label_class.as_ptr(),
                        label.as_ptr(),
                        WS_CHILD | WS_VISIBLE,
                        16,
                        16,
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
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
                        16,
                        88,
                        420,
                        32,
                        hwnd,
                        POINTER_CONTROL_ID as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                let pause_button = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        button_class.as_ptr(),
                        pause_text.as_ptr(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
                        16,
                        132,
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
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
                        152,
                        132,
                        140,
                        32,
                        hwnd,
                        STOP_CONTROL_ID as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                if label_window.is_null()
                    || pointer_button.is_null()
                    || pause_button.is_null()
                    || stop_button.is_null()
                {
                    return -1;
                }
                unsafe {
                    (*state_pointer).pause_button = pause_button;
                    (*state_pointer).pointer_button = pointer_button;
                }
                0
            }
            WM_COMMAND if ((wparam >> 16) & 0xffff) as u32 == BN_CLICKED => {
                let control_id = (wparam & 0xffff) as u16;
                match control_id {
                    PAUSE_CONTROL_ID => {
                        let paused = unsafe { (*state_pointer).playback.toggle_pause() };
                        let text = wide(if paused { "Resume" } else { "Pause" });
                        let pause_button = unsafe { (*state_pointer).pause_button };
                        unsafe { SetWindowTextW(pause_button, text.as_ptr()) };
                        0
                    }
                    POINTER_CONTROL_ID => {
                        let enabled =
                            unsafe { (*state_pointer).playback.toggle_pointer_observation() };
                        let text = wide(pointer_observation_label(enabled));
                        let pointer_button = unsafe { (*state_pointer).pointer_button };
                        unsafe { SetWindowTextW(pointer_button, text.as_ptr()) };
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
        use super::{
            CursorHalo, MAX_ASCII_FRAME_BYTES, ParticleFieldGenerator, PlaybackState,
            SCENE_COLUMNS, SCENE_ROWS, SceneDimensions, SceneGlyphs, SceneParameters,
            SceneResourceBudget, SceneRuntime, approved_pointer_snapshots, detach_all,
            fill_pointer_button_events, new_lease_set, pointer_sample_is_fresh,
            reduce_lease_events, replace_leases_from_snapshot, styled_cells,
            topology_refresh_required, topology_revision_changed,
        };
        use ascii_core::{Generation, MonitorFallbackMatch, MonitorId, MonitorIdentity};
        use ascii_platform::{
            AdapterVersion, CapabilitySnapshot, HostEvent, HostEventQueue, HostIdentity,
            HostRestrictions, HostStateSnapshot, MAX_POINTER_TRANSITIONS,
            MAX_WINDOWS_HOST_DISPLAYS, PointerButton, PointerInputSource, PointerInteraction,
            PointerLocation, SurfaceLeaseRegistry, SurfaceRetirementReason,
        };
        use ascii_scene::NormalizedPoint;
        use ascii_scene::{ApprovedSnapshots, NormalizedButtonEvent};
        use std::time::Duration;

        #[test]
        fn native_privacy_label_fits_its_client_area() {
            use super::{ControlWindow, PRIVACY_LABEL_ID, RECT};
            use windows_sys::Win32::{
                Graphics::Gdi::{DT_CALCRECT, DT_WORDBREAK, DrawTextW, GetDC, ReleaseDC},
                UI::WindowsAndMessaging::{GetClientRect, GetDlgItem, GetWindowTextW},
            };

            let controls = ControlWindow::new().unwrap();
            let label = unsafe { GetDlgItem(controls.hwnd, i32::from(PRIVACY_LABEL_ID)) };
            assert!(!label.is_null());
            let mut text = [0_u16; 256];
            let chars = unsafe { GetWindowTextW(label, text.as_mut_ptr(), text.len() as i32) };
            assert!(chars > 0);
            let mut measured = RECT::default();
            assert_ne!(unsafe { GetClientRect(label, &mut measured) }, 0);
            let available_height = measured.bottom - measured.top;
            let dc = unsafe { GetDC(label) };
            assert!(!dc.is_null());
            let required_height = unsafe {
                DrawTextW(
                    dc,
                    text.as_ptr(),
                    chars,
                    &mut measured,
                    DT_CALCRECT | DT_WORDBREAK,
                )
            };
            unsafe { ReleaseDC(label, dc) };
            assert!(
                (1..=available_height).contains(&required_height),
                "privacy copy needs {required_height}px; label has {available_height}px"
            );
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

        #[test]
        fn frame_budget_covers_initial_scene_renderer_peak() {
            // Mirrors renderer::plan and ensure_frame_budget: a 16-byte GPU cell and the CPU,
            // GPU, and staging copies coexist during the first presentation.
            let cell_bytes = u64::from(SCENE_COLUMNS)
                .checked_mul(u64::from(SCENE_ROWS))
                .and_then(|cells| cells.checked_mul(16))
                .expect("fixed desktop scene cell bytes fit");
            let required_frame_bytes = cell_bytes
                .checked_mul(3)
                .expect("fixed desktop scene renderer peak fits");
            assert!(MAX_ASCII_FRAME_BYTES >= required_frame_bytes);
        }

        #[test]
        fn topology_revision_reconciliation_and_sample_freshness_are_checked_independently() {
            assert!(!topology_revision_changed(Generation::from_value(7), 7));
            assert!(topology_revision_changed(Generation::from_value(7), 8));
            assert!(!topology_refresh_required(false, false));
            assert!(topology_refresh_required(false, true));
            assert!(topology_refresh_required(true, false));
            assert!(!pointer_sample_is_fresh(100, 2_101));
            assert!(pointer_sample_is_fresh(101, 2_101));
            assert!(!pointer_sample_is_fresh(3_000, 2_101));
        }

        #[test]
        fn approved_snapshots_preserve_ordered_button_edges() {
            let mut pointer = PointerInteraction::new();
            assert!(pointer.preview_position(
                1,
                MonitorId::new([1; 16]).unwrap(),
                PointerLocation::new(100, 200),
            ));
            assert!(pointer.observe_buttons(
                2,
                PointerButton::Left as u8,
                ascii_platform::Confidence::High,
                PointerInputSource::PreviewOnly,
            ));
            assert!(pointer.observe_buttons(
                3,
                0,
                ascii_platform::Confidence::High,
                PointerInputSource::PreviewOnly,
            ));
            let step = pointer.take_step();
            let mut button_events = [NormalizedButtonEvent::new(0, false); MAX_POINTER_TRANSITIONS];
            let count = fill_pointer_button_events(&step, &mut button_events);
            let snapshots = approved_pointer_snapshots(&step, &button_events[..count]);
            let events = snapshots.pointer_buttons().unwrap();
            assert_eq!(events.len(), 2);
            assert!(events[0].pressed());
            assert!(!events[1].pressed());
            assert_eq!(events[0].button(), events[1].button());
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
        fn editor_local_preview_input_reaches_the_desktop_scene_without_global_consent() {
            let budget = SceneResourceBudget::new(4_194_304);
            let parameters = SceneParameters::new(0xA51C_2026, 1.0, 128, 60, true).unwrap();
            let dimensions = SceneDimensions::new(64, 36).unwrap();
            let mut baseline = SceneRuntime::try_new(
                parameters,
                dimensions,
                ParticleFieldGenerator::default(),
                &budget,
            )
            .unwrap();
            let mut interactive = SceneRuntime::try_new(
                parameters,
                dimensions,
                ParticleFieldGenerator::default(),
                &budget,
            )
            .unwrap();
            let initial = baseline.frame().to_vec();
            let mut pointer = ascii_platform::PointerInteraction::new();
            assert!(pointer.preview_position(
                1,
                MonitorId::new([1; 16]).unwrap(),
                ascii_platform::PointerLocation::new(u16::MAX - 1, 1),
            ));
            let step = pointer.take_step();
            assert!(step.preview_only);
            let snapshots = approved_pointer_snapshots(&step, &[]);
            for _ in 0..240 {
                baseline
                    .advance(Duration::from_millis(17), &ApprovedSnapshots::empty())
                    .unwrap();
                interactive
                    .advance(Duration::from_millis(17), &snapshots)
                    .unwrap();
            }
            assert_ne!(interactive.frame(), initial);
            assert_ne!(interactive.frame(), baseline.frame());
        }

        #[test]
        fn cursor_halo_moves_and_clips_over_unchanged_scene() {
            let dimensions = SceneDimensions::new(24, 12).unwrap();
            let glyphs = SceneGlyphs {
                space: 0,
                dot: 1,
                plus: 2,
                star: 3,
            };
            // The underlying '+' makes this exercise color as well as glyph changes.
            let scene = ['+'; 24 * 12];
            let render = |halo| {
                styled_cells(&scene, 24, glyphs, halo)
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap()
            };
            let plain = render(None);
            let center = render(Some(CursorHalo::at(
                NormalizedPoint::new(32768, 32768),
                dimensions,
            )));
            assert_ne!(center[3 * 24 + 12], plain[3 * 24 + 12]);
            assert_eq!(center[3 * 24 + 12].glyph(), plain[3 * 24 + 12].glyph());
            assert_eq!(center[6 * 24 + 12], plain[6 * 24 + 12]);

            let corner = render(Some(CursorHalo::at(
                NormalizedPoint::new(u16::MAX, u16::MAX),
                dimensions,
            )));
            assert_eq!(corner[3 * 24 + 12], plain[3 * 24 + 12]);
            assert_ne!(corner[8 * 24 + 23], plain[8 * 24 + 23]);
            assert_eq!(
                corner[8 * 24],
                plain[8 * 24],
                "must not wrap across the desktop"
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
            registry
                .update_host_health(ascii_platform::HostHealth::Healthy)
                .unwrap();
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
            let capabilities = CapabilitySnapshot::unknown(host, HostRestrictions::empty());
            let mut snapshot = HostStateSnapshot::new(capabilities);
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
