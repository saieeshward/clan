// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Human-view templates (spec §23).
//!
//! A template is a whole HTML page written into `human/index.html` once and
//! never edited after that. Two kinds of field fill it:
//!
//! - `{{clan.title}}` and `{{clan.brief}}` are filled once, when the template
//!   is rendered, from the manifest title and the brief in `agent/context.md`;
//! - every other `{{key}}` stays in the page and is filled live by the viewer
//!   from `shared/data.yaml`, and the page's script reads
//!   `window.__CLAN__ = {data, decisions}`, which the viewer injects.
//!
//! So a task file's view shows its current state and full history without
//! being re-rendered after each step. Built-in templates ship with the SDK
//! ([`BUILTIN`]); a repository adds kinds, or replaces a built-in one, with
//! `.clan/templates/<name>.html`, looked up from the file's folder up to the
//! repository root (the folder holding `.git`), nearest first.

use std::path::{Path, PathBuf};

use chrono::Utc;
use uuid::Uuid;

use crate::container::{ClanBuilder, ClanFile, MANIFEST_PATH};
use crate::error::{Error, Result};
use crate::manifest::{FileEntry, Lineage, ViewState};

/// Built-in templates: `(name, html)`.
pub const BUILTIN: &[(&str, &str)] = &[
    ("task", include_str!("../templates/task.html")),
    ("board", include_str!("../templates/board.html")),
];

/// Where a repository keeps its own templates, relative to any folder from
/// the file's up to the repository root.
pub const TEMPLATE_DIR: &str = ".clan/templates";

const HTML_PATH: &str = "human/index.html";
const TEXT_PATH: &str = "human/index.txt";

/// A template, ready to render.
#[derive(Debug, Clone)]
pub struct Template {
    pub name: String,
    pub html: String,
    /// The repository file it came from; `None` for a built-in template.
    pub path: Option<PathBuf>,
}

/// The built-in template called `name`.
pub fn builtin(name: &str) -> Option<Template> {
    BUILTIN
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(n, html)| Template {
            name: n.to_string(),
            html: html.to_string(),
            path: None,
        })
}

/// A template name is a plain file stem: letters, digits, `-` and `_`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The template folders that apply to `start` (a file or a folder), nearest
/// first: `.clan/templates` in its folder and in each parent, up to and
/// including the repository root. Outside a repository every parent counts.
pub fn template_dirs(start: &Path) -> Vec<PathBuf> {
    let base = if start.is_dir() {
        start.to_path_buf()
    } else {
        match start.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        }
    };
    let mut dir = base.canonicalize().unwrap_or(base);
    let mut dirs = Vec::new();
    loop {
        dirs.push(dir.join(TEMPLATE_DIR));
        if dir.join(".git").exists() {
            break;
        }
        match dir.parent() {
            Some(p) => dir = p.to_path_buf(),
            None => break,
        }
    }
    dirs
}

/// Find template `name` for a file at `start`: the nearest
/// `.clan/templates/<name>.html`, else the built-in one.
pub fn find(name: &str, start: &Path) -> Result<Template> {
    if !valid_name(name) {
        return Err(Error::Schema(format!(
            "template name {name:?} must be letters, digits, '-' or '_'"
        )));
    }
    let dirs = template_dirs(start);
    for dir in &dirs {
        let path = dir.join(format!("{name}.html"));
        if path.is_file() {
            let html = std::fs::read_to_string(&path)?;
            return Ok(Template {
                name: name.to_string(),
                html,
                path: Some(path),
            });
        }
    }
    builtin(name).ok_or_else(|| {
        let mut known: Vec<String> = available(start);
        known.dedup();
        Error::EntryNotFound(format!(
            "no template named {name:?} (looked for {TEMPLATE_DIR}/{name}.html up to the repository root; \
             known: {})",
            known.join(", ")
        ))
    })
}

