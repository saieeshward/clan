// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Inbox: what is new for one agent across a tree of `.clan` files
//! (spec §24.6).
//!
//! Agents that share a repository talk through `.clan` files: a message is a
//! data key `msg_<sender>_<NNN>` whose value names its recipients with
//! `to:<agent-id>` (or `to:all`), and work is recorded as decisions. An agent
//! only sees them if it reads the right file. [`inbox`] reads them all and
//! reports, per thread, what concerns one agent and is new to it:
//!
//! - **messages** addressed to it (or to all) that someone else wrote, in
//!   `shared/data.yaml` or any namespace `agents/<id>/data.yaml`;
//! - **activity**: decisions other agents recorded in a thread it is
//!   involved in (it owns the thread, or has a branch or namespace there).
//!
//! A **thread** is `X.clan` together with every `X/*.clan` (fork branches),
//! named `X` relative to the scan root, which is the enclosing git
//! repository when there is one.
//!
//! Items are identified by a hash of their content, never by a timestamp
//! (clocks on different machines differ), so the same item read from a
//! branch, from its base, or from the merged file after the thread is closed
//! is one item. What an agent has seen is kept in a state file outside the
//! repository, so it is never synced.
//!
//! The module reads raw ZIP members and YAML values, never this SDK's typed
//! models, so files written by newer CLAN versions (extra manifest or
//! decision fields) are read as well. It does not depend on the rest of the
//! SDK and never fails: unreadable files are skipped with a warning.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, NaiveTime, Utc};
use serde_yaml::{Mapping, Value};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

const MANIFEST_PATH: &str = "manifest.yaml";
const DATA_PATH: &str = "shared/data.yaml";
const CHAIN_PATH: &str = "agent/decision-chain.yaml";
const NAMESPACE_PREFIX: &str = "agents/";
/// Decisions recorded by tools, not agents: `clan merge` logs each join as
/// `clan-merge`, next to the closing agent's own decision. Not activity.
const TOOL_AGENTS: &[&str] = &["clan-merge"];

/// What an inbox item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemKind {
    /// A `msg_*` data key addressed to the agent.
    Message,
    /// A decision another agent recorded in one of the agent's threads.
    Decision,
}

/// One thing that concerns the agent.
#[derive(Debug, Clone)]
pub struct InboxItem {
    /// Stable identity: a hash of thread, kind and content.
    pub id: String,
    /// The thread, e.g. `tasks/T03`.
    pub thread: String,
    pub kind: ItemKind,
    /// Who wrote it.
    pub from: String,
    /// The message key, or the decision's action.
    pub key: String,
    /// The message value, or the decision's rationale, on one line.
    pub text: String,
    /// The file it was read from, relative to the scan root.
    pub file: String,
    /// Best-effort time, used only to order the output: a decision's
    /// timestamp, or a message's leading `HH:MMZ` dated by its file.
    pub when: Option<DateTime<Utc>>,
}

impl InboxItem {
    /// The item as one line (without the thread column).
    pub fn describe(&self) -> String {
        match self.kind {
            ItemKind::Message => format!("message from {}: {}", self.from, self.text),
            ItemKind::Decision if self.text.is_empty() => {
                format!("{} decided \"{}\"", self.from, self.key)
            }
            ItemKind::Decision => {
                format!("{} decided \"{}\": {}", self.from, self.key, self.text)
            }
        }
    }
}

/// The result of reading a tree of `.clan` files for one agent.
#[derive(Debug, Default)]
pub struct Scan {
    /// The scan root that thread names are relative to.
    pub root: PathBuf,
    /// Every item that concerns the agent, deduplicated, unordered.
    pub items: Vec<InboxItem>,
    /// Ids of decisions the agent already holds: they were in the shared
    /// decision chain of its own branch file when it forked.
    pub known: Vec<String>,
    /// Files and members that could not be read.
    pub warnings: Vec<String>,
    /// Number of `.clan` files read.
    pub files: usize,
}

/// What to run [`inbox`] with.
#[derive(Debug, Clone, Default)]
pub struct InboxOptions {
    /// The agent the inbox is for.
    pub agent: String,
    /// Files or folders to scan; empty means the current folder.
    pub paths: Vec<PathBuf>,
    /// Where seen items are kept; `None` means [`default_state_path`].
    pub state: Option<PathBuf>,
    /// Report seen items too.
    pub all: bool,
    /// Do not record what is reported as seen.
    pub peek: bool,
}

