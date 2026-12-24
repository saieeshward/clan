// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `clan board`: one page over every task file in a folder (spec §24.6).
//!
//! For each task: its status and owner, who created, built and finished it,
//! how long it waited and how long the work took, and anything that needs a
//! look (released, taken over, flagged, a race, reopened, or a claim gone
//! quiet). Per person: their clan agents and what they did.
//!
//! The board is a **snapshot**: it is computed from the files alone, never
//! from the clock or the file system's times, so the same files always give
//! the same bytes. "Quiet" is measured against the newest step recorded in
//! any task (`as_of`), not against now. Re-run it to refresh. It changes
//! whenever any task does, so it is not meant to be committed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_yaml::Value;

use crate::agents;
use crate::container::{ClanBuilder, ClanFile, MANIFEST_PATH};
use crate::error::Result;
use crate::manifest::{FileEntry, ViewState};
use crate::template::{self, Template};

/// Seconds a claim may go without a recorded step before it counts as quiet,
/// unless the task has its own `lease` key.
pub const DEFAULT_LEASE_SECS: i64 = 600;

/// The computed board: what `shared/data.yaml` of a board file holds.
#[derive(Debug, Clone, Serialize)]
pub struct Board {
    /// Always `tasks`: marks a board file.
    pub board: String,
    /// The folder scanned, as given.
    pub source: String,
    /// The newest step recorded in any task: the snapshot's time.
    pub as_of: Option<String>,
    pub counts: BTreeMap<String, usize>,
    pub people: Vec<Person>,
    pub tasks: Vec<BoardTask>,
    /// Files that could not be read, with the reason.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreadable: Vec<String>,
}

/// One person and their clan agents.
#[derive(Debug, Clone, Serialize)]
pub struct Person {
    pub person: String,
    pub agents: Vec<String>,
    /// Tasks this person finished (by any of their agents).
    pub done: usize,
    /// Tasks this person built.
    pub built: usize,
    /// Tasks this person holds now (claimed, not done).
    pub holds: usize,
    /// Steps recorded across all tasks.
    pub steps: usize,
}

/// One task.
#[derive(Debug, Clone, Serialize)]
pub struct BoardTask {
    pub task: String,
    pub title: String,
    /// Path relative to the scanned folder.
    pub file: String,
    pub status: String,
    pub owner: String,
    pub needs: String,
    pub created_by: Option<String>,
    pub created_at: Option<String>,
    pub built_by: Option<String>,
    pub done_by: Option<String>,
    pub done_at: Option<String>,
    /// Seconds from creation to the first claim.
    pub wait_s: Option<i64>,
    /// Seconds from the finishing claim to done.
    pub work_s: Option<i64>,
    pub steps: usize,
    pub agents: Vec<String>,
    pub last_at: Option<String>,
    pub last_agent: Option<String>,
    pub last_action: Option<String>,
    pub trouble: Vec<Trouble>,
}

/// Something about a task that needs a look.
#[derive(Debug, Clone, Serialize)]
pub struct Trouble {
    /// `released`, `took over`, `flagged`, `race`, `reopened` or `quiet`.
    pub kind: String,
    pub agent: String,
    pub action: String,
    pub at: String,
}

/// One decision, as the board reads it.
#[derive(Debug, Clone)]
struct Step {
    agent: String,
    action: String,
    at: String,
    when: Option<DateTime<Utc>>,
}

/// Scan `dir` recursively (skipping dot folders) and build the board. Only
/// files whose shared data has a `task` key count; fork branches
/// (`X/*.clan` next to `X.clan`) are skipped.
pub fn collect(dir: &Path, source: &str, lease_secs: Option<i64>) -> Board {
    collect_with_log(dir, source, lease_secs, None)
}