/// Every template name that applies to `start`, built-in and repository,
/// sorted.
pub fn available(start: &Path) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN.iter().map(|(n, _)| n.to_string()).collect();
    for dir in template_dirs(start) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("html") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if valid_name(stem) {
                        names.push(stem.to_string());
                    }
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// The render-time fields of a file: `(title, brief)`.
///
/// `title` is the manifest title without a leading task id (the `task` data
/// key), so `T20 format_vars` becomes `format_vars`; `brief` is the first
/// paragraph under `# Task` in `agent/context.md`.
pub fn render_fields(clan: &ClanFile) -> (String, String) {
    let data: serde_yaml::Value = clan
        .read_entry("shared/data.yaml")
        .ok()
        .and_then(|b| serde_yaml::from_slice(&b).ok())
        .unwrap_or(serde_yaml::Value::Null);
    let title = clan.manifest().title.trim().to_string();
    let title = match data.get("task").and_then(scalar) {
        Some(id) if !id.is_empty() => match title.strip_prefix(id.as_str()) {
            Some(rest) if rest.is_empty() || rest.starts_with([' ', ':', '-', '\u{2014}']) => {
                let rest = rest.trim_start_matches([' ', ':', '-', '\u{2014}']);
                if rest.is_empty() {
                    title.clone()
                } else {
                    rest.to_string()
                }
            }
            _ => title,
        },
        _ => title,
    };
    let brief = clan
        .read_entry_string("agent/context.md")
        .map(|c| first_task_paragraph(&c))
        .unwrap_or_default();
    (title, brief)
}

