//! `asciiwall scene test`: exact golden frames for authored scenes (SDK-009).
//!
//! The project is compiled from its sources (exactly like `asciiwall build`, writing nothing),
//! and every case of `tests/scene.tests.json` is played with the engine's
//! [`ascii_scene::ScenePlayer`]: viewport (physical pixels and device pixel ratio), font, seed,
//! fixed-step ticks, parameter overrides and an optional synthetic pointer track. The frames at
//! the requested ticks are compared glyph for glyph and colour for colour with
//! `tests/goldens/<case>.txt`; `--update` records them instead.
//!
//! A golden pins the glyph-table fingerprint of the font it was recorded with. A different
//! fingerprint (another font file or version) is an environment error, never a diff, because
//! the frames are not comparable. Nothing reads the wall clock, the network or another process.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable};
use ascii_core::{Budget, CancellationToken};
use ascii_program::{ParamDecl, ParamKind, ParamValue};
use ascii_scene::{
    CharCell, CharFrame, MediaPreferences, NormalizedPoint, PlayerOptions, SceneDimensions,
    ScenePlayer, SceneResourceBudget, SceneViewport,
};
use serde_json::{Value, json};

use crate::author::{self, Project, display, plural};
use crate::diagnostic::{CliError, strip_terminal_controls};
use crate::package::Report;

/// Largest test file.
const MAX_TESTS_BYTES: u64 = 256 * 1024;
/// Largest golden file.
const MAX_GOLDEN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CASES: usize = 64;
const MAX_FRAMES_PER_CASE: usize = 16;
/// Ten minutes of the 60 Hz scene clock.
const MAX_TICK: u64 = 36_000;
const MAX_POINTER_SAMPLES: usize = 4_096;
/// The logical cell of the authoring font geometry, in pixels at 100% scale.
pub(crate) const CELL_PX: (u32, u32) = (8, 12);
/// The default glyph ramp (`--glyph-ramp`), darkest to brightest: the table programs index.
pub(crate) const DEFAULT_REPERTOIRE: &str = ascii_scene::style::DEFAULT_GLYPH_RAMP;
const GOLDEN_MAGIC: &str = "asciiwall-scene-golden 1";

/// Command options.
pub(crate) struct Options<'a> {
    pub update: bool,
    pub font: Option<&'a Path>,
    pub case: Option<&'a str>,
    /// Directory for review PNGs of every rendered frame.
    pub png: Option<&'a Path>,
}

/// Converts composed cells to the glyph-indexed frame the CPU rasterizer draws; a character
/// the table lacks draws as its first glyph.
pub(crate) fn ascii_frame(
    grid: ascii_core::GridSize,
    cells: &[CharCell],
    table: &GlyphTable,
    budget: &Budget,
    token: &CancellationToken,
) -> Result<ascii_core::AsciiFrame, ascii_core::Error> {
    let glyphs = table.glyphs();
    let cells = cells
        .iter()
        .map(|cell| {
            let index = glyphs
                .iter()
                .position(|glyph| glyph.character() == cell.ch)
                .unwrap_or(0);
            ascii_core::AsciiCell::new(index as u32, cell.fg, cell.bg)
        })
        .collect();
    ascii_core::AsciiFrame::try_new(
        grid,
        ascii_core::FrameMetadata::new(
            ascii_core::GlyphTableId::new(*table.fingerprint()),
            0,
            1,
            0,
            0,
        ),
        cells,
        glyphs.len() as u32,
        budget,
        token,
    )
}

/// Writes every frame of `golden` as `<dir>/<case>-<tick>.png`, stretched over the case's
/// physical viewport exactly as the wallpaper presenter draws a frame (MON-004).
fn write_pngs(
    dir: &Path,
    golden: &Golden,
    viewport: Viewport,
    table: &GlyphTable,
    token: &CancellationToken,
) -> Result<Vec<String>, CliError> {
    std::fs::create_dir_all(dir)
        .map_err(|error| author::io_error("cannot create the PNG directory", &error))?;
    let budget = render_budget();
    let grid = ascii_core::GridSize::new(golden.columns, golden.rows);
    let mut written = Vec::with_capacity(golden.frames.len());
    for (tick, cells) in &golden.frames {
        let failed = |_| CliError::dynamic(15, "scene.test-png", "internal", "cannot draw a frame");
        let frame = ascii_frame(grid, cells, table, &budget, token).map_err(failed)?;
        let raster = ascii_render::rasterize_viewport(
            &frame,
            table,
            viewport.width,
            viewport.height,
            &budget,
            token,
        )
        .map_err(failed)?;
        let mut png = Vec::new();
        raster.write_png(&mut png, token).map_err(|_| {
            CliError::dynamic(
                15,
                "scene.test-png",
                "internal",
                "cannot encode a review PNG",
            )
        })?;
        let name = format!("{}-{tick}.png", golden.case);
        crate::output::publish_file(&dir.join(&name), true, token, |file| file.write_all(&png))
            .map_err(|_| CliError::io("cannot write a review PNG"))?;
        written.push(name);
    }
    Ok(written)
}