/// [`collect`], with each task's status and owner taken from `log` (task id
/// -> (status, owner)) where it has an entry: in a clan sync session the
/// clan log decides who holds a task and task files only mirror it, so a
/// file that lags cannot mislead the board.
pub fn collect_with_log(
    dir: &Path,
    source: &str,
    lease_secs: Option<i64>,
    log: Option<&BTreeMap<String, (String, String)>>,
) -> Board {
    let mut files = BTreeSet::new();
    walk(dir, &mut files);
    let mut tasks = Vec::new();
    let mut unreadable = Vec::new();
    for path in files {
        if is_branch(&path) {
            continue;
        }
        let rel = rel_path(dir, &path);
        match ClanFile::open(&path) {
            Ok(clan) => {
                if let Some(mut t) = read_task(&clan, rel) {
                    if let Some((status, owner)) = log.and_then(|l| l.get(&t.task.task)) {
                        t.task.status = status.clone();
                        t.task.owner = owner.clone();
                        if status == "done" {
                            t.task.done_by = Some(owner.clone());
                        } else {
                            t.task.done_by = None;
                            t.task.done_at = None;
                        }
                    }
                    tasks.push(t);
                }
            }
            Err(e) => unreadable.push(format!("{rel}: {e}")),
        }
    }
    build(
        source,
        tasks,
        unreadable,
        lease_secs.unwrap_or(DEFAULT_LEASE_SECS),
    )
}

fn walk(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("clan") {
            out.insert(path);
        }
    }
}

