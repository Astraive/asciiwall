//! Accessible text, narrow/200-percent layout and focus order (ACC-003).
//!
//! These are pure models: they decide what a control announces, how a long (translated or RTL)
//! label wraps without truncation, and in which order focus moves. A native front end binds them;
//! no screen-reader or window-capture evidence is produced here.
//!
//! [`model`] (ACC-001) adds the control-semantics completeness model and modal focus lifecycle.

pub mod model;

use crate::locale::{Arg, Locale, MessageKey, ValidName, format_message};

/// Columns available after UI scaling: layouts at 200 percent have half the room.
#[must_use]
pub fn effective_columns(window_columns: usize, ui_scale: f64) -> usize {
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let columns = (window_columns as f64 / scale).floor() as usize;
    columns.max(1)
}

/// Wraps `text` to `columns` characters per line at word boundaries. Nothing is dropped or
/// ellipsized: an over-long word is split, so the full label stays readable and actionable.
#[must_use]
pub fn wrap_label(text: &str, columns: usize) -> Vec<String> {
    let columns = columns.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut len = 0usize;
    for word in text.split_whitespace() {
        let mut chars: Vec<char> = word.chars().collect();
        while chars.len() > columns {
            if len > 0 {
                lines.push(std::mem::take(&mut line));
                len = 0;
            }
            let rest = chars.split_off(columns);
            lines.push(chars.into_iter().collect());
            chars = rest;
        }
        let word_len = chars.len();
        if len > 0 && len + 1 + word_len > columns {
            lines.push(std::mem::take(&mut line));
            len = 0;
        }
        if len > 0 {
            line.push(' ');
            len += 1;
        }
        line.extend(chars);
        len += word_len;
    }
    if len > 0 {
        lines.push(line);
    }
    lines
}

/// Visual position of the control at `logical` index in a row of `count` controls. Focus order is
/// always logical (first to last); right-to-left locales mirror only where it is drawn.
#[must_use]
pub fn visual_index(logical: usize, count: usize, rtl: bool) -> usize {
    if rtl && logical < count {
        count - 1 - logical
    } else {
        logical
    }
}

/// A control as announced: label, full value and optional state, in that order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlAnnouncement {
    pub label: String,
    pub value: String,
}

impl ControlAnnouncement {
    /// Joins label and value in the announcement order `label: value`.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}: {}", self.label, self.value)
    }
}

/// Announces the UI-scale control with its full localized value.
#[must_use]
pub fn announce_ui_scale(locale: Locale, scale: f64) -> ControlAnnouncement {
    ControlAnnouncement {
        label: format_message(locale, MessageKey::NavSettings, &[]),
        value: format_message(
            locale,
            MessageKey::ScaleValue,
            &[("value", Arg::Decimal(scale, 2))],
        ),
    }
}

/// Announces a missing file by its validated display name only. The signature takes no path or
/// window title, so neither can appear in the announcement.
#[must_use]
pub fn announce_file_not_found(locale: Locale, name: &ValidName) -> String {
    format_message(
        locale,
        MessageKey::ErrorFileNotFound,
        &[("name", Arg::Name(name.clone()))],
    )
}
