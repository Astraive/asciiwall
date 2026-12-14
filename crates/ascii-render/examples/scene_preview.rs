//! Renders any validated package scene graph through the shared draft-v1 executor (FX-001).
//!
//! The scene document passes the shared validator and graph checks, compiles into a bounded
//! [`ascii_scene::SceneProgram`] and runs on [`ascii_scene::SceneExecutor`] with the bundled
//! first-party generator sources ([`ascii_scene::BundledSources`]): the same path a host uses to
//! play a library scene. Nothing here is a second renderer or a per-scene special case, so a
//! community recipe's static preview shows exactly what the engine executes.
//!
//! Timeline: generators advance an exact number of fixed 60 Hz simulation steps. The run
//! catches up in bounded jumps of at most [`ascii_scene::MAX_SOURCE_CATCH_UP_STEPS`], then plays
//! the final `--warmup` seconds at the `--fps` presentation cadence so trail and reaction state
//! is the state a viewer would see at `--step`. Reaction nodes get no feed unless `--pointer` or
//! `--click` supply one (optional feeds are off for previews), so they pass their input through.
//!
//! The grid fills a viewport of exactly its native cell size (8 x 16 pixels per cell), so every
//! generator uses its hosted, aspect-correct layout exactly as on a desktop of that size.
//!
//! Transparent cells are flattened over the opaque `--background` (the wallpaper backdrop) before
//! rasterizing, because a PNG preview has no desktop behind it. The glyph table is the
//! source-generated v2 cell font (`support/cell_font.rs`), 8 x 16 pixel cells, unless `--font`
//! names a local TrueType file; shipped previews must use the source-generated font.
//!
//! ```text
//! cargo run --release -p ascii-render --example scene_preview -- --out <dir> --scene <scene.json>
//!     [--layout wide|portrait|<columns>x<rows>] [--step <n>] [--fps <n>] [--warmup <seconds>]
//!     [--background #rrggbb] [--pointer <x>,<y>] [--click <step>:<x>,<y>]... [--name <stem>]
//!     [--font <file.ttf>]
//! ```
//!
//! Every written file is printed as `<sha256>  <name>  <bytes> bytes`, followed by one
//! `frame <fnv64> cells=<n> nonblank=<n>` line describing the executed character frame.

#[allow(dead_code)]
#[path = "support/cell_font.rs"]
mod cell_font;

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, FrameMetadata, GlyphTableId, GridSize,
};
use ascii_render::{ExportTarget, export, rasterize_static};
use ascii_scene::{
    BundledSources, CacheContext, CharFrame, ClickEvent, ClickFeed, ExecutionContext,
    MAX_SOURCE_CATCH_UP_STEPS, NormalizedPoint, PointerFeedSample, ReactionFeeds, SceneExecutor,
    SceneResourceBudget, SceneViewport, compile_scene,
};
use sha2::{Digest, Sha256};

/// Layout name, grid columns and rows (8 x 16 pixel cells): 1600 x 896 and 544 x 1920 pixels.
const LAYOUTS: [(&str, u32, u32); 2] = [("wide", 200, 56), ("portrait", 68, 120)];
/// Fixed simulation rate of the bundled generator sources.
const SIMULATION_HZ: u64 = 60;
/// Largest grid the example accepts in either dimension.
const MAX_DIMENSION: u32 = 1024;

struct Options {
    out: PathBuf,
    scene: PathBuf,
    layout: String,
    step: u64,
    fps: u64,
    warmup_seconds: u64,
    background: [u8; 3],
    pointer: Option<(f64, f64)>,
    clicks: Vec<(u64, f64, f64)>,
    name: Option<String>,
    font: Option<PathBuf>,
}

