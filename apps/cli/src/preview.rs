//! `preview`: shows a source converted to ASCII in an ordinary, interactive top-level window.
//!
//! The source (PNG/JPEG still or GIF/APNG animation) is converted with the shared density
//! engine and rasterized on the CPU. The window is a normal application window: it has a title
//! bar, can be moved, resized, minimized and closed (Esc also closes it), and is never parented
//! to the desktop, a wallpaper host or a controller. Animations play at their own timing unless
//! `--safe-mode` asks for the first frame only. Cancellation (Ctrl+C) closes the window.
//!
//! The window backend is Windows-only in this build (macOS/Linux deferred); elsewhere a valid
//! request ends in a capability error that states no desktop host was started.

use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ascii_convert::{GlyphConfig, GlyphRepertoire, NormalizedRasterResources};
use ascii_core::CancellationToken;
use ascii_media::{DecodeLimits, DecodeResources};
use ascii_render::rasterize_static;
use serde_json::{Value, json};

use crate::arguments::{Color, Format, Matcher, PreviewArgs};
use crate::bake::{BakeSource, decode_source, read_source};
use crate::diagnostic::CliError;
use crate::font::load_glyph_table_with_repertoire;
use crate::preset::AppliedPreset;
use crate::{ExecutionError, conversion_budget, convert, density_error, font_error};

/// Grid width when `--columns` is not given.
const DEFAULT_COLUMNS: u32 = 120;
const PREVIEW_REPERTOIRE: &str = " .:-=+*#%@";
/// Bound on all retained preview rasters together.
const MAX_PREVIEW_RASTER_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SOURCE_DECODE_BYTES: u64 = 512 * 1024 * 1024;

/// One rendered frame: tight top-down BGRA8 rows and how long it stays on screen.
// Read only by the Windows preview window.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct PreviewFrame {
    pub bgra: Vec<u8>,
    pub delay: Option<Duration>,
}

/// Everything the window shows.
pub(crate) struct PreviewImage {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<PreviewFrame>,
}

/// How the window was closed.
// Read only by the Windows preview window.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Closed {
    /// The user closed the window (close button, Alt+F4 or Esc).
    User,
    /// The CLI's cancellation token fired (for example Ctrl+C).
    Cancelled,
}

/// Context the CLI dispatcher passes in.
pub(crate) struct Context<'a> {
    pub json: bool,
    pub quiet: bool,
    pub offline: bool,
    pub config: Option<&'a Path>,
    /// `--data-root`, which locates the preset store.
    pub data_root: Option<&'a Path>,
}

fn state(request: &PreviewArgs, columns: u32, preset: Option<&AppliedPreset>) -> Value {
    json!({
        "window": "ordinary",
        "desktop_host": false,
        "safe_mode": request.safe_mode,
        "columns": columns,
        "preset": preset.map(AppliedPreset::json),
    })
}

pub(crate) fn run(
    request: &PreviewArgs,
    context: Context<'_>,
    cancellation: &Arc<CancellationToken>,
    stdout: &mut impl Write,
) -> Result<(), ExecutionError> {
    if request.source.as_os_str().is_empty()
        || request
            .font
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
    {
        return Err(CliError::usage("source and font paths must not be empty").into());
    }
    crate::reject_unsupported_globals(context.offline, context.config, "preview")?;
    let preset = match request.preset.as_deref() {
        Some(id) => Some(crate::preset::load(
            &crate::package::resolve_roots(context.data_root)?,
            id,
        )?),
        None => None,
    };
    // An explicit --columns wins over the preset's grid.columns.
    let columns = request
        .columns
        .or_else(|| preset.as_ref().and_then(|preset| preset.columns))
        .unwrap_or(DEFAULT_COLUMNS);
    let repertoire = preset
        .as_ref()
        .and_then(|preset| preset.repertoire.as_deref())
        .unwrap_or(PREVIEW_REPERTOIRE);
    let state = state(request, columns, preset.as_ref());
    if cancellation.is_cancelled() {
        return Err(CliError::cancelled("preview was cancelled").into());
    }
    let Some(font_path) = request.font.as_deref() else {
        return Err(CliError::capability_detail(
            "no built-in font is available; select a local font with --font".to_owned(),
            Some(state),
        )
        .into());
    };
    if !cfg!(windows) {
        return Err(CliError::capability_detail(
            "the preview window backend is only built for Windows; no desktop host was started"
                .to_owned(),
            Some(state),
        )
        .into());
    }
    let image = prepare(request, font_path, columns, repertoire, cancellation)?;
    let frames = image.frames.len();
    let closed = show(&image, &request.source, cancellation)?;
    if closed == Closed::Cancelled {
        return Err(CliError::cancelled("preview was cancelled; the window was closed").into());
    }
    if context.json {
        let mut status = json!({
            "schema_version": 1,
            "command": "preview",
            "status": "ok",
            "result": state,
        });
        status["result"]["frames"] = json!(frames);
        status["result"]["pixels"] = json!({ "width": image.width, "height": image.height });
        status["result"]["closed_by"] = json!("user");
        crate::write_success_status(stdout, &status).map_err(ExecutionError::SuccessStatus)?;
    } else if !context.quiet {
        let _ = writeln!(io::stderr().lock(), "preview closed");
    }
    Ok(())
}

