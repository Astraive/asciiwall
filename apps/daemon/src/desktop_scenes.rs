// Responsive per-monitor scenes (MON-004). Each display gets its own grid, planned from its
// physical size, DPI and work area, and its own engine `LiveOutput`; no frame is shared or
// stretched across outputs. Generators borrow the presenter's immutable glyph table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SceneChoice {
    Particles,
    Matrix,
    Starfield,
    Wave,
    Noise,
    EventHorizon,
    /// An installed library scene package (INT-007): an index into [`library_scenes`].
    Library(u8),
}

/// Installed library scenes that passed every check at startup (receipt re-verification, the
/// shared scene validator, `stored: valid, activation: live` against this host's profile and
/// generator activation). Set once, before the controller publishes its packages.
static LIBRARY_SCAN: std::sync::OnceLock<super::library_scenes::LibraryScan> =
    std::sync::OnceLock::new();

/// The library scenes this run offers (empty until [`install_library_scan`]).
fn library_scenes() -> &'static [super::library_scenes::LibraryScene] {
    LIBRARY_SCAN.get().map_or(&[], |scan| scan.scenes.as_slice())
}

/// Offers the scan's scenes for this run; at most `u8::MAX` entries are kept. Only the first
/// call wins.
fn install_library_scan(mut scan: super::library_scenes::LibraryScan) {
    scan.scenes.truncate(usize::from(u8::MAX));
    let _ = LIBRARY_SCAN.set(scan);
}

/// One bounded line about installed packages that are not offered, or `None`.
fn library_notice() -> Option<String> {
    let skipped = &LIBRARY_SCAN.get()?.skipped;
    let (label, reason) = skipped.first()?;
    let more = skipped.len() - 1;
    Some(if more == 0 {
        format!("Library: {label} is not offered: {}.", reason.describe())
    } else {
        format!(
            "Library: {label} is not offered: {} ({more} more not offered).",
            reason.describe()
        )
    })
}

impl SceneChoice {
    /// What every display plays for this choice. A library entry plays its activated output
    /// node on the generator of its kind, with the document's own parameters and seed.
    fn source(self) -> ascii_scene::LiveSource<'static> {
        use ascii_scene::{LiveSceneKind, LiveSource};
        LiveSource::Builtin(match self {
            Self::Particles => LiveSceneKind::Particles,
            Self::Matrix => LiveSceneKind::Matrix,
            Self::Starfield => LiveSceneKind::Starfield,
            Self::Wave => LiveSceneKind::Waves,
            Self::Noise => LiveSceneKind::Noise,
            Self::EventHorizon => LiveSceneKind::EventHorizon,
            Self::Library(index) => {
                return library_scenes()
                    .get(usize::from(index))
                    .map_or(LiveSource::Builtin(LiveSceneKind::Particles), |scene| {
                        LiveSource::Package(&scene.node)
                    });
            }
        })
    }
}

/// Logical scene bytes per display. A re-layout builds the replacement while the current scene
/// is alive, so this admits two scenes at the largest profile's grid.
const OUTPUT_SCENE_BYTES: u64 = 64 * 1024 * 1024;

struct OutputSlot<'a> {
    display: ascii_core::MonitorIdentity,
    output: ascii_runtime::live_output::LiveOutput<'a>,
    budget: SceneResourceBudget,
    frame: Arc<AsciiFrame>,
}

/// The per-display scene set driven by the desktop loop.
struct DesktopOutputs<'a> {
    table: &'a GlyphTable,
    font: ascii_runtime::responsive::FontCell,
    profile: ascii_runtime::quality::QualityProfile,
    choice: SceneChoice,
    slots: Vec<OutputSlot<'a>>,
}

/// A pointer sample routed to one display, only ever built while the user's consent is on.
#[derive(Clone, Copy)]
struct RoutedPointer {
    monitor: MonitorId,
    position: Option<ascii_scene::NormalizedPoint>,
    buttons: [ascii_scene::NormalizedButtonEvent; ascii_platform::MAX_POINTER_TRANSITIONS],
    button_count: usize,
}

