use std::borrow::Cow;
use std::io::{self, Write};

/// A stable exit category and a terminal-safe human explanation.
#[derive(Debug)]
pub struct CliError {
    pub exit: u8,
    pub code: Cow<'static, str>,
    pub category: &'static str,
    pub message: Cow<'static, str>,
    /// Optional deterministic `result` object reported with a failed JSON status.
    pub result: Option<serde_json::Value>,
}

impl CliError {
    pub fn usage(message: &'static str) -> Self {
        Self::new(2, "cli.usage", "usage", message)
    }

    pub fn validation(message: &'static str) -> Self {
        Self::new(3, "cli.validation", "validation", message)
    }

    pub fn capability(message: &'static str) -> Self {
        Self::new(4, "cli.capability-unavailable", "capability", message)
    }
    pub fn graphics(message: &'static str) -> Self {
        Self::new(7, "cli.graphics", "graphics", message)
    }

    pub fn permission(message: &'static str) -> Self {
        Self::new(5, "cli.permission-denied", "permission", message)
    }

    pub fn io(message: &'static str) -> Self {
        Self::new(8, "cli.io", "io", message)
    }
    pub fn media(message: &'static str) -> Self {
        Self::new(6, "cli.media", "media", message)
    }

    /// A capability failure whose message names build-specific facts such as an encoder list.
    pub fn capability_detail(message: String, result: Option<serde_json::Value>) -> Self {
        Self {
            exit: 4,
            code: Cow::Borrowed("cli.capability-unavailable"),
            category: "capability",
            message: Cow::Owned(message),
            result,
        }
    }

    pub fn cancelled(message: &'static str) -> Self {
        Self::new(10, "cli.cancelled", "cancelled", message)
    }

    pub fn resource(message: &'static str) -> Self {
        Self::new(11, "cli.resource-limit", "resource-limit", message)
    }

    /// Package conflict (exit 12): identity, version or active-reference conflicts.
    pub fn conflict(
        code: impl Into<Cow<'static, str>>,
        message: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self::dynamic(12, code, "conflict", message)
    }

    /// Integrity failure (exit 13): hash, size or digest verification failed.
    pub fn integrity(
        code: impl Into<Cow<'static, str>>,
        message: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self::dynamic(13, code, "integrity", message)
    }

    /// Explicit optional network operation failed (exit 14).
    pub fn network(
        code: impl Into<Cow<'static, str>>,
        message: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self::dynamic(14, code, "network", message)
    }

    /// Error with a caller-computed stable code and message.
    pub fn dynamic(
        exit: u8,
        code: impl Into<Cow<'static, str>>,
        category: &'static str,
        message: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            exit,
            code: code.into(),
            category,
            message: message.into(),
            result: None,
        }
    }

    fn new(exit: u8, code: &'static str, category: &'static str, message: &'static str) -> Self {
        Self::dynamic(exit, code, category, message)
    }
}

/// Removes CSI, OSC, DCS, SOS, PM, and APC sequences, including their C1 forms.
/// Newlines and tabs are retained for help/diagnostic layout; other controls and bidi controls
/// are removed. Unterminated control strings consume the rest of the text.
pub fn strip_terminal_controls(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']') => skip_control_string(&mut chars, true),
                Some('P' | 'X' | '^' | '_') => skip_control_string(&mut chars, false),
                Some(next) if ('\u{20}'..='\u{2f}').contains(&next) => {
                    for part in chars.by_ref() {
                        if !('\u{20}'..='\u{2f}').contains(&part) {
                            break;
                        }
                    }
                }
                Some(_) | None => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            '\u{9d}' => skip_control_string(&mut chars, true),
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => skip_control_string(&mut chars, false),
            '\n' | '\t' => output.push(ch),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => {}
            _ if ch.is_control() => {}
            _ => output.push(ch),
        }
    }
    output
}

fn skip_csi(chars: &mut std::str::Chars<'_>) {
    for ch in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&ch) {
            break;
        }
    }
}

fn skip_control_string(chars: &mut std::str::Chars<'_>, bell_terminates: bool) {
    let mut previous_escape = false;
    for ch in chars.by_ref() {
        if ch == '\u{9c}' || (bell_terminates && ch == '\u{07}') || (previous_escape && ch == '\\')
        {
            break;
        }
        previous_escape = ch == '\u{1b}';
    }
}

pub fn print_error(
    error: &CliError,
    json: bool,
    command: &'static str,
    stdout: &mut impl Write,
) -> io::Result<()> {
    let mut message = strip_terminal_controls(&error.message);
    if let Some((index, _)) = message.char_indices().nth(4096) {
        message.truncate(index);
    }
    if json {
        let result = serde_json::json!({
            "schema_version": 1,
            "command": command,
            "status": "error",
            "error": {
                "code": error.code,
                "category": error.category,
                "message": message,
                "retryable": false
            },
            "result": error.result.clone().unwrap_or(serde_json::Value::Null)
        });
        serde_json::to_writer(&mut *stdout, &result)?;
        writeln!(stdout)?;
        stdout.flush()
    } else {
        let stderr = io::stderr();
        let mut stream = stderr.lock();
        writeln!(stream, "{message}")?;
        stream.flush()
    }
}

pub fn print_help(text: &str, stdout: &mut impl Write) -> io::Result<()> {
    write!(stdout, "{}", strip_terminal_controls(text))?;
    stdout.flush()
}

#[cfg(test)]
mod tests {
    use super::{CliError, strip_terminal_controls};
    use crate::error::ExitCategory;

    #[test]
    fn every_constructor_matches_the_frozen_taxonomy() {
        let errors = [
            CliError::usage("m"),
            CliError::validation("m"),
            CliError::capability("m"),
            CliError::permission("m"),
            CliError::media("m"),
            CliError::graphics("m"),
            CliError::io("m"),
            CliError::cancelled("m"),
            CliError::resource("m"),
            CliError::conflict("c.x", "m"),
            CliError::integrity("c.x", "m"),
            CliError::network("c.x", "m"),
            CliError::capability_detail("m".into(), None),
        ];
        for error in errors {
            let category = ExitCategory::from_exit_code(error.exit).expect("assigned exit code");
            assert_eq!(category.name(), error.category, "{}", error.code);
            assert_ne!(category, ExitCategory::Ok);
        }
    }

    #[test]
    fn strips_sgr_osc_clipboard_c1_and_bidi_controls() {
        let hostile = concat!(
            "before",
            "\x1b]52;c;secret\x07",
            "after ",
            "\x1b[31m",
            "red",
            "\x1b[0m",
            "\u{9d}0;title\u{9c}",
            "\u{202e}",
            "!"
        );
        assert_eq!(strip_terminal_controls(hostile), "beforeafter red!");
    }

    #[test]
    fn unterminated_control_strings_do_not_leak_their_payload() {
        assert_eq!(strip_terminal_controls("safe\x1b]0;untrusted"), "safe");
        assert_eq!(strip_terminal_controls("safe\u{90}payload"), "safe");
    }
}