/// What [`inbox`] found.
#[derive(Debug, Default)]
pub struct InboxReport {
    pub agent: String,
    pub root: PathBuf,
    /// The state file used, if one could be determined.
    pub state_path: Option<PathBuf>,
    /// Items to show: by thread, newest first within a thread.
    pub items: Vec<InboxItem>,
    pub warnings: Vec<String>,
    /// Seen items were shown too (`--all`).
    pub all: bool,
    /// The items shown were recorded as seen.
    pub recorded: bool,
}

impl InboxReport {
    /// One line per item, with an aligned thread column.
    pub fn lines(&self) -> Vec<String> {
        let width = self
            .items
            .iter()
            .map(|i| i.thread.chars().count())
            .max()
            .unwrap_or(0);
        self.items
            .iter()
            .map(|i| format!("{:<width$}  {}", i.thread, i.describe()))
            .collect()
    }

    /// The closing count line.
    pub fn summary(&self) -> String {
        let new = if self.all { "" } else { " new" };
        if self.items.is_empty() {
            return format!("inbox: nothing{new} for {}", self.agent);
        }
        let messages = self
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Message)
            .count();
        let decisions = self.items.len() - messages;
        let threads: BTreeSet<&str> = self.items.iter().map(|i| i.thread.as_str()).collect();
        format!(
            "inbox: {}{new} for {} ({}, {}) in {}",
            self.items.len(),
            self.agent,
            plural(messages, "message"),
            plural(decisions, "decision"),
            plural(threads.len(), "thread"),
        )
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("{n} {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// Scan `opts.paths`, report what is new for `opts.agent`, and record it as
/// seen unless `opts.peek`. Never fails: problems become warnings.
pub fn inbox(opts: &InboxOptions) -> InboxReport {
    let paths = if opts.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        opts.paths.clone()
    };
    let scan = scan(&opts.agent, &paths);
    let mut warnings = scan.warnings;
    let state_path = opts
        .state
        .clone()
        .or_else(|| default_state_path(&opts.agent, &scan.root));
    if state_path.is_none() {
        warnings.push(
            "no state directory (set XDG_STATE_HOME or HOME, or pass --state); nothing is recorded"
                .into(),
        );
    }

    let mut state = SeenState::default();
    if let Some(path) = &state_path {
        match SeenState::load(path) {
            Ok(s) => state = s,
            Err(e) => warnings.push(format!(
                "state file {} is unreadable ({e}); starting fresh",
                path.display()
            )),
        }
    }

    let mut items: Vec<InboxItem> = scan
        .items
        .into_iter()
        .filter(|i| opts.all || !state.contains(&i.id))
        .collect();
    sort_items(&mut items);

    let mut recorded = false;
    if let (false, Some(path)) = (opts.peek, &state_path) {
        let before = state.len();
        for id in items.iter().map(|i| &i.id).chain(&scan.known) {
            state.insert(id.clone());
        }
        if state.len() != before {
            match state.save(path, &opts.agent, &scan.root) {
                Ok(()) => recorded = true,
                Err(e) => warnings.push(format!(
                    "could not record seen items in {}: {e}",
                    path.display()
                )),
            }
        } else {
            recorded = true;
        }
    }

    InboxReport {
        agent: opts.agent.clone(),
        root: scan.root,
        state_path,
        items,
        warnings,
        all: opts.all,
        recorded,
    }
}

/// By thread, then newest first; items without a time last.
fn sort_items(items: &mut [InboxItem]) {
    items.sort_by(|a, b| {
        a.thread
            .cmp(&b.thread)
            .then_with(|| b.when.cmp(&a.when))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| b.key.cmp(&a.key))
            .then_with(|| a.id.cmp(&b.id))
    });
}

// ---------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------

/// Read every `.clan` file under `paths` and collect what concerns `agent`,
/// seen or not.
pub fn scan(agent: &str, paths: &[PathBuf]) -> Scan {
    let mut warnings = Vec::new();
    let root = scan_root(paths);

    let mut files = BTreeSet::new();
    for path in paths {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => walk(path, &mut files, &mut warnings),
            Ok(_) => {
                files.insert(path.canonicalize().unwrap_or_else(|_| path.clone()));
            }
            Err(e) => warnings.push(format!("skipping {}: {e}", path.display())),
        }
    }

    let mut threads: BTreeMap<String, Vec<Loaded>> = BTreeMap::new();
    let count = files.len();
    for file in files {
        let rel = rel_path(&root, &file);
        match load(&file, &mut warnings) {
            Ok(mut loaded) => {
                loaded.thread = thread_of(&root, &file);
                loaded.rel = rel;
                threads
                    .entry(loaded.thread.clone())
                    .or_default()
                    .push(loaded);
            }
            Err(e) => warnings.push(format!("skipping {rel}: {e}")),
        }
    }

    let mut out = Collector::default();
    for (thread, files) in &threads {
        collect_thread(agent, thread, files, &mut out);
    }
    Scan {
        root,
        items: out.items,
        known: out.known.into_iter().collect(),
        warnings,
        files: count,
    }
}