impl RoutedPointer {
    fn from_step(step: &ascii_platform::PointerStep) -> Option<Self> {
        let monitor = step.output?;
        let mut buttons = [ascii_scene::NormalizedButtonEvent::new(0, false);
            ascii_platform::MAX_POINTER_TRANSITIONS];
        let mut button_count = 0;
        for event in step.transitions[..step.transition_count].iter().flatten() {
            let pressed = match event.kind {
                ascii_platform::PointerEventKind::ButtonPressed => true,
                ascii_platform::PointerEventKind::ButtonReleased => false,
                _ => continue,
            };
            let Some(button) = event.button else { continue };
            let index = match button {
                ascii_platform::PointerButton::Left => 0,
                ascii_platform::PointerButton::Right => 1,
                ascii_platform::PointerButton::Middle => 2,
                ascii_platform::PointerButton::Auxiliary1 => 3,
                ascii_platform::PointerButton::Auxiliary2 => 4,
            };
            buttons[button_count] = ascii_scene::NormalizedButtonEvent::new(index, pressed);
            button_count += 1;
        }
        Some(Self {
            monitor,
            position: step
                .position
                .map(|point| ascii_scene::NormalizedPoint::new(point.x_q16(), point.y_q16())),
            buttons,
            button_count,
        })
    }

    fn snapshots(&self) -> ApprovedSnapshots<'_> {
        ApprovedSnapshots::filter(
            ascii_scene::SnapshotCapabilities::new(true, true, false, false),
            ascii_scene::SnapshotCandidates::new(
                self.position,
                (self.button_count > 0).then(|| &self.buttons[..self.button_count]),
                None,
                None,
            ),
        )
    }
}

impl<'a> DesktopOutputs<'a> {
    fn new(
        table: &'a GlyphTable,
        font: ascii_runtime::responsive::FontCell,
        profile: ascii_runtime::quality::QualityProfile,
        choice: SceneChoice,
    ) -> io::Result<Self> {
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(MAX_WINDOWS_HOST_DISPLAYS)
            .map_err(|_| io::Error::other("unable to reserve display outputs"))?;
        Ok(Self { table, font, profile, choice, slots })
    }

    #[cfg(test)]
    fn choice(&self) -> SceneChoice {
        self.choice
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether any display waits for its debounced re-layout.
    fn relayout_pending(&self) -> bool {
        self.slots.iter().any(|slot| slot.output.relayout_pending())
    }

    fn slot_for(&self, display: ascii_core::MonitorIdentity) -> Option<&OutputSlot<'a>> {
        self.slots.iter().find(|slot| slot.display == display)
    }

    /// The current frame for a display, or `None` until its output exists.
    fn frame_for(&self, display: ascii_core::MonitorIdentity) -> Option<&Arc<AsciiFrame>> {
        self.slot_for(display).map(|slot| &slot.frame)
    }

    #[cfg(test)]
    fn plan_for(
        &self,
        display: ascii_core::MonitorIdentity,
    ) -> Option<ascii_runtime::responsive::GridPlan> {
        self.slot_for(display).map(|slot| slot.output.plan())
    }

    /// Reconciles outputs with the current displays: new displays are planned and rendered
    /// immediately, removed displays release their scenes, and changed metrics are queued for a
    /// debounced re-layout. Returns true when the set or any frame changed.
    fn sync(
        &mut self,
        displays: &[(ascii_core::MonitorIdentity, ascii_runtime::responsive::OutputMetrics)],
        context: &FrameContext<'_>,
        frame_id: &mut u64,
        now_ms: u64,
    ) -> Result<bool, Box<dyn Error>> {
        let before = self.slots.len();
        self.slots
            .retain(|slot| displays.iter().any(|(display, _)| *display == slot.display));
        let mut changed = self.slots.len() != before;
        for &(display, metrics) in displays {
            if let Some(slot) = self.slots.iter_mut().find(|slot| slot.display == display) {
                if slot.output.metrics() != metrics {
                    slot.output.notify(
                        ascii_runtime::responsive::DisplayChanges::RESIZE
                            .union(ascii_runtime::responsive::DisplayChanges::DPI)
                            .union(ascii_runtime::responsive::DisplayChanges::WORK_AREA),
                        metrics,
                        now_ms,
                    );
                }
                continue;
            }
            if self.slots.len() == MAX_WINDOWS_HOST_DISPLAYS {
                return Err(io::Error::other("Windows display capacity exceeded").into());
            }
            let budget = SceneResourceBudget::new(OUTPUT_SCENE_BYTES);
            let output = ascii_runtime::live_output::LiveOutput::new(
                self.table,
                self.choice.source(),
                metrics,
                ascii_runtime::live_output::LiveOutputConfig::new(self.font, self.profile),
                &budget,
            )?;
            let id = next_id(frame_id)?;
            let frame = Arc::new(output.render(metadata(context, id, &output), &context.budget, context.cancellation)?);
            self.slots.push(OutputSlot { display, output, budget, frame });
            changed = true;
        }
        Ok(changed)
    }

