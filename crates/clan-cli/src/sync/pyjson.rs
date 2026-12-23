// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! JSON exactly as Python's `json.dumps(x, sort_keys=True)` writes it.
//!
//! Python clansync signs `sha256(json.dumps(args, sort_keys=True))`, so a
//! signature only verifies on the other side if both write the same bytes:
//! `", "` and `": "` separators, sorted keys, and every character outside
//! printable ASCII escaped as `\uXXXX` (surrogate pairs above U+FFFF).

use serde_json::Value;
use sha2::{Digest, Sha256};

/// `json.dumps(v, sort_keys=True)`.
pub fn dumps(v: &Value) -> String {
    let mut out = String::new();
    write(&mut out, v);
    out
}

/// Python clansync's `H(*args)`: the hex SHA-256 of the sorted JSON of the
/// argument list.
pub fn h(args: &[Value]) -> String {
    sha256_hex(dumps(&Value::Array(args.to_vec())).as_bytes())
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn write(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if n.is_f64() {
                out.push_str(&py_float(n.as_f64().unwrap_or(0.0)));
            } else {
                out.push_str(&n.to_string());
            }
        }
        Value::String(s) => write_str(out, s),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write(out, x);
            }
            out.push(']');
        }
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_str(out, k);
                out.push_str(": ");
                write(out, &m[k]);
            }
            out.push('}');
        }
    }
}

fn py_float(f: f64) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else if f.fract() == 0.0 && f.abs() < 1e16 {
        format!("{f:.1}")
    } else {
        format!("{f}")
    }
}

fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(ch),
            _ => {
                let mut buf = [0u16; 2];
                for unit in ch.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Expected values were produced by CPython 3's json and hashlib.
    #[test]
    fn matches_python_dumps() {
        let v = json!(["change", "sai:ab", 1, {"z": 1, "a": [null, true, false]},
                       "naïve — 😀 \"q\"\n\t\u{1}\u{7f}/"]);
        assert_eq!(
            dumps(&v),
            r#"["change", "sai:ab", 1, {"a": [null, true, false], "z": 1}, "na\u00efve \u2014 \ud83d\ude00 \"q\"\n\t\u0001\u007f/"]"#
        );
    }

    #[test]
    fn matches_python_h() {
        let v = json!(["change", "sai:ab", 1, {"z": 1, "a": [null, true, false]},
                       "naïve — 😀 \"q\"\n\t\u{1}\u{7f}/"]);
        let args: Vec<Value> = v.as_array().unwrap().clone();
        assert_eq!(
            h(&args),
            "c978b6b43624f5c03b03bb2d24f39d858e8d8317ca5c6cf8aeaf234056d5824c"
        );
        assert_eq!(
            h(&[json!("join"), json!("00ff"), json!("abcd")]),
            "e40ad968879409f70d21d09848521bedc4560a8bcd991eb419689871272cbdbb"
        );
        let s = json!({"n": 1, "id": "x", "branch": "main", "budget": 6,
                       "members": {"sai": "aa"}, "order": ["sai"], "by": "aa"});
        assert_eq!(
            h(&[s]),
            "1f53b424aa188e3503df7a36fa21e585dd996b4637ec13cb1127713c395562dd"
        );
    }
}
