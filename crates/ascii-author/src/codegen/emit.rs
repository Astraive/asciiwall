//! Canonical JSON text for compiler output.
//!
//! The same input and compiler version must give the same bytes on every machine, so the text
//! is produced here rather than by a serializer whose map order depends on features: object
//! keys are sorted by their UTF-8 bytes, indentation is two spaces, lines end with LF and the
//! document ends with one newline. Arrays of scalars (an op, a register list, a constant pool)
//! stay on one line, which keeps ops readable one per line. Numbers are written by
//! `serde_json` (integers exactly; the only non-integers are built-in node parameters, written
//! with the shortest round-trip form). There are no timestamps, paths or locale-dependent text.

use serde_json::Value;

/// Serializes `value` canonically, with a trailing newline.
#[must_use]
pub fn canonical(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0);
    out.push('\n');
    out
}

fn is_scalar(value: &Value) -> bool {
    !matches!(value, Value::Array(_) | Value::Object(_))
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn write_scalar(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => out.push_str(&Value::String(text.clone()).to_string()),
        Value::Array(_) | Value::Object(_) => {}
    }
}

fn write_value(out: &mut String, value: &Value, depth: usize) {
    match value {
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
            } else if items.iter().all(is_scalar) {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    write_scalar(out, item);
                }
                out.push(']');
            } else {
                out.push_str("[\n");
                for (index, item) in items.iter().enumerate() {
                    indent(out, depth + 1);
                    write_value(out, item, depth + 1);
                    if index + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                indent(out, depth);
                out.push(']');
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
            out.push_str("{\n");
            for (index, key) in keys.iter().enumerate() {
                indent(out, depth + 1);
                write_scalar(out, &Value::String((*key).clone()));
                out.push_str(": ");
                if let Some(item) = map.get(*key) {
                    write_value(out, item, depth + 1);
                }
                if index + 1 < keys.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            indent(out, depth);
            out.push('}');
        }
        scalar => write_scalar(out, scalar),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_are_sorted_and_scalar_arrays_stay_inline() {
        let value = json!({
            "b": [1, 2, "x"],
            "a": { "z": null, "y": [] , "x": {} },
            "ops": [["ld.const", 0, 1], ["st.out", "intensity", 0]],
            "s": "é\"\n",
            "f": 0.4,
        });
        let text = canonical(&value);
        assert_eq!(
            text,
            "{\n  \"a\": {\n    \"x\": {},\n    \"y\": [],\n    \"z\": null\n  },\n  \"b\": [1, 2, \"x\"],\n  \"f\": 0.4,\n  \"ops\": [\n    [\"ld.const\", 0, 1],\n    [\"st.out\", \"intensity\", 0]\n  ],\n  \"s\": \"é\\\"\\n\"\n}\n"
        );
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, value);
        assert_eq!(canonical(&parsed), text);
    }
}