fn parse() -> Result<Options, Box<dyn Error>> {
    let mut options = Options {
        out: PathBuf::new(),
        scene: PathBuf::new(),
        layout: "wide".into(),
        step: 600,
        fps: 30,
        warmup_seconds: 2,
        background: [0, 0, 0],
        pointer: None,
        clicks: Vec::new(),
        name: None,
        font: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--out" => options.out = PathBuf::from(value()?),
            "--scene" => options.scene = PathBuf::from(value()?),
            "--layout" => options.layout = value()?,
            "--step" => options.step = value()?.parse()?,
            "--fps" => options.fps = value()?.parse()?,
            "--warmup" => options.warmup_seconds = value()?.parse()?,
            "--background" => options.background = parse_rgb(&value()?)?,
            "--pointer" => options.pointer = Some(parse_point(&value()?)?),
            "--click" => {
                let text = value()?;
                let (step, point) = text.split_once(':').ok_or("--click is <step>:<x>,<y>")?;
                let (x, y) = parse_point(point)?;
                options.clicks.push((step.parse()?, x, y));
            }
            "--name" => options.name = Some(value()?),
            "--font" => options.font = Some(PathBuf::from(value()?)),
            _ => return Err(format!("unknown argument {flag}").into()),
        }
    }
    if options.out.as_os_str().is_empty() || options.scene.as_os_str().is_empty() {
        return Err("--out <dir> and --scene <scene.json> are required".into());
    }
    if !(1..=60).contains(&options.fps) {
        return Err("--fps must be within 1..=60".into());
    }
    if options.warmup_seconds > 10 {
        return Err("--warmup must be at most 10 seconds".into());
    }
    if options.step > 60 * 60 * SIMULATION_HZ {
        return Err("--step must be at most one hour of simulation".into());
    }
    options.clicks.sort_by_key(|click| click.0);
    Ok(options)
}

fn parse_rgb(text: &str) -> Result<[u8; 3], Box<dyn Error>> {
    let digits = text.strip_prefix('#').ok_or("--background is #rrggbb")?;
    if digits.len() != 6 || !digits.is_ascii() {
        return Err("--background is #rrggbb".into());
    }
    let channel = |index: usize| u8::from_str_radix(&digits[index..index + 2], 16);
    Ok([channel(0)?, channel(2)?, channel(4)?])
}

fn parse_point(text: &str) -> Result<(f64, f64), Box<dyn Error>> {
    let (x, y) = text.split_once(',').ok_or("a point is <x>,<y>")?;
    let (x, y): (f64, f64) = (x.parse()?, y.parse()?);
    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return Err("point coordinates are normalized to 0..=1".into());
    }
    Ok((x, y))
}

fn normalized((x, y): (f64, f64)) -> NormalizedPoint {
    // In range by `parse_point`, so the products fit u16.
    NormalizedPoint::new((x * 65_535.0).round() as u16, (y * 65_535.0).round() as u16)
}

fn glyph_table(font: Option<&Path>) -> Result<GlyphTable, Box<dyn Error>> {
    let bytes = match font {
        Some(path) => fs::read(path)?,
        None => cell_font::cell_font_v2(),
    };
    let repertoire = GlyphRepertoire::new(cell_font::CELL_FONT_V2_CHARACTERS)?;
    // 13 px em: the 600-unit advance is 7.8 px inside an 8 x 16 cell with the baseline at 12 px.
    let geometry = GlyphConfig::new(13.0, 8, 16, 12)?;
    Ok(build_glyph_table(
        &bytes,
        &repertoire,
        &geometry,
        &Budget::new(16 << 20, 16 << 20, 16 << 20),
        &CancellationToken::new(),
    )?)
}

