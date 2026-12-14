// The desktop owns one shared scene. Generators borrow the presenter's immutable glyph table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SceneChoice {
    Particles,
    Matrix,
    Starfield,
    Wave,
    Noise,
    EventHorizon,
}

enum DesktopScene<'a> {
    Particles(SceneRuntime<ParticleFieldGenerator<'static>>),
    Matrix(SceneRuntime<ascii_scene::MatrixRainGenerator<'a>>),
    Starfield(SceneRuntime<ascii_scene::StarfieldGenerator<'a>>),
    Wave(SceneRuntime<ascii_scene::WaveFieldGenerator<'a>>),
    Noise(SceneRuntime<ascii_scene::NoiseFieldGenerator<'a>>),
    // Boxed: the generator keeps its colour, tone and glyph tables inline.
    EventHorizon(Box<SceneRuntime<ascii_scene::EventHorizonV2Generator<'a>>>),
}

impl<'a> DesktopScene<'a> {
    fn new(
        choice: SceneChoice,
        table: &'a GlyphTable,
        dimensions: SceneDimensions,
        budget: &SceneResourceBudget,
    ) -> Result<Self, ascii_core::Error> {
        let parameters = SceneParameters::DEFAULT;
        Ok(match choice {
            SceneChoice::Particles => Self::Particles(SceneRuntime::try_new(
                parameters, dimensions, ParticleFieldGenerator::default(), budget,
            )?),
            SceneChoice::Matrix => Self::Matrix(SceneRuntime::try_new(
                parameters, dimensions,
                ascii_scene::MatrixRainGenerator::new(
                    "desktop.matrix",
                    ascii_scene::MatrixRainConfig::new(1.0, 10.0, 20, 0x00ff_66ff)?,
                    table,
                ),
                budget,
            )?),
            SceneChoice::Starfield => Self::Starfield(SceneRuntime::try_new(
                parameters, dimensions,
                ascii_scene::StarfieldGenerator::new("desktop.starfield", ascii_scene::StarfieldConfig::ambient(), table),
                budget,
            )?),
            SceneChoice::Wave => Self::Wave(SceneRuntime::try_new(
                parameters, dimensions,
                ascii_scene::WaveFieldGenerator::new(
                    table, ascii_scene::WaveFieldConfig::new(10.0, 2.0, 0.5, 0x66cc_ffff)?,
                ),
                budget,
            )?),
            SceneChoice::Noise => Self::Noise(SceneRuntime::try_new(
                parameters, dimensions,
                ascii_scene::NoiseFieldGenerator::new(table, ascii_scene::NoiseFieldConfig::cloud()),
                budget,
            )?),
            // Ray-traced black hole (SCN-013): the default preset, prepared once per grid.
            SceneChoice::EventHorizon => Self::EventHorizon(Box::new(SceneRuntime::try_new(
                parameters, dimensions,
                ascii_scene::EventHorizonV2Generator::new(table, ascii_scene::EventHorizonV2Config::default_preset())
                    .with_node_id("desktop.event-horizon"),
                budget,
            )?)),
        })
    }

    fn dimensions(&self) -> SceneDimensions {
        match self {
            Self::Particles(scene) => scene.dimensions(),
            Self::Matrix(scene) => scene.dimensions(),
            Self::Starfield(scene) => scene.dimensions(),
            Self::Wave(scene) => scene.dimensions(),
            Self::Noise(scene) => scene.dimensions(),
            Self::EventHorizon(scene) => scene.dimensions(),
        }
    }

    fn simulation_step_count(&self) -> u64 {
        match self {
            Self::Particles(scene) => scene.simulation_step_count(),
            Self::Matrix(scene) => scene.simulation_step_count(),
            Self::Starfield(scene) => scene.simulation_step_count(),
            Self::Wave(scene) => scene.simulation_step_count(),
            Self::Noise(scene) => scene.simulation_step_count(),
            Self::EventHorizon(scene) => scene.simulation_step_count(),
        }
    }

    fn advance(&mut self, elapsed: Duration) -> Result<ascii_scene::AdvanceReport, ascii_core::Error> {
        let snapshots = ApprovedSnapshots::empty();
        match self {
            Self::Particles(scene) => scene.advance(elapsed, &snapshots),
            Self::Matrix(scene) => scene.advance(elapsed, &snapshots),
            Self::Starfield(scene) => scene.advance(elapsed, &snapshots),
            Self::Wave(scene) => scene.advance(elapsed, &snapshots),
            Self::Noise(scene) => scene.advance(elapsed, &snapshots),
            Self::EventHorizon(scene) => scene.advance(elapsed, &snapshots),
        }
    }

    fn render(&self, context: &FrameContext<'_>, frame_id: u64) -> Result<Arc<AsciiFrame>, Box<dyn Error>> {
        if let Self::Particles(scene) = self {
            return build_ascii_frame(scene.frame(), scene.dimensions(), None, context, frame_id, scene.simulation_step_count());
        }
        let hz = u64::from(SceneParameters::DEFAULT.simulation_hz());
        let pts = self.simulation_step_count().checked_mul(1_000_000)
            .and_then(|value| value.checked_div(hz))
            .and_then(|value| i64::try_from(value).ok())
            .ok_or(ascii_core::Error::SizeOverflow)?;
        let metadata = FrameMetadata::new(
            GlyphTableId::new(*context.glyph_table.fingerprint()), frame_id, 1, pts, 1_000_000 / hz,
        );
        let frame = match self {
            Self::Matrix(scene) => scene.render_ascii_frame(metadata, &context.budget, context.cancellation)?,
            Self::Starfield(scene) => scene.render_ascii_frame(metadata, &context.budget, context.cancellation)?,
            Self::Wave(scene) => scene.render_ascii_frame(metadata, &context.budget, context.cancellation)?,
            Self::Noise(scene) => scene.render_ascii_frame(metadata, &context.budget, context.cancellation)?,
            Self::EventHorizon(scene) => scene.render_ascii_frame(metadata, &context.budget, context.cancellation)?,
            Self::Particles(_) => unreachable!(),
        };
        Ok(Arc::new(frame))
    }
}

// Keep the previous runtime and frame alive until the native presenter accepts the replacement.
fn switch_scene<'a>(
    choice: SceneChoice,
    scene: &mut DesktopScene<'a>,
    context: &FrameContext<'a>,
    budget: &SceneResourceBudget,
    current_frame: &mut Arc<AsciiFrame>,
    next_frame_id: &mut u64,
    present: impl FnOnce(&Arc<AsciiFrame>) -> Result<bool, Box<dyn Error>>,
) -> Result<bool, Box<dyn Error>> {
    let id = next_frame_id.checked_add(1).ok_or(ascii_core::Error::SizeOverflow)?;
    let replacement = DesktopScene::new(choice, context.glyph_table, scene.dimensions(), budget)?;
    let frame = replacement.render(context, id)?;
    if !present(&frame)? {
        return Ok(false);
    }
    *scene = replacement;
    *current_frame = frame;
    *next_frame_id = id;
    Ok(true)
}

// A complete lease-local frame preserves the chosen scene's colors outside the halo.
fn build_halo_frame(
    base: &AsciiFrame,
    halo: CursorHalo,
    context: &FrameContext<'_>,
    frame_id: u64,
) -> Result<Arc<AsciiFrame>, Box<dyn Error>> {
    ascii_core::validate_grid_budget(base.size(), &context.budget, context.cancellation)?;
    let mut cells = Vec::new();
    cells.try_reserve_exact(base.cells().len()).map_err(|_| ascii_core::Error::AllocationFailed)?;
    let columns = base.size().columns() as usize;
    let accent = AsciiCell::new(context.glyphs.plus, [80, 255, 229, 255], [0, 50, 59, 255]);
    for (index, &cell) in base.cells().iter().enumerate() {
        if index % 256 == 0 && context.cancellation.is_cancelled() {
            return Err(ascii_core::Error::Cancelled.into());
        }
        cells.push(if halo.covers(index % columns, index / columns) { accent } else { cell });
    }
    let metadata = FrameMetadata::new(base.glyph_table_id(), frame_id, base.generation(), base.pts_us(), base.duration_us());
    Ok(Arc::new(AsciiFrame::try_new(
        base.size(), metadata, cells,
        u32::try_from(context.glyph_table.glyphs().len()).map_err(|_| ascii_core::Error::SizeOverflow)?,
        &context.budget, context.cancellation,
    )?))
}
