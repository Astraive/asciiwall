//! `bake`: validates a precompute request, resolves a deterministic recipe, and gates the
//! export on capabilities the build actually has.
//!
//! The engine currently exposes no ascii-clip writer and no video encoder (VID-012/VID-013/
//! VID-014 own them), so a valid request ends in a capability error that names the real
//! inventory. No destination or staging file is created before an export can complete, so an
//! existing output is always preserved.

use std::fs;
use std::io;
use std::path::Path;

use ascii_core::CancellationToken;
use ascii_render::FrameRate;
use serde_json::{Value, json};

use crate::arguments::{BakeArgs, BakeFormat, EventReplay};
use crate::diagnostic::CliError;
use crate::font::open_regular_input_file;

/// Video encoders compiled into this build. The engine has no encoder today, so the inventory
/// is empty; an encoder is added here only together with the code that links it.
pub(crate) const VIDEO_ENCODERS: &[&str] = &[];

const MAX_FRAMES: u64 = 108_000;
const MAX_DIMENSION: u32 = 16_384;
const MAX_TIME_MS: u64 = 24 * 60 * 60 * 1000;

/// Everything that determines a bake, in a stable key order. Equal requests give equal recipes.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct BakeRecipe {
    pub format: BakeFormat,
    pub fps: (u32, u32),
    pub start_ms: u64,
    pub duration_ms: u64,
    pub frames: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub seed: u64,
    pub seed_defaulted: bool,
    pub encoder: Option<String>,
    pub font_recorded: bool,
    pub event_replay: EventReplay,
}

impl BakeRecipe {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "format": match self.format {
                BakeFormat::AsciiClip => "ascii-clip",
                BakeFormat::Video => "video",
            },
            "fps": { "numerator": self.fps.0, "denominator": self.fps.1 },
            "time_range_ms": { "start": self.start_ms, "duration": self.duration_ms },
            "frames": self.frames,
            "width": self.width,
            "height": self.height,
            "seed": self.seed,
            "seed_defaulted": self.seed_defaulted,
            "encoder": self.encoder,
            "font_recorded": self.font_recorded,
            "event_replay": match self.event_replay {
                EventReplay::None => "none",
                EventReplay::Recorded => "recorded",
            },
            "audio": "absent",
            "warnings": warnings(self.format),
        })
    }
}

fn warnings(format: BakeFormat) -> Vec<&'static str> {
    let mut notes = vec![
        "Live pointer, click, and window interaction is not retained in a bake; only the recorded recipe above is.",
    ];
    if format == BakeFormat::Video {
        notes.push(
            "Video pixels show the ASCII artwork; grid structure and glyph choices are not editable data after baking.",
        );
    }
    notes
}