/// One emulated viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Viewport {
    pub width: u32,
    pub height: u32,
    /// Device pixel ratio in percent (100 = 1x).
    pub scale_percent: u16,
}

impl Viewport {
    /// The grid and attached viewport: one logical cell is `CELL_PX` times the pixel ratio.
    pub(crate) fn dimensions(self) -> Result<SceneDimensions, String> {
        let scale = u32::from(self.scale_percent);
        let columns = (self.width * 100 / (CELL_PX.0 * scale)).max(1);
        let rows = (self.height * 100 / (CELL_PX.1 * scale)).max(1);
        let viewport = SceneViewport::new(self.width, self.height)
            .and_then(|viewport| viewport.with_scale_percent(self.scale_percent))
            .ok_or_else(|| format!("viewport {self} is outside the supported range"))?;
        SceneDimensions::new(columns, rows)
            .and_then(|dimensions| dimensions.with_viewport(viewport))
            .map_err(|_| format!("viewport {self} gives an unsupported {columns}x{rows} grid"))
    }

    /// Parses `WIDTHxHEIGHT` with a pixel ratio.
    pub(crate) fn parse(text: &str, dpr: f64) -> Result<Self, String> {
        let (width, height) = text
            .trim()
            .split_once(['x', 'X'])
            .ok_or_else(|| format!("`{}` is not WIDTHxHEIGHT", strip_terminal_controls(text)))?;
        let parse = |value: &str| {
            value
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|value| (1..=ascii_scene::MAX_VIEWPORT_EXTENT).contains(value))
        };
        let (Some(width), Some(height)) = (parse(width), parse(height)) else {
            return Err(format!(
                "`{}` must be two sizes from 1 to {} pixels",
                strip_terminal_controls(text),
                ascii_scene::MAX_VIEWPORT_EXTENT
            ));
        };
        Ok(Self {
            width,
            height,
            scale_percent: scale_percent(dpr)?,
        })
    }
}

impl std::fmt::Display for Viewport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}x{}", self.width, self.height)?;
        if self.scale_percent != 100 {
            write!(formatter, "@{}%", self.scale_percent)?;
        }
        Ok(())
    }
}

/// A device pixel ratio as an engine scale percentage.
pub(crate) fn scale_percent(dpr: f64) -> Result<u16, String> {
    let percent = (dpr * 100.0).round();
    if !dpr.is_finite()
        || !(f64::from(ascii_scene::MIN_SCALE_PERCENT)..=f64::from(ascii_scene::MAX_SCALE_PERCENT))
            .contains(&percent)
    {
        return Err(format!(
            "the pixel ratio must be from {} to {}",
            f64::from(ascii_scene::MIN_SCALE_PERCENT) / 100.0,
            f64::from(ascii_scene::MAX_SCALE_PERCENT) / 100.0
        ));
    }
    Ok(percent as u16)
}

/// A parameter value from JSON, typed by its declaration.
pub(crate) fn param_value(decl: &ParamDecl, value: &Value) -> Result<ParamValue, String> {
    let id = decl.id.as_str();
    let parsed = match (&decl.kind, value) {
        (ParamKind::Number { .. }, Value::Number(number)) => number
            .as_f64()
            .map(|v| (v * 65_536.0).round())
            .filter(|v| v.is_finite() && *v >= f64::from(i32::MIN) && *v <= f64::from(i32::MAX))
            .map(|v| ParamValue::Number(v as i32)),
        (ParamKind::Int { .. }, Value::Number(number)) => number
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .map(ParamValue::Int),
        (ParamKind::Bool { .. }, Value::Bool(v)) => Some(ParamValue::Bool(*v)),
        (ParamKind::Color { .. }, Value::String(text)) => parse_color(text).map(ParamValue::Color),
        (ParamKind::Choice { options, .. }, Value::String(text)) => options
            .iter()
            .position(|option| option.as_str() == text)
            .and_then(|index| u16::try_from(index).ok())
            .map(ParamValue::Choice),
        _ => None,
    };
    parsed.ok_or_else(|| {
        format!(
            "parameter `{id}` is a `{}`; the value {} does not fit it",
            decl.kind.key(),
            strip_terminal_controls(&value.to_string())
        )
    })
}

fn parse_color(text: &str) -> Option<[u8; 4]> {
    let hex = text.strip_prefix('#')?;
    if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |index: usize| u8::from_str_radix(&hex[index..index + 2], 16).ok();
    Some([
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if hex.len() == 8 { byte(6)? } else { 255 },
    ])
}

/// The local font of the CLI when none is given: Consolas on Windows.
pub(crate) fn default_font() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let windows =
        std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    Some(windows.join("Fonts").join("consola.ttf"))
}

