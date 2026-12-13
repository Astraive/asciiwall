//! Frozen exit-status taxonomy and deterministic batch precedence.
//!
//! The numeric codes, symbols and category names below are the machine contract documented in
//! `docs/cli/exit-codes-and-errors.md`. Human messages may localize; scripts depend on the exit
//! code, the error `category`, the stable error `code`, and the `schema_version`. Changing the
//! meaning of an existing code requires a major CLI contract revision.

use std::fmt;

/// Schema version of the single-object JSON result and of NDJSON stream records.
pub const MACHINE_SCHEMA_VERSION: u32 = 1;

/// Every exit status of the CLI contract. Code 1 is intentionally unassigned.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ExitCategory {
    Ok,
    Usage,
    Validation,
    Capability,
    Permission,
    Media,
    Graphics,
    Io,
    Controller,
    Cancelled,
    ResourceLimit,
    Conflict,
    Integrity,
    Network,
    Internal,
}

impl ExitCategory {
    /// All categories in ascending exit-code order.
    pub const ALL: [Self; 15] = [
        Self::Ok,
        Self::Usage,
        Self::Validation,
        Self::Capability,
        Self::Permission,
        Self::Media,
        Self::Graphics,
        Self::Io,
        Self::Controller,
        Self::Cancelled,
        Self::ResourceLimit,
        Self::Conflict,
        Self::Integrity,
        Self::Network,
        Self::Internal,
    ];

    /// The process exit status.
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Usage => 2,
            Self::Validation => 3,
            Self::Capability => 4,
            Self::Permission => 5,
            Self::Media => 6,
            Self::Graphics => 7,
            Self::Io => 8,
            Self::Controller => 9,
            Self::Cancelled => 10,
            Self::ResourceLimit => 11,
            Self::Conflict => 12,
            Self::Integrity => 13,
            Self::Network => 14,
            Self::Internal => 15,
        }
    }

    /// The machine category string reported in `error.category`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Usage => "usage",
            Self::Validation => "validation",
            Self::Capability => "capability",
            Self::Permission => "permission",
            Self::Media => "media",
            Self::Graphics => "graphics",
            Self::Io => "io",
            Self::Controller => "controller",
            Self::Cancelled => "cancelled",
            Self::ResourceLimit => "resource-limit",
            Self::Conflict => "conflict",
            Self::Integrity => "integrity",
            Self::Network => "network",
            Self::Internal => "internal",
        }
    }

    /// Maps an exit status to its category; unassigned codes (1 and 16..) return `None`.
    pub fn from_exit_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.exit_code() == code)
    }

    /// Maps a category string to its category; unknown strings return `None`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }

    /// Interprets a possibly unknown error `code` through its `category`, then its exit status.
    ///
    /// New error codes may be added within existing categories, so a consumer that does not
    /// recognize `code` must still be able to act on the category. Anything that cannot be
    /// interpreted at all is treated as `Internal` and never as success.
    pub fn interpret(category: &str, exit_status: Option<u8>) -> Self {
        Self::from_name(category)
            .filter(|c| *c != Self::Ok)
            .or_else(|| {
                exit_status
                    .and_then(Self::from_exit_code)
                    .filter(|c| *c != Self::Ok)
            })
            .unwrap_or(Self::Internal)
    }

    /// Batch precedence rank; lower ranks win. `None` for `Ok` and for cancellation, which is
    /// handled separately by [`batch_exit`].
    ///
    /// Order: usage (an invalid invocation never starts work), integrity/security, validation,
    /// conflict, resource, permission, capability, media, graphics, I/O, controller/network,
    /// internal.
    const fn precedence(self) -> Option<u8> {
        match self {
            Self::Ok | Self::Cancelled => None,
            Self::Usage => Some(0),
            Self::Integrity => Some(1),
            Self::Validation => Some(2),
            Self::Conflict => Some(3),
            Self::ResourceLimit => Some(4),
            Self::Permission => Some(5),
            Self::Capability => Some(6),
            Self::Media => Some(7),
            Self::Graphics => Some(8),
            Self::Io => Some(9),
            Self::Controller => Some(10),
            Self::Network => Some(11),
            Self::Internal => Some(12),
        }
    }
}

impl fmt::Display for ExitCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Collected outcome of a batch of independent items.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BatchOutcome {
    /// Category of every item failure, in any order.
    pub failures: Vec<ExitCategory>,
    /// Cancellation was observed before any output was committed.
    pub cancelled_before_commit: bool,
    /// An archive/package output was only partially produced.
    pub partial_archive: bool,
    /// Outputs that were fully committed; reported explicitly alongside a nonzero exit.
    pub completed_outputs: Vec<String>,
}

/// Deterministic batch exit status, independent of the order failures were observed in.
///
/// Cancellation before commit is always exit 10. Otherwise the highest-precedence failure wins.
/// A partial archive is never success: with no recorded failure it is reported as I/O (8).
/// Cancellation after commit began cannot retract published output and is ranked as `Io`
/// only when it caused a partial archive.
pub fn batch_exit(outcome: &BatchOutcome) -> ExitCategory {
    if outcome.cancelled_before_commit {
        return ExitCategory::Cancelled;
    }
    let mut best = outcome
        .failures
        .iter()
        .copied()
        .filter_map(|c| c.precedence().map(|rank| (rank, c)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, c)| c);
    if best.is_none() && outcome.failures.contains(&ExitCategory::Cancelled) {
        best = Some(ExitCategory::Cancelled);
    }
    match best {
        Some(category) => category,
        None if outcome.partial_archive => ExitCategory::Io,
        None => ExitCategory::Ok,
    }
}

