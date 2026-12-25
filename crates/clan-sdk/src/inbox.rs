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
//!   involved in (it owns the thread, or has a branch or namespace there);
//! - the **board**: a thread whose shared data has a `task` key is a task
//!   (`status` open/claimed/done, `owner`, `needs`, `not_by`, optional `files`
//!   and `symbols`). An open task whose needs are done and that the agent may
//!   take is *ready*; a task that became done is announced to everyone else;
//!   a task the agent had claimed that now has another owner is reported to
//!   it. A claimed task whose file has not changed here for its lease is
//!   *stale*: others may take it over, and its owner is told. [`board`]
//!   shows every task at once, and [`wait`] blocks until something new
//!   arrives.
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
use std::time::SystemTime;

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
/// How long a claimed task may go without a change before it is stale, when
/// neither its `lease` key nor the caller says otherwise.
pub const DEFAULT_LEASE: std::time::Duration = std::time::Duration::from_secs(600);

/// What an inbox item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemKind {
    /// An open task the agent can claim now.
    Ready,
    /// A task someone else finished.
    Done,
    /// A task the agent had claimed now belongs to someone else.
    Claimed,
    /// A task someone else claimed whose file has not changed here for its
    /// lease: the agent may take it over.
    Stale,
    /// A task the agent claimed whose file has not changed here for its
    /// lease: others may take it over unless it lands a change.
    OwnStale,
    /// A `msg_*` data key addressed to the agent.
    Message,
    /// A decision another agent recorded in one of the agent's threads.
    Decision,
}

impl ItemKind {
    /// Ready, done, claimed and stale: items about the task board.
    pub fn is_board(self) -> bool {
        matches!(
            self,
            Self::Ready | Self::Done | Self::Claimed | Self::Stale | Self::OwnStale
        )
    }

    /// Listed before everything else, across threads: a claim about to be
    /// lost, then work to take.
    fn rank(self) -> u8 {
        match self {
            Self::OwnStale => 0,
            Self::Ready => 1,
            Self::Stale => 2,
            _ => 3,
        }
    }
}

/// One thing that concerns the agent.
#[derive(Debug, Clone)]
pub struct InboxItem {
    /// Stable identity: a hash of thread, kind and content.
    pub id: String,
    /// The thread, e.g. `tasks/T03`.
    pub thread: String,
    pub kind: ItemKind,
    /// Who wrote it; for a board item, the task's owner (empty if none).
    pub from: String,
    /// The message key, the decision's action, or the task id.
    pub key: String,
    /// The message value, the decision's rationale, or the task title, on
    /// one line.
    pub text: String,
    /// For a ready task, what it may touch: `files: ...; symbols: ...`; for
    /// a stale one, the command to take it over or to keep it.
    pub detail: String,
    /// The file it was read from, relative to the scan root.
    pub file: String,
    /// Best-effort time, used only to order the output: a decision's
    /// timestamp, or a message's leading `HH:MMZ` dated by its file.
    pub when: Option<DateTime<Utc>>,
    /// For a stale task: how long its file has not changed here, and its
    /// lease.
    pub lapse: Option<(std::time::Duration, std::time::Duration)>,
}

impl InboxItem {
    /// The item as one line (without the thread column).
    pub fn describe(&self) -> String {
        match self.kind {
            ItemKind::Ready if self.detail.is_empty() => format!("ready to claim: {}", self.text),
            ItemKind::Ready => format!("ready to claim: {}  [{}]", self.text, self.detail),
            ItemKind::Done if self.from.is_empty() => format!("done: {}", self.text),
            ItemKind::Done => format!("done by {}: {}", self.from, self.text),
            ItemKind::Claimed => format!("claimed by {} (not you)", self.from),
            ItemKind::Stale => {
                let (idle, lease) = self.lapse.unwrap_or_default();
                format!(
                    "stale: claimed by {}, no change here for {} (lease {}); take over: {}",
                    self.from,
                    span(idle),
                    span(lease),
                    self.detail
                )
            }
            ItemKind::OwnStale => {
                let (idle, _) = self.lapse.unwrap_or_default();
                format!(
                    "your claim is stale here ({}): land progress or {}",
                    span(idle),
                    self.detail
                )
            }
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
    /// Members that could not be read, and paths that could not be walked.
    pub warnings: Vec<String>,
    /// Files that could not be opened (not a zip yet: maybe being written).
    pub unreadable: Vec<String>,
    /// Every task found (threads with a `task` key).
    pub tasks: Vec<Task>,
    /// Number of `.clan` files read.
    pub files: usize,
    /// How soon the next claimed task goes stale, if one is claimed.
    pub next_lapse: Option<std::time::Duration>,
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
    /// How long a claimed task may go unchanged before it is stale, unless
    /// the task has a `lease` key; `None` means [`DEFAULT_LEASE`].
    pub lease: Option<std::time::Duration>,
    /// Corrects each task's status, owner and idle time before board items
    /// are made (a clan sync session: the log, not the files, decides who
    /// holds a task). Called on every scan, so it can read fresh state.
    pub overlay: Option<Overlay>,
}

/// Adjusts scanned tasks in place: see [`InboxOptions::overlay`].
pub type OverlayFn = dyn Fn(&mut [Task]) + Send + Sync;

/// See [`InboxOptions::overlay`].
#[derive(Clone)]
pub struct Overlay(pub std::sync::Arc<OverlayFn>);

impl std::fmt::Debug for Overlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Overlay")
    }
}

impl InboxOptions {
    fn lease(&self) -> std::time::Duration {
        self.lease.unwrap_or(DEFAULT_LEASE)
    }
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
    /// Set by [`wait`] when it gave up: how long it waited.
    pub timed_out: Option<std::time::Duration>,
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
            return match self.timed_out {
                Some(waited) => format!(
                    "inbox: nothing{new} for {} after {} s",
                    self.agent,
                    waited.as_secs()
                ),
                None => format!("inbox: nothing{new} for {}", self.agent),
            };
        }
        let count = |kind| self.items.iter().filter(|i| i.kind == kind).count();
        let mut kinds = Vec::new();
        for (kind, label) in [
            (ItemKind::Ready, "ready"),
            (ItemKind::Done, "done"),
            (ItemKind::Claimed, "claimed"),
            (ItemKind::Stale, "stale"),
            (ItemKind::OwnStale, "own stale"),
        ] {
            let n = count(kind);
            if n > 0 {
                kinds.push(format!("{n} {label}"));
            }
        }
        kinds.push(plural(count(ItemKind::Message), "message"));
        kinds.push(plural(count(ItemKind::Decision), "decision"));
        let threads: BTreeSet<&str> = self.items.iter().map(|i| i.thread.as_str()).collect();
        format!(
            "inbox: {}{new} for {} ({}) in {}",
            self.items.len(),
            self.agent,
            kinds.join(", "),
            plural(threads.len(), "thread"),
        )
    }
}

/// A duration for people: `45 s` under two minutes, else whole minutes.
pub fn span(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    if secs < 120 {
        format!("{secs} s")
    } else {
        format!("{} min", secs / 60)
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
    run(opts, false).report
}

fn scan_paths(opts: &InboxOptions) -> Vec<PathBuf> {
    if opts.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        opts.paths.clone()
    }
}

/// What [`run`] found, with what [`wait`] needs to know besides.
struct Run {
    report: InboxReport,
    /// How many files could not be opened.
    unreadable: usize,
    /// How soon the next claim goes stale.
    next_lapse: Option<std::time::Duration>,
}