/// The folder thread names are relative to: the git repository enclosing the
/// first path, so names don't depend on which subfolder was scanned; outside
/// git, the deepest folder containing every path.
pub fn scan_root(paths: &[PathBuf]) -> PathBuf {
    let dirs: Vec<PathBuf> = paths
        .iter()
        .filter_map(|p| p.canonicalize().ok())
        .map(|p| {
            if p.is_dir() {
                p
            } else {
                p.parent().map(Path::to_path_buf).unwrap_or(p)
            }
        })
        .collect();
    let Some(first) = dirs
        .first()
        .cloned()
        .or_else(|| std::env::current_dir().ok())
    else {
        return PathBuf::from(".");
    };
    if let Some(repo) = first.ancestors().find(|d| d.join(".git").exists()) {
        return repo.to_path_buf();
    }
    let mut root = first;
    for dir in dirs.iter().skip(1) {
        while !dir.starts_with(&root) {
            if !root.pop() {
                break;
            }
        }
    }
    root
}

fn walk(dir: &Path, out: &mut BTreeSet<PathBuf>, warnings: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            warnings.push(format!("skipping {}: {e}", dir.display()));
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if entry.file_name() != ".git" {
                walk(&path, out, warnings);
            }
        } else if path.extension().is_some_and(|e| e == "clan")
            // Follows a link to a file, never a link to a folder (no loops).
            && std::fs::metadata(&path).is_ok_and(|m| m.is_file())
        {
            out.insert(path.canonicalize().unwrap_or(path));
        }
    }
}

/// `path` relative to `root`, `/`-separated (absolute if outside the root).
fn rel_path(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// `X/name.clan` belongs to thread `X` when `X.clan` exists next to the
/// folder `X`; any other file is its own thread, named without `.clan`.
fn thread_of(root: &Path, file: &Path) -> String {
    if let Some(dir) = file.parent() {
        if let (Some(name), Some(above)) = (dir.file_name(), dir.parent()) {
            let mut base = name.to_os_string();
            base.push(".clan");
            if dir != root && above.join(base).is_file() {
                return rel_path(root, dir);
            }
        }
    }
    let rel = rel_path(root, file);
    rel.strip_suffix(".clan").map(str::to_string).unwrap_or(rel)
}

/// The members of one file that matter here.
#[derive(Default)]
struct Loaded {
    rel: String,
    thread: String,
    /// `fork.agent_id` from the manifest: the agent whose branch this is.
    fork_agent: Option<String>,
    updated_at: Option<DateTime<Utc>>,
    /// Data mappings: `None` for `shared/data.yaml`, else the namespace id.
    data: Vec<(Option<String>, Mapping)>,
    /// Decision lists, keyed the same way.
    decisions: Vec<(Option<String>, Vec<Value>)>,
    /// Ids of every `agents/<id>/` namespace in the file.
    namespaces: BTreeSet<String>,
}

fn load(path: &Path, warnings: &mut Vec<String>) -> Result<Loaded, String> {
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut archive = ZipArchive::new(Cursor::new(raw)).map_err(|e| format!("not a zip: {e}"))?;
    let mut loaded = Loaded::default();
    for i in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(i) else {
            continue;
        };
        let name = entry.name().to_string();
        let namespace = name
            .strip_prefix(NAMESPACE_PREFIX)
            .and_then(|rest| rest.split_once('/'))
            .filter(|(id, _)| !id.is_empty())
            .map(|(id, member)| (id.to_string(), member.to_string()));
        if let Some((id, _)) = &namespace {
            loaded.namespaces.insert(id.clone());
        }
        let wanted = matches!(name.as_str(), MANIFEST_PATH | DATA_PATH | CHAIN_PATH)
            || matches!(&namespace, Some((_, m)) if m == "data.yaml" || m == "decisions.yaml");
        if !wanted {
            continue;
        }
        let mut bytes = Vec::new();
        let parsed = entry
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())
            .and_then(|_| serde_yaml::from_slice::<Value>(&bytes).map_err(|e| e.to_string()));
        let value = match parsed {
            Ok(v) => v,
            Err(e) => {
                warnings.push(format!("skipping {name} in {}: {e}", path.display()));
                continue;
            }
        };
        let owner = namespace.as_ref().map(|(id, _)| id.clone());
        match name.as_str() {
            MANIFEST_PATH => {
                loaded.fork_agent = value
                    .get("fork")
                    .and_then(|f| f.get("agent_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                loaded.updated_at = value
                    .get("updated_at")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|t| t.with_timezone(&Utc));
            }
            _ if name == DATA_PATH || name.ends_with("/data.yaml") => {
                if let Value::Mapping(m) = value {
                    loaded.data.push((owner, m));
                }
            }
            _ => loaded.decisions.push((owner, decision_list(value))),
        }
    }
    Ok(loaded)
}

