//! Declarative responsive layout for scene documents (scene 1.3, MON-004).
//!
//! Scene 1.3 is scene 1.2 plus one optional top-level `layout` object: a CSS-like `fit`
//! (`object-fit`), an `anchor` (`object-position`) and ordered `breakpoints` (media queries)
//! whose `set` maps `<node-id>.<param>` to numeric overrides. The engine resolves the layout
//! against each output's viewport; this module only validates and carries the data. Documents
//! without `layout`, and every older scene version, behave exactly as before.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::scene_registry::parameter_schema;
use crate::validation::{Error, ErrorKind};
use crate::{Scene, SceneNode};

/// Scene document version that adds the optional `layout` object to scene 1.2.
pub const SCENE_LAYOUT_VERSION: &str = "1.3";
/// Maximum breakpoints in one layout.
pub const MAX_LAYOUT_BREAKPOINTS: usize = 16;
/// Maximum overrides in one breakpoint.
pub const MAX_LAYOUT_OVERRIDES: usize = 32;

/// Validated `layout` object. Strings keep the document spelling; the engine parses them.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneLayout {
    /// `contain`, `cover`, `fill`, `none` or `scale-down`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<LayoutAnchor>,
    /// Ordered; later matching breakpoints win.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breakpoints: Vec<LayoutBreakpoint>,
}

/// `object-position`: `start`, `center`, `end` or `<n>%` per axis.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutAnchor {
    pub x: String,
    pub y: String,
}

/// One media query and the parameter overrides it applies.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutBreakpoint {
    pub when: LayoutMediaQuery,
    /// `<node-id>.<param>` to a numeric value.
    pub set: BTreeMap<String, f64>,
}

/// Media conditions; every present field must match. Lengths are absolute (`px`, `dp`, `rem`,
/// `cells`); viewport-relative units are rejected by the schema.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutMediaQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_aspect: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_aspect: Option<f64>,
    /// `landscape` or `portrait`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_height: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_scale: Option<f64>,
}

/// A validated scene and its optional responsive layout.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedSceneDocument {
    pub scene: Scene,
    /// Present only in scene 1.3 documents that declare `layout`.
    pub layout: Option<SceneLayout>,
}

fn semantic(location: String, message: &str) -> Error {
    Error {
        kind: ErrorKind::Semantic,
        location,
        message: message.into(),
    }
}

fn node_kind_and_params(
    nodes: &[SceneNode],
    id: &str,
) -> Option<(&'static str, serde_json::Value)> {
    nodes.iter().find_map(|node| {
        let value = serde_json::to_value(node).ok()?;
        (value.get("id")?.as_str()? == id).then(|| {
            (
                node.kind_name(),
                value.get("params").cloned().unwrap_or_default(),
            )
        })
    })
}

/// Checks what the schema cannot: ordered ranges, override targets and parameter bounds.
pub(crate) fn validate_layout_semantics(scene: &Scene, layout: &SceneLayout) -> Result<(), Error> {
    let mut disk_candidates: BTreeMap<String, (Vec<f64>, Vec<f64>)> = BTreeMap::new();
    for (index, breakpoint) in layout.breakpoints.iter().enumerate() {
        let base = format!("$.layout.breakpoints[{index}]");
        let when = &breakpoint.when;
        if let (Some(min), Some(max)) = (when.min_aspect, when.max_aspect)
            && min > max
        {
            return Err(semantic(
                format!("{base}.when"),
                "min_aspect exceeds max_aspect",
            ));
        }
        if let (Some(min), Some(max)) = (when.min_scale, when.max_scale)
            && min > max
        {
            return Err(semantic(
                format!("{base}.when"),
                "min_scale exceeds max_scale",
            ));
        }
        if breakpoint.set.len() > MAX_LAYOUT_OVERRIDES {
            return Err(semantic(format!("{base}.set"), "too many overrides"));
        }
        for (key, &value) in &breakpoint.set {
            let location = format!("{base}.set.{key}");
            let (node_id, param) = key.split_once('.').ok_or_else(|| {
                semantic(location.clone(), "override key is not <node-id>.<param>")
            })?;
            if !value.is_finite() {
                return Err(semantic(location, "override value is not finite"));
            }
            let (kind, params) = node_kind_and_params(&scene.nodes, node_id)
                .ok_or_else(|| semantic(location.clone(), "override names an unknown node"))?;
            // Scene 1.4 program nodes are made responsive by the style tables; their parameters
            // (pool sizes, program bindings) are fixed at activation.
            if ascii_program::ProgramNodeKind::parse(kind).is_some() {
                return Err(semantic(
                    location,
                    "program nodes are styled through the style tables, not layout overrides",
                ));
            }
            let schema = parameter_schema(kind)
                .and_then(|schema| schema.pointer(&format!("/properties/{param}")))
                .ok_or_else(|| semantic(location.clone(), "override names an unknown parameter"))?;
            match schema.get("type").and_then(serde_json::Value::as_str) {
                Some("number") => {}
                Some("integer") if value.fract() == 0.0 => {}
                Some("integer") => {
                    return Err(semantic(
                        location,
                        "integer parameter needs an integral value",
                    ));
                }
                _ => return Err(semantic(location, "override names a non-numeric parameter")),
            }
            let bound = |name: &str| schema.get(name).and_then(serde_json::Value::as_f64);
            if bound("minimum").is_some_and(|minimum| value < minimum)
                || bound("maximum").is_some_and(|maximum| value > maximum)
                || bound("exclusiveMinimum").is_some_and(|minimum| value <= minimum)
                || bound("exclusiveMaximum").is_some_and(|maximum| value >= maximum)
            {
                return Err(semantic(
                    location,
                    "override is outside the parameter range",
                ));
            }
            if kind == "event-horizon-v2" && matches!(param, "disk_inner" | "disk_outer") {
                let entry = disk_candidates
                    .entry(node_id.to_owned())
                    .or_insert_with(|| {
                        let read =
                            |name: &str| params.get(name).and_then(serde_json::Value::as_f64);
                        (
                            read("disk_inner").into_iter().collect(),
                            read("disk_outer").into_iter().collect(),
                        )
                    });
                if param == "disk_inner" {
                    entry.0.push(value);
                } else {
                    entry.1.push(value);
                }
            }
        }
    }
    // Any cascade combination must keep the disk at least 4M wide.
    for (node_id, (inner, outer)) in disk_candidates {
        let widest_inner = inner.iter().copied().fold(f64::MIN, f64::max);
        let narrowest_outer = outer.iter().copied().fold(f64::MAX, f64::min);
        if narrowest_outer < widest_inner + 4.0 {
            return Err(semantic(
                format!("$.layout.breakpoints.set.{node_id}.disk_outer"),
                "breakpoint overrides can make disk_outer less than 4 beyond disk_inner",
            ));
        }
    }
    Ok(())
}
