//! What a command prints: the plain v1 output, or with `--json` one document in the envelope
//! `wt` uses, and the exit code.

use crate::error::{Error, Result, Warning};
use serde_json::{json, Value};

/// What a command produced.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Printed to stdout without `--json`. Empty: nothing.
    pub plain: String,
    /// `result` of the envelope.
    pub result: Value,
    pub warnings: Vec<Warning>,
}

/// One line of JSON the way Python's `json.dumps` writes it by default: `, ` and `: ` as
/// separators and non-ASCII escaped. `new` and `touch` printed exactly this in v1.
pub fn py_json(v: &Value) -> String {
    fn string(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
                c => {
                    for unit in c.encode_utf16(&mut [0; 2]) {
                        out.push_str(&format!("\\u{unit:04x}"));
                    }
                }
            }
        }
        out.push('"');
    }
    fn go(v: &Value, out: &mut String) {
        match v {
            Value::String(s) => string(s, out),
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    go(x, out);
                }
                out.push(']');
            }
            Value::Object(m) => {
                out.push('{');
                for (i, (k, x)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    string(k, out);
                    out.push_str(": ");
                    go(x, out);
                }
                out.push('}');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    go(v, &mut out);
    out
}

fn warnings_json(warnings: &[Warning]) -> Value {
    warnings.iter().map(|w| json!({"code": w.code, "message": w.message})).collect()
}

/// The envelope of a success.
pub fn envelope_ok(command: &str, outcome: &Outcome) -> Value {
    json!({"schema": 1, "ok": true, "command": command, "result": outcome.result,
           "warnings": warnings_json(&outcome.warnings)})
}

/// The envelope of a failure.
pub fn envelope_err(command: &str, e: &Error) -> Value {
    let mut error = json!({"code": e.code.as_str(), "exit": e.code.exit(), "message": e.message});
    if let Some(h) = &e.hint {
        error["hint"] = json!(h);
    }
    json!({"schema": 1, "ok": false, "command": command, "error": error})
}

/// Print the outcome and return the exit code. With `--json` stdout carries exactly one
/// document; messages for a person go to stderr either way.
pub fn emit(as_json: bool, command: &str, outcome: Result<Outcome>) -> i32 {
    match outcome {
        Ok(out) => {
            for w in &out.warnings {
                eprintln!("artifacts: warning: {}", w.message);
            }
            if as_json {
                println!("{}", envelope_ok(command, &out));
            } else if !out.plain.is_empty() {
                println!("{}", out.plain);
            }
            0
        }
        Err(e) => {
            eprintln!("artifacts: {}", e.message);
            if let Some(h) = &e.hint {
                eprintln!("  hint: {h}");
            }
            if as_json {
                println!("{}", envelope_err(command, &e));
            }
            e.code.exit()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a3_plain_json_is_what_python_printed() {
        let v =
            json!({"dir": "/home/user/a b", "n": 3, "ok": true, "none": null, "t": "Größe \"x\" 😀\n", "l": [1, "a"]});
        assert_eq!(
            py_json(&v),
            r#"{"dir": "/home/user/a b", "n": 3, "ok": true, "none": null, "t": "Gr\u00f6\u00dfe \"x\" \ud83d\ude00\n", "l": [1, "a"]}"#
        );
    }
}