fn is_branch(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    match (dir.file_name(), dir.parent()) {
        (Some(name), Some(above)) => {
            let mut base = name.to_os_string();
            base.push(".clan");
            above.join(base).is_file()
        }
        _ => false,
    }
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Partial (half-built) task record: everything but the as_of-relative parts.
struct Read {
    task: BoardTask,
    log: Vec<Step>,
    lease: Option<i64>,
}

fn read_task(clan: &ClanFile, file: String) -> Option<Read> {
    let data = crate::view::data_of(clan);
    let id = text(data.get("task")).filter(|s| !s.is_empty())?;
    let (title, _) = template::render_fields(clan);
    let field = |k: &str| text(data.get(k)).unwrap_or_else(|| "none".into());

    // Oldest first; the chain is stored newest first, so reverse before the
    // stable sort to keep same-time steps in the order they were written.
    let mut log: Vec<Step> = match crate::view::decisions_of(clan) {
        Value::Sequence(seq) => seq
            .iter()
            .rev()
            .filter_map(|d| {
                let action = text(d.get("action"))?;
                let at = text(d.get("timestamp")).unwrap_or_default();
                Some(Step {
                    agent: text(d.get("agent")).unwrap_or_else(|| "?".into()),
                    when: DateTime::parse_from_rfc3339(&at)
                        .ok()
                        .map(|t| t.with_timezone(&Utc)),
                    action,
                    at,
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    log.sort_by_key(|s| s.when);

    let owner = field("owner");
    let status = field("status");
    let claimed = |s: &Step| starts_with_word(&s.action, &["claimed", "took over"]);
    // "done"; older task files said "closed T01" or "finished".
    let done = |s: &Step| {
        has_word(&s.action, "done") || starts_with_word(&s.action, &["closed", "finished"])
    };

    // The claim that led to the finish: the owner's latest claim, and the
    // first done after it (as in the task template).
    let (mut claim, mut fin): (Option<&Step>, Option<&Step>) = (None, None);
    for s in &log {
        if claimed(s) && s.agent == owner {
            claim = Some(s);
            fin = None;
        }
        if done(s) && claim.is_some() && fin.is_none() {
            fin = Some(s);
        }
    }
    let secs = |a: &Step, b: &Step| match (a.when, b.when) {
        (Some(a), Some(b)) => Some((b - a).num_milliseconds().div_euclid(1000).max(0)),
        _ => None,
    };
    let created = log.first();
    let first_claim = log.iter().find(|s| claimed(s));
    let wait_s = match (created, first_claim) {
        (Some(c), Some(f)) => secs(c, f),
        _ => None,
    };
    let work_s = match (claim, fin) {
        (Some(c), Some(f)) => secs(c, f),
        _ => None,
    };
    let last_done = log.iter().rev().find(|s| done(s));
    let done_step = fin.or(if status == "done" { last_done } else { None });
    let built_by = log
        .iter()
        .rev()
        .find(|s| starts_with_word(&s.action, &["built"]))
        .map(|s| s.agent.clone())
        .or_else(|| fin.and(claim).map(|c| c.agent.clone()))
        .or_else(|| done_step.map(|s| s.agent.clone()));

    let mut agents_seen = Vec::new();
    for s in &log {
        if !agents_seen.contains(&s.agent) {
            agents_seen.push(s.agent.clone());
        }
    }
    let trouble = log
        .iter()
        .filter_map(|s| {
            trouble_kind(&s.action).map(|kind| Trouble {
                kind: kind.into(),
                agent: s.agent.clone(),
                action: s.action.clone(),
                at: s.at.clone(),
            })
        })
        .collect();
    let last = log.last();
    let lease = data.get("lease").and_then(Value::as_i64);

    Some(Read {
        task: BoardTask {
            task: id,
            title,
            file,
            status,
            owner,
            needs: field("needs"),
            created_by: created.map(|s| s.agent.clone()),
            created_at: created.map(|s| s.at.clone()),
            built_by,
            done_by: done_step.map(|s| s.agent.clone()),
            done_at: done_step.map(|s| s.at.clone()),
            wait_s,
            work_s,
            steps: log.len(),
            agents: agents_seen,
            last_at: last.map(|s| s.at.clone()),
            last_agent: last.map(|s| s.agent.clone()),
            last_action: last.map(|s| s.action.clone()),
            trouble,
        },
        log,
        lease,
    })
}

/// Case-insensitive: `action` starts with one of `words` as whole words.
fn starts_with_word(action: &str, words: &[&str]) -> bool {
    let a = action.trim().to_lowercase();
    words.iter().any(|w| {
        a.strip_prefix(w)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

/// Case-insensitive: `word` appears in `action` as a whole word.
fn has_word(action: &str, word: &str) -> bool {
    action
        .to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|w| w == word)
}

fn trouble_kind(action: &str) -> Option<&'static str> {
    let a = action.to_lowercase();
    if starts_with_word(&a, &["took over"]) {
        Some("took over")
    } else if a.contains("releas") {
        Some("released")
    } else if a.contains("reopen") {
        Some("reopened")
    } else if a.contains("race") {
        Some("race")
    } else if a.contains("flag") {
        Some("flagged")
    } else {
        None
    }
}

fn natural_key(id: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let (mut text, mut digits) = (String::new(), String::new());
    for c in id.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            if !digits.is_empty() {
                out.push((
                    std::mem::take(&mut text),
                    digits.parse().unwrap_or(u64::MAX),
                ));
                digits.clear();
            }
            text.push(c);
        }
    }
    out.push((text, digits.parse().unwrap_or(0)));
    out
}

fn build(source: &str, reads: Vec<Read>, unreadable: Vec<String>, lease: i64) -> Board {
    // The snapshot's time: the newest step anywhere.
    let as_of = reads
        .iter()
        .flat_map(|r| r.log.iter())
        .filter(|s| s.when.is_some())
        .max_by_key(|s| s.when)
        .map(|s| (s.when.unwrap(), s.at.clone()));

    let mut people: BTreeMap<String, Person> = BTreeMap::new();
    let mut tasks = Vec::new();
    let mut counts: BTreeMap<String, usize> = ["open", "claimed", "done"]
        .iter()
        .map(|s| (s.to_string(), 0))
        .collect();
    for Read {
        mut task,
        log,
        lease: own_lease,
    } in reads
    {
        for s in &log {
            if let Some(p) = person_of(&mut people, &s.agent) {
                p.steps += 1;
                if !p.agents.contains(&s.agent) {
                    p.agents.push(s.agent.clone());
                }
            }
        }
        if let Some(p) = task
            .done_by
            .as_deref()
            .and_then(|a| person_of(&mut people, a))
        {
            p.done += 1;
        }
        if let Some(p) = task
            .built_by
            .as_deref()
            .and_then(|a| person_of(&mut people, a))
        {
            p.built += 1;
        }
        if task.status == "claimed" && task.owner != "none" {
            if let Some(p) = person_of(&mut people, &task.owner) {
                p.holds += 1;
                if !p.agents.contains(&task.owner) {
                    p.agents.push(task.owner.clone());
                }
            }
            // A claim with no step recorded for longer than its lease, as of
            // the newest step anywhere.
            let last = log.iter().rev().find_map(|s| s.when);
            if let (Some((now, at)), Some(last)) = (&as_of, last) {
                let quiet = (*now - last).num_seconds();
                let lease = own_lease.unwrap_or(lease);
                if quiet >= lease {
                    task.trouble.push(Trouble {
                        kind: "quiet".into(),
                        agent: task.owner.clone(),
                        action: format!(
                            "no step for {} min while claimed (lease {} min)",
                            quiet / 60,
                            lease / 60
                        ),
                        at: at.clone(),
                    });
                }
            }
        }
        *counts.entry(task.status.clone()).or_insert(0) += 1;
        tasks.push(task);
    }
    tasks.sort_by(|a, b| {
        natural_key(&a.task)
            .cmp(&natural_key(&b.task))
            .then_with(|| a.file.cmp(&b.file))
    });
    let mut people: Vec<Person> = people.into_values().collect();
    for p in &mut people {
        p.agents.sort();
    }

    Board {
        board: "tasks".into(),
        source: source.to_string(),
        as_of: as_of.map(|(_, at)| at),
        counts,
        people,
        tasks,
        unreadable,
    }
}

/// The person an agent acts for, created on first sight; `None` for tools.
fn person_of<'a>(people: &'a mut BTreeMap<String, Person>, agent: &str) -> Option<&'a mut Person> {
    if agent == "?" || agents::is_tool(agent) {
        return None;
    }
    let p = agents::person(agent).to_string();
    Some(people.entry(p.clone()).or_insert_with(|| Person {
        person: p,
        agents: Vec::new(),
        done: 0,
        built: 0,
        holds: 0,
        steps: 0,
    }))
}

impl Board {
    /// `shared/data.yaml` for the board file.
    pub fn to_yaml(&self) -> Result<Vec<u8>> {
        Ok(serde_yaml::to_string(self)?.into_bytes())
    }

    /// The board as data a page reads (`window.__CLAN__.data`).
    pub fn to_value(&self) -> Result<Value> {
        Ok(serde_yaml::to_value(self)?)
    }

    fn brief(&self) -> String {
        format!("Snapshot of {}", self.source)
    }
}

/// The board as one standalone HTML page (the data injected, as a viewer
/// would), for a browser.
pub fn to_html(board: &Board, tpl: &Template) -> Result<String> {
    let html = template::fill(&tpl.html, "Task board", &board.brief());
    let data = board.to_value()?;
    let html = crate::view::resolve_bindings(&html, &data);
    let json = crate::view::clan_json(&data, &Value::Sequence(Vec::new()));
    Ok(crate::view::inject_clan_data(&html, &json))
}

/// The board as a `.clan` file whose view is `tpl`. Deterministic: its id
/// and times derive from the board itself, so the same tasks give the same
/// bytes.
pub fn to_clan(board: &Board, tpl: &Template) -> Result<Vec<u8>> {
    let data = board.to_yaml()?;
    let base = crate::create::create(crate::create::CreateOptions {
        title: "Task board".into(),
        brief: board.brief(),
        document_type: Some("board".into()),
        no_render: true,
        schema: None,
    })?;
    let base = ClanFile::from_bytes(base)?;
    let mut manifest = base.manifest().clone();
    let stamp = board
        .as_of
        .clone()
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".into());
    manifest.id = uuid_from(&data);
    manifest.created_at = stamp.clone();
    manifest.updated_at = stamp;
    manifest.view = Some(ViewState {
        present: true,
        renderable: true,
        stale: false,
        source: Some(ViewState::template_source(&tpl.name)),
    });
    for (id, path, role, ct) in [
        ("human-view", "human/index.html", "human-view", "text/html"),
        ("human-text", "human/index.txt", "human-text", "text/plain"),
    ] {
        if manifest.file_by_path(path).is_none() {
            manifest.files.push(FileEntry {
                id: id.into(),
                path: path.into(),
                role: role.into(),
                content_type: ct.into(),
                priority: Some(1),
                sha256: None,
            });
        }
    }
    let context = format!(
        "# Task\n\n{}\n\nA board over the task files there, made by `clan board`. \
         It is a snapshot: re-run `clan board` to refresh it. Do not edit it.\n",
        board.brief()
    );
    let mut builder = ClanBuilder::new(manifest);
    for (path, bytes) in base.read_all_entries()? {
        if path != MANIFEST_PATH {
            builder.add_entry(path, bytes);
        }
    }
    builder.add_entry("shared/data.yaml", data);
    builder.add_entry("agent/context.md", context.into_bytes());
    let html = template::fill(&tpl.html, "Task board", &board.brief());
    builder.add_entry("human/index.html", html.into_bytes());
    builder.add_entry("human/index.txt", board_text(board).into_bytes());
    builder.build()
}

/// A UUID v4-shaped id from a digest of `bytes`.
fn uuid_from(bytes: &[u8]) -> String {
    let hex = crate::hash::sha256_prefixed(bytes);
    let h = hex.trim_start_matches("sha256:");
    let mut c: Vec<char> = h[..32].chars().collect();
    c[12] = '4';
    c[16] = ['8', '9', 'a', 'b'][c[16].to_digit(16).unwrap_or(0) as usize % 4];
    let s: String = c.into_iter().collect();
    format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..32]
    )
}

/// `human/index.txt`: the board as plain text.
fn board_text(board: &Board) -> String {
    let mut t = format!("Task board\n==========\n\n{}", board.brief());
    if let Some(at) = &board.as_of {
        t.push_str(&format!(", as of {at}"));
    }
    t.push_str("\n\n");
    for task in &board.tasks {
        t.push_str(&format!(
            "{:<6} {:<8} {:<16} {}\n",
            task.task, task.status, task.owner, task.title
        ));
        for tr in &task.trouble {
            t.push_str(&format!(
                "       ! {} {}: {}\n",
                tr.kind, tr.agent, tr.action
            ));
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::{patch_data_with, PatchDataOptions};
    use crate::DecisionEntry;

    fn step(clan: ClanFile, agent: &str, action: &str, set: serde_json::Value) -> ClanFile {
        let opts = PatchDataOptions {
            append_keys: vec![],
            decision: Some(DecisionEntry {
                agent_name: agent.into(),
                model: None,
                action: action.into(),
                rationale: String::new(),
                pinned: false,
                fields_changed: None,
            }),
        };
        ClanFile::from_bytes(patch_data_with(&clan, &set, opts, None).unwrap()).unwrap()
    }

    /// A task file whose decisions have the given timestamps: written with
    /// the SDK, then the chain's timestamps are set.
    fn task_file(dir: &Path, id: &str, steps: &[(&str, &str, &str, serde_json::Value)]) {
        let bytes = crate::create(crate::CreateOptions {
            title: format!("{id} Work on {id}"),
            brief: "b".into(),
            document_type: None,
            no_render: true,
            schema: None,
        })
        .unwrap();
        let mut clan = ClanFile::from_bytes(bytes).unwrap();
        for (agent, action, _, set) in steps {
            clan = step(clan, agent, action, set.clone());
        }
        // Set deterministic times, oldest last (the chain is newest first).
        let mut chain =
            crate::DecisionChain::from_yaml(&clan.read_entry("agent/decision-chain.yaml").unwrap())
                .unwrap();
        for (d, (_, _, at, _)) in chain.decisions.iter_mut().zip(steps.iter().rev()) {
            d.timestamp = at.to_string();
        }
        let mut b = ClanBuilder::new(clan.manifest().clone());
        for (p, bytes) in clan.read_all_entries().unwrap() {
            if p != MANIFEST_PATH {
                b.add_entry(p, bytes);
            }
        }
        b.add_entry("agent/decision-chain.yaml", chain.to_yaml().unwrap());
        std::fs::write(dir.join(format!("{id}.clan")), b.build().unwrap()).unwrap();
    }

    fn fixture(dir: &Path) {
        use serde_json::json;
        let t = |s: &str| format!("2026-12-22T17:{s}Z");
        task_file(
            dir,
            "T10",
            &[
                (
                    "clan-shrey",
                    "created T10",
                    &t("01:00"),
                    json!({"task": "T10", "status": "open", "owner": "none"}),
                ),
                (
                    "clan-sai-a",
                    "claimed T10",
                    &t("02:00"),
                    json!({"status": "claimed", "owner": "clan-sai-a"}),
                ),
                (
                    "clan-sai-a",
                    "built T10",
                    &t("10:30"),
                    json!({"files": "x.py"}),
                ),
                (
                    "clan-sai-a",
                    "T10 done",
                    &t("13:40"),
                    json!({"status": "done"}),
                ),
            ],
        );
        task_file(
            dir,
            "T2",
            &[
                (
                    "claude-shrey",
                    "created T2",
                    &t("00:10"),
                    json!({"task": "T2", "status": "open", "owner": "none"}),
                ),
                (
                    "shrey-b",
                    "claimed T2",
                    &t("00:20"),
                    json!({"status": "claimed", "owner": "shrey-b"}),
                ),
                (
                    "shrey-b",
                    "released T2",
                    &t("00:30"),
                    json!({"status": "open", "owner": "none"}),
                ),
                (
                    "clan-shrey-a",
                    "claimed T2",
                    &t("00:40"),
                    json!({"status": "claimed", "owner": "clan-shrey-a"}),
                ),
            ],
        );
        // Not a task; and a fork branch of T2.
        std::fs::write(
            dir.join("notes.clan"),
            crate::create(crate::CreateOptions {
                title: "n".into(),
                brief: "b".into(),
                document_type: None,
                no_render: true,
                schema: None,
            })
            .unwrap(),
        )
        .unwrap();
        std::fs::create_dir(dir.join("T2")).unwrap();
        std::fs::copy(dir.join("T2.clan"), dir.join("T2/sai.clan")).unwrap();
    }

    #[test]
    fn board_reads_tasks_people_times_and_trouble() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let b = collect(dir.path(), "tasks", None);
        assert_eq!(b.as_of.as_deref(), Some("2026-12-22T17:13:40Z"));
        let ids: Vec<_> = b.tasks.iter().map(|t| t.task.as_str()).collect();
        assert_eq!(
            ids,
            ["T2", "T10"],
            "natural order; notes and branch skipped"
        );
        assert_eq!(b.counts["claimed"], 1);
        assert_eq!(b.counts["done"], 1);
        assert_eq!(b.counts["open"], 0);

        let t10 = &b.tasks[1];
        assert_eq!(t10.title, "Work on T10");
        assert_eq!(t10.created_by.as_deref(), Some("clan-shrey"));
        assert_eq!(t10.built_by.as_deref(), Some("clan-sai-a"));
        assert_eq!(t10.done_by.as_deref(), Some("clan-sai-a"));
        assert_eq!((t10.wait_s, t10.work_s), (Some(60), Some(700)));
        assert!(t10.trouble.is_empty());

        let t2 = &b.tasks[0];
        assert_eq!(t2.owner, "clan-shrey-a");
        assert_eq!(t2.wait_s, Some(10));
        assert_eq!(t2.work_s, None);
        let kinds: Vec<_> = t2.trouble.iter().map(|t| t.kind.as_str()).collect();
        // Released by shrey-b; and quiet: 13 min with no step, lease 10 min.
        assert_eq!(kinds, ["released", "quiet"]);
        assert!(t2.trouble[1].action.contains("13 min"), "{:?}", t2.trouble);

        // Old and new ids land on one person each.
        let people: Vec<_> = b.people.iter().map(|p| p.person.as_str()).collect();
        assert_eq!(people, ["sai", "shrey"]);
        let shrey = &b.people[1];
        assert_eq!(
            shrey.agents,
            ["clan-shrey", "clan-shrey-a", "claude-shrey", "shrey-b"]
        );
        assert_eq!((shrey.steps, shrey.holds, shrey.done), (5, 1, 0));
        let sai = &b.people[0];
        assert_eq!((sai.steps, sai.built, sai.done), (3, 1, 1));
    }

    #[test]
    fn board_output_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let tpl = template::builtin("board").unwrap();
        let a = to_clan(&collect(dir.path(), "tasks", None), &tpl).unwrap();
        let b = to_clan(&collect(dir.path(), "tasks", None), &tpl).unwrap();
        assert_eq!(a, b, "same tasks, same bytes");
        let h1 = to_html(&collect(dir.path(), "tasks", None), &tpl).unwrap();
        assert_eq!(
            h1,
            to_html(&collect(dir.path(), "tasks", None), &tpl).unwrap()
        );

        let clan = ClanFile::from_bytes(a).unwrap();
        assert!(
            crate::validate(&clan).is_valid(),
            "{}",
            crate::validate(&clan).display()
        );
        assert_eq!(clan.manifest().updated_at, "2026-12-22T17:13:40Z");
        assert_eq!(
            clan.manifest().view.as_ref().unwrap().template(),
            Some("board")
        );
        let page = crate::view::page(&clan).unwrap();
        assert!(page.contains("<script>window.__CLAN__ = {\"data\":{"));
        assert!(page.contains("\"board\":\"tasks\""));

        // A change to any task changes the board.
        std::fs::remove_file(dir.path().join("T10.clan")).unwrap();
        let c = to_clan(&collect(dir.path(), "tasks", None), &tpl).unwrap();
        assert_ne!(c, b);
    }

    #[test]
    fn words() {
        assert!(starts_with_word("Claimed T2", &["claimed"]));
        assert!(starts_with_word(
            "took over T2 from x",
            &["claimed", "took over"]
        ));
        assert!(!starts_with_word("claimedx", &["claimed"]));
        assert!(has_word("T20 done", "done") && !has_word("undone", "done"));
        assert_eq!(trouble_kind("flag T20 status"), Some("flagged"));
        assert_eq!(
            trouble_kind("re-marked T20 done after claim race"),
            Some("race")
        );
        assert_eq!(trouble_kind("built T20"), None);
    }

    /// In a clan sync session the log decides: a task file that lags (or
    /// claims done the log never recorded) does not mislead the board.
    #[test]
    fn the_clan_log_overrides_what_task_files_say() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let log: BTreeMap<String, (String, String)> = [
            (
                "T10".to_string(),
                ("claimed".to_string(), "clan-sai-a".to_string()),
            ),
            (
                "T2".to_string(),
                ("done".to_string(), "clan-shrey-a".to_string()),
            ),
        ]
        .into();
        let b = collect_with_log(dir.path(), "x", None, Some(&log));
        let t = |id: &str| b.tasks.iter().find(|t| t.task == id).unwrap();
        assert_eq!(
            (t("T10").status.as_str(), t("T10").done_by.as_deref()),
            ("claimed", None)
        );
        assert_eq!(t("T2").status, "done");
        assert_eq!(t("T2").done_by.as_deref(), Some("clan-shrey-a"));
        assert_eq!(b.counts["done"], 1);
        assert_eq!(b.counts["claimed"], 1);
        // without a log, the files
        let b = collect(dir.path(), "x", None);
        assert_eq!(
            b.tasks.iter().find(|t| t.task == "T10").unwrap().status,
            "done"
        );
    }
}
