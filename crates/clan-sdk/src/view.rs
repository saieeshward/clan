// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a viewer does to `human/index.html` before showing it (spec §8, §23):
//! fill `{{key}}` bindings from `shared/data.yaml`, and inject
//! `window.__CLAN__ = {data, decisions}` for the page's own script. The
//! desktop viewer uses these functions, so a test that calls them sees the
//! page exactly as the viewer shows it.

use crate::container::ClanFile;

/// Replace each `{{key}}` (or `{{a.b.0}}` path) with its scalar value from
/// `data`. Unknown keys and unterminated braces are kept verbatim; a key that
/// names a list or map becomes empty.
pub fn resolve_bindings(html: &str, data: &serde_yaml::Value) -> String {
    // Byte-indexed scan — no Vec<char> allocation over the document.
    let mut output = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                let key = after[..end].trim();
                output.push_str(&resolve_key(key, data));
                rest = &after[end + 2..];
            }
            None => {
                // Unterminated braces: keep the remainder verbatim.
                output.push_str(&rest[start..]);
                return output;
            }
        }
    }
    output.push_str(rest);
    output
}

fn resolve_key(key: &str, data: &serde_yaml::Value) -> String {
    let mut current = data;
    for part in key.split('.') {
        current = match current {
            serde_yaml::Value::Mapping(m) => {
                match m.get(serde_yaml::Value::String(part.to_string())) {
                    Some(v) => v,
                    None => return format!("{{{{{key}}}}}"),
                }
            }
            serde_yaml::Value::Sequence(s) => {
                match part.parse::<usize>().ok().and_then(|i| s.get(i)) {
                    Some(v) => v,
                    None => return format!("{{{{{key}}}}}"),
                }
            }
            _ => return format!("{{{{{key}}}}}"),
        };
    }
    match current {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Number(n) => n.to_string(),
        serde_yaml::Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// `shared/data.yaml` of a file, or null.
pub fn data_of(clan: &ClanFile) -> serde_yaml::Value {
    clan.read_entry("shared/data.yaml")
        .ok()
        .and_then(|b| serde_yaml::from_slice(&b).ok())
        .unwrap_or(serde_yaml::Value::Null)
}

/// The decisions of `agent/decision-chain.yaml` as raw YAML (newest first,
/// unknown fields kept), or an empty list.
pub fn decisions_of(clan: &ClanFile) -> serde_yaml::Value {
    clan.read_entry("agent/decision-chain.yaml")
        .ok()
        .and_then(|b| serde_yaml::from_slice::<serde_yaml::Value>(&b).ok())
        .and_then(|c| c.get("decisions").cloned())
        .filter(serde_yaml::Value::is_sequence)
        .unwrap_or_else(|| serde_yaml::Value::Sequence(Vec::new()))
}

/// The object a page's script reads as `window.__CLAN__`: `{data, decisions}`,
/// as JSON that is safe inside a `<script>` element.
pub fn clan_json(data: &serde_yaml::Value, decisions: &serde_yaml::Value) -> String {
    let data = if data.is_null() {
        serde_json::Value::Object(Default::default())
    } else {
        serde_json::to_value(data).unwrap_or_default()
    };
    let decisions = serde_json::to_value(decisions).unwrap_or_default();
    let json = serde_json::json!({ "data": data, "decisions": decisions }).to_string();
    // A `</script>` or `<!--` inside a value must not end the element: `<`
    // only occurs inside JSON strings, where `\u003c` means the same.
    json.replace('<', "\\u003c")
}

/// Insert `<script>window.__CLAN__ = ...;</script>` before `</head>` (or
/// `<body`, or at the top of a fragment), ahead of the page's own scripts.
pub fn inject_clan_data(html: &str, clan_json: &str) -> String {
    let script_tag = format!("<script>window.__CLAN__ = {clan_json};</script>");
    // ASCII-only lowering keeps byte offsets valid in `html`.
    let lower = html.to_ascii_lowercase();
    if let Some(i) = lower.find("</head>") {
        format!("{}{script_tag}{}", &html[..i], &html[i..])
    } else if let Some(i) = lower.find("<body") {
        format!("{}{script_tag}{}", &html[..i], &html[i..])
    } else {
        format!("{script_tag}\n{html}")
    }
}

/// `human/index.html` with bindings filled and `window.__CLAN__` injected:
/// the page as the viewer shows it (before its own edit bridge and styles).
pub fn page(clan: &ClanFile) -> crate::Result<String> {
    let html = clan.read_entry_string("human/index.html")?;
    let data = data_of(clan);
    let resolved = resolve_bindings(&html, &data);
    Ok(inject_clan_data(
        &resolved,
        &clan_json(&data, &decisions_of(clan)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(src: &str) -> serde_yaml::Value {
        serde_yaml::from_str(src).unwrap()
    }

    #[test]
    fn bindings_resolve_scalars_and_paths() {
        let data = yaml("a: 1\nb: {c: x}\nl: [p, q]\nflag: true\n");
        assert_eq!(
            resolve_bindings("{{a}} {{ b.c }} {{l.1}} {{flag}} {{l}} {{nope}} {{x", &data),
            "1 x q true  {{nope}} {{x"
        );
    }

    #[test]
    fn injected_json_cannot_close_the_script() {
        let data = yaml("msg: '</script><script>alert(1)</script> <!-- x'\n");
        let json = clan_json(&data, &serde_yaml::Value::Sequence(vec![]));
        assert!(!json.contains("</script"), "{json}");
        assert!(!json.contains("<!--"), "{json}");
        // Still valid JSON with the same value.
        let back: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back["data"]["msg"],
            "</script><script>alert(1)</script> <!-- x"
        );
        assert_eq!(back["decisions"], serde_json::json!([]));
    }

    #[test]
    fn injection_goes_before_head_end_or_body() {
        let j = "{}";
        assert_eq!(
            inject_clan_data("<HTML><head></HEAD><body>", j),
            "<HTML><head><script>window.__CLAN__ = {};</script></HEAD><body>"
        );
        assert_eq!(
            inject_clan_data("<body>x", j),
            "<script>window.__CLAN__ = {};</script><body>x"
        );
        assert_eq!(
            inject_clan_data("<p>x</p>", j),
            "<script>window.__CLAN__ = {};</script>\n<p>x</p>"
        );
    }
}