    /// Applies settled re-layouts and renders their first frame at the new grid.
    fn poll_relayouts(
        &mut self,
        context: &FrameContext<'_>,
        frame_id: &mut u64,
        now_ms: u64,
    ) -> Result<bool, Box<dyn Error>> {
        let mut changed = false;
        for slot in &mut self.slots {
            if slot.output.poll_relayout(now_ms, &slot.budget)? {
                let id = next_id(frame_id)?;
                slot.frame = Arc::new(slot.output.render(
                    metadata(context, id, &slot.output),
                    &context.budget,
                    context.cancellation,
                )?);
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Advances every output; only the display under a consented pointer sees pointer data.
    fn advance(
        &mut self,
        elapsed: Duration,
        pointer: Option<&RoutedPointer>,
        context: &FrameContext<'_>,
        frame_id: &mut u64,
    ) -> Result<(bool, bool), Box<dyn Error>> {
        let mut stepped = false;
        let mut changed = false;
        for slot in &mut self.slots {
            let routed = pointer.filter(|pointer| pointer.monitor == slot.display.id());
            let report = match routed {
                Some(pointer) => slot.output.advance(elapsed, &pointer.snapshots())?,
                None => slot.output.advance(elapsed, &ApprovedSnapshots::empty())?,
            };
            stepped |= report.simulation_steps() > 0;
            if !report.output_refreshed() {
                continue;
            }
            let started = Instant::now();
            let id = next_id(frame_id)?;
            let candidate = slot.output.render(metadata(context, id, &slot.output), &context.budget, context.cancellation)?;
            let cost = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            if slot.output.observe_frame_time(cost, &slot.budget)? {
                // The tier changed: the grid was re-planned, so render at the new grid now.
                let id = next_id(frame_id)?;
                slot.frame = Arc::new(slot.output.render(metadata(context, id, &slot.output), &context.budget, context.cancellation)?);
                changed = true;
            } else if candidate.cells() != slot.frame.cells() {
                slot.frame = Arc::new(candidate);
                changed = true;
            }
        }
        Ok((stepped, changed))
    }

    /// Switches every display. On failure the previous scenes stay current.
    fn switch(
        &mut self,
        choice: SceneChoice,
        context: &FrameContext<'_>,
        frame_id: &mut u64,
    ) -> Result<(), Box<dyn Error>> {
        let previous = self.choice;
        for index in 0..self.slots.len() {
            let slot = &mut self.slots[index];
            if let Err(error) = slot.output.switch_scene(choice.source(), &slot.budget) {
                for slot in &mut self.slots[..index] {
                    let _ = slot.output.switch_scene(previous.source(), &slot.budget);
                }
                return Err(error.into());
            }
        }
        self.choice = choice;
        for slot in &mut self.slots {
            let id = next_id(frame_id)?;
            slot.frame = Arc::new(slot.output.render(metadata(context, id, &slot.output), &context.budget, context.cancellation)?);
        }
        Ok(())
    }
}

fn next_id(frame_id: &mut u64) -> Result<u64, ascii_core::Error> {
    *frame_id = frame_id.checked_add(1).ok_or(ascii_core::Error::SizeOverflow)?;
    Ok(*frame_id)
}

fn metadata(
    context: &FrameContext<'_>,
    frame_id: u64,
    output: &ascii_runtime::live_output::LiveOutput<'_>,
) -> FrameMetadata {
    let hz = u64::from(SceneParameters::DEFAULT.simulation_hz());
    let pts = output.scene().simulation_step_count().saturating_mul(1_000_000) / hz;
    FrameMetadata::new(
        GlyphTableId::new(*context.glyph_table.fingerprint()),
        frame_id,
        1,
        i64::try_from(pts).unwrap_or(i64::MAX),
        1_000_000 / hz,
    )
}

/// A one-cell blank frame shown while the hidden surfaces are created, before any display has a
/// planned grid.
fn blank_frame(context: &FrameContext<'_>) -> Result<Arc<AsciiFrame>, Box<dyn Error>> {
    let space = context
        .glyph_table
        .glyphs()
        .iter()
        .position(|glyph| glyph.character() == ' ')
        .and_then(|position| u32::try_from(position).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "glyph table has no space"))?;
    let metadata = FrameMetadata::new(GlyphTableId::new(*context.glyph_table.fingerprint()), 0, 1, 0, 16_666);
    Ok(Arc::new(AsciiFrame::try_new(
        ascii_core::GridSize::new(1, 1),
        metadata,
        vec![AsciiCell::new(space, [0, 0, 0, 255], [0, 0, 0, 255])],
        u32::try_from(context.glyph_table.glyphs().len()).map_err(|_| ascii_core::Error::SizeOverflow)?,
        &context.budget,
        context.cancellation,
    )?))
}