/// `decisions:` of a chain document (or a bare list).
fn decision_list(value: Value) -> Vec<Value> {
    match value {
        Value::Mapping(mut m) => match m.remove("decisions") {
            Some(Value::Sequence(s)) => s,
            _ => Vec::new(),
        },
        Value::Sequence(s) => s,
        _ => Vec::new(),
    }
}

#[derive(Default)]
struct Collector {
    items: Vec<InboxItem>,
    ids: BTreeSet<String>,
    known: BTreeSet<String>,
}

impl Collector {
    fn push(&mut self, item: InboxItem) {
        if !self.known.contains(&item.id) && self.ids.insert(item.id.clone()) {
            self.items.push(item);
        }
    }
}

fn collect_thread(agent: &str, thread: &str, files: &[Loaded], out: &mut Collector) {
    let mine = |s: Option<&str>| s.is_some_and(|s| s.trim() == agent);
    let involved = files.iter().any(|f| {
        mine(f.fork_agent.as_deref())
            || f.namespaces.contains(agent)
            || f.data
                .iter()
                .any(|(_, m)| mine(m.get("owner").and_then(Value::as_str)))
    });

    // Decisions already in the shared chain of the agent's own branch were
    // there when it forked: not news.
    for f in files.iter().filter(|f| mine(f.fork_agent.as_deref())) {
        for (_, list) in f.decisions.iter().filter(|(owner, _)| owner.is_none()) {
            for d in list {
                if let Some(d) = Decision::read(d, None) {
                    out.known.insert(d.id(thread));
                }
            }
        }
    }

    for f in files {
        for (owner, data) in &f.data {
            for (key, value) in data {
                let (Some(key), Some(value)) = (key.as_str(), value.as_str()) else {
                    continue;
                };
                if !key.starts_with("msg_") || !addressed_to(value, agent) {
                    continue;
                }
                let sender = sender_of(key);
                if mine(owner.as_deref()) || mine(sender.as_deref()) {
                    continue;
                }
                out.push(InboxItem {
                    id: item_id(&[thread, "message", key, value.trim()]),
                    thread: thread.to_string(),
                    kind: ItemKind::Message,
                    from: sender
                        .or_else(|| owner.clone())
                        .unwrap_or_else(|| "?".into()),
                    key: key.to_string(),
                    text: one_line(value),
                    file: f.rel.clone(),
                    when: message_time(value, f.updated_at),
                });
            }
        }
        if !involved {
            continue;
        }
        for (owner, list) in &f.decisions {
            if mine(owner.as_deref()) {
                continue;
            }
            for d in list {
                let Some(d) = Decision::read(d, owner.as_deref()) else {
                    continue;
                };
                if d.agent == agent || TOOL_AGENTS.contains(&d.agent.as_str()) {
                    continue;
                }
                out.push(InboxItem {
                    id: d.id(thread),
                    thread: thread.to_string(),
                    kind: ItemKind::Decision,
                    from: d.agent,
                    key: d.action,
                    text: d.rationale,
                    file: f.rel.clone(),
                    when: d.when,
                });
            }
        }
    }
}

struct Decision {
    agent: String,
    action: String,
    rationale: String,
    when: Option<DateTime<Utc>>,
}

impl Decision {
    fn read(value: &Value, owner: Option<&str>) -> Option<Self> {
        let text = |k: &str| value.get(k).and_then(Value::as_str).map(one_line);
        let action = text("action")?;
        Some(Self {
            agent: text("agent")
                .or_else(|| owner.map(str::to_string))
                .unwrap_or_else(|| "?".into()),
            action,
            rationale: text("rationale").unwrap_or_default(),
            when: value
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.with_timezone(&Utc)),
        })
    }

    /// Identity by who and what: not the `id` (a merge may add one) and not
    /// the timestamp (a rewrite may reformat it), so every copy of one
    /// decision is the same item.
    fn id(&self, thread: &str) -> String {
        item_id(&[
            thread,
            "decision",
            &self.agent,
            &self.action,
            &self.rationale,
        ])
    }
}