/// [`inbox`], also returning how many files could not be opened. With
/// `quiet_unreadable`, those are not warned about (a file being written
/// right now; [`wait`] reads it again next round).
fn run(opts: &InboxOptions, quiet_unreadable: bool) -> Run {
    let scan = scan_at(
        &opts.agent,
        &scan_paths(opts),
        opts.lease(),
        SystemTime::now(),
        opts.overlay.as_ref(),
    );
    let next_lapse = scan.next_lapse;
    let unreadable = scan.unreadable.len();
    let mut warnings = scan.warnings;
    if !quiet_unreadable {
        warnings.extend(scan.unreadable);
    }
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

    let report = InboxReport {
        agent: opts.agent.clone(),
        root: scan.root,
        state_path,
        items,
        warnings,
        all: opts.all,
        recorded,
        timed_out: None,
    };
    Run {
        report,
        unreadable,
        next_lapse,
    }
}

/// First, across all threads: own stale claims, ready tasks, stale tasks to
/// take over. Then by thread, board items first, then newest first; items
/// without a time last.
fn sort_items(items: &mut [InboxItem]) {
    items.sort_by(|a, b| {
        a.kind
            .rank()
            .cmp(&b.kind.rank())
            .then_with(|| a.thread.cmp(&b.thread))
            .then_with(|| b.kind.is_board().cmp(&a.kind.is_board()))
            .then_with(|| b.when.cmp(&a.when))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| b.key.cmp(&a.key))
            .then_with(|| a.id.cmp(&b.id))
    });
}

// ---------------------------------------------------------------------------
// Waiting
// ---------------------------------------------------------------------------

/// Block until [`inbox`] has something new for `opts.agent`, then return it
/// exactly as [`inbox`] would (recorded as seen unless `opts.peek`).
///
/// Every `interval` it stats the `*.clan` files under the paths and reads
/// them again only when one was added, removed, or changed size or mtime,
/// or when a claimed task's lease runs out (it sleeps no longer than that,
/// so a stale claim wakes it although no file changed). A file that cannot
/// be opened (being written right now) is skipped without a warning and
/// read again next round. After `timeout` (`None`: never) it returns an
/// empty report with `timed_out` set. `opts.all` is ignored: seen items
/// would wake it at once.
pub fn wait(
    opts: &InboxOptions,
    interval: std::time::Duration,
    timeout: Option<std::time::Duration>,
) -> InboxReport {
    use std::time::Instant;
    let opts = InboxOptions {
        all: false,
        ..opts.clone()
    };
    let peek = InboxOptions {
        peek: true,
        ..opts.clone()
    };
    let paths = scan_paths(&opts);
    let start = Instant::now();
    let mut last = None;
    let mut retry = false;
    // When the next claimed task goes stale: read again then, changed or not.
    let mut lapse: Option<Instant> = None;
    let mut warnings = Vec::new();
    loop {
        let print = fingerprint(&paths);
        let lapsed = lapse.is_some_and(|at| Instant::now() >= at);
        if retry || lapsed || last.as_ref() != Some(&print) {
            // Look without recording; record only once there is news, so a
            // concurrent `clan inbox` that marked things seen is respected.
            let looked = run(&peek, true);
            retry = looked.unreadable > 0 && last.as_ref() != Some(&print);
            last = Some(print);
            // A little late rather than early: the scan measures with the
            // system clock, the sleep with a monotonic one.
            lapse = looked
                .next_lapse
                .map(|d| Instant::now() + d + std::time::Duration::from_millis(20));
            let looked = looked.report;
            warnings.clone_from(&looked.warnings);
            if !looked.items.is_empty() {
                if opts.peek {
                    return looked;
                }
                let report = run(&opts, true).report;
                if !report.items.is_empty() {
                    return report;
                }
            }
        }
        let mut nap = interval;
        if let Some(at) = lapse {
            nap = nap.min(at.saturating_duration_since(Instant::now()));
        }
        let elapsed = start.elapsed();
        if let Some(timeout) = timeout {
            if elapsed >= timeout {
                return InboxReport {
                    agent: opts.agent.clone(),
                    root: scan_root(&paths),
                    state_path: opts
                        .state
                        .clone()
                        .or_else(|| default_state_path(&opts.agent, &scan_root(&paths))),
                    warnings,
                    timed_out: Some(timeout),
                    ..InboxReport::default()
                };
            }
            std::thread::sleep(nap.min(timeout - elapsed));
        } else {
            std::thread::sleep(nap);
        }
    }
}

/// Size and mtime of every `*.clan` file under `paths`: what [`wait`]
/// compares between rounds.
type Fingerprint = BTreeMap<PathBuf, (u64, Option<std::time::SystemTime>)>;

