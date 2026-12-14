//! Renders every live scene through the live wallpaper path at chosen outputs (MON-004).
//!
//! For each output it plans the responsive grid (`ascii_runtime::responsive`), prepares the
//! scene through `ascii_runtime::live_output::LiveOutput`, advances it in real 60 Hz steps and
//! stretches the coloured frame over the output exactly like the wallpaper presenter
//! (`rasterize_viewport`). `--legacy` instead reproduces the pre-MON-004 desktop path (a fixed
//! 120x68 grid with the ` .+*` repertoire stretched over the output) for before/after review.
//! `--package-scene <scene.json>` (repeatable) also renders a package scene document: its output
//! node is activated through the shared validator and played as a `LiveSource::Package`, the
//! path the desktop uses for installed library scenes (INT-007). `--scenes none` skips the
//! built-in scenes.
//!
//! ```text
//! cargo run --release -p ascii-render --example live_scene_gallery -- --out <dir>
//!     [--font <file.ttf>] [--outputs 1920x1080@100,3440x1440@100,1080x1920@100]
//!     [--scenes all|none|event-horizon,matrix,...] [--seconds 6] [--pointer 0.62,0.4]
//!     [--profile performance|balanced|quiet|battery] [--legacy]
//!     [--package-scene <scene.json>]...
//! ```

// The gallery uses only the v2 font; the v1 helpers serve the other examples.
#[allow(dead_code)]
#[path = "support/cell_font.rs"]
mod cell_font;

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use ascii_convert::{
    GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table, measure_cell_width,
};
use ascii_core::{Budget, CancellationToken, FrameMetadata, GlyphTableId};
use ascii_render::rasterize_viewport;
use ascii_runtime::live_output::{LiveOutput, LiveOutputConfig};
use ascii_runtime::quality::QualityProfile;
use ascii_runtime::responsive::{FontCell, OutputMetrics};
use ascii_scene::{
    ActivatedNode, ApprovedSnapshots, LIVE_REPERTOIRE, LiveScene, LiveSceneKind, LiveSource,
    NormalizedButtonEvent, NormalizedPoint, SceneDimensions, SceneParameters, SceneResourceBudget,
    SnapshotCandidates, SnapshotCapabilities,
};

struct Options {
    out: PathBuf,
    font: Option<PathBuf>,
    outputs: Vec<(u32, u32, u16)>,
    scenes: Vec<LiveSceneKind>,
    seconds: f64,
    pointer: Option<(f64, f64)>,
    profile: QualityProfile,
    legacy: bool,
    /// `(file stem, activated output node)` of each `--package-scene`.
    packages: Vec<(String, ActivatedNode)>,
}

fn parse() -> Result<Options, Box<dyn Error>> {
    let mut options = Options {
        out: PathBuf::from("live-gallery"),
        font: None,
        outputs: vec![(1920, 1080, 100), (3440, 1440, 100), (1080, 1920, 100)],
        scenes: LiveSceneKind::ALL.to_vec(),
        seconds: 6.0,
        pointer: None,
        profile: QualityProfile::Performance,
        legacy: false,
        packages: Vec::new(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "--legacy" {
            options.legacy = true;
            continue;
        }
        let value = args.next().ok_or("missing flag value")?;
        match flag.as_str() {
            "--out" => options.out = PathBuf::from(value),
            "--font" => options.font = Some(PathBuf::from(value)),
            "--seconds" => options.seconds = value.parse()?,
            "--outputs" => {
                options.outputs = value
                    .split(',')
                    .map(|item| -> Result<(u32, u32, u16), Box<dyn Error>> {
                        let (size, scale) = item.split_once('@').unwrap_or((item, "100"));
                        let (width, height) = size.split_once('x').ok_or("bad output")?;
                        Ok((width.parse()?, height.parse()?, scale.parse()?))
                    })
                    .collect::<Result<_, _>>()?;
            }
            "--scenes" if value == "none" => options.scenes.clear(),
            "--package-scene" => {
                let path = PathBuf::from(value);
                let bytes = fs::read(&path)?;
                let scene = ascii_package::validate_scene(&bytes)?;
                let node = ascii_scene::activate_from_scene(&scene, &scene.output)?;
                let stem = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("scene")
                    .to_owned();
                options.packages.push((stem, node));
            }
            "--scenes" => {
                if value != "all" {
                    options.scenes = value
                        .split(',')
                        .map(|key| {
                            LiveSceneKind::ALL
                                .into_iter()
                                .find(|kind| kind.key() == key)
                                .ok_or("unknown scene")
                        })
                        .collect::<Result<_, _>>()?;
                }
            }
            "--pointer" => {
                let (x, y) = value.split_once(',').ok_or("pointer is x,y")?;
                options.pointer = Some((x.parse()?, y.parse()?));
            }
            "--profile" => {
                options.profile = match value.as_str() {
                    "performance" => QualityProfile::Performance,
                    "balanced" => QualityProfile::Balanced,
                    "quiet" => QualityProfile::Quiet,
                    "battery" => QualityProfile::Battery,
                    _ => return Err("unknown profile".into()),
                }
            }
            other => return Err(format!("unknown flag {other}").into()),
        }
    }
    Ok(options)
}

fn big_budget() -> Budget {
    Budget::new(256 << 20, 512 << 20, 1 << 34)
}

/// The live glyph table at `scale_percent`, like the desktop: 16 px line at 100%.
fn live_table(
    font: &[u8],
    characters: &str,
    scale_percent: u16,
) -> Result<GlyphTable, Box<dyn Error>> {
    let scale = f32::from(scale_percent) / 100.0;
    let repertoire = GlyphRepertoire::new(characters)?;
    let raster = 16.0 * scale;
    let width = measure_cell_width(
        font,
        &repertoire,
        raster,
        &big_budget(),
        &CancellationToken::new(),
    )?;
    let height = (16.0 * scale).round() as u32;
    let baseline = (13.0 * scale).round() as u32;
    let config = GlyphConfig::new(raster, width, height, baseline)?;
    Ok(build_glyph_table(
        font,
        &repertoire,
        &config,
        &big_budget(),
        &CancellationToken::new(),
    )?)
}

fn snapshots<'a>(
    pointer: Option<(f64, f64)>,
    buttons: Option<&'a [NormalizedButtonEvent]>,
) -> ApprovedSnapshots<'a> {
    let Some((x, y)) = pointer else {
        return ApprovedSnapshots::empty();
    };
    let point = NormalizedPoint::new((x * 65_535.0) as u16, (y * 65_535.0) as u16);
    ApprovedSnapshots::filter(
        SnapshotCapabilities::new(true, true, false, false),
        SnapshotCandidates::new(Some(point), buttons, None, None),
    )
}