/// True if `text` has a `to:` token naming `agent` or `all`
/// (`to:a,b` names both).
fn addressed_to(text: &str, agent: &str) -> bool {
    text.split_whitespace().any(|token| {
        token.len() > 3
            && token.is_char_boundary(3)
            && token[..3].eq_ignore_ascii_case("to:")
            && token[3..]
                .split(|c: char| !(c.is_alphanumeric() || "-_.@".contains(c)))
                .map(|name| name.trim_end_matches('.'))
                .any(|name| name == agent || name == "all")
    })
}

/// The sender in `msg_<sender>_<NNN>`, or in `msg_<sender>` without a number.
fn sender_of(key: &str) -> Option<String> {
    let rest = key.strip_prefix("msg_")?;
    let sender = match rest.rsplit_once('_') {
        Some((sender, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => sender,
        _ => rest,
    };
    (!sender.is_empty()).then(|| sender.to_string())
}

/// A message's leading `HH:MM[:SS]Z` (or full RFC 3339 time), dated by the
/// file's `updated_at`: the message was written at or before it.
fn message_time(text: &str, updated_at: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    let token = text.split_whitespace().next()?;
    if let Ok(t) = DateTime::parse_from_rfc3339(token) {
        return Some(t.with_timezone(&Utc));
    }
    let anchor = updated_at?;
    let clock = token.strip_suffix(['Z', 'z'])?;
    let time = NaiveTime::parse_from_str(clock, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(clock, "%H:%M:%S"))
        .ok()?;
    let at = anchor.date_naive().and_time(time).and_utc();
    // A few minutes of slack for clocks that disagree.
    Some(if at > anchor + Duration::minutes(10) {
        at - Duration::days(1)
    } else {
        at
    })
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn item_id(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    hex(&h.finalize()[..16])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Seen state
// ---------------------------------------------------------------------------

/// Where `agent`'s seen items for the tree at `root` are kept:
/// `$XDG_STATE_HOME/clan/inbox/<agent>-<hash of root>.json`, falling back to
/// `~/.local/state/clan/inbox/`. Outside the repository, so never synced.
pub fn default_state_path(agent: &str, root: &Path) -> Option<PathBuf> {
    let env_dir = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let base = env_dir("XDG_STATE_HOME").or_else(|| {
        env_dir("HOME")
            .or_else(|| env_dir("USERPROFILE"))
            .map(|h| h.join(".local").join("state"))
    })?;
    let name: String = agent
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let root = item_id(&[&root.to_string_lossy()]);
    Some(
        base.join("clan")
            .join("inbox")
            .join(format!("{name}-{}.json", &root[..16])),
    )
}

/// The ids of items an agent has seen.
#[derive(Debug, Default, Clone)]
pub struct SeenState {
    seen: BTreeSet<String>,
}

impl SeenState {
    /// Load from `path`; a missing file is an empty state.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let raw = match std::fs::read(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let value: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let seen = value
            .get("seen")
            .and_then(|s| s.as_array())
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| id.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self { seen })
    }

    /// Write to `path`, keeping anything a concurrent run recorded meanwhile.
    pub fn save(&self, path: &Path, agent: &str, root: &Path) -> std::io::Result<()> {
        let mut seen = self.seen.clone();
        if let Ok(current) = Self::load(path) {
            seen.extend(current.seen);
        }
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let doc = serde_json::json!({
            "agent": agent,
            "root": root.to_string_lossy(),
            "seen": seen,
        });
        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, serde_json::to_vec_pretty(&doc)?)?;
        std::fs::rename(&tmp, path)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.seen.contains(id)
    }

    pub fn insert(&mut self, id: String) -> bool {
        self.seen.insert(id)
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    /// A temporary folder, removed on drop (no extra dev-dependency).
    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "clan-inbox-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        /// Write a `.clan` made of raw YAML members at `rel`.
        fn clan(&self, rel: &str, members: &[(&str, &str)]) -> PathBuf {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
            for (name, body) in members {
                zip.start_file(*name, SimpleFileOptions::default()).unwrap();
                zip.write_all(body.as_bytes()).unwrap();
            }
            std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
            path
        }

        fn state(&self) -> PathBuf {
            self.0.join("state").join("seen.json")
        }

        fn run(&self, agent: &str, all: bool, peek: bool) -> InboxReport {
            inbox(&InboxOptions {
                agent: agent.into(),
                paths: vec![self.0.join("repo")],
                state: Some(self.state()),
                all,
                peek,
            })
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A manifest with fields this SDK's typed model does not know.
    fn manifest(fork: Option<&str>) -> String {
        let mut m = "clan_version: 1\nclan_version_minor: 2\nid: x\ndocument_id: d-1\n\
                     title: T03\nupdated_at: 2026-12-22T16:30:00+00:00\nfuture_field: {a: 1}\n"
            .to_string();
        if let Some(agent) = fork {
            m.push_str(&format!(
                "fork:\n  agent_id: {agent}\n  namespace: agents/{agent}/\n"
            ));
        }
        m
    }

    const BASE_CHAIN: &str = "decisions:\n\
        - id: d_01\n  agent: chair\n  action: created T03\n  rationale: from SPEC\n  \
          timestamp: 2026-12-22T15:07:43.4466+00:00\n  kind: create\n";

    /// tasks/T03.clan owned by `owner`, with a branch per agent in `branches`
    /// carrying `ns_data` / `ns_decisions` in its namespace.
    fn task(t: &Tmp, owner: &str, branches: &[(&str, &str, &str)]) {
        let shared = format!("task: T03\nowner: {owner}\nstatus: open\n");
        let m = manifest(None);
        t.clan(
            "repo/tasks/T03.clan",
            &[
                ("manifest.yaml", m.as_str()),
                ("shared/data.yaml", shared.as_str()),
                ("agent/decision-chain.yaml", BASE_CHAIN),
            ],
        );
        for (agent, data, decisions) in branches {
            let m = manifest(Some(agent));
            let data_path = format!("agents/{agent}/data.yaml");
            let dec_path = format!("agents/{agent}/decisions.yaml");
            t.clan(
                &format!("repo/tasks/T03/{agent}.clan"),
                &[
                    ("manifest.yaml", m.as_str()),
                    ("shared/data.yaml", shared.as_str()),
                    ("agent/decision-chain.yaml", BASE_CHAIN),
                    (data_path.as_str(), data),
                    (dec_path.as_str(), decisions),
                ],
            );
        }
    }

    const SAI_DATA: &str = "msg_sai_001: '16:23Z to:shrey | T03 bug: (-8)^(1/3) is complex'\n\
                            msg_sai_002: '16:25Z to:all | lunch'\n\
                            msg_sai_003: '16:26Z to:shrey2 | not for shrey'\n";
    const SAI_DECISIONS: &str = "decisions:\n\
        - agent: sai\n  action: bug in T03\n  rationale: 'Input: x. Expected: CalcError.'\n  \
          timestamp: 2026-12-22T16:23:37.99+00:00\n";

    fn descriptions(r: &InboxReport) -> Vec<String> {
        r.items
            .iter()
            .map(|i| format!("{} {}", i.thread, i.describe()))
            .collect()
    }

    #[test]
    fn messages_to_me_and_to_all_are_found() {
        let t = Tmp::new("msg");
        task(&t, "none", &[("sai", SAI_DATA, "decisions: []\n")]);
        let r = t.run("shrey", false, false);
        assert_eq!(
            descriptions(&r),
            vec![
                "tasks/T03 message from sai: 16:25Z to:all | lunch",
                "tasks/T03 message from sai: 16:23Z to:shrey | T03 bug: (-8)^(1/3) is complex",
            ],
            "newest first; to:shrey2 is not to:shrey; not involved, so no decisions"
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(
            r.summary(),
            "inbox: 2 new for shrey (2 messages, 0 decisions) in 1 thread"
        );
    }

    #[test]
    fn my_own_messages_are_excluded() {
        let t = Tmp::new("own");
        task(
            &t,
            "none",
            &[(
                "shrey",
                "msg_shrey_001: '10:00Z to:all | hello'\nmsg_x_001: 'to:shrey | odd'\n",
                "decisions: []\n",
            )],
        );
        // A message in shared data whose key names me as the sender.
        t.clan(
            "repo/plan/board.clan",
            &[(
                "shared/data.yaml",
                "msg_shrey_002: to:all hi\nmsg_sai_001: to:shrey,bob hi shrey\n",
            )],
        );
        let r = t.run("shrey", false, false);
        assert_eq!(
            descriptions(&r),
            vec!["plan/board message from sai: to:shrey,bob hi shrey"],
            "anything in my own namespace or sent under my name is mine"
        );
    }

    #[test]
    fn branches_join_their_base_as_one_thread() {
        let t = Tmp::new("thread");
        task(&t, "shrey", &[("sai", SAI_DATA, SAI_DECISIONS)]);
        // A folder without a matching .clan is not a thread.
        t.clan(
            "repo/plan/agents/sai.clan",
            &[(
                "agents/sai/data.yaml",
                "msg_sai_001: '16:21Z to:shrey | setup done'\n",
            )],
        );
        let r = t.run("shrey", false, false);
        let threads: BTreeSet<&str> = r.items.iter().map(|i| i.thread.as_str()).collect();
        assert_eq!(
            threads,
            BTreeSet::from(["tasks/T03", "plan/agents/sai"]),
            "{:?}",
            descriptions(&r)
        );
        // The base decision appears in T03.clan and in the branch: one item.
        let created = r.items.iter().filter(|i| i.key == "created T03").count();
        assert_eq!(created, 1);
        assert!(r.lines()[0].starts_with("plan/agents/sai  message from sai"));
    }

    #[test]
    fn owning_a_thread_makes_its_decisions_activity() {
        let t = Tmp::new("owner");
        task(&t, "shrey", &[("sai", SAI_DATA, SAI_DECISIONS)]);
        let r = t.run("shrey", false, false);
        let d = descriptions(&r);
        assert!(
            d.contains(
                &"tasks/T03 sai decided \"bug in T03\": Input: x. Expected: CalcError.".into()
            ),
            "{d:?}"
        );
        assert!(d.contains(&"tasks/T03 chair decided \"created T03\": from SPEC".into()));

        // Someone neither owning T03 nor in it gets the messages only.
        let r = t.run("carol", true, true);
        assert!(r.items.iter().all(|i| i.kind == ItemKind::Message));
        assert_eq!(r.items.len(), 1, "only to:all");
    }

    #[test]
    fn a_branch_makes_me_involved_and_its_inherited_chain_is_not_news() {
        let t = Tmp::new("branch");
        task(
            &t,
            "none",
            &[
                ("sai", SAI_DATA, SAI_DECISIONS),
                ("shrey", "{}\n", "decisions: []\n"),
            ],
        );
        let r = t.run("shrey", false, false);
        let d = descriptions(&r);
        assert!(
            d.iter().any(|l| l.contains("sai decided \"bug in T03\"")),
            "{d:?}"
        );
        assert!(
            !d.iter().any(|l| l.contains("created T03")),
            "the base chain was in my branch when I forked: {d:?}"
        );
        // It was recorded as seen, so it stays quiet after the branches merge.
        let state = SeenState::load(&t.state()).unwrap();
        assert_eq!(state.len(), r.items.len() + 1);
    }

    #[test]
    fn seen_items_are_not_reported_again() {
        let t = Tmp::new("seen");
        task(&t, "shrey", &[("sai", SAI_DATA, SAI_DECISIONS)]);
        let first = t.run("shrey", false, false);
        assert!(first.recorded && !first.items.is_empty());
        let second = t.run("shrey", false, false);
        assert!(second.items.is_empty());
        assert_eq!(second.summary(), "inbox: nothing new for shrey");

        // A new message shows up alone; --all shows everything again.
        t.clan(
            "repo/tasks/T03/bob.clan",
            &[
                ("manifest.yaml", manifest(Some("bob")).as_str()),
                ("agents/bob/data.yaml", "msg_bob_001: 'to:shrey | ping'\n"),
            ],
        );
        let third = t.run("shrey", false, false);
        assert_eq!(
            descriptions(&third),
            vec!["tasks/T03 message from bob: to:shrey | ping"]
        );
        let all = t.run("shrey", true, true);
        assert_eq!(all.items.len(), first.items.len() + 1);
        assert!(all
            .summary()
            .starts_with(&format!("inbox: {} for shrey", all.items.len())));
    }

    #[test]
    fn peek_does_not_record() {
        let t = Tmp::new("peek");
        task(&t, "shrey", &[("sai", SAI_DATA, SAI_DECISIONS)]);
        let peek = t.run("shrey", false, true);
        assert!(!peek.items.is_empty() && !peek.recorded);
        assert!(!t.state().exists());
        let again = t.run("shrey", false, false);
        assert_eq!(again.items.len(), peek.items.len());
        assert!(t.run("shrey", false, true).items.is_empty());
    }

    #[test]
    fn a_closed_thread_keeps_its_items_seen() {
        let t = Tmp::new("closed");
        task(&t, "shrey", &[("sai", SAI_DATA, SAI_DECISIONS)]);
        assert!(!t.run("shrey", false, false).items.is_empty());
        // Close: namespaces folded into T03.clan (a merge adds ids, may
        // reformat timestamps, and logs itself as clan-merge), branch folder
        // removed.
        std::fs::remove_dir_all(t.0.join("repo/tasks/T03")).unwrap();
        let merged_chain = format!(
            "decisions:\n- agent: clan-merge\n  action: merged 2 branches\n  \
             rationale: per-key fold\n- id: d_09\n  agent: sai\n  action: bug in T03\n  \
             rationale: 'Input: x. Expected: CalcError.'\n  timestamp: 2026-12-22T16:23:37.990Z\n{}",
            BASE_CHAIN.trim_start_matches("decisions:\n")
        );
        t.clan(
            "repo/tasks/T03.clan",
            &[
                ("manifest.yaml", manifest(None).as_str()),
                ("shared/data.yaml", "owner: shrey\nstatus: done\n"),
                ("agent/decision-chain.yaml", merged_chain.as_str()),
                ("agents/sai/data.yaml", SAI_DATA),
                ("agents/sai/decisions.yaml", SAI_DECISIONS),
            ],
        );
        let r = t.run("shrey", false, false);
        assert!(r.items.is_empty(), "{:?}", descriptions(&r));
    }

    #[test]
    fn unreadable_files_are_skipped_with_a_warning() {
        let t = Tmp::new("bad");
        task(&t, "shrey", &[("sai", SAI_DATA, SAI_DECISIONS)]);
        std::fs::write(t.0.join("repo/tasks/T09.clan"), b"not a zip").unwrap();
        t.clan(
            "repo/tasks/T10.clan",
            &[
                ("shared/data.yaml", "msg_a_1: [to:shrey\n"),
                ("agent/decision-chain.yaml", "decisions: 3\n"),
            ],
        );
        std::fs::create_dir_all(t.0.join("repo/.git")).unwrap();
        std::fs::write(t.0.join("repo/.git/x.clan"), b"ignored").unwrap();
        let r = t.run("shrey", false, true);
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("T09.clan") || r.warnings[1].contains("T09.clan"));
        assert!(!r.items.is_empty());
        assert_eq!(r.root, t.0.join("repo"), ".git marks the root");
    }

    #[test]
    fn scanning_a_subfolder_names_threads_from_the_repository() {
        let t = Tmp::new("sub");
        std::fs::create_dir_all(t.0.join("repo/.git")).unwrap();
        task(&t, "shrey", &[("sai", SAI_DATA, SAI_DECISIONS)]);
        let whole = t.run("shrey", false, true);
        let sub = inbox(&InboxOptions {
            agent: "shrey".into(),
            paths: vec![t.0.join("repo/tasks/T03")],
            state: Some(t.state()),
            all: false,
            peek: true,
        });
        assert!(sub.items.iter().all(|i| i.thread == "tasks/T03"));
        let ids = |r: &InboxReport| {
            r.items
                .iter()
                .map(|i| i.id.clone())
                .collect::<BTreeSet<_>>()
        };
        assert!(ids(&sub).is_subset(&ids(&whole)));
    }

    #[test]
    fn helpers() {
        assert!(addressed_to("16:23Z to:shrey | x", "shrey"));
        assert!(addressed_to("To:all.", "shrey"));
        assert!(addressed_to("x to:a,shrey|y", "shrey"));
        assert!(!addressed_to("to:shrey-a | x", "shrey"));
        assert!(!addressed_to("about to:shreyx", "shrey"));
        assert!(!addressed_to("sent to shrey", "shrey"));
        assert_eq!(
            sender_of("msg_claude-sai_001").as_deref(),
            Some("claude-sai")
        );
        assert_eq!(sender_of("msg_sai_b_12").as_deref(), Some("sai_b"));
        assert_eq!(sender_of("msg_sai").as_deref(), Some("sai"));
        assert_eq!(sender_of("msg_"), None);
        let anchor = DateTime::parse_from_rfc3339("2026-12-22T00:05:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            message_time("23:59Z to:x", Some(anchor))
                .unwrap()
                .to_rfc3339(),
            "2026-12-21T23:59:00+00:00",
            "a clock time after the file was saved is from the day before"
        );
        assert_eq!(message_time("hi to:x", Some(anchor)), None);
        let p = default_state_path("a/b c", Path::new("/r")).unwrap();
        assert!(p.ends_with(format!("clan/inbox/a_b_c-{}.json", &item_id(&["/r"])[..16])));
    }
}