fn format_from_path(path: &Path) -> Option<BakeFormat> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if name.ends_with(".ascii-clip") || name.ends_with(".asciiclip") {
        Some(BakeFormat::AsciiClip)
    } else if [".webm", ".mp4", ".mkv"]
        .iter()
        .any(|extension| name.ends_with(extension))
    {
        Some(BakeFormat::Video)
    } else {
        None
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Parses `N` or `N/D` into a reduced rational no higher than the engine's frame-rate ceiling.
pub(crate) fn parse_fps(text: &str) -> Result<(u32, u32), CliError> {
    let invalid = || CliError::usage("--fps must be a positive rational such as 30 or 30000/1001");
    let (numerator, denominator) = match text.split_once('/') {
        Some((n, d)) => (n, d),
        None => (text, "1"),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(numerator) || !digits(denominator) {
        return Err(invalid());
    }
    let numerator: u32 = numerator.parse().map_err(|_| invalid())?;
    let denominator: u32 = denominator.parse().map_err(|_| invalid())?;
    FrameRate::new(numerator, denominator)
        .map_err(|_| CliError::usage("--fps must be positive and no higher than 240 frames/s"))?;
    let divisor = gcd(numerator, denominator);
    Ok((numerator / divisor, denominator / divisor))
}

/// Parses `1500ms`, `12s`, or `2.5s` (at most millisecond precision) into milliseconds.
pub(crate) fn parse_time_ms(text: &str) -> Result<u64, CliError> {
    let invalid = || CliError::usage("times must look like 1500ms, 12s, or 2.5s");
    let milliseconds = if let Some(value) = text.strip_suffix("ms") {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        value.parse::<u64>().map_err(|_| invalid())?
    } else if let Some(value) = text.strip_suffix('s') {
        let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
        if whole.is_empty()
            || fraction.len() > 3
            || !whole.bytes().all(|byte| byte.is_ascii_digit())
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(invalid());
        }
        let whole: u64 = whole.parse().map_err(|_| invalid())?;
        let fraction: u64 = format!("{fraction:0<3}").parse().map_err(|_| invalid())?;
        whole
            .checked_mul(1000)
            .and_then(|value| value.checked_add(fraction))
            .ok_or_else(invalid)?
    } else {
        return Err(invalid());
    };
    if milliseconds > MAX_TIME_MS {
        return Err(CliError::resource("time range exceeds 24 hours"));
    }
    Ok(milliseconds)
}

/// Validates the request (no filesystem access) and resolves the recipe.
pub(crate) fn resolve_recipe(request: &BakeArgs) -> Result<BakeRecipe, CliError> {
    if request.source.as_os_str().is_empty()
        || request.output.as_os_str().is_empty()
        || request
            .font
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
    {
        return Err(CliError::usage(
            "source, font, and output paths must not be empty",
        ));
    }
    let inferred = format_from_path(&request.output);
    if request.format.is_some() && inferred.is_some() && request.format != inferred {
        return Err(CliError::usage(
            "output format conflicts with the file extension",
        ));
    }
    let format = request.format.or(inferred).ok_or_else(|| {
        CliError::usage("specify --format when the output extension does not identify a format")
    })?;
    if format == BakeFormat::AsciiClip && request.encoder.is_some() {
        return Err(CliError::usage(
            "--encoder is only valid with --format video",
        ));
    }
    let fps = parse_fps(&request.fps)?;
    let start_ms = parse_time_ms(&request.start)?;
    let duration_ms = parse_time_ms(&request.duration)?;
    if duration_ms == 0 {
        return Err(CliError::usage("--duration must be positive"));
    }
    let frames = u128::from(duration_ms) * u128::from(fps.0) / (u128::from(fps.1) * 1000);
    if frames == 0 {
        return Err(CliError::usage(
            "the time range is shorter than one frame at --fps",
        ));
    }
    if frames > u128::from(MAX_FRAMES) {
        return Err(CliError::resource(
            "the time range and frame rate exceed the bake frame limit",
        ));
    }
    if request
        .width
        .into_iter()
        .chain(request.height)
        .any(|dimension| dimension > MAX_DIMENSION)
    {
        return Err(CliError::resource(
            "bake dimensions exceed the supported maximum",
        ));
    }
    Ok(BakeRecipe {
        format,
        fps,
        start_ms,
        duration_ms,
        frames: u64::try_from(frames).unwrap_or(MAX_FRAMES),
        width: request.width,
        height: request.height,
        seed: request.seed.unwrap_or(0),
        seed_defaulted: request.seed.is_none(),
        encoder: request.encoder.clone(),
        font_recorded: request.font.is_some(),
        event_replay: request.event_replay,
    })
}

fn encoder_listing() -> String {
    if VIDEO_ENCODERS.is_empty() {
        "none".to_owned()
    } else {
        VIDEO_ENCODERS.join(", ")
    }
}

fn check_output(request: &BakeArgs) -> Result<(), CliError> {
    match fs::symlink_metadata(&request.output) {
        Ok(metadata) if metadata.is_dir() => Err(CliError::io("output path is a directory")),
        Ok(_) if !request.overwrite => Err(CliError::usage(
            "output already exists; use --overwrite to replace it",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            Err(CliError::permission("cannot inspect output path"))
        }
        Err(_) => Err(CliError::io("cannot inspect output path")),
    }
}

pub(crate) fn run(
    request: &BakeArgs,
    _json: bool,
    offline: bool,
    config: Option<&Path>,
    cancellation: &CancellationToken,
) -> Result<(), CliError> {
    let recipe = resolve_recipe(request)?;
    check_output(request)?;
    crate::reject_unsupported_globals(offline, config, "bake")?;
    open_regular_input_file(&request.source, cancellation)
        .map_err(crate::image_open_error)
        .map(drop)?;
    if cancellation.is_cancelled() {
        return Err(CliError::cancelled("bake was cancelled"));
    }
    let recipe_json = recipe.to_json();
    let result = Some(json!({ "recipe": recipe_json }));
    match recipe.format {
        BakeFormat::Video => {
            let supported = encoder_listing();
            let selected = match recipe.encoder.as_deref() {
                Some(name) if VIDEO_ENCODERS.contains(&name) => Some(name),
                Some(_) | None => None,
            };
            if selected.is_none() {
                let message = match recipe.encoder.as_deref() {
                    Some(name) => format!(
                        "video encoder \"{}\" is not included in this build; supported encoders: {supported}",
                        crate::diagnostic::strip_terminal_controls(name)
                    ),
                    None => format!(
                        "no video encoder is included in this build; supported encoders: {supported}"
                    ),
                };
                let mut error = CliError::capability_detail(message, result);
                if let Some(Value::Object(map)) = error.result.as_mut() {
                    map.insert("supported_encoders".to_owned(), json!(VIDEO_ENCODERS));
                }
                return Err(error);
            }
            Err(CliError::capability_detail(
                "the video export service is not available in this build".to_owned(),
                result,
            ))
        }
        BakeFormat::AsciiClip => Err(CliError::capability_detail(
            "the ascii-clip writer is not available in this build".to_owned(),
            result,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_is_reduced_and_bounded() {
        assert_eq!(parse_fps("30").unwrap(), (30, 1));
        assert_eq!(parse_fps("60000/2002").unwrap(), (30000, 1001));
        for bad in ["0", "30/0", "-1", "30.5", "241", "a/b", "", "1/"] {
            assert!(parse_fps(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn times_parse_with_millisecond_precision() {
        assert_eq!(parse_time_ms("12s").unwrap(), 12_000);
        assert_eq!(parse_time_ms("2.5s").unwrap(), 2_500);
        assert_eq!(parse_time_ms("1500ms").unwrap(), 1_500);
        for bad in ["12", "s", ".5s", "1.2345s", "-1s", "1m"] {
            assert!(parse_time_ms(bad).is_err(), "{bad}");
        }
    }
}