fn main() -> Result<(), Box<dyn Error>> {
    let options = parse()?;
    fs::create_dir_all(&options.out)?;
    let windows_font =
        std::env::var_os("WINDIR").map(|dir| PathBuf::from(dir).join("Fonts").join("consola.ttf"));
    let font_path = options
        .font
        .clone()
        .or(windows_font.filter(|path| path.exists()));
    let (font, characters): (Vec<u8>, &str) = match &font_path {
        Some(path) => (fs::read(path)?, LIVE_REPERTOIRE),
        None => (
            cell_font::cell_font_v2(),
            cell_font::CELL_FONT_V2_CHARACTERS,
        ),
    };
    let characters = if options.legacy { " .+*" } else { characters };
    let base = live_table(&font, characters, 100)?;
    let font_cell = FontCell::new(base.cell_width(), base.cell_height());
    let cancellation = CancellationToken::new();
    let steps = (options.seconds * 60.0).round() as u64;
    for &(width, height, scale) in &options.outputs {
        let table = if options.legacy {
            live_table(&font, characters, 100)?
        } else {
            live_table(&font, characters, scale)?
        };
        let metadata =
            FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), steps, 1, 0, 16_666);
        let sources: Vec<(String, LiveSource<'_>)> = options
            .scenes
            .iter()
            .map(|&kind| (kind.key().to_owned(), LiveSource::Builtin(kind)))
            .chain(
                options
                    .packages
                    .iter()
                    .filter(|_| !options.legacy)
                    .map(|(stem, node)| (format!("package-{stem}"), LiveSource::Package(node))),
            )
            .collect();
        for (key, source) in &sources {
            let (key, source) = (key.as_str(), *source);
            let kind = source.kind();
            let started = std::time::Instant::now();
            let budget = SceneResourceBudget::new(64 << 20);
            let press = [NormalizedButtonEvent::new(0, true)];
            let (frame, grid) = if options.legacy {
                // Pre-MON-004 desktop: one fixed grid, no viewport, stretched over the output.
                let dimensions = SceneDimensions::new(120, 68)?;
                let mut scene =
                    LiveScene::new(kind, &table, dimensions, SceneParameters::DEFAULT, &budget)?;
                for _ in 0..steps {
                    scene.advance(Duration::from_micros(16_667), &ApprovedSnapshots::empty())?;
                }
                (
                    scene.render_ascii_frame(metadata, &big_budget(), &cancellation)?,
                    (120, 68),
                )
            } else {
                let metrics = OutputMetrics::new(width, height, scale);
                let mut output = LiveOutput::new(
                    &table,
                    source,
                    metrics,
                    LiveOutputConfig::new(font_cell, options.profile),
                    &budget,
                )?;
                for step in 0..steps {
                    // One click a second before the snapshot (wave ripples, particle repel).
                    let buttons = (step + 60 == steps).then_some(&press[..]);
                    output.advance(
                        Duration::from_micros(16_667),
                        &snapshots(options.pointer, buttons),
                    )?;
                }
                let plan = output.plan();
                (
                    output.render(metadata, &big_budget(), &cancellation)?,
                    (plan.columns, plan.rows),
                )
            };
            let raster =
                rasterize_viewport(&frame, &table, width, height, &big_budget(), &cancellation)?;
            let mut png = Vec::new();
            raster.write_png(&mut png, &cancellation)?;
            let suffix = match (options.legacy, options.pointer.is_some()) {
                (true, _) => "-legacy",
                (false, true) => "-pointer",
                (false, false) => "",
            };
            let name = format!("{key}-{width}x{height}@{scale}{suffix}.png");
            fs::write(options.out.join(&name), &png)?;
            eprintln!(
                "{name}: grid {}x{} in {:.0} ms",
                grid.0,
                grid.1,
                started.elapsed().as_secs_f64() * 1000.0
            );
        }
    }
    Ok(())
}