fn layout(text: &str) -> Result<(String, u32, u32), Box<dyn Error>> {
    if let Some((name, columns, rows)) = LAYOUTS.iter().find(|(name, _, _)| *name == text) {
        return Ok(((*name).to_owned(), *columns, *rows));
    }
    let (columns, rows) = text
        .split_once('x')
        .ok_or("--layout is wide, portrait or <columns>x<rows>")?;
    let (columns, rows): (u32, u32) = (columns.parse()?, rows.parse()?);
    if !(1..=MAX_DIMENSION).contains(&columns) || !(1..=MAX_DIMENSION).contains(&rows) {
        return Err(format!("grid dimensions must be within 1..={MAX_DIMENSION}").into());
    }
    Ok((format!("{columns}x{rows}"), columns, rows))
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    fs::write(path, bytes)?;
    println!(
        "{}  {}  {} bytes",
        sha256(bytes),
        path.file_name().unwrap_or_default().to_string_lossy(),
        bytes.len()
    );
    Ok(())
}

/// The millisecond at which the bundled sources reach exactly `step` fixed steps.
fn step_millis(step: u64) -> u64 {
    (step * 1_000).div_ceil(SIMULATION_HZ)
}

/// Execution times: bounded catch-up jumps, then the presentation cadence over the warm-up.
fn timeline(step: u64, fps: u64, warmup_seconds: u64) -> Vec<u64> {
    let warmup_start = step.saturating_sub(warmup_seconds * SIMULATION_HZ);
    let mut steps = vec![0];
    let mut at = 0;
    while at < warmup_start {
        at = (at + MAX_SOURCE_CATCH_UP_STEPS).min(warmup_start);
        steps.push(at);
    }
    let frame_steps = (SIMULATION_HZ / fps).max(1);
    while at < step {
        at = (at + frame_steps).min(step);
        steps.push(at);
    }
    steps.dedup();
    steps
}

/// Source-over `color` onto the opaque backdrop.
fn over(color: [u8; 4], backdrop: [u8; 3]) -> [u8; 3] {
    let alpha = u32::from(color[3]);
    let mix = |top: u8, bottom: u8| {
        ((u32::from(top) * alpha + u32::from(bottom) * (255 - alpha) + 127) / 255) as u8
    };
    [
        mix(color[0], backdrop[0]),
        mix(color[1], backdrop[1]),
        mix(color[2], backdrop[2]),
    ]
}