/// Builds the glyph table programs index: the repertoire is the ramp, darkest first.
pub(crate) fn glyph_table(
    font: &Path,
    repertoire: &str,
    token: &CancellationToken,
) -> Result<GlyphTable, CliError> {
    let repertoire = GlyphRepertoire::new(repertoire)
        .map_err(|_| CliError::validation("the glyph repertoire is invalid"))?;
    let geometry = GlyphConfig::new(8.0, CELL_PX.0, CELL_PX.1, 9)
        .map_err(|_| CliError::validation("the font geometry is invalid"))?;
    let budget = Budget::new(64 << 20, 64 << 20, 64 << 20);
    crate::font::load_glyph_table_with_repertoire(font, &repertoire, &geometry, &budget, token)
        .map_err(crate::font_error)
}

/// The render budget: the grid itself is bounded by the engine's grid limits.
pub(crate) fn render_budget() -> Budget {
    Budget::new(1 << 34, 1 << 32, 1 << 32)
}

/// The scene memory budget of one player.
pub(crate) fn scene_budget() -> SceneResourceBudget {
    SceneResourceBudget::new(512 << 20)
}

// ---------------------------------------------------------------------------------------------
// Test file
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Case {
    name: String,
    viewport: Viewport,
    seed: Option<u32>,
    ticks: Vec<u64>,
    params: Vec<(String, Value)>,
    pointer: Vec<(u64, NormalizedPoint)>,
    reduced_motion: bool,
    font: Option<PathBuf>,
}

struct TestFile {
    font: Option<PathBuf>,
    repertoire: String,
    cases: Vec<Case>,
}

fn invalid_tests(message: impl Into<String>) -> CliError {
    CliError::dynamic(3, "scene.tests-invalid", "validation", message.into())
}

fn unknown_keys(
    object: &serde_json::Map<String, Value>,
    allowed: &[&str],
    at: &str,
) -> Result<(), CliError> {
    match object.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(invalid_tests(format!(
            "{at}: unknown key `{}`",
            strip_terminal_controls(key)
        ))),
        None => Ok(()),
    }
}

fn font_path(
    project: &Project,
    value: Option<&Value>,
    at: &str,
) -> Result<Option<PathBuf>, CliError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.is_empty() && text.len() <= 1024 => {
            let path = PathBuf::from(text);
            Ok(Some(if path.is_absolute() {
                path
            } else {
                project.root.join(path)
            }))
        }
        Some(_) => Err(invalid_tests(format!("{at}: `font` must be a path"))),
    }
}