/// Decodes, converts and rasterizes the frames the window will show.
fn prepare(
    request: &PreviewArgs,
    font_path: &Path,
    columns: u32,
    repertoire: &str,
    cancellation: &CancellationToken,
) -> Result<PreviewImage, CliError> {
    let budget = conversion_budget(Color::Mono, Matcher::Density, Format::Png);
    let resources = NormalizedRasterResources::new(budget.max_raster_bytes());
    let repertoire = GlyphRepertoire::new(repertoire)
        .map_err(|_| CliError::validation("preview repertoire is invalid"))?;
    let geometry = GlyphConfig::new(8.0, 8, 12, 9)
        .map_err(|_| CliError::validation("configured font geometry is invalid"))?;
    let glyphs =
        load_glyph_table_with_repertoire(font_path, &repertoire, &geometry, &budget, cancellation)
            .map_err(font_error)?;
    let bytes = read_source(&request.source, budget.max_raster_bytes(), cancellation)?;
    let limits = DecodeLimits::new(
        budget,
        DecodeResources::new(1, MAX_SOURCE_DECODE_BYTES),
        16_384,
        16_384,
        budget.max_raster_bytes(),
        budget.max_frame_bytes(),
    );
    let source: BakeSource = decode_source(&bytes, &limits, cancellation)?;
    drop(bytes);
    let columns =
        NonZeroU32::new(columns).ok_or_else(|| CliError::validation("columns must be positive"))?;
    let shown = if request.safe_mode {
        1
    } else {
        source.frame_count()
    };
    let mut frames = Vec::with_capacity(shown);
    let mut size = (0, 0);
    let mut retained = 0_u64;
    for index in 0..shown {
        if cancellation.is_cancelled() {
            return Err(CliError::cancelled("preview was cancelled"));
        }
        let frame = convert::monochrome_density(
            source.image(index).view(),
            &glyphs,
            columns,
            &budget,
            &resources,
            cancellation,
        )
        .map_err(density_error)?
        .into_frame();
        let raster =
            rasterize_static(&frame, &glyphs, &budget, cancellation).map_err(crate::core_error)?;
        retained = retained.saturating_add(raster.pixels().len() as u64);
        if retained > MAX_PREVIEW_RASTER_BYTES {
            return Err(CliError::resource(
                "the animation is too large to preview; use --safe-mode or fewer --columns",
            ));
        }
        size = (raster.width(), raster.height());
        // Opaque premultiplied RGBA to the BGRA byte order GDI expects.
        let bgra = raster
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], u8::MAX])
            .collect();
        frames.push(PreviewFrame {
            bgra,
            delay: if request.safe_mode {
                None
            } else {
                source.duration(index)
            },
        });
    }
    Ok(PreviewImage {
        width: size.0,
        height: size.1,
        frames,
    })
}

#[cfg(windows)]
fn show(
    image: &PreviewImage,
    source: &Path,
    cancellation: &Arc<CancellationToken>,
) -> Result<Closed, CliError> {
    let title = format!(
        "asciiwall preview - {}",
        source
            .file_name()
            .map(|name| crate::diagnostic::strip_terminal_controls(&name.to_string_lossy()))
            .unwrap_or_default()
    );
    crate::preview_window::show(image, &title, cancellation)
        .map_err(|_| CliError::graphics("cannot open the preview window"))
}

#[cfg(not(windows))]
fn show(
    _image: &PreviewImage,
    _source: &Path,
    _cancellation: &Arc<CancellationToken>,
) -> Result<Closed, CliError> {
    Err(CliError::capability(
        "the preview window backend is only built for Windows",
    ))
}