fn fingerprint(paths: &[PathBuf]) -> Fingerprint {
    let mut files = BTreeSet::new();
    let mut ignored = Vec::new();
    for path in paths {
        if path.is_dir() {
            walk(path, &mut files, &mut ignored);
        } else {
            files.insert(path.clone());
        }
    }
    files
        .into_iter()
        .filter_map(|f| {
            let meta = std::fs::metadata(&f).ok()?;
            Some((f, (meta.len(), meta.modified().ok())))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The task board
// ---------------------------------------------------------------------------

/// Shared-data keys that describe a task.
const TASK_KEYS: &[&str] = &[
    "task", "status", "owner", "needs", "not_by", "files", "symbols", "lease",
];

/// A task: a thread whose shared data has a `task` key. Older tasks were
/// claimed in per-agent branches (`X/<agent>.clan`, namespaced data); their
/// task keys are laid over the shared data of `X.clan`.
#[derive(Debug, Clone)]
pub struct Task {
    pub thread: String,
    /// The task's own file, `X.clan`, relative to the scan root.
    pub file: String,
    /// The `task` key, e.g. `T09`.
    pub id: String,
    /// The manifest title.
    pub title: String,
    /// `open`, `claimed` or `done` (lower-cased).
    pub status: String,
    /// `None` when `none` or empty.
    pub owner: Option<String>,
    /// Task ids that must be done first.
    pub needs: Vec<String>,
    /// Who may not take it: agent ids, or `owner of <task>`.
    pub not_by: Vec<String>,
    pub files: Option<String>,
    pub symbols: Option<String>,
    /// How many distinct decisions wrote `status` or `owner`. It grows when
    /// the task is claimed, finished or reopened, and only then.
    pub generation: usize,
    /// Agents that recorded a decision writing `owner` (a claim).
    pub claimers: BTreeSet<String>,
    /// Time of the newest decision that wrote `status` or `owner`.
    pub when: Option<DateTime<Utc>>,
    /// How long a claim may go unchanged before it is stale: the task's
    /// `lease` key (seconds), else the caller's default.
    pub lease: std::time::Duration,
    /// When the task's files last changed in this folder, by this machine's
    /// clock: the newest mtime of `X.clan` and `X/*.clan`.
    pub changed: Option<SystemTime>,
    /// How long they have not changed, measured when they were read.
    pub idle: Option<std::time::Duration>,
}

/// Whether an agent can take a task now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    /// Not open: claimed or done.
    NotOpen,
    /// Open but left to another agent (`owner` set).
    Reserved(String),
    /// `not_by` excludes the agent (the entry that does).
    Barred(String),
    /// These needs are not done yet.
    Blocked(Vec<String>),
    /// Claimed by `owner`, but unchanged here for `idle`, longer than its
    /// lease: the agent may take it over.
    Stale {
        owner: String,
        idle: std::time::Duration,
    },
    /// The agent's own claim, unchanged here for this long, longer than its
    /// lease: others may take it over.
    OwnStale(std::time::Duration),
}

impl Readiness {
    /// For the board's READY column.
    pub fn label(&self) -> String {
        match self {
            Self::Ready => "yes".into(),
            Self::NotOpen => "no".into(),
            Self::Reserved(owner) => format!("no (left to {owner})"),
            Self::Barred(rule) => format!("no (not_by: {rule})"),
            Self::Blocked(needs) => format!("blocked by {}", needs.join(", ")),
            Self::Stale { owner, idle } => format!("stale (owner {owner}, {})", span(*idle)),
            Self::OwnStale(idle) => format!("no (your claim is stale, {})", span(*idle)),
        }
    }

    /// Ready, or stale: the agent can take it now.
    pub fn is_takeable(&self) -> bool {
        matches!(self, Self::Ready | Self::Stale { .. })
    }
}

impl Task {
    /// `files: ...; symbols: ...`, or empty.
    pub fn scope(&self) -> String {
        let mut parts = Vec::new();
        if let Some(f) = &self.files {
            parts.push(format!("files: {f}"));
        }
        if let Some(s) = &self.symbols {
            parts.push(format!("symbols: {s}"));
        }
        parts.join("; ")
    }

    fn is(&self, status: &str) -> bool {
        self.status == status
    }

    /// How long a claimed task has gone unchanged here, if that is at least
    /// its lease. Open and done tasks, and claims without an owner, are
    /// never stale.
    pub fn stale(&self) -> Option<std::time::Duration> {
        self.idle
            .filter(|idle| self.is("claimed") && self.owner.is_some() && *idle >= self.lease)
    }

    /// For a claim that is not stale yet: how long until it is.
    fn until_stale(&self) -> Option<std::time::Duration> {
        if !self.is("claimed") || self.owner.is_none() || self.stale().is_some() {
            return None;
        }
        self.idle.map(|idle| self.lease - idle)
    }

    /// Whether `agent` can take this task, given every task scanned.
    pub fn readiness(&self, agent: &str, tasks: &[Task]) -> Readiness {
        let stale = match (self.stale(), self.owner.as_deref()) {
            (Some(idle), Some(owner)) if owner == agent => return Readiness::OwnStale(idle),
            (Some(idle), Some(owner)) => Some((owner.to_string(), idle)),
            _ => None,
        };
        if stale.is_none() && !self.is("open") {
            return Readiness::NotOpen;
        }
        if let Some(owner) = self
            .owner
            .as_ref()
            .filter(|o| *o != agent && stale.is_none())
        {
            return Readiness::Reserved(owner.clone());
        }
        for rule in &self.not_by {
            let barred = match strip_prefix_ci(rule, "owner of ") {
                Some(other) => tasks
                    .iter()
                    .any(|t| t.id == other.trim() && t.owner.as_deref() == Some(agent)),
                None => rule == agent,
            };
            if barred {
                return Readiness::Barred(rule.clone());
            }
        }
        let open: Vec<String> = self
            .needs
            .iter()
            .filter(|need| !tasks.iter().any(|t| &t.id == *need && t.is("done")))
            .cloned()
            .collect();
        if !open.is_empty() {
            Readiness::Blocked(open)
        } else if let Some((owner, idle)) = stale {
            Readiness::Stale { owner, idle }
        } else {
            Readiness::Ready
        }
    }

    /// The command for `agent` to take this task over from its owner.
    pub fn takeover_command(&self, agent: &str) -> String {
        format!("clan task takeover {} --agent {agent}", self.id)
    }

    /// The command for the owner to keep its claim fresh.
    pub fn beat_command(&self, agent: &str) -> String {
        format!("clan task beat {} --agent {agent}", self.id)
    }

    fn read(
        thread: &str,
        files: &[Loaded],
        lease: std::time::Duration,
        now: SystemTime,
    ) -> Option<Self> {
        let base_rel = format!("{thread}.clan");
        let base = files.iter().find(|f| f.rel == base_rel)?;
        let data = task_data(base, files);
        let text = |key: &str| {
            data.get(key)
                .map(scalar_text)
                .map(|s| one_line(&s))
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
        };
        let id = text("task")?;
        let list = |key: &str, sep: &dyn Fn(char) -> bool| -> Vec<String> {
            match data.get(key) {
                Some(Value::Sequence(items)) => items.iter().map(scalar_text).collect(),
                Some(v) => scalar_text(v).split(sep).map(str::to_string).collect(),
                None => Vec::new(),
            }
            .into_iter()
            .map(|s| one_line(&s))
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
            .collect()
        };

        // Decisions that wrote status or owner, each counted once however
        // many files carry it.
        let mut writes = BTreeSet::new();
        let mut claimers = BTreeSet::new();
        let mut when = None;
        for f in files {
            for (owner, list) in &f.decisions {
                for d in list {
                    let fields = fields_changed(d);
                    let action = d.get("action").and_then(Value::as_str).unwrap_or("");
                    let agent = d
                        .get("agent")
                        .and_then(Value::as_str)
                        .or(owner.as_deref())
                        .unwrap_or("?")
                        .trim()
                        .to_string();
                    let claim = match &fields {
                        Some(f) => f.iter().any(|k| k == "owner") && !f.iter().any(|k| k == "task"),
                        None => strip_prefix_ci(action.trim(), "claim").is_some(),
                    };
                    if claim {
                        claimers.insert(agent);
                    }
                    let wrote = fields
                        .as_ref()
                        .is_some_and(|f| f.iter().any(|k| k == "status" || k == "owner"));
                    if !wrote {
                        continue;
                    }
                    let identity = match d.get("id").and_then(Value::as_str) {
                        Some(id) => id.to_string(),
                        None => item_id(&[&serde_yaml::to_string(d).unwrap_or_default()]),
                    };
                    writes.insert(identity);
                    let at = d
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|t| t.with_timezone(&Utc));
                    when = when.max(at);
                }
            }
        }

        // Measured with this machine's clock only: when the files last
        // changed here, never a time written on another machine.
        let changed = files.iter().filter_map(|f| f.modified).max();
        let lease = data
            .get("lease")
            .map(scalar_text)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|secs| secs.is_finite() && *secs > 0.0)
            .map(std::time::Duration::from_secs_f64)
            .unwrap_or(lease);

        Some(Self {
            thread: thread.to_string(),
            file: base.rel.clone(),
            title: base
                .title
                .as_deref()
                .map(one_line)
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| id.clone()),
            status: text("status").unwrap_or_default().to_lowercase(),
            owner: text("owner"),
            needs: list("needs", &|c: char| c == ',' || c.is_whitespace()),
            not_by: list("not_by", &|c: char| c == ','),
            files: text("files"),
            symbols: text("symbols"),
            generation: writes.len(),
            claimers,
            when: when.or(base.updated_at),
            lease,
            changed,
            // A file stamped in the future has just changed.
            idle: changed.map(|at| now.duration_since(at).unwrap_or_default()),
            id,
        })
    }
}