fn parse_case(project: &Project, value: &Value, index: usize) -> Result<Case, CliError> {
    let at = format!("cases[{index}]");
    let object = value
        .as_object()
        .ok_or_else(|| invalid_tests(format!("{at} must be an object")))?;
    unknown_keys(
        object,
        &[
            "name",
            "viewport",
            "seed",
            "ticks",
            "params",
            "pointer",
            "reduced_motion",
            "font",
            "$comment",
        ],
        &at,
    )?;
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        })
        .ok_or_else(|| invalid_tests(format!("{at}: `name` must be 1 to 64 of a-z, 0-9, - and _")))?
        .to_owned();
    let at = format!("case `{name}`");
    let viewport = object
        .get("viewport")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid_tests(format!("{at}: `viewport` must be an object")))?;
    unknown_keys(viewport, &["width", "height", "dpr"], &at)?;
    let extent = |key: &str| {
        viewport
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| (1..=ascii_scene::MAX_VIEWPORT_EXTENT).contains(value))
            .ok_or_else(|| invalid_tests(format!("{at}: viewport `{key}` must be 1 to 16384")))
    };
    let dpr = match viewport.get("dpr") {
        None => 1.0,
        Some(value) => value
            .as_f64()
            .ok_or_else(|| invalid_tests(format!("{at}: viewport `dpr` must be a number")))?,
    };
    let viewport = Viewport {
        width: extent("width")?,
        height: extent("height")?,
        scale_percent: scale_percent(dpr)
            .map_err(|error| invalid_tests(format!("{at}: {error}")))?,
    };
    let seed = match object.get("seed") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|seed| u32::try_from(seed).ok())
                .ok_or_else(|| {
                    invalid_tests(format!("{at}: `seed` must be a 32-bit unsigned integer"))
                })?,
        ),
    };
    let ticks: Vec<u64> = match object.get("ticks") {
        None => vec![0],
        Some(Value::Number(number)) => vec![number.as_u64().unwrap_or(u64::MAX)],
        Some(Value::Array(items)) => items
            .iter()
            .map(|tick| tick.as_u64().unwrap_or(u64::MAX))
            .collect(),
        Some(_) => {
            return Err(invalid_tests(format!(
                "{at}: `ticks` must be a tick or a list of ticks"
            )));
        }
    };
    if ticks.is_empty()
        || ticks.len() > MAX_FRAMES_PER_CASE
        || ticks.iter().any(|tick| *tick > MAX_TICK)
        || ticks.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(invalid_tests(format!(
            "{at}: `ticks` must be 1 to {MAX_FRAMES_PER_CASE} increasing ticks from 0 to {MAX_TICK}"
        )));
    }
    let params = match object.get("params") {
        None => Vec::new(),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect(),
        Some(_) => return Err(invalid_tests(format!("{at}: `params` must be an object"))),
    };
    let mut pointer = Vec::new();
    match object.get("pointer") {
        None => {}
        Some(Value::Array(samples)) if samples.len() <= MAX_POINTER_SAMPLES => {
            for sample in samples {
                let parsed = sample.as_object().and_then(|sample| {
                    let tick = sample
                        .get("tick")?
                        .as_u64()
                        .filter(|tick| *tick <= MAX_TICK)?;
                    let coordinate = |key: &str| {
                        sample
                            .get(key)?
                            .as_f64()
                            .filter(|value| (0.0..=1.0).contains(value))
                            .map(|value| (value * 65_535.0).round() as u16)
                    };
                    (sample.len() == 3).then_some(())?;
                    Some((
                        tick,
                        NormalizedPoint::new(coordinate("x")?, coordinate("y")?),
                    ))
                });
                let Some(sample) = parsed else {
                    return Err(invalid_tests(format!(
                        "{at}: pointer samples are {{ \"tick\", \"x\", \"y\" }} with x and y from 0 to 1"
                    )));
                };
                if pointer.last().is_some_and(|(last, _)| *last >= sample.0) {
                    return Err(invalid_tests(format!("{at}: pointer ticks must increase")));
                }
                pointer.push(sample);
            }
        }
        Some(_) => {
            return Err(invalid_tests(format!(
                "{at}: `pointer` must be a list of at most {MAX_POINTER_SAMPLES} samples"
            )));
        }
    }
    let reduced_motion = match object.get("reduced_motion") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(invalid_tests(format!(
                "{at}: `reduced_motion` must be a boolean"
            )));
        }
    };
    Ok(Case {
        name,
        viewport,
        seed,
        ticks,
        params,
        pointer,
        reduced_motion,
        font: font_path(project, object.get("font"), &at)?,
    })
}

fn load_tests(project: &Project) -> Result<TestFile, CliError> {
    let path = project.path(&project.tests);
    let bytes = match author::read_bounded(&path, MAX_TESTS_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err(CliError::resource("the scene test file exceeds 256 KiB")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(CliError::dynamic(
                3,
                "scene.tests-missing",
                "validation",
                format!("{} does not exist; add golden cases there", project.tests),
            ));
        }
        Err(error) => return Err(author::io_error("cannot read the scene test file", &error)),
    };
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| invalid_tests(format!("{} is not valid JSON: {error}", project.tests)))?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid_tests("the scene test file must be a JSON object"))?;
    unknown_keys(
        object,
        &["schema", "font", "repertoire", "cases", "$comment"],
        &project.tests,
    )?;
    if object.get("schema") != Some(&json!(1)) {
        return Err(invalid_tests(format!(
            "{}: `schema` must be 1",
            project.tests
        )));
    }
    let repertoire = match object.get("repertoire") {
        None => DEFAULT_REPERTOIRE.to_owned(),
        Some(Value::String(text)) if GlyphRepertoire::new(text).is_ok() => text.clone(),
        Some(_) => {
            return Err(invalid_tests(
                "`repertoire` must be distinct single-cell glyphs, darkest first",
            ));
        }
    };
    let cases = object
        .get("cases")
        .and_then(Value::as_array)
        .filter(|cases| !cases.is_empty() && cases.len() <= MAX_CASES)
        .ok_or_else(|| invalid_tests(format!("`cases` must list 1 to {MAX_CASES} cases")))?;
    let cases = cases
        .iter()
        .enumerate()
        .map(|(index, case)| parse_case(project, case, index))
        .collect::<Result<Vec<_>, _>>()?;
    let mut names = std::collections::BTreeSet::new();
    if let Some(duplicate) = cases.iter().find(|case| !names.insert(case.name.as_str())) {
        return Err(invalid_tests(format!(
            "case `{}` is listed twice",
            duplicate.name
        )));
    }
    Ok(TestFile {
        font: font_path(project, object.get("font"), &project.tests)?,
        repertoire,
        cases,
    })
}

// ---------------------------------------------------------------------------------------------
// Goldens
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
struct Golden {
    case: String,
    fingerprint: String,
    columns: u32,
    rows: u32,
    frames: Vec<(u64, Vec<CharCell>)>,
}

