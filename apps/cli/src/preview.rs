//! `preview`: a normal interactive window request.
//!
//! This build has no interactive preview window backend, so a valid request reports a
//! capability error. It never starts a controller, wallpaper host, or desktop surface, and the
//! reported state says so explicitly.

use std::path::Path;

use ascii_core::CancellationToken;
use serde_json::json;

use crate::arguments::PreviewArgs;
use crate::diagnostic::CliError;
use crate::font::open_regular_input_file;

pub(crate) fn run(
    request: &PreviewArgs,
    _json: bool,
    offline: bool,
    config: Option<&Path>,
    cancellation: &CancellationToken,
) -> Result<(), CliError> {
    if request.source.as_os_str().is_empty() {
        return Err(CliError::usage("source path must not be empty"));
    }
    crate::reject_unsupported_globals(offline, config, "preview")?;
    open_regular_input_file(&request.source, cancellation)
        .map_err(crate::image_open_error)
        .map(drop)?;
    if cancellation.is_cancelled() {
        return Err(CliError::cancelled("preview was cancelled"));
    }
    let state = json!({
        "window": "ordinary",
        "desktop_host": false,
        "safe_mode": request.safe_mode,
        "columns": request.columns,
        "preset": request.preset,
    });
    if request.preset.is_some() {
        return Err(CliError::capability_detail(
            "presets require the shared preset registry, which is unavailable in this build"
                .to_owned(),
            Some(state),
        ));
    }
    Err(CliError::capability_detail(
        "the interactive preview window is not available in this build; no desktop host was started"
            .to_owned(),
        Some(state),
    ))
}