/// Maximum characters of embedded text in a machine error message.
pub const MAX_MESSAGE_CHARS: usize = 4096;

/// Strips terminal control sequences and caps embedded text for machine output.
pub fn sanitize_text(text: &str) -> String {
    let mut clean = crate::diagnostic::strip_terminal_controls(text);
    if let Some((index, _)) = clean.char_indices().nth(MAX_MESSAGE_CHARS) {
        clean.truncate(index);
    }
    clean
}

/// Builds the version 1 JSON result object for a failed command.
///
/// `field` should be a manifest field path or package-relative name, never a full local path.
/// `completed_outputs` lists outputs committed before the failure.
pub fn error_result(
    command: &str,
    code: &str,
    category: ExitCategory,
    message: &str,
    field: Option<&str>,
    completed_outputs: &[String],
) -> serde_json::Value {
    let mut error = serde_json::json!({
        "code": sanitize_text(code),
        "category": category.name(),
        "message": sanitize_text(message),
        "retryable": false,
    });
    if let Some(field) = field {
        error["field"] = serde_json::Value::String(sanitize_text(field));
    }
    let mut result = serde_json::json!({
        "schema_version": MACHINE_SCHEMA_VERSION,
        "command": command,
        "status": "error",
        "error": error,
    });
    if !completed_outputs.is_empty() {
        result["completed_outputs"] = serde_json::json!(completed_outputs);
    }
    result
}

/// Serializes one NDJSON stream record (progress or result): exactly one line, no human text.
pub fn ndjson_record(kind: &str, payload: &serde_json::Value) -> String {
    let mut line = serde_json::to_string(&serde_json::json!({
        "schema_version": MACHINE_SCHEMA_VERSION,
        "type": kind,
        "data": payload,
    }))
    .unwrap_or_else(|_| String::from("{}"));
    line.push('\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_and_are_exact() {
        let expected = [0u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let actual: Vec<u8> = ExitCategory::ALL.iter().map(|c| c.exit_code()).collect();
        assert_eq!(actual, expected);
        for c in ExitCategory::ALL {
            assert_eq!(ExitCategory::from_exit_code(c.exit_code()), Some(c));
            assert_eq!(ExitCategory::from_name(c.name()), Some(c));
        }
        assert_eq!(ExitCategory::from_exit_code(1), None);
        assert_eq!(ExitCategory::from_exit_code(16), None);
    }

    #[test]
    fn unknown_codes_stay_category_interpretable() {
        assert_eq!(
            ExitCategory::interpret("validation", None),
            ExitCategory::Validation
        );
        assert_eq!(
            ExitCategory::interpret("future-category", Some(8)),
            ExitCategory::Io
        );
        assert_eq!(
            ExitCategory::interpret("future-category", Some(99)),
            ExitCategory::Internal
        );
        assert_eq!(ExitCategory::interpret("ok", None), ExitCategory::Internal);
    }

    #[test]
    fn precedence_is_order_independent() {
        let chain = [
            ExitCategory::Integrity,
            ExitCategory::Validation,
            ExitCategory::ResourceLimit,
            ExitCategory::Permission,
            ExitCategory::Capability,
            ExitCategory::Media,
            ExitCategory::Graphics,
            ExitCategory::Io,
            ExitCategory::Controller,
            ExitCategory::Internal,
        ];
        for start in 0..chain.len() {
            let mut failures = chain[start..].to_vec();
            failures.reverse();
            let outcome = BatchOutcome {
                failures,
                ..BatchOutcome::default()
            };
            assert_eq!(batch_exit(&outcome), chain[start]);
        }
    }

    #[test]
    fn cancellation_and_partial_archive_rules() {
        let cancelled = BatchOutcome {
            failures: vec![ExitCategory::Integrity],
            cancelled_before_commit: true,
            ..BatchOutcome::default()
        };
        assert_eq!(batch_exit(&cancelled).exit_code(), 10);
        let partial = BatchOutcome {
            partial_archive: true,
            ..BatchOutcome::default()
        };
        assert_eq!(batch_exit(&partial), ExitCategory::Io);
        assert_eq!(batch_exit(&BatchOutcome::default()), ExitCategory::Ok);
    }

    #[test]
    fn error_result_sanitizes_and_caps() {
        let hostile = format!("a\u{1b}]52;c;x\u{7}b{}", "z".repeat(10_000));
        let value = error_result(
            "package.import",
            "x.y",
            ExitCategory::Validation,
            &hostile,
            Some("assets[2].path"),
            &[],
        );
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("ab"));
        assert_eq!(message.chars().count(), MAX_MESSAGE_CHARS);
        assert!(!message.contains('\u{1b}'));
        assert_eq!(value["error"]["field"], "assets[2].path");
    }
}
