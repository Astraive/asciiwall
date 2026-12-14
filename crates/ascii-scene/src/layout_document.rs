//! Converts a validated scene 1.3 `layout` object into engine layout values (MON-004).
//!
//! `ascii_package::validate_scene_document` validates the declarative data; this module turns
//! its strings into [`ObjectFit`], [`Anchor`] and [`MediaQuery`] values and keeps the ordered
//! breakpoints in an owned list that resolves against any [`Layout`], exactly like the borrowed
//! [`crate::Breakpoints`]: later matching breakpoints win.

use ascii_core::{Error, MalformedReason};
use ascii_package::{LayoutAnchor, LayoutMediaQuery, SceneLayout};

use crate::{
    Anchor, AnchorPosition, Layout, Length, MediaQuery, ObjectFit, Orientation, SceneLayoutPolicy,
};

/// One owned `<node-id>.<param>` override.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnedOverride {
    pub key: String,
    pub value: f64,
}

/// One owned media query with its overrides.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnedBreakpoint {
    pub query: MediaQuery,
    pub overrides: Vec<OwnedOverride>,
}

/// Ordered, owned breakpoints from a scene document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OwnedBreakpoints {
    entries: Vec<OwnedBreakpoint>,
}

impl OwnedBreakpoints {
    #[must_use]
    pub fn entries(&self) -> &[OwnedBreakpoint] {
        &self.entries
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The value of `key` (`<node-id>.<param>`) after every matching breakpoint, or `base`.
    #[must_use]
    pub fn resolve(&self, layout: &Layout, key: &str, base: f64) -> f64 {
        let mut value = base;
        for breakpoint in &self.entries {
            if layout.matches(&breakpoint.query) {
                for item in &breakpoint.overrides {
                    if item.key == key && item.value.is_finite() {
                        value = item.value;
                    }
                }
            }
        }
        value
    }

    /// [`Self::resolve`] for one node parameter.
    #[must_use]
    pub fn resolve_param(&self, layout: &Layout, node_id: &str, param: &str, base: f64) -> f64 {
        let mut value = base;
        for breakpoint in &self.entries {
            if layout.matches(&breakpoint.query) {
                for item in &breakpoint.overrides {
                    if item
                        .key
                        .split_once('.')
                        .is_some_and(|(node, name)| node == node_id && name == param)
                        && item.value.is_finite()
                    {
                        value = item.value;
                    }
                }
            }
        }
        value
    }
}

/// A scene document's resolved layout policy and breakpoints.
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentLayout {
    pub policy: SceneLayoutPolicy,
    pub breakpoints: OwnedBreakpoints,
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

fn anchor_position(text: &str) -> Result<AnchorPosition, Error> {
    Ok(match text {
        "start" => AnchorPosition::Start,
        "center" => AnchorPosition::Center,
        "end" => AnchorPosition::End,
        other => {
            let percent: f64 = other
                .strip_suffix('%')
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?;
            if !(0.0..=100.0).contains(&percent) {
                return Err(invalid());
            }
            AnchorPosition::Percent(percent)
        }
    })
}

fn anchor(document: &LayoutAnchor) -> Result<Anchor, Error> {
    Ok(Anchor {
        x: anchor_position(&document.x)?,
        y: anchor_position(&document.y)?,
    })
}

/// Media bounds must be absolute: viewport-relative units would make a query self-referential.
fn absolute_length(text: Option<&str>) -> Result<Option<Length>, Error> {
    text.map(|text| {
        let length = Length::parse(text).ok_or_else(invalid)?;
        match length {
            Length::Px(value) | Length::Dp(value) | Length::Rem(value) | Length::Cells(value)
                if value >= 0.0 =>
            {
                Ok(length)
            }
            _ => Err(invalid()),
        }
    })
    .transpose()
}

fn finite(value: Option<f64>) -> Result<Option<f64>, Error> {
    match value {
        Some(value) if !value.is_finite() || value <= 0.0 => Err(invalid()),
        other => Ok(other),
    }
}

fn media_query(document: &LayoutMediaQuery) -> Result<MediaQuery, Error> {
    Ok(MediaQuery {
        min_aspect: finite(document.min_aspect)?,
        max_aspect: finite(document.max_aspect)?,
        orientation: match document.orientation.as_deref() {
            None => None,
            Some("landscape") => Some(Orientation::Landscape),
            Some("portrait") => Some(Orientation::Portrait),
            Some(_) => return Err(invalid()),
        },
        min_width: absolute_length(document.min_width.as_deref())?,
        max_width: absolute_length(document.max_width.as_deref())?,
        min_height: absolute_length(document.min_height.as_deref())?,
        max_height: absolute_length(document.max_height.as_deref())?,
        min_scale: finite(document.min_scale)?,
        max_scale: finite(document.max_scale)?,
    })
}

/// Converts a validated document layout. Missing `fit` or `anchor` keep `default`, and a
/// document without `layout` yields `default` with no breakpoints.
///
/// # Errors
///
/// [`Error::Malformed`] for values the package validator would also reject (defence in depth
/// for layouts constructed in code).
pub fn document_layout(
    layout: Option<&SceneLayout>,
    default: SceneLayoutPolicy,
) -> Result<DocumentLayout, Error> {
    let Some(layout) = layout else {
        return Ok(DocumentLayout {
            policy: default,
            breakpoints: OwnedBreakpoints::default(),
        });
    };
    if layout.breakpoints.len() > ascii_package::MAX_LAYOUT_BREAKPOINTS {
        return Err(invalid());
    }
    let fit = match layout.fit.as_deref() {
        Some(text) => ObjectFit::parse(text).ok_or_else(invalid)?,
        None => default.fit,
    };
    let anchor = match &layout.anchor {
        Some(document) => anchor(document)?,
        None => default.anchor,
    };
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(layout.breakpoints.len())
        .map_err(|_| Error::AllocationFailed)?;
    for breakpoint in &layout.breakpoints {
        if breakpoint.set.is_empty() || breakpoint.set.len() > ascii_package::MAX_LAYOUT_OVERRIDES {
            return Err(invalid());
        }
        let mut overrides = Vec::new();
        overrides
            .try_reserve_exact(breakpoint.set.len())
            .map_err(|_| Error::AllocationFailed)?;
        for (key, &value) in &breakpoint.set {
            if !value.is_finite() || key.split_once('.').is_none() {
                return Err(invalid());
            }
            overrides.push(OwnedOverride {
                key: key.clone(),
                value,
            });
        }
        entries.push(OwnedBreakpoint {
            query: media_query(&breakpoint.when)?,
            overrides,
        });
    }
    Ok(DocumentLayout {
        policy: SceneLayoutPolicy { fit, anchor },
        breakpoints: OwnedBreakpoints { entries },
    })
}