/// The task keys of a thread: `X.clan`'s shared data, with what each legacy
/// branch `X/<agent>.clan` wrote in its namespace laid over it. A branch key
/// counts only if the branch changed it (it differs from the branch's copy
/// of the shared data); if `X.clan` changed it too since the fork, the file
/// modified later wins.
fn task_data(base: &Loaded, files: &[Loaded]) -> Mapping {
    let base_shared = shared_data(base);
    let mut data = base_shared.cloned().unwrap_or_default();
    let mut branches: Vec<&Loaded> = files.iter().filter(|f| f.rel != base.rel).collect();
    branches.sort_by(|a, b| a.updated_at.cmp(&b.updated_at).then(a.rel.cmp(&b.rel)));
    for branch in branches {
        let forked = shared_data(branch);
        let own = |ns: &Option<String>| match (&branch.fork_agent, ns) {
            (_, None) => false,
            (Some(agent), Some(ns)) => agent.trim() == ns,
            (None, Some(_)) => true,
        };
        for (_, ns_data) in branch.data.iter().filter(|(ns, _)| own(ns)) {
            for key in TASK_KEYS {
                let Some(value) = ns_data.get(*key) else {
                    continue;
                };
                let at_fork = forked.and_then(|m| m.get(*key));
                if at_fork == Some(value) {
                    continue;
                }
                let now = base_shared.and_then(|m| m.get(*key));
                if now == at_fork || branch.updated_at > base.updated_at {
                    data.insert(Value::from(*key), value.clone());
                }
            }
        }
    }
    data
}

fn shared_data(file: &Loaded) -> Option<&Mapping> {
    file.data
        .iter()
        .find(|(ns, _)| ns.is_none())
        .map(|(_, data)| data)
}

/// A decision's `fields_changed`, if it records one.
fn fields_changed(decision: &Value) -> Option<Vec<String>> {
    match decision.get("fields_changed")? {
        Value::Sequence(keys) => Some(
            keys.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        ),
        _ => None,
    }
}

/// A scalar as text; a list as `a, b`.
fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Sequence(items) => items.iter().map(scalar_text).collect::<Vec<_>>().join(", "),
        _ => String::new(),
    }
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// Board items for `agent`: ready tasks, tasks others finished, tasks it
/// had claimed that now belong to someone else, and stale claims. Identities
/// change only when what is announced changes, so each is shown once; a
/// stale claim once per stale episode (the files' mtime here marks it).
fn board_items(agent: &str, tasks: &[Task], out: &mut Collector) {
    for task in tasks {
        let owner = task.owner.clone().unwrap_or_default();
        let generation = task.generation.to_string();
        let item = |kind, id: String, detail: String| InboxItem {
            id,
            thread: task.thread.clone(),
            kind,
            from: owner.clone(),
            key: task.id.clone(),
            text: task.title.clone(),
            detail,
            file: task.file.clone(),
            when: task.when,
            lapse: None,
        };
        let episode = || {
            let at = task
                .changed
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .unwrap_or_default();
            format!("{}.{:09}", at.as_secs(), at.subsec_nanos())
        };
        let readiness = task.readiness(agent, tasks);
        if let Readiness::Stale { idle, .. } | Readiness::OwnStale(idle) = readiness {
            let (kind, label, command) = match readiness {
                Readiness::OwnStale(_) => {
                    (ItemKind::OwnStale, "own-stale", task.beat_command(agent))
                }
                _ => (ItemKind::Stale, "stale", task.takeover_command(agent)),
            };
            let id = item_id(&[&task.thread, label, &owner, &generation, &episode()]);
            out.push(InboxItem {
                lapse: Some((idle, task.lease)),
                ..item(kind, id, command)
            });
        }
        if readiness == Readiness::Ready {
            let id = item_id(&[
                &task.thread,
                "ready",
                &task.status,
                &owner,
                &task.needs.join(","),
                &task.title,
                &generation,
            ]);
            out.push(item(ItemKind::Ready, id, task.scope()));
        }
        let mine = owner == agent;
        if task.is("done") && !mine {
            let id = item_id(&[&task.thread, "done", &owner, &generation]);
            out.push(item(ItemKind::Done, id, String::new()));
        }
        if !mine && !owner.is_empty() && task.claimers.contains(agent) {
            let id = item_id(&[&task.thread, "claimed", &owner, &generation]);
            out.push(item(ItemKind::Claimed, id, String::new()));
        }
    }
}

/// Every task under some paths, for `clan inbox --board`.
#[derive(Debug, Default)]
pub struct Board {
    pub agent: String,
    pub root: PathBuf,
    /// Ordered by task id (`T2` before `T10`).
    pub tasks: Vec<Task>,
    pub warnings: Vec<String>,
}

/// Read every task under `paths` (default `.`), with `lease` (`None`:
/// [`DEFAULT_LEASE`]) for tasks without a `lease` key. Records nothing.
pub fn board(agent: &str, paths: &[PathBuf], lease: Option<std::time::Duration>) -> Board {
    let opts = InboxOptions {
        paths: paths.to_vec(),
        lease,
        ..InboxOptions::default()
    };
    let scan = scan(agent, &scan_paths(&opts), opts.lease());
    let mut tasks = scan.tasks;
    tasks.sort_by(|a, b| {
        natural_key(&a.id)
            .cmp(&natural_key(&b.id))
            .then(a.thread.cmp(&b.thread))
    });
    let mut warnings = scan.warnings;
    warnings.extend(scan.unreadable);
    Board {
        agent: agent.to_string(),
        root: scan.root,
        tasks,
        warnings,
    }
}

impl Board {
    /// A table: task, status, owner, ready for the agent, title, scope.
    pub fn lines(&self) -> Vec<String> {
        if self.tasks.is_empty() {
            return vec![format!("board: no tasks under {}", self.root.display())];
        }
        let ready = format!("READY ({})", self.agent);
        let mut rows = vec![[
            "TASK".to_string(),
            "STATUS".into(),
            "OWNER".into(),
            ready,
            "TITLE".into(),
            "SCOPE".into(),
        ]];
        for t in &self.tasks {
            rows.push([
                t.id.clone(),
                if t.status.is_empty() {
                    "?".into()
                } else {
                    t.status.clone()
                },
                t.owner.clone().unwrap_or_else(|| "-".into()),
                t.readiness(&self.agent, &self.tasks).label(),
                t.title.clone(),
                t.scope(),
            ]);
        }
        let mut widths = [0usize; 6];
        for row in &rows {
            for (w, cell) in widths.iter_mut().zip(row) {
                *w = (*w).max(cell.chars().count());
            }
        }
        rows.iter()
            .map(|row| {
                let mut line = String::new();
                for (i, cell) in row.iter().enumerate() {
                    if i + 1 == row.len() {
                        line.push_str(cell);
                    } else {
                        line.push_str(&format!("{cell:<w$}  ", w = widths[i]));
                    }
                }
                line.trim_end().to_string()
            })
            .collect()
    }

    /// The first task the agent can claim now.
    pub fn first_ready(&self) -> Option<&Task> {
        self.tasks
            .iter()
            .find(|t| t.readiness(&self.agent, &self.tasks) == Readiness::Ready)
    }

    /// The first stale task the agent can take over.
    pub fn first_stale(&self) -> Option<&Task> {
        self.tasks.iter().find(|t| {
            matches!(
                t.readiness(&self.agent, &self.tasks),
                Readiness::Stale { .. }
            )
        })
    }
}