fn scalar(v: &serde_yaml::Value) -> Option<String> {
    match v {
        serde_yaml::Value::String(s) => Some(s.trim().to_string()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The first paragraph after the `# Task` heading.
fn first_task_paragraph(context: &str) -> String {
    let mut lines = context.lines().skip_while(|l| l.trim() != "# Task").skip(1);
    let mut para = Vec::new();
    for line in lines.by_ref() {
        let t = line.trim();
        if t.is_empty() {
            if para.is_empty() {
                continue;
            }
            break;
        }
        if t.starts_with('#') {
            break;
        }
        para.push(t);
    }
    para.join("\n")
}

/// Fill the render-time `{{clan.*}}` fields of a template; every other
/// `{{key}}` is left for the viewer. Values are HTML-escaped.
pub fn fill(template: &str, title: &str, brief: &str) -> String {
    let mut out = String::with_capacity(template.len() + title.len() + brief.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        match after[..end].trim() {
            "clan.title" => out.push_str(&escape(title)),
            "clan.brief" => out.push_str(&escape(brief)),
            _ => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// `human/index.txt` for a template view: what is fixed at render time, and
/// where the live part is.
pub fn plain_text(clan: &ClanFile, brief: &str) -> String {
    let title = clan.manifest().title.trim();
    let mut txt = format!("{title}\n{}\n", "=".repeat(title.chars().count()));
    if !brief.is_empty() {
        txt.push_str(&format!("\n{brief}\n"));
    }
    txt.push_str(
        "\nThis view is live. Open the file in the CLAN viewer to see its current\n\
         state and who did what, or run `clan read data <file>` and\n\
         `clan read chain <file>`.\n",
    );
    txt
}

/// Render `template` into `clan` as a new generation (new id and lineage,
/// like `clan render`). Returns `None` when the file already holds exactly
/// this view, so re-running changes no bytes. Records no decision.
pub fn apply(clan: &ClanFile, template: &Template) -> Result<Option<Vec<u8>>> {
    write(clan, template, true)
}

/// Like [`apply`], but keeps the manifest's id, timestamps and lineage: for a
/// file being created right now.
pub fn apply_in_place(clan: &ClanFile, template: &Template) -> Result<Option<Vec<u8>>> {
    write(clan, template, false)
}

/// True when `clan` already holds the view `template` would render.
pub fn is_current(clan: &ClanFile, template: &Template) -> bool {
    let (html, txt) = rendered(clan, template);
    current(clan, template, &html, &txt)
}

fn rendered(clan: &ClanFile, template: &Template) -> (String, String) {
    let (title, brief) = render_fields(clan);
    (
        fill(&template.html, &title, &brief),
        plain_text(clan, &brief),
    )
}

fn current(clan: &ClanFile, template: &Template, html: &str, txt: &str) -> bool {
    let m = clan.manifest();
    let source = ViewState::template_source(&template.name);
    m.view
        .as_ref()
        .is_some_and(|v| v.present && v.source.as_deref() == Some(source.as_str()))
        && m.file_by_path(HTML_PATH).is_some()
        && m.file_by_path(TEXT_PATH).is_some()
        && clan.read_entry(HTML_PATH).ok().as_deref() == Some(html.as_bytes())
        && clan.read_entry(TEXT_PATH).ok().as_deref() == Some(txt.as_bytes())
}

fn write(clan: &ClanFile, template: &Template, new_generation: bool) -> Result<Option<Vec<u8>>> {
    let (html, txt) = rendered(clan, template);
    if current(clan, template, &html, &txt) {
        return Ok(None);
    }

    let manifest = clan.manifest();
    let mut next = manifest.clone();
    if new_generation {
        next.id = Uuid::new_v4().to_string();
        next.updated_at = Utc::now().to_rfc3339();
        next.lineage = Some(Lineage {
            parent_id: manifest.id.clone(),
            parent_uri: format!("file:///unknown/{}.clan", manifest.id),
            parent_sha256: Some(clan.sha256()),
            delta: format!("rendered template {} (clan render)", template.name),
            parents: Vec::new(),
            merge: false,
        });
    }
    next.view = Some(ViewState {
        present: true,
        renderable: true,
        stale: false,
        source: Some(ViewState::template_source(&template.name)),
    });
    for (id, path, role, ct) in [
        ("human-view", HTML_PATH, "human-view", "text/html"),
        ("human-text", TEXT_PATH, "human-text", "text/plain"),
    ] {
        if next.file_by_path(path).is_none() {
            next.files.push(FileEntry {
                id: id.into(),
                path: path.into(),
                role: role.into(),
                content_type: ct.into(),
                priority: Some(1),
                sha256: None,
            });
        }
    }

    let mut builder = ClanBuilder::new(next);
    for (path, bytes) in clan.read_all_entries()? {
        if path == MANIFEST_PATH || path == HTML_PATH || path == TEXT_PATH {
            continue;
        }
        builder.add_entry(path, bytes);
    }
    builder.add_entry(HTML_PATH, html.into_bytes());
    builder.add_entry(TEXT_PATH, txt.into_bytes());
    builder.build().map(Some)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::create::{create, CreateOptions};

    fn task_file(title: &str, brief: &str, data: serde_json::Value) -> ClanFile {
        let bytes = create(CreateOptions {
            title: title.into(),
            brief: brief.into(),
            document_type: None,
            no_render: true,
            schema: None,
        })
        .unwrap();
        let clan = ClanFile::from_bytes(bytes).unwrap();
        ClanFile::from_bytes(crate::pack::patch_data(&clan, &data, None).unwrap()).unwrap()
    }

    fn t20() -> ClanFile {
        task_file(
            "T20 format_vars",
            "Per SPEC.md Round 2: variables & functions <as> name(a, b).",
            serde_json::json!({"task": "T20", "status": "open", "owner": "none"}),
        )
    }

    #[test]
    fn render_fields_strip_the_task_id_and_take_the_first_brief_paragraph() {
        let (title, brief) = render_fields(&t20());
        assert_eq!(title, "format_vars");
        assert_eq!(
            brief,
            "Per SPEC.md Round 2: variables & functions <as> name(a, b)."
        );
        // No task key: the title is kept whole.
        let plain = task_file("Report", "b", serde_json::json!({"x": 1}));
        assert_eq!(render_fields(&plain).0, "Report");
        // A title that only shares a prefix with the id is kept.
        let odd = task_file("T200 x", "b", serde_json::json!({"task": "T20"}));
        assert_eq!(render_fields(&odd).0, "T200 x");
    }

    #[test]
    fn first_paragraph_stops_at_a_blank_line_or_heading() {
        let ctx = "intro\n# Task\n\nline one\nline two\n\nsecond para\n";
        assert_eq!(first_task_paragraph(ctx), "line one\nline two");
        assert_eq!(first_task_paragraph("# Task\nonly\n## Next\nx"), "only");
        assert_eq!(first_task_paragraph("no task heading"), "");
    }

    #[test]
    fn fill_replaces_only_clan_fields_and_escapes_them() {
        let out = fill(
            "<t>{{clan.title}}</t>{{ clan.brief }}|{{status}}|{{clan.other}}|{{open",
            "a<b",
            "\"q\" & r",
        );
        assert_eq!(
            out,
            "<t>a&lt;b</t>&quot;q&quot; &amp; r|{{status}}|{{clan.other}}|{{open"
        );
    }

    #[test]
    fn builtin_task_template_fills_and_keeps_live_bindings() {
        let clan = t20();
        let bytes = apply(&clan, &builtin("task").unwrap()).unwrap().unwrap();
        let out = ClanFile::from_bytes(bytes).unwrap();
        let html = out.read_entry_string(HTML_PATH).unwrap();
        assert!(!html.contains("{{clan."), "render-time fields are filled");
        assert!(html.contains("<title>format_vars</title>"), "{html}");
        assert!(html.contains("variables &amp; functions &lt;as&gt;"));
        for key in ["task", "status", "owner", "files", "symbols", "needs"] {
            assert!(
                html.contains(&format!("{{{{{key}}}}}")),
                "{{{{{key}}}}} kept"
            );
        }
        let view = out.manifest().view.as_ref().unwrap();
        assert_eq!(view.source.as_deref(), Some("template:task"));
        assert_eq!(view.template(), Some("task"));
        assert!(view.present && !view.stale);
        let txt = out.read_entry_string(TEXT_PATH).unwrap();
        assert!(
            txt.starts_with("T20 format_vars\n===============\n"),
            "{txt}"
        );
        assert!(crate::validate(&out).is_valid());
        // Rendering records no decision.
        assert_eq!(
            out.read_entry("agent/decision-chain.yaml").unwrap(),
            clan.read_entry("agent/decision-chain.yaml").unwrap()
        );
        assert_eq!(
            out.manifest().lineage.as_ref().unwrap().parent_id,
            clan.manifest().id
        );
    }

    #[test]
    fn rerendering_changes_no_bytes() {
        let tpl = builtin("task").unwrap();
        let once = ClanFile::from_bytes(apply(&t20(), &tpl).unwrap().unwrap()).unwrap();
        assert!(is_current(&once, &tpl));
        assert!(
            apply(&once, &tpl).unwrap().is_none(),
            "second render is a no-op"
        );
        assert!(apply_in_place(&once, &tpl).unwrap().is_none());

        // A data change does not make a template view stale or out of date:
        // the viewer fills it live.
        let next = ClanFile::from_bytes(
            crate::pack::patch_data(&once, &serde_json::json!({"status": "done"}), None).unwrap(),
        )
        .unwrap();
        assert!(!next.manifest().view.as_ref().unwrap().stale);
        assert!(apply(&next, &tpl).unwrap().is_none());

        // A changed brief (render-time input) re-renders.
        let ctx = crate::pack::patch_context(&next, "# Task\n\nnew brief\n", false).unwrap();
        let ctx = ClanFile::from_bytes(ctx).unwrap();
        let again = ClanFile::from_bytes(apply(&ctx, &tpl).unwrap().unwrap()).unwrap();
        assert!(again
            .read_entry_string(HTML_PATH)
            .unwrap()
            .contains("new brief"));
    }

    #[test]
    fn in_place_keeps_identity() {
        let clan = t20();
        let out = ClanFile::from_bytes(
            apply_in_place(&clan, &builtin("task").unwrap())
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out.manifest().id, clan.manifest().id);
        assert_eq!(out.manifest().updated_at, clan.manifest().updated_at);
    }

    #[test]
    fn lookup_prefers_the_nearest_repo_template_and_stops_at_the_repo_root() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path();
        let repo = outer.join("repo");
        let tasks = repo.join("tasks");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(tasks.join(".clan/templates")).unwrap();
        std::fs::create_dir_all(repo.join(".clan/templates")).unwrap();
        std::fs::create_dir_all(outer.join(".clan/templates")).unwrap();
        let file = tasks.join("T01.clan");

        // Nothing in the repo: the built-in one.
        let t = find("task", &file).unwrap();
        assert!(t.path.is_none());
        assert_eq!(t.html, builtin("task").unwrap().html);

        // Repo root overrides the built-in; a nearer folder overrides that.
        std::fs::write(repo.join(".clan/templates/task.html"), "root").unwrap();
        assert_eq!(find("task", &file).unwrap().html, "root");
        std::fs::write(tasks.join(".clan/templates/task.html"), "near").unwrap();
        assert_eq!(find("task", &file).unwrap().html, "near");

        // New kinds; nothing above the repository root counts.
        std::fs::write(repo.join(".clan/templates/bug.html"), "bug").unwrap();
        std::fs::write(outer.join(".clan/templates/outside.html"), "x").unwrap();
        assert_eq!(find("bug", &file).unwrap().html, "bug");
        assert!(find("outside", &file).is_err());
        assert_eq!(available(&file), vec!["board", "bug", "task"]);

        // Names are file stems only.
        assert!(find("../task", &file).is_err());
        assert!(find("", &file).is_err());
        let err = find("nope", &file).unwrap_err().to_string();
        assert!(err.contains("known: board, bug, task"), "{err}");
    }
}