/// Binds the executed character frame to `table`, flattening translucency over `background`.
fn ascii_frame(
    frame: &CharFrame,
    table: &GlyphTable,
    background: [u8; 3],
    metadata: FrameMetadata,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<AsciiFrame, Box<dyn Error>> {
    let index: BTreeMap<char, u32> = table
        .glyphs()
        .iter()
        .enumerate()
        .map(|(position, glyph)| Ok((glyph.character(), u32::try_from(position)?)))
        .collect::<Result<_, std::num::TryFromIntError>>()?;
    let space = *index.get(&' ').ok_or("the glyph table has no space")?;
    let mut cells = Vec::with_capacity(frame.cells().len());
    for cell in frame.cells() {
        let bg = over(cell.bg, background);
        let glyph = *index
            .get(&cell.ch)
            .ok_or_else(|| format!("glyph {:?} is outside the preview table", cell.ch))?;
        let (glyph, fg) = if cell.fg[3] == 0 {
            (space, bg)
        } else {
            (glyph, over(cell.fg, bg))
        };
        cells.push(AsciiCell::new(
            glyph,
            [fg[0], fg[1], fg[2], 255],
            [bg[0], bg[1], bg[2], 255],
        ));
    }
    Ok(AsciiFrame::try_new(
        frame.grid(),
        metadata,
        cells,
        u32::try_from(table.glyphs().len())?,
        budget,
        cancellation,
    )?)
}

fn fnv64(frame: &CharFrame) -> u64 {
    frame.content_hash()
}

fn main() -> Result<(), Box<dyn Error>> {
    let options = parse()?;
    fs::create_dir_all(&options.out)?;
    let (layout_name, columns, rows) = layout(&options.layout)?;
    let bytes = fs::read(&options.scene)?;
    let scene = ascii_package::validate_scene(&bytes)?;
    ascii_package::validate_graph(&scene).map_err(|error| error.to_string())?;
    let table = glyph_table(options.font.as_deref())?;
    println!("glyph-table {}", sha256(table.fingerprint()));

    let budget = Budget::new(256 << 20, 256 << 20, 1 << 32);
    let cancellation = CancellationToken::new();
    let program = compile_scene(scene.clone(), &budget)?;
    let order = program.order().join(",");
    let mut executor = SceneExecutor::new(program);
    let mut sources =
        BundledSources::generators_only(&scene, &table, SceneResourceBudget::default())?;
    // The grid fills a viewport of exactly its native cell size, like a still export: generators
    // use their hosted, aspect-correct layout (MON-004) rather than legacy cell space.
    let viewport = SceneViewport::new(columns * table.cell_width(), rows * table.cell_height())
        .ok_or("the preview viewport is out of range")?;
    sources.set_viewport(Some(viewport));
    let grid = GridSize::new(columns, rows);
    let mut font_fingerprint = [0_u8; 8];
    font_fingerprint.copy_from_slice(&table.fingerprint()[..8]);
    let cache = CacheContext {
        grid,
        source_generation: 0,
        font_fingerprint: u64::from_le_bytes(font_fingerprint),
        timeline_epoch: 0,
    };

    let started = std::time::Instant::now();
    let mut frame = None;
    let mut pending_clicks = options.clicks.iter().peekable();
    let mut previous_step = None;
    for at in timeline(options.step, options.fps, options.warmup_seconds) {
        let mut events = Vec::new();
        while let Some((_, x, y)) = pending_clicks.next_if(|click| click.0 <= at) {
            events.push(ClickEvent {
                position: Some(normalized((*x, *y))),
                qualified: true,
                wheel: false,
            });
        }
        let feeds = ReactionFeeds {
            pointer: options.pointer.map(|point| PointerFeedSample {
                position: Some(normalized(point)),
                reset: previous_step.is_none(),
            }),
            clicks: (!options.clicks.is_empty()).then_some(ClickFeed { events: &events }),
            ..ReactionFeeds::NONE
        };
        let context = ExecutionContext {
            cache,
            time_millis: step_millis(at),
            budget: &budget,
            cancellation: &cancellation,
        };
        frame = Some(executor.execute_with_feeds(&context, &feeds, &mut sources)?);
        previous_step = Some(at);
    }
    let frame = frame.ok_or("the timeline executed no frame")?;
    eprintln!(
        "{layout_name} {columns}x{rows} step {}: executed {order} in {:.1} ms",
        options.step,
        started.elapsed().as_secs_f64() * 1_000.0
    );

    let metadata = FrameMetadata::new(
        GlyphTableId::new(*table.fingerprint()),
        options.step,
        1,
        i64::try_from(options.step * 1_000_000 / SIMULATION_HZ)?,
        1_000_000 / options.fps,
    );
    let ascii = ascii_frame(
        &frame,
        &table,
        options.background,
        metadata,
        &budget,
        &cancellation,
    )?;
    let stem = options.name.clone().unwrap_or_else(|| {
        let scene_stem = options
            .scene
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("scene");
        format!("{scene_stem}-{layout_name}")
    });
    let text = export(&ascii, &table, ExportTarget::Text, &budget, &cancellation)?;
    write(&options.out.join(format!("{stem}.txt")), text.bytes())?;
    let raster = rasterize_static(&ascii, &table, &budget, &cancellation)?;
    let mut png = Vec::new();
    raster.write_png(&mut png, &cancellation)?;
    write(&options.out.join(format!("{stem}.png")), &png)?;
    let nonblank = frame
        .cells()
        .iter()
        .filter(|cell| cell.ch != ' ' && cell.fg[3] != 0)
        .count();
    println!(
        "frame {:016x} cells={} nonblank={nonblank}",
        fnv64(&frame),
        frame.cells().len()
    );
    Ok(())
}