fn hex(bytes: [u8; 4]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn encode(golden: &Golden) -> String {
    let mut out = String::new();
    out.push_str(GOLDEN_MAGIC);
    out.push('\n');
    out.push_str(&format!("case {}\n", golden.case));
    out.push_str(&format!("glyph-table {}\n", golden.fingerprint));
    out.push_str(&format!("grid {}x{}\n", golden.columns, golden.rows));
    let columns = golden.columns as usize;
    for (tick, cells) in &golden.frames {
        out.push_str(&format!("frame {tick}\n"));
        for row in cells.chunks(columns) {
            out.push('|');
            out.extend(row.iter().map(|cell| cell.ch));
            out.push_str("|\n");
        }
        let mut palette: Vec<([u8; 4], [u8; 4])> = Vec::new();
        let mut index = BTreeMap::new();
        let mut rows = Vec::new();
        for row in cells.chunks(columns) {
            let line: Vec<String> = row
                .iter()
                .map(|cell| {
                    let entry = *index.entry((cell.fg, cell.bg)).or_insert_with(|| {
                        palette.push((cell.fg, cell.bg));
                        palette.len() - 1
                    });
                    entry.to_string()
                })
                .collect();
            rows.push(line.join(" "));
        }
        out.push_str(&format!("colors {}\n", palette.len()));
        for (fg, bg) in &palette {
            out.push_str(&format!("{} {}\n", hex(*fg), hex(*bg)));
        }
        for row in rows {
            out.push_str(&row);
            out.push('\n');
        }
    }
    out.push_str("end\n");
    out
}

fn decode(text: &str) -> Result<Golden, String> {
    let mut lines = text.lines();
    let mut next = |what: &str| lines.next().ok_or_else(|| format!("ends before {what}"));
    if next("the header")? != GOLDEN_MAGIC {
        return Err("is not an asciiwall scene golden (version 1)".to_owned());
    }
    let field = |line: &str, key: &str| -> Result<String, String> {
        line.strip_prefix(key)
            .and_then(|rest| rest.strip_prefix(' '))
            .map(str::to_owned)
            .ok_or_else(|| format!("expected `{key}`"))
    };
    let case = field(next("the case")?, "case")?;
    let fingerprint = field(next("the glyph table")?, "glyph-table")?;
    let grid = field(next("the grid")?, "grid")?;
    let (columns, rows) = grid
        .split_once('x')
        .and_then(|(c, r)| Some((c.parse::<u32>().ok()?, r.parse::<u32>().ok()?)))
        .filter(|(c, r)| *c > 0 && *r > 0 && u64::from(*c) * u64::from(*r) <= 1 << 22)
        .ok_or("has an invalid grid")?;
    let (width, height) = (columns as usize, rows as usize);
    let mut frames = Vec::new();
    loop {
        let line = next("`end`")?;
        if line == "end" {
            break;
        }
        if frames.len() >= MAX_FRAMES_PER_CASE {
            return Err("has too many frames".to_owned());
        }
        let tick: u64 = field(line, "frame")?
            .parse()
            .map_err(|_| "has an invalid frame tick".to_owned())?;
        let mut cells = Vec::with_capacity(width * height);
        for _ in 0..height {
            let row = next("a frame row")?;
            let inner = row
                .strip_prefix('|')
                .and_then(|row| row.strip_suffix('|'))
                .ok_or("has a malformed frame row")?;
            if inner.chars().count() != width {
                return Err("has a frame row of the wrong width".to_owned());
            }
            cells.extend(inner.chars().map(|ch| CharCell {
                ch,
                fg: [0; 4],
                bg: [0; 4],
            }));
        }
        let count: usize = field(next("the colours")?, "colors")?
            .parse()
            .map_err(|_| "has an invalid colour count".to_owned())?;
        if count > width * height {
            return Err("has too many colours".to_owned());
        }
        let mut palette = Vec::with_capacity(count);
        for _ in 0..count {
            let entry = next("a colour")?;
            let parsed = entry.split_once(' ').and_then(|(fg, bg)| {
                Some((
                    parse_color(&format!("#{fg}"))?,
                    parse_color(&format!("#{bg}"))?,
                ))
            });
            palette.push(
                parsed
                    .filter(|_| entry.len() == 17)
                    .ok_or("has an invalid colour")?,
            );
        }
        for row in 0..height {
            let line = next("a colour row")?;
            let indices: Vec<&str> = line.split(' ').collect();
            if indices.len() != width {
                return Err("has a colour row of the wrong width".to_owned());
            }
            for (column, index) in indices.into_iter().enumerate() {
                let (fg, bg) = index
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| palette.get(index))
                    .ok_or("has an invalid colour index")?;
                let cell = &mut cells[row * width + column];
                cell.fg = *fg;
                cell.bg = *bg;
            }
        }
        frames.push((tick, cells));
    }
    Ok(Golden {
        case,
        fingerprint,
        columns,
        rows,
        frames,
    })
}