/// `T2` before `T10`: text and numbers compared as such.
fn natural_key(id: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut digits = String::new();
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

// ---------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------

/// Read every `.clan` file under `paths` and collect what concerns `agent`,
/// seen or not. A claimed task without a `lease` key is stale after `lease`.
pub fn scan(agent: &str, paths: &[PathBuf], lease: std::time::Duration) -> Scan {
    scan_at(agent, paths, lease, SystemTime::now(), None)
}

/// [`scan`], measuring how long task files went unchanged up to `now`.
fn scan_at(
    agent: &str,
    paths: &[PathBuf],
    lease: std::time::Duration,
    now: SystemTime,
    overlay: Option<&Overlay>,
) -> Scan {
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
    let mut unreadable = Vec::new();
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
            Err(e) => unreadable.push(format!("skipping {rel}: {e}")),
        }
    }

    let mut out = Collector::default();
    for (thread, files) in &threads {
        collect_thread(agent, thread, files, &mut out);
    }
    let mut tasks: Vec<Task> = threads
        .iter()
        .filter_map(|(thread, files)| Task::read(thread, files, lease, now))
        .collect();
    if let Some(o) = overlay {
        (o.0)(&mut tasks);
    }
    board_items(agent, &tasks, &mut out);
    let next_lapse = tasks.iter().filter_map(Task::until_stale).min();
    Scan {
        root,
        items: out.items,
        known: out.known.into_iter().collect(),
        warnings,
        unreadable,
        tasks,
        files: count,
        next_lapse,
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
    title: Option<String>,
    updated_at: Option<DateTime<Utc>>,
    /// The file's mtime, by this machine's clock.
    modified: Option<SystemTime>,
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
    let mut loaded = Loaded {
        modified: modified(path),
        ..Loaded::default()
    };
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
                loaded.title = value.get("title").map(scalar_text);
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

/// A file's mtime: when it last changed in this folder, by this machine's
/// clock. The only time a lease is measured against.
fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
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
                    detail: String::new(),
                    file: f.rel.clone(),
                    when: message_time(value, f.updated_at),
                    lapse: None,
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
                // A decision that only wrote messages (or progress notes) is
                // not news of its own: the message is reported as such.
                if fields_changed(d).is_some_and(|f| {
                    !f.is_empty()
                        && f.iter()
                            .all(|k| k.starts_with("msg_") || k.starts_with("progress_"))
                }) {
                    continue;
                }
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
                    detail: String::new(),
                    file: f.rel.clone(),
                    when: d.when,
                    lapse: None,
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
                lease: None,
                overlay: None,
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
        let shared = format!("task: T03\nowner: {owner}\nstatus: claimed\n");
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
            lease: None,
            overlay: None,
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
        assert_eq!(sender_of("msg_clan-sai_001").as_deref(), Some("clan-sai"));
        assert_eq!(
            sender_of("msg_clan-sai-b_002").as_deref(),
            Some("clan-sai-b")
        );
        // Older lead ids still parse.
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

    // --- The task board ---

    /// One decision of a chain: `(id, agent, action, fields_changed)`.
    type D<'a> = (&'a str, &'a str, &'a str, &'a [&'a str]);

    fn chain(decisions: &[D]) -> String {
        let mut out = "decisions:\n".to_string();
        for (n, (id, agent, action, fields)) in decisions.iter().enumerate() {
            out.push_str(&format!(
                "- id: {id}\n  agent: {agent}\n  action: {action}\n  rationale: ''\n  \
                 timestamp: 2026-12-22T16:{:02}:00+00:00\n",
                10 + n
            ));
            if !fields.is_empty() {
                out.push_str(&format!("  fields_changed: [{}]\n", fields.join(", ")));
            }
        }
        out
    }

    const CREATED: D = (
        "d_c",
        "chair",
        "created",
        &["task", "status", "owner", "needs", "not_by"],
    );

    /// `repo/tasks/<id>.clan` titled `title` with shared `data` and `decisions`.
    #[test]
    fn an_overlay_decides_status_over_the_files() {
        // a clan sync session: the log says T01 is held and T02 done, while
        // the files here still say open
        let t = Tmp::new("overlay");
        task_file(&t, "T01", "A", "status: open\n", &[CREATED]);
        task_file(&t, "T02", "B", "status: open\n", &[CREATED]);
        task_file(&t, "T03", "C", "status: open\nneeds: T02\n", &[CREATED]);
        let opts = InboxOptions {
            agent: "shrey".into(),
            paths: vec![t.0.join("repo")],
            state: Some(t.state()),
            peek: true,
            ..InboxOptions::default()
        };
        let ready = |r: &InboxReport| {
            r.items
                .iter()
                .filter(|i| i.kind == ItemKind::Ready)
                .map(|i| i.key.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ready(&inbox(&opts)), vec!["T01", "T02"]);
        let log = InboxOptions {
            overlay: Some(Overlay(std::sync::Arc::new(|tasks: &mut [Task]| {
                for t in tasks {
                    match t.id.as_str() {
                        "T01" => (t.status, t.owner) = ("claimed".into(), Some("sai".into())),
                        "T02" => (t.status, t.owner) = ("done".into(), Some("sai".into())),
                        _ => {}
                    }
                    t.idle = Some(std::time::Duration::ZERO);
                }
            }))),
            ..opts
        };
        assert_eq!(ready(&inbox(&log)), vec!["T03"]);
    }

    fn task_file(t: &Tmp, id: &str, title: &str, data: &str, decisions: &[D]) -> PathBuf {
        let m = format!(
            "clan_version: 1\nclan_version_minor: 2\ntitle: {title}\n\
             updated_at: 2026-12-22T16:30:00+00:00\n"
        );
        let data = format!("task: {id}\n{data}");
        let chain = chain(decisions);
        t.clan(
            &format!("repo/tasks/{id}.clan"),
            &[
                ("manifest.yaml", m.as_str()),
                ("shared/data.yaml", data.as_str()),
                ("agent/decision-chain.yaml", chain.as_str()),
            ],
        )
    }

    fn board_lines(r: &InboxReport) -> Vec<String> {
        r.items
            .iter()
            .filter(|i| i.kind.is_board())
            .map(|i| format!("{} {}", i.thread, i.describe()))
            .collect()
    }

    #[test]
    fn ready_once_its_needs_are_done() {
        let t = Tmp::new("ready");
        let claimed_t01: &[D] = &[CREATED, ("d_1", "sai", "claimed T01", &["owner", "status"])];
        task_file(
            &t,
            "T01",
            "Tokenizer",
            "status: claimed\nowner: sai\nneeds: none\n",
            claimed_t01,
        );
        task_file(
            &t,
            "T09",
            "Parse numbers",
            "status: open\nowner: none\nneeds: T01, T07\nnot_by: none\n\
             files: calc/parser.py\nsymbols: parse_number\n",
            &[CREATED],
        );
        task_file(
            &t,
            "T07",
            "Lexer",
            "status: done\nowner: shrey\n",
            &[CREATED],
        );
        let r = t.run("shrey", false, false);
        assert!(board_lines(&r).is_empty(), "{:?}", descriptions(&r));
        let b = board("shrey", &[t.0.join("repo")], None);
        let t09 = b.tasks.iter().find(|t| t.id == "T09").unwrap();
        assert_eq!(
            t09.readiness("shrey", &b.tasks),
            Readiness::Blocked(vec!["T01".into()]),
            "T07 is done; T01 is not"
        );

        // T01 is finished: T09 is ready, and T01 done is news.
        let done: &[D] = &[CREATED, claimed_t01[1], ("d_2", "sai", "done", &["status"])];
        task_file(&t, "T01", "Tokenizer", "status: done\nowner: sai\n", done);
        let r = t.run("shrey", false, false);
        assert_eq!(
            board_lines(&r),
            vec![
                "tasks/T09 ready to claim: Parse numbers  \
                 [files: calc/parser.py; symbols: parse_number]",
                "tasks/T01 done by sai: Tokenizer",
            ],
            "ready first"
        );
        assert_eq!(r.items[0].kind, ItemKind::Ready);
        assert!(r.lines()[0].starts_with("tasks/T09  ready to claim"));
        assert!(
            r.summary()
                .starts_with("inbox: 2 new for shrey (1 ready, 1 done, 0 messages"),
            "{}",
            r.summary()
        );
        assert!(t.run("shrey", false, false).items.is_empty(), "each once");

        // An unknown need is never done.
        task_file(&t, "T10", "X", "status: open\nneeds: T99\n", &[CREATED]);
        assert!(t.run("shrey", false, true).items.is_empty());
    }

    #[test]
    fn a_step_that_only_wrote_a_message_is_not_a_decision_item() {
        let t = Tmp::new("msgstep");
        let steps: &[D] = &[
            CREATED,
            ("d_1", "shrey", "claimed T05", &["owner", "status"]),
            ("d_2", "sai", "message to shrey", &["msg_sai_001"]),
            ("d_3", "sai", "progress on T05", &["progress_sai"]),
        ];
        task_file(
            &t,
            "T05",
            "Parser",
            "status: claimed\nowner: shrey\nmsg_sai_001: '16:20Z to:shrey | hi'\n",
            steps,
        );
        let r = t.run("shrey", false, false);
        let kinds: Vec<ItemKind> = r.items.iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            [ItemKind::Message, ItemKind::Decision],
            "{:?}",
            descriptions(&r)
        );
        assert_eq!(r.items[1].key, "created", "only the chair's step");
    }

    #[test]
    fn not_by_bars_an_agent_or_the_owner_of_a_task() {
        let t = Tmp::new("notby");
        task_file(&t, "T01", "A", "status: done\nowner: shrey\n", &[CREATED]);
        task_file(
            &t,
            "T05",
            "Test A",
            "status: open\nneeds: T01\nnot_by: owner of T01\n",
            &[CREATED],
        );
        task_file(&t, "T06", "B", "status: open\nnot_by: sai\n", &[CREATED]);
        let ready = |agent: &str| -> Vec<String> {
            t.run(agent, true, true)
                .items
                .into_iter()
                .filter(|i| i.kind == ItemKind::Ready)
                .map(|i| i.key)
                .collect()
        };
        assert_eq!(ready("shrey"), vec!["T06"], "shrey owns T01");
        assert_eq!(ready("sai"), vec!["T05"], "not_by: sai");
        assert_eq!(ready("bob"), vec!["T05", "T06"]);
        let b = board("shrey", &[t.0.join("repo")], None);
        let label = |id: &str| {
            let task = b.tasks.iter().find(|t| t.id == id).unwrap();
            task.readiness("shrey", &b.tasks).label()
        };
        assert_eq!(label("T05"), "no (not_by: owner of T01)");
        assert_eq!(label("T06"), "yes");
        assert_eq!(label("T01"), "no");
    }

    #[test]
    fn a_reopened_task_is_announced_again_but_not_for_unrelated_changes() {
        let t = Tmp::new("reopen");
        let open = "status: open\nowner: none\nneeds: none\n";
        task_file(&t, "T09", "Parse", open, &[CREATED]);
        let first = t.run("shrey", false, false);
        assert_eq!(board_lines(&first), vec!["tasks/T09 ready to claim: Parse"]);

        // Another key, a message and a decision that wrote neither status nor
        // owner: not news about the task.
        let note: D = ("d_n", "chair", "noted", &["files", "msg_chair_001"]);
        let busy = format!("{open}files: a.py\nmsg_chair_001: 'to:bob | hi'\n");
        task_file(&t, "T09", "Parse", &busy, &[CREATED, note]);
        assert!(t.run("shrey", false, false).items.is_empty());

        // Claimed, finished, reopened: ready again.
        let claim: D = ("d_1", "sai", "claimed T09", &["owner", "status"]);
        let done: D = ("d_2", "sai", "done", &["status"]);
        let reopen: D = ("d_3", "chair", "reopened", &["status", "owner"]);
        task_file(
            &t,
            "T09",
            "Parse",
            "status: claimed\nowner: sai\n",
            &[CREATED, note, claim],
        );
        assert!(t.run("shrey", false, false).items.is_empty(), "not mine");
        task_file(
            &t,
            "T09",
            "Parse",
            "status: done\nowner: sai\n",
            &[CREATED, note, claim, done],
        );
        assert_eq!(
            board_lines(&t.run("shrey", false, false)),
            vec!["tasks/T09 done by sai: Parse"]
        );
        task_file(
            &t,
            "T09",
            "Parse",
            open,
            &[CREATED, note, claim, done, reopen],
        );
        assert_eq!(
            board_lines(&t.run("shrey", false, false)),
            vec!["tasks/T09 ready to claim: Parse"]
        );

        // A new title or new needs: announced again.
        task_file(
            &t,
            "T09",
            "Parse ints",
            open,
            &[CREATED, note, claim, done, reopen],
        );
        assert_eq!(t.run("shrey", false, false).items.len(), 1);
        let needs = "status: open\nowner: none\nneeds: T01\n";
        task_file(&t, "T01", "A", "status: done\nowner: shrey\n", &[CREATED]);
        task_file(
            &t,
            "T09",
            "Parse ints",
            needs,
            &[CREATED, note, claim, done, reopen],
        );
        assert_eq!(
            board_lines(&t.run("shrey", false, false)),
            vec!["tasks/T09 ready to claim: Parse ints"]
        );
    }

    #[test]
    fn done_is_news_for_everyone_but_its_owner() {
        let t = Tmp::new("done");
        task_file(
            &t,
            "T02",
            "Parser",
            "status: done\nowner: sai\n",
            &[CREATED],
        );
        assert!(board_lines(&t.run("sai", false, true)).is_empty());
        assert_eq!(
            board_lines(&t.run("shrey", false, true)),
            vec!["tasks/T02 done by sai: Parser"]
        );
        assert_eq!(t.run("bob", false, true).items.len(), 1);
    }

    #[test]
    fn a_lost_claim_is_reported_to_the_loser_only() {
        let t = Tmp::new("lost");
        // Both claimed at once; the merge kept sai's value and both decisions.
        task_file(
            &t,
            "T09",
            "Parse",
            "status: claimed\nowner: sai\n",
            &[
                CREATED,
                ("d_s", "shrey", "claimed T09", &["owner", "status"]),
                ("d_a", "sai", "claimed T09", &["owner", "status"]),
            ],
        );
        assert_eq!(
            board_lines(&t.run("shrey", false, false)),
            vec!["tasks/T09 claimed by sai (not you)"]
        );
        assert!(t.run("shrey", false, false).items.is_empty());
        assert!(board_lines(&t.run("sai", false, true)).is_empty());
        assert!(
            board_lines(&t.run("chair", false, true)).is_empty(),
            "creating is not claiming"
        );
    }

    #[test]
    fn the_board_is_a_table_of_every_task() {
        let t = Tmp::new("board");
        task_file(&t, "T10", "Ten", "status: open\nneeds: T02\n", &[CREATED]);
        task_file(
            &t,
            "T02",
            "Two",
            "status: claimed\nowner: sai\nfiles: a.py\n",
            &[CREATED],
        );
        task_file(
            &t,
            "T03",
            "Three",
            "status: open\nowner: none\nfiles: b.py\nsymbols: f, g\n",
            &[CREATED],
        );
        t.clan("repo/plan/base.clan", &[("shared/data.yaml", "goal: x\n")]);
        let b = board("shrey", &[t.0.join("repo")], None);
        assert_eq!(
            b.lines(),
            vec![
                "TASK  STATUS   OWNER  READY (shrey)   TITLE  SCOPE",
                "T02   claimed  sai    no              Two    files: a.py",
                "T03   open     -      yes             Three  files: b.py; symbols: f, g",
                "T10   open     -      blocked by T02  Ten",
            ],
            "ordered T2 < T10, plan/base is not a task"
        );
        assert_eq!(b.first_ready().map(|t| t.id.as_str()), Some("T03"));
        assert!(!t.state().exists(), "the board records nothing");
    }

    #[test]
    fn legacy_branch_claims_are_laid_over_the_shared_data() {
        let t = Tmp::new("legacy");
        let shared = "task: T03\nstatus: open\nowner: none\n";
        let base = |updated: &str, data: &str| {
            let m = format!("title: Eval\nupdated_at: {updated}\n");
            t.clan(
                "repo/tasks/T03.clan",
                &[("manifest.yaml", m.as_str()), ("shared/data.yaml", data)],
            );
        };
        base("2026-12-22T16:00:00Z", shared);
        let m = "title: Eval\nupdated_at: 2026-12-22T16:10:00Z\nfork:\n  agent_id: sai\n";
        t.clan(
            "repo/tasks/T03/sai.clan",
            &[
                ("manifest.yaml", m),
                ("shared/data.yaml", shared),
                (
                    "agents/sai/data.yaml",
                    "owner: sai\nstatus: claimed\nnote: x\n",
                ),
                // Another agent's namespace in sai's branch is not sai's.
                ("agents/bob/data.yaml", "owner: bob\n"),
            ],
        );
        let tasks = || board("shrey", &[t.0.join("repo")], None).tasks;
        let task = &tasks()[0];
        assert_eq!(
            (task.status.as_str(), task.owner.as_deref()),
            ("claimed", Some("sai"))
        );

        // The base changed a key since the fork: the later file wins.
        base(
            "2026-12-22T16:20:00Z",
            "task: T03\nstatus: done\nowner: none\n",
        );
        let task = &tasks()[0];
        assert_eq!(
            (task.status.as_str(), task.owner.as_deref()),
            ("done", Some("sai"))
        );
        base(
            "2026-12-22T16:05:00Z",
            "task: T03\nstatus: done\nowner: none\n",
        );
        assert_eq!(tasks()[0].status, "claimed");
    }

    #[test]
    fn wait_returns_as_soon_as_something_arrives() {
        use std::time::{Duration, Instant};
        let t = Tmp::new("wait");
        task_file(&t, "T01", "A", "status: done\nowner: shrey\n", &[CREATED]);
        let opts = InboxOptions {
            agent: "shrey".into(),
            paths: vec![t.0.join("repo")],
            state: Some(t.state()),
            ..InboxOptions::default()
        };
        // The first run shows chair's decision in shrey's T01; then quiet.
        assert_eq!(inbox(&opts).items.len(), 1);
        assert!(inbox(&opts).items.is_empty());

        let dir = t.0.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let t = Tmp(dir);
            // Half a file first, as if it were being written right now.
            let path = t.0.join("repo/tasks/T09.clan");
            std::fs::write(&path, b"PK\x03\x04 half").unwrap();
            std::thread::sleep(Duration::from_millis(250));
            task_file(&t, "T09", "Parse", "status: open\nneeds: T01\n", &[CREATED]);
            std::mem::forget(t);
        });
        let start = Instant::now();
        let r = wait(
            &opts,
            Duration::from_millis(50),
            Some(Duration::from_secs(20)),
        );
        writer.join().unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        assert!(r.timed_out.is_none());
        assert_eq!(board_lines(&r), vec!["tasks/T09 ready to claim: Parse"]);
        assert!(
            r.warnings.is_empty(),
            "a half-written file is not warned about: {:?}",
            r.warnings
        );
        assert!(
            r.recorded && inbox(&opts).items.is_empty(),
            "recorded as seen"
        );
    }

    #[test]
    fn wait_times_out_cleanly() {
        use std::time::{Duration, Instant};
        let t = Tmp::new("timeout");
        task_file(&t, "T01", "A", "status: done\nowner: shrey\n", &[CREATED]);
        let opts = InboxOptions {
            agent: "shrey".into(),
            paths: vec![t.0.join("repo")],
            state: Some(t.state()),
            ..InboxOptions::default()
        };
        inbox(&opts);
        let seen = std::fs::read(t.state()).unwrap();
        let start = Instant::now();
        let r = wait(
            &opts,
            Duration::from_millis(50),
            Some(Duration::from_millis(300)),
        );
        assert!(start.elapsed() >= Duration::from_millis(300));
        assert!(r.items.is_empty());
        assert_eq!(r.timed_out, Some(Duration::from_millis(300)));
        assert_eq!(r.summary(), "inbox: nothing new for shrey after 0 s");
        assert_eq!(std::fs::read(t.state()).unwrap(), seen, "nothing recorded");
    }

    // --- Claim leases ---

    /// Make `path` look unchanged here for `secs` seconds.
    fn age(path: &Path, secs: u64) {
        let at = SystemTime::now() - std::time::Duration::from_secs(secs);
        std::fs::File::options()
            .append(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    const CLAIM: D = ("d_1", "sai", "claimed T49", &["owner", "status"]);

    /// tasks/T49.clan, claimed by sai, unchanged here for `secs` seconds.
    fn claimed(t: &Tmp, extra: &str, secs: u64) -> PathBuf {
        let data = format!("status: claimed\nowner: sai\nneeds: none\n{extra}");
        let path = task_file(t, "T49", "Eval", &data, &[CREATED, CLAIM]);
        age(&path, secs);
        path
    }

    fn peek_with(t: &Tmp, agent: &str, lease: Option<u64>) -> InboxReport {
        inbox(&InboxOptions {
            agent: agent.into(),
            paths: vec![t.0.join("repo")],
            state: Some(t.state()),
            peek: true,
            lease: lease.map(std::time::Duration::from_secs),
            ..InboxOptions::default()
        })
    }

    const STALE_T49: &str = "tasks/T49 stale: claimed by sai, no change here for 11 min \
                             (lease 10 min); take over: clan task takeover T49 --agent shrey";

    #[test]
    fn a_claim_is_stale_after_its_lease_and_not_before() {
        let t = Tmp::new("stale");
        let path = claimed(&t, "", 540);
        assert!(board_lines(&peek_with(&t, "shrey", None)).is_empty());
        assert!(board("shrey", &[t.0.join("repo")], None).tasks[0]
            .stale()
            .is_none());

        age(&path, 700);
        let r = peek_with(&t, "shrey", None);
        assert_eq!(board_lines(&r), vec![STALE_T49]);
        assert_eq!(r.items[0].kind, ItemKind::Stale);
        assert_eq!(
            r.lines()[0],
            STALE_T49.replacen("tasks/T49 ", "tasks/T49  ", 1),
            "the line as printed"
        );
        assert!(
            r.summary()
                .starts_with("inbox: 1 new for shrey (1 stale, 0 messages"),
            "{}",
            r.summary()
        );

        // A change in a legacy branch folder X/ counts as a change of X.
        let m = "title: Eval\nfork:\n  agent_id: sai\n";
        t.clan("repo/tasks/T49/sai.clan", &[("manifest.yaml", m)]);
        assert!(board_lines(&peek_with(&t, "shrey", None)).is_empty());
        age(&t.0.join("repo/tasks/T49/sai.clan"), 650);
        let r = peek_with(&t, "shrey", None);
        assert_eq!(r.items[0].lapse.unwrap().0.as_secs() / 60, 10, "newest");
    }

    #[test]
    fn the_lease_key_overrides_the_default() {
        let t = Tmp::new("leasekey");
        claimed(&t, "lease: 60\n", 90);
        task_file(
            &t,
            "T50",
            "Long",
            "status: claimed\nowner: bob\nlease: 3600\n",
            &[CREATED],
        );
        age(&t.0.join("repo/tasks/T50.clan"), 700);
        let keys = |r: InboxReport| -> Vec<String> {
            r.items
                .into_iter()
                .filter(|i| i.kind == ItemKind::Stale)
                .map(|i| format!("{} {}", i.key, i.describe()))
                .collect()
        };
        assert_eq!(
            keys(peek_with(&t, "shrey", None)),
            vec![
                "T49 stale: claimed by sai, no change here for 90 s (lease 60 s); \
                  take over: clan task takeover T49 --agent shrey"
            ],
            "T49's lease is 60 s; T50's is an hour"
        );
        // Without its key, T49 would follow --lease.
        claimed(&t, "", 90);
        assert!(keys(peek_with(&t, "shrey", None)).is_empty());
        assert_eq!(keys(peek_with(&t, "shrey", Some(60))).len(), 1);
        assert_eq!(
            keys(peek_with(&t, "shrey", Some(1))),
            vec![
                "T49 stale: claimed by sai, no change here for 90 s (lease 1 s); \
                 take over: clan task takeover T49 --agent shrey"
            ],
            "T50 keeps its own hour"
        );
    }

    #[test]
    fn open_and_done_tasks_never_go_stale() {
        let t = Tmp::new("never");
        let day = 86_400;
        for (id, data) in [
            ("T01", "status: done\nowner: sai\n"),
            ("T02", "status: open\nowner: none\n"),
            ("T03", "status: open\nowner: sai\n"),
            ("T04", "status: claimed\nowner: none\n"),
        ] {
            age(&task_file(&t, id, id, data, &[CREATED]), day);
        }
        for agent in ["shrey", "sai"] {
            let r = peek_with(&t, agent, Some(1));
            assert!(
                !r.items
                    .iter()
                    .any(|i| matches!(i.kind, ItemKind::Stale | ItemKind::OwnStale)),
                "{agent}: {:?}",
                descriptions(&r)
            );
        }
        let b = board(
            "shrey",
            &[t.0.join("repo")],
            Some(std::time::Duration::from_secs(1)),
        );
        assert!(b.tasks.iter().all(|t| t.stale().is_none()));
        assert!(b.first_stale().is_none());
    }

    #[test]
    fn the_owner_gets_a_notice_not_the_stale_item() {
        let t = Tmp::new("ownstale");
        claimed(&t, "", 700);
        let r = peek_with(&t, "sai", None);
        assert_eq!(
            board_lines(&r),
            vec![
                "tasks/T49 your claim is stale here (11 min): land progress or \
                  clan task beat T49 --agent sai"
            ]
        );
        assert_eq!(r.items[0].kind, ItemKind::OwnStale);
        assert!(r.summary().contains("(1 own stale, "), "{}", r.summary());
        // Another agent's notice and the owner's are different items.
        let other = peek_with(&t, "shrey", None);
        assert_ne!(other.items[0].id, r.items[0].id);
    }

    #[test]
    fn a_stale_episode_is_announced_once() {
        let t = Tmp::new("episode");
        claimed(&t, "", 700);
        let first = t.run("shrey", false, false);
        assert_eq!(board_lines(&first), vec![STALE_T49]);
        assert!(t.run("shrey", false, false).items.is_empty(), "once");

        // The owner lands a change (a beat): fresh again, nothing to say.
        let path = claimed(&t, "beat: 1\n", 0);
        assert!(t.run("shrey", false, false).items.is_empty());
        // ...and later goes quiet again: a new episode, announced again.
        age(&path, 720);
        let again = t.run("shrey", false, false);
        assert_eq!(
            board_lines(&again),
            vec![STALE_T49.replace("11 min", "12 min")]
        );
        assert_ne!(again.items[0].id, first.items[0].id);
        assert!(t.run("shrey", false, false).items.is_empty());
    }

    #[test]
    fn the_board_offers_a_stale_task() {
        let t = Tmp::new("staleboard");
        claimed(&t, "", 700);
        task_file(
            &t,
            "T54",
            "Report",
            "status: open\nowner: none\nneeds: T49\n",
            &[CREATED],
        );
        task_file(
            &t,
            "T60",
            "Audit",
            "status: claimed\nowner: sai\nnot_by: shrey\n",
            &[CREATED],
        );
        age(&t.0.join("repo/tasks/T60.clan"), 700);
        let b = board("shrey", &[t.0.join("repo")], None);
        assert_eq!(
            b.lines(),
            vec![
                "TASK  STATUS   OWNER  READY (shrey)              TITLE   SCOPE",
                "T49   claimed  sai    stale (owner sai, 11 min)  Eval",
                "T54   open     -      blocked by T49             Report",
                "T60   claimed  sai    no (not_by: shrey)         Audit",
            ]
        );
        assert!(b.first_ready().is_none());
        assert_eq!(b.first_stale().map(|t| t.id.as_str()), Some("T49"));
        assert!(b.tasks[0].readiness("shrey", &b.tasks).is_takeable());
        assert_eq!(
            b.tasks[0].readiness("sai", &b.tasks).label(),
            "no (your claim is stale, 11 min)"
        );
        // Barred from T60: no stale item for it either.
        assert_eq!(board_lines(&peek_with(&t, "shrey", None)), vec![STALE_T49]);
    }

    #[test]
    fn wait_wakes_when_a_lease_runs_out_without_any_change() {
        use std::time::{Duration, Instant};
        let t = Tmp::new("waitlease");
        claimed(&t, "lease: 1.5\n", 0);
        let opts = InboxOptions {
            agent: "shrey".into(),
            paths: vec![t.0.join("repo")],
            state: Some(t.state()),
            ..InboxOptions::default()
        };
        assert!(inbox(&opts).items.is_empty());
        let start = Instant::now();
        // An interval far longer than the lease: only the lease can wake it.
        let r = wait(
            &opts,
            Duration::from_secs(30),
            Some(Duration::from_secs(20)),
        );
        let waited = start.elapsed();
        assert!(r.timed_out.is_none());
        assert!(
            waited >= Duration::from_millis(1200) && waited < Duration::from_secs(5),
            "{waited:?}"
        );
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.items[0].kind, ItemKind::Stale);
        assert!(inbox(&opts).items.is_empty(), "recorded as seen");
    }
}