fn cell_json(cell: &CharCell) -> Value {
    json!({ "glyph": cell.ch.to_string(), "fg": hex(cell.fg), "bg": hex(cell.bg) })
}

/// The first difference between a golden and a rendering, as JSON and text.
fn first_difference(expected: &Golden, actual: &Golden) -> (Value, String) {
    if (expected.columns, expected.rows) != (actual.columns, actual.rows) {
        return (
            json!({ "kind": "grid", "expected": format!("{}x{}", expected.columns, expected.rows), "actual": format!("{}x{}", actual.columns, actual.rows) }),
            format!(
                "grid is {}x{}, the golden has {}x{}",
                actual.columns, actual.rows, expected.columns, expected.rows
            ),
        );
    }
    let ticks = |golden: &Golden| {
        golden
            .frames
            .iter()
            .map(|(tick, _)| *tick)
            .collect::<Vec<_>>()
    };
    if ticks(expected) != ticks(actual) {
        return (
            json!({ "kind": "ticks", "expected": ticks(expected), "actual": ticks(actual) }),
            format!(
                "frames at ticks {:?}, the golden has {:?}",
                ticks(actual),
                ticks(expected)
            ),
        );
    }
    let columns = actual.columns as usize;
    for ((tick, want), (_, got)) in expected.frames.iter().zip(&actual.frames) {
        let differing = want.iter().zip(got).filter(|(a, b)| a != b).count();
        if let Some(index) = want.iter().zip(got).position(|(a, b)| a != b) {
            let (column, row) = (index % columns, index / columns);
            return (
                json!({
                    "kind": "cells",
                    "tick": tick,
                    "column": column,
                    "row": row,
                    "differing_cells": differing,
                    "expected": cell_json(&want[index]),
                    "actual": cell_json(&got[index]),
                }),
                format!(
                    "tick {tick}: {} differ; first at column {column}, row {row}: expected {:?} {}/{}, got {:?} {}/{}",
                    plural(differing, "cell"),
                    want[index].ch,
                    hex(want[index].fg),
                    hex(want[index].bg),
                    got[index].ch,
                    hex(got[index].fg),
                    hex(got[index].bg),
                ),
            );
        }
    }
    (json!({ "kind": "none" }), String::new())
}

// ---------------------------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------------------------

fn render_case(
    scene: &ascii_package::Scene,
    decls: &[ParamDecl],
    pointer_capability: bool,
    table: &GlyphTable,
    case: &Case,
    token: &CancellationToken,
) -> Result<Golden, String> {
    let mut scene = scene.clone();
    if let Some(seed) = case.seed {
        scene.seed = seed;
    }
    let mut params = Vec::with_capacity(case.params.len());
    for (id, value) in &case.params {
        let decl = decls
            .iter()
            .find(|decl| decl.id.as_str() == id)
            .ok_or_else(|| {
                format!(
                    "parameter `{}` is not declared",
                    strip_terminal_controls(id)
                )
            })?;
        params.push((id.clone(), param_value(decl, value)?));
    }
    let dimensions = case.viewport.dimensions()?;
    let options = PlayerOptions {
        dimensions,
        // A scene whose programs read the pointer declares the capability; the test grants
        // it, and steps without a sample (no track, or after the track ends, like consent
        // revoked mid-run) read zero and inactive.
        pointer: pointer_capability,
        preferences: MediaPreferences {
            reduced_motion: case.reduced_motion,
            ..MediaPreferences::default()
        },
        params,
    };
    let mut player = ScenePlayer::new(&scene, table, &options, &scene_budget())
        .map_err(|error| format!("the scene cannot play: {error}"))?;
    let budget = render_budget();
    let mut frames = Vec::with_capacity(case.ticks.len());
    let mut sample = 0usize;
    let mut position = None;
    for &tick in &case.ticks {
        while player.steps() < tick {
            if token.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let step = player.steps() + 1;
            while sample < case.pointer.len() && case.pointer[sample].0 <= step {
                position = Some(case.pointer[sample].1);
                sample += 1;
            }
            player
                .step(position)
                .map_err(|error| format!("step {step} failed: {error}"))?;
        }
        let frame: CharFrame = player
            .render(&budget, token)
            .map_err(|error| format!("tick {tick} cannot render: {error}"))?;
        frames.push((tick, frame.cells().to_vec()));
    }
    Ok(Golden {
        case: case.name.clone(),
        fingerprint: table
            .fingerprint()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        columns: dimensions.columns(),
        rows: dimensions.rows(),
        frames,
    })
}

/// `asciiwall scene test [<dir>] [--update] [--font PATH] [--case NAME]`.
pub(crate) fn run(
    dir: &Path,
    options: &Options<'_>,
    token: &CancellationToken,
) -> Result<Report, CliError> {
    let project = author::load_project(dir)?;
    let tests = load_tests(&project)?;
    let cases: Vec<&Case> = tests
        .cases
        .iter()
        .filter(|case| options.case.is_none_or(|name| case.name == name))
        .collect();
    if cases.is_empty() {
        return Err(CliError::dynamic(
            2,
            "scene.test-unknown-case",
            "usage",
            "no case of the test file has that name",
        ));
    }
    let sources = author::read_sources(&project)?;
    let compiled = author::compile(&project, sources, &|| token.is_cancelled())
        .ok_or_else(|| CliError::cancelled("scene test was cancelled"))?;
    let Some(build) = compiled
        .output
        .build
        .as_ref()
        .filter(|_| !compiled.output.has_errors())
    else {
        return Err(author::build_failed(&compiled, &project));
    };
    let scene = ascii_package::validate_scene(build.scene_json.as_bytes()).map_err(|error| {
        CliError::dynamic(
            15,
            "scene.test-internal",
            "internal",
            format!("the compiled scene failed package validation: {error:?}"),
        )
    })?;
    let decls: Vec<ParamDecl> = scene
        .program
        .as_deref()
        .map(|program| program.params().to_vec())
        .unwrap_or_default();
    let pointer_capability = build.capabilities.contains(&"pointer");
    let goldens = project.path(&project.tests).parent().map_or_else(
        || project.root.join("goldens"),
        |parent| parent.join("goldens"),
    );
    let mut tables: BTreeMap<PathBuf, GlyphTable> = BTreeMap::new();
    let mut results = Vec::new();
    let mut human = String::new();
    let (mut failed, mut environment) = (0usize, 0usize);
    for case in cases {
        if token.is_cancelled() {
            return Err(CliError::cancelled("scene test was cancelled"));
        }
        let font = options
            .font
            .map(Path::to_path_buf)
            .or_else(|| case.font.clone())
            .or_else(|| tests.font.clone())
            .or_else(default_font)
            .ok_or_else(|| {
                CliError::capability_detail(
                    "no built-in font is available on this platform; select a local font with --font or `font` in the test file".to_owned(),
                    None,
                )
            })?;
        if !tables.contains_key(&font) {
            let table = glyph_table(&font, &tests.repertoire, token).map_err(|mut error| {
                error.message = format!("{} ({})", error.message, display(&font)).into();
                error
            })?;
            tables.insert(font.clone(), table);
        }
        let table = &tables[&font];
        let path = goldens.join(format!("{}.txt", case.name));
        let shown = format!("{}/{}.txt", display(&goldens), case.name);
        let actual = match render_case(&scene, &decls, pointer_capability, table, case, token) {
            Ok(actual) => actual,
            Err(_) if token.is_cancelled() => {
                return Err(CliError::cancelled("scene test was cancelled"));
            }
            Err(message) => {
                failed += 1;
                human.push_str(&format!("FAIL {}: {message}\n", case.name));
                results.push(json!({ "name": case.name, "status": "error", "message": message }));
                continue;
            }
        };
        let pngs = match options.png {
            Some(dir) => write_pngs(dir, &actual, case.viewport, table, token)?,
            None => Vec::new(),
        };
        let summary = json!({
            "pngs": pngs,
            "name": case.name,
            "viewport": case.viewport.to_string(),
            "grid": format!("{}x{}", actual.columns, actual.rows),
            "ticks": case.ticks,
            "golden": shown,
            "glyph_table": actual.fingerprint,
        });
        if options.update {
            std::fs::create_dir_all(&goldens)
                .map_err(|error| author::io_error("cannot create the goldens directory", &error))?;
            let text = encode(&actual);
            crate::output::publish_file(&path, true, token, |file| file.write_all(text.as_bytes()))
                .map_err(|error| match error {
                    crate::output::PublishError::Cancelled => {
                        CliError::cancelled("scene test was cancelled")
                    }
                    crate::output::PublishError::Io(error) => {
                        author::io_error("cannot write a golden", &error)
                    }
                    _ => CliError::io("cannot write a golden"),
                })?;
            human.push_str(&format!(
                "updated {} ({} at {})\n",
                case.name,
                plural(actual.frames.len(), "frame"),
                case.viewport
            ));
            let mut entry = summary;
            entry["status"] = json!("updated");
            results.push(entry);
            continue;
        }
        let expected = match author::read_bounded(&path, MAX_GOLDEN_BYTES) {
            Ok(Some(bytes)) => String::from_utf8(bytes)
                .map_err(|_| "is not UTF-8".to_owned())
                .and_then(|text| decode(&text)),
            Ok(None) => Err("is larger than 64 MiB".to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                failed += 1;
                human.push_str(&format!(
                    "MISSING {}: no golden at {shown}; record it with `asciiwall scene test --update`\n",
                    case.name
                ));
                let mut entry = summary;
                entry["status"] = json!("missing");
                results.push(entry);
                continue;
            }
            Err(error) => return Err(author::io_error("cannot read a golden", &error)),
        };
        let mut entry = summary;
        match expected {
            Err(reason) => {
                failed += 1;
                human.push_str(&format!(
                    "FAIL {}: the golden {shown} {reason}\n",
                    case.name
                ));
                entry["status"] = json!("error");
                entry["message"] = json!(format!("the golden {reason}"));
            }
            Ok(expected) if expected.fingerprint != actual.fingerprint => {
                environment += 1;
                human.push_str(&format!(
                    "ENVIRONMENT {}: the golden was recorded with glyph table {}, this font gives {}; use the same font file (--font) or re-record with --update\n",
                    case.name, expected.fingerprint, actual.fingerprint
                ));
                entry["status"] = json!("environment");
                entry["expected_glyph_table"] = json!(expected.fingerprint);
            }
            Ok(expected) if expected == actual => {
                human.push_str(&format!(
                    "ok {} ({} at {})\n",
                    case.name,
                    plural(actual.frames.len(), "frame"),
                    case.viewport
                ));
                entry["status"] = json!("pass");
            }
            Ok(expected) => {
                failed += 1;
                let (difference, text) = first_difference(&expected, &actual);
                human.push_str(&format!("FAIL {}: {text}\n", case.name));
                entry["status"] = json!("fail");
                entry["difference"] = difference;
            }
        }
        results.push(entry);
    }
    let total = results.len();
    let result = json!({
        "project": project.id,
        "cases": results,
        "passed": total - failed - environment,
        "failed": failed,
        "environment": environment,
        "updated": options.update,
    });
    if failed > 0 {
        human.push_str(&format!(
            "{}: {} of {} failed",
            project.id,
            plural(failed, "case"),
            total
        ));
        let mut error = CliError::dynamic(3, "scene.test-failed", "validation", human);
        error.result = Some(result);
        return Err(error);
    }
    if environment > 0 {
        human.push_str(&format!(
            "{}: {} could not be compared in this environment",
            project.id,
            plural(environment, "case")
        ));
        let mut error = CliError::dynamic(4, "scene.test-environment", "capability", human);
        error.result = Some(result);
        return Err(error);
    }
    human.push_str(&format!(
        "{}: {} {}\n",
        project.id,
        plural(total, "case"),
        if options.update { "recorded" } else { "passed" }
    ));
    Ok(Report {
        command: "scene.test",
        human,
        json: result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden() -> Golden {
        let cell = |ch, fg: u8| CharCell {
            ch,
            fg: [fg, 2, 3, 255],
            bg: [0, 0, 0, 0],
        };
        Golden {
            case: "a".to_owned(),
            fingerprint: "00ff".to_owned(),
            columns: 3,
            rows: 2,
            frames: vec![
                (
                    0,
                    vec![
                        cell(' ', 1),
                        cell('|', 1),
                        cell('é', 9),
                        cell('@', 1),
                        cell(' ', 1),
                        cell('#', 4),
                    ],
                ),
                (5, vec![cell('.', 1); 6]),
            ],
        }
    }

    #[test]
    fn goldens_round_trip_exactly() {
        let golden = golden();
        let text = encode(&golden);
        assert_eq!(decode(&text).unwrap(), golden);
        assert!(text.contains("| |é|\n"), "{text}");
    }

    #[test]
    fn corrupt_goldens_are_rejected() {
        let text = encode(&golden());
        for bad in [
            text.replace("grid 3x2", "grid 4x2"),
            text.replace("colors 3", "colors 9"),
            text.replace("end\n", ""),
            text.replace(GOLDEN_MAGIC, "asciiwall-scene-golden 2"),
        ] {
            assert!(decode(&bad).is_err());
        }
    }

    #[test]
    fn first_difference_names_tick_cell_and_colours() {
        let expected = golden();
        let mut actual = golden();
        actual.frames[1].1[4].fg = [9, 9, 9, 9];
        let (json, text) = first_difference(&expected, &actual);
        assert_eq!(json["tick"], 5);
        assert_eq!(json["column"], 1);
        assert_eq!(json["row"], 1);
        assert!(text.contains("09090909"), "{text}");
    }

    #[test]
    fn viewports_map_to_grids_with_the_pixel_ratio() {
        let viewport = Viewport::parse("1920x1080", 1.0).unwrap();
        let dimensions = viewport.dimensions().unwrap();
        assert_eq!((dimensions.columns(), dimensions.rows()), (240, 90));
        let hidpi = Viewport::parse("3840x2160", 2.0).unwrap();
        let dimensions = hidpi.dimensions().unwrap();
        assert_eq!((dimensions.columns(), dimensions.rows()), (240, 90));
        assert!(Viewport::parse("0x10", 1.0).is_err());
        assert!(Viewport::parse("10", 1.0).is_err());
        assert!(scale_percent(9.0).is_err());
    }
}
