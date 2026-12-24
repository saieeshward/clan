// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The agent work loop as commands: `clan task ...`, `clan msg`, `clan next`.
//!
//! Each step is one command that does the whole step. In a clan sync session
//! the clan log decides who holds a task (`clan sync task`), the task file
//! mirrors it for people and views, and the step is submitted and waited for,
//! so every answer says plainly whether it **landed** (committed). Outside a
//! session the file alone is written, and the answer says nothing was sent.
//!
//! Exit codes: 0 yes or done; 1 no (take another, or not yours); 2 usage or
//! setup (the message ends with `try: ...`); 3 unknown (no answer in time:
//! repeat the same command, it is never done twice).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clan_sdk::inbox::{Board, Readiness};
use clan_sdk::{ClanFile, DecisionEntry};
use clap::Subcommand;
use serde_json::{json, Value};

use crate::guide;

pub const YES: i32 = 0;
pub const NO: i32 = 1;
pub const USAGE: i32 = 2;
pub const UNKNOWN: i32 = 3;

#[derive(Subcommand, Debug)]
pub enum TaskCmd {
    /// Write a new task file (tasks/ID.clan) with a live task page.
    New {
        /// Task id, e.g. T9.
        id: String,
        /// Short title.
        title: String,
        /// What to do: the brief the agent who takes it reads.
        #[arg(long)]
        brief: String,
        /// Task ids that must be done first (comma-separated).
        #[arg(long, value_name = "IDS")]
        needs: Option<String>,
        /// Who may not take it: agent ids, or "owner of T3" (comma-separated).
        #[arg(long, value_name = "WHO")]
        not_by: Option<String>,
        /// Files it may touch (comma-separated).
        #[arg(long)]
        files: Option<String>,
        /// Functions it may touch inside those files (comma-separated).
        #[arg(long)]
        symbols: Option<String>,
        /// Seconds without a step before others may take it over.
        #[arg(long, value_name = "SECS")]
        lease: Option<u64>,
        /// Folder for the file (default: tasks/ at the repo root).
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Write the file but don't submit it (submit several later with
        /// clan sync submit).
        #[arg(long)]
        no_submit: bool,
        #[command(flatten)]
        who: Who,
    },
    /// Every task: status, owner, whether you can take it now.
    List {
        #[command(flatten)]
        who: Who,
    },
    /// One task in full: brief, fields, who did what, messages.
    Show {
        /// Task id (or its .clan file).
        task: String,
        /// Show every step, not just the last 8.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        who: Who,
    },
    /// Take an open task. Exit 0: yours. Exit 1: not yours, take another.
    Claim {
        task: String,
        /// Seconds without a step before others may take it over (default:
        /// the task's lease key, else 600).
        #[arg(long, value_name = "SECS")]
        lease: Option<i64>,
        #[command(flatten)]
        who: Who,
    },
    /// Keep your claim alive on long work, with a progress note.
    Beat {
        task: String,
        /// What you are doing now.
        #[arg(long, default_value = "working")]
        note: String,
        #[command(flatten)]
        who: Who,
    },
    /// Finish a task you hold: record how, mark it done, submit your folder.
    Done {
        task: String,
        /// How you did it, and anything surprising.
        #[arg(short = 'm', long = "message", value_name = "HOW")]
        message: String,
        #[command(flatten)]
        who: Who,
    },
    /// Give back a task you hold, unfinished.
    Release {
        task: String,
        /// Why (recorded on the task).
        #[arg(long, default_value = "")]
        why: String,
        #[command(flatten)]
        who: Who,
    },
    /// Take over a claimed task whose owner went quiet past its lease.
    Takeover {
        task: String,
        #[command(flatten)]
        who: Who,
    },
    /// Fold a task's per-agent branches (tasks/T9/*.clan) into its file.
    Close {
        task: String,
        #[command(flatten)]
        who: Who,
    },
}

/// Who is acting, and how to answer: on every work-loop command.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct Who {
    /// Your agent id (default: $CLAN_AGENT, else this seat's name).
    #[arg(long)]
    pub agent: Option<String>,
    /// The model you run on, recorded on your steps.
    #[arg(long, env = "CLAN_MODEL", value_name = "NAME")]
    pub model: Option<String>,
    /// Print the answer as one JSON object.
    #[arg(long)]
    pub json: bool,
}

/// Everything a command needs to know about where it runs.
struct Ctx {
    root: PathBuf,
    agent: String,
    model: Option<String>,
    json: bool,
    #[cfg(feature = "sync")]
    live: Option<crate::sync::client::Client>,
}

impl Ctx {
    fn open(who: &Who, need_agent: bool) -> Result<Ctx> {
        let cwd = std::env::current_dir().context("no current folder")?;
        let repo = guide::find_repo(&cwd);
        let root = repo.as_ref().map(|r| r.top.clone()).unwrap_or(cwd);
        #[cfg(feature = "sync")]
        let (seat, live) = match &repo {
            Some(r) => (
                crate::sync::client::probe(&r.common, &r.top).seat,
                crate::sync::client::connect(&r.common, &r.top)?,
            ),
            None => (None, None),
        };
        #[cfg(not(feature = "sync"))]
        let seat: Option<String> = None;
        let agent = match guide::agent_id(who.agent.as_deref(), seat.as_deref()) {
            Some((a, _)) => a,
            None if need_agent => bail!(
                "who are you? Your agent id is clan-<person> (a lead) or clan-<person>-<letter> \
                 (a worker). try: export CLAN_AGENT=clan-<person>-a, or pass --agent"
            ),
            None => String::new(),
        };
        if agent
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '|')
        {
            bail!("agent id {agent:?} has spaces or |. try: --agent clan-<person>-a");
        }
        Ok(Ctx {
            root,
            agent,
            model: who
                .model
                .as_ref()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            json: who.json,
            #[cfg(feature = "sync")]
            live,
        })
    }

    fn live(&self) -> bool {
        #[cfg(feature = "sync")]
        return self.live.is_some();
        #[cfg(not(feature = "sync"))]
        false
    }

    /// Every task under the repo, as this agent sees them.
    fn board(&self, extra: Option<&Path>) -> Board {
        let mut files = guide::clan_files(&self.root);
        if let Some(p) = extra {
            files.push(p.to_path_buf());
        }
        clan_sdk::inbox::board(&self.agent, &files, None)
    }

    /// The task called `arg` (an id, or a task file).
    fn find(&self, arg: &str) -> Result<(Board, usize)> {
        let as_path = Path::new(arg);
        let path = (arg.ends_with(".clan") && as_path.is_file())
            .then(|| as_path.canonicalize().ok())
            .flatten();
        let board = self.board(path.as_deref());
        let i = board.tasks.iter().position(|t| {
            t.id == arg
                || path.as_ref().is_some_and(|p| {
                    board.root.join(&t.file).canonicalize().ok().as_ref() == Some(p)
                })
        });
        match i {
            Some(i) => Ok((board, i)),
            None => bail!(
                "no task {arg} under {}. try: clan task list",
                self.root.display()
            ),
        }
    }

    fn entry(
        &self,
        action: String,
        rationale: String,
        fields: Option<Vec<String>>,
    ) -> DecisionEntry {
        DecisionEntry {
            agent_name: self.agent.clone(),
            model: self.model.clone(),
            action,
            rationale,
            pinned: false,
            fields_changed: fields,
        }
    }

    /// Write data keys into a task file, recorded as one step.
    fn set(&self, file: &Path, patch: Value, action: String, rationale: String) -> Result<()> {
        let clan = open(file)?;
        let keys = patch
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        let bytes = if clan.manifest().fork.is_some() {
            clan_sdk::patch_data_namespaced(&clan, &patch)?
        } else {
            let opts = clan_sdk::pack::PatchDataOptions {
                append_keys: vec![],
                decision: Some(self.entry(action, rationale, Some(keys))),
            };
            clan_sdk::pack::patch_data_with(&clan, &patch, opts, None)?
        };
        crate::write_atomic(file, &bytes)
    }

    /// Record a step that changes no data.
    fn decide(&self, file: &Path, action: String, rationale: String) -> Result<()> {
        let clan = open(file)?;
        let bytes = clan_sdk::patch_decision(&clan, self.entry(action, rationale, None), None)?;
        crate::write_atomic(file, &bytes)
    }

    /// Submit and wait: only `only` (else the whole folder), as work on a
    /// task when `task` is given.
    #[allow(unused_variables)]
    fn land(
        &self,
        msg: &str,
        only: Option<&[PathBuf]>,
        task: Option<(&str, u64, bool)>,
    ) -> Landing {
        #[cfg(feature = "sync")]
        if let Some(c) = &self.live {
            let top = c
                .top()
                .canonicalize()
                .unwrap_or_else(|_| c.top().to_path_buf());
            let only = only.map(|ps| {
                ps.iter()
                    .map(|p| {
                        let abs = std::path::absolute(p).unwrap_or_else(|_| p.clone());
                        let abs = match (abs.parent(), abs.file_name()) {
                            (Some(d), Some(n)) => {
                                d.canonicalize().unwrap_or(d.to_path_buf()).join(n)
                            }
                            _ => abs,
                        };
                        abs.strip_prefix(&top)
                            .map(|r| r.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_else(|_| p.to_string_lossy().into_owned())
                    })
                    .collect()
            });
            let out = match c.submit(msg, &self.agent, only, task) {
                Ok(o) => o,
                Err(e) => return Landing::Error(format!("{e:#}")),
            };
            if let Some(e) = out.get("err").and_then(Value::as_str) {
                let last = e.lines().last().unwrap_or(e).to_string();
                if e.contains("nothing to submit") {
                    return if c.has_open() {
                        Landing::Unknown(
                            "an earlier submit is still open (clan sync status)".into(),
                        )
                    } else {
                        Landing::Already
                    };
                }
                if out.get("refused").is_some() {
                    return Landing::Refused(last);
                }
                if out.get("unknown").is_some() {
                    return Landing::Unknown(last);
                }
                return Landing::Error(last);
            }
            let ok = out.get("ok").and_then(Value::as_str).unwrap_or("");
            let committed = ok.lines().last().unwrap_or(ok).to_string();
            return Landing::Landed {
                commit: out.get("commit").and_then(Value::as_str).map(String::from),
                text: committed,
            };
        }
        Landing::Local
    }
}

fn open(path: &Path) -> Result<ClanFile> {
    ClanFile::open(path).with_context(|| format!("could not open {}", path.display()))
}

/// Whether a submit landed.
#[cfg_attr(not(feature = "sync"), allow(dead_code))]
enum Landing {
    /// No session: only the file was written.
    Local,
    Landed {
        commit: Option<String>,
        text: String,
    },
    /// Nothing new to send, and nothing open: it landed before.
    Already,
    Refused(String),
    Unknown(String),
    Error(String),
}

impl Landing {
    fn code(&self) -> i32 {
        match self {
            Landing::Local | Landing::Landed { .. } | Landing::Already => YES,
            Landing::Refused(_) => NO,
            Landing::Unknown(_) => UNKNOWN,
            Landing::Error(_) => USAGE,
        }
    }

    fn landed(&self) -> Option<bool> {
        match self {
            Landing::Local => None,
            Landing::Landed { .. } | Landing::Already => Some(true),
            _ => Some(false),
        }
    }

    fn line(&self) -> String {
        match self {
            Landing::Local => "local only: no clan sync session here, so nothing was sent".into(),
            Landing::Landed { text, .. } => format!("landed: {text}"),
            Landing::Already => "landed (nothing new to send)".into(),
            Landing::Refused(why) => {
                format!("NOT landed: {why}; your edits are still in your folder")
            }
            Landing::Unknown(why) => {
                format!("NOT landed yet: {why}. Repeat the same command (it is never done twice)")
            }
            Landing::Error(why) => format!("NOT landed: {why}"),
        }
    }

    fn commit(&self) -> Option<String> {
        match self {
            Landing::Landed { commit, .. } => commit.clone(),
            _ => None,
        }
    }
}

/// What a command answers.
#[derive(Default)]
struct Report {
    code: i32,
    task: String,
    lines: Vec<String>,
    epoch: Option<u64>,
    landed: Option<bool>,
    commit: Option<String>,
    next: Vec<String>,
}

impl Report {
    fn no(task: &str, line: String, next: &str) -> Report {
        Report {
            code: NO,
            task: task.into(),
            lines: vec![line],
            next: vec![next.into()],
            ..Default::default()
        }
    }

    fn with_landing(mut self, l: &Landing) -> Report {
        self.lines.push(l.line());
        self.landed = l.landed();
        self.commit = l.commit();
        if self.code == YES {
            self.code = l.code();
        }
        if matches!(l, Landing::Refused(_) | Landing::Error(_)) {
            self.next = vec!["clan sync status".into()];
        }
        self
    }
}

/// Print a report; return the exit code.
fn emit(ctx: &Ctx, r: Report, hints: &crate::Hints) -> i32 {
    if ctx.json {
        let v = json!({
            "ok": r.code == YES, "code": r.code, "task": r.task, "agent": ctx.agent,
            "epoch": r.epoch, "landed": r.landed, "commit": r.commit,
            "live": ctx.live(), "text": r.lines.join("\n"),
        });
        println!("{v}");
    } else {
        for l in &r.lines {
            println!("{l}");
        }
    }
    hints.emit(&r.next);
    r.code
}

/// Run one `clan task` command; the exit code.
pub fn task(cmd: TaskCmd, hints: &crate::Hints) -> Result<i32> {
    match cmd {
        TaskCmd::New {
            id,
            title,
            brief,
            needs,
            not_by,
            files,
            symbols,
            lease,
            dir,
            no_submit,
            who,
        } => {
            let ctx = Ctx::open(&who, true)?;
            let fields = NewTask {
                needs,
                not_by,
                files,
                symbols,
                lease,
            };
            let r = new_task(&ctx, &id, &title, &brief, fields, dir, no_submit)?;
            Ok(emit(&ctx, r, hints))
        }
        TaskCmd::List { who } => {
            let ctx = Ctx::open(&who, false)?;
            list(&ctx, hints)
        }
        TaskCmd::Show { task, all, who } => {
            let ctx = Ctx::open(&who, false)?;
            show(&ctx, &task, all)
        }
        TaskCmd::Claim { task, lease, who } => {
            let ctx = Ctx::open(&who, true)?;
            let r = claim(&ctx, &task, lease)?;
            Ok(emit(&ctx, r, hints))
        }
        TaskCmd::Beat { task, note, who } => {
            let ctx = Ctx::open(&who, true)?;
            let r = beat(&ctx, &task, &note)?;
            Ok(emit(&ctx, r, hints))
        }
        TaskCmd::Done { task, message, who } => {
            let ctx = Ctx::open(&who, true)?;
            let r = done(&ctx, &task, &message)?;
            Ok(emit(&ctx, r, hints))
        }
        TaskCmd::Release { task, why, who } => {
            let ctx = Ctx::open(&who, true)?;
            let r = release(&ctx, &task, &why)?;
            Ok(emit(&ctx, r, hints))
        }
        TaskCmd::Takeover { task, who } => {
            let ctx = Ctx::open(&who, true)?;
            let r = takeover(&ctx, &task)?;
            Ok(emit(&ctx, r, hints))
        }
        TaskCmd::Close { task, who } => {
            let ctx = Ctx::open(&who, true)?;
            let r = close(&ctx, &task)?;
            Ok(emit(&ctx, r, hints))
        }
    }
}

/// The log's view of a task, in a session.
#[cfg(feature = "sync")]
fn log_task(ctx: &Ctx, id: &str) -> Result<Option<crate::sync::client::LogTask>> {
    match &ctx.live {
        Some(c) => Ok(c.task_info(id)?),
        None => Ok(None),
    }
}

/// Whether the task is held by the agent; the epoch in a session. Err: the
/// "not yours" report.
fn held(ctx: &Ctx, board: &Board, i: usize, verb: &str) -> Result<Result<Option<u64>, Report>> {
    let t = &board.tasks[i];
    let id = &t.id;
    let me = &ctx.agent;
    let not_yours = |holder: Option<&str>, done: bool| {
        if done && holder == Some(me.as_str()) {
            return if verb == "done" {
                Report {
                    code: YES,
                    task: id.clone(),
                    lines: vec![format!("{id} is already done, by you.")],
                    landed: ctx.live().then_some(true),
                    next: vec!["next task: clan next".into()],
                    ..Default::default()
                }
            } else {
                Report::no(
                    id,
                    format!("not {verb}: {id} is done, by you"),
                    "next task: clan next",
                )
            };
        }
        let state = match (holder, done) {
            (Some(h), true) => format!("done by {h}"),
            (Some(h), false) => format!("held by {h}"),
            (None, _) => "open".to_string(),
        };
        let next = match holder {
            Some(h) if !done => {
                format!("tell its holder what you have: clan msg {h} \"...\" --task {id}")
            }
            Some(_) => "next task: clan next".to_string(),
            None => format!("clan task claim {id}"),
        };
        Report::no(
            id,
            format!("not {verb}: {id} is not yours ({state}); don't report it as yours"),
            &next,
        )
    };
    #[cfg(feature = "sync")]
    if ctx.live() {
        return Ok(match log_task(ctx, id)? {
            Some(l) if l.owner.as_deref() == Some(me.as_str()) && !l.done => Ok(Some(l.epoch)),
            Some(l) => Err(not_yours(l.owner.as_deref(), l.done)),
            None => Err(Report::no(
                id,
                format!("not {verb}: you never claimed {id} in this session"),
                &format!("clan task claim {id}"),
            )),
        });
    }
    let owner = t.owner.as_deref();
    Ok(if owner == Some(me.as_str()) && t.status == "claimed" {
        Ok(None)
    } else {
        Err(not_yours(owner, t.status == "done"))
    })
}

/// A task op on the log; Ok(epoch) or Err(report) for no / unknown.
#[cfg(feature = "sync")]
fn log_op(
    ctx: &Ctx,
    op: &str,
    id: &str,
    epoch: Option<u64>,
    lease: Option<i64>,
) -> Result<Result<Option<u64>, Report>> {
    let Some(c) = &ctx.live else {
        return Ok(Ok(None));
    };
    let a = c.task_op(op, id, epoch, &ctx.agent, lease)?;
    if let Some(e) = a.get("err").and_then(Value::as_str) {
        if a.get("unknown").is_some() {
            return Ok(Err(Report {
                code: UNKNOWN,
                task: id.into(),
                lines: vec![format!("no answer in time: {e}")],
                next: vec![format!("repeat: clan task {op} {id}")],
                ..Default::default()
            }));
        }
        bail!("{e}. try: clan sync status");
    }
    let text = a
        .get("ok")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if a.get("yes").and_then(Value::as_bool) == Some(false) {
        return Ok(Err(Report::no(id, text, "take another: clan next")));
    }
    Ok(Ok(a.get("epoch").and_then(Value::as_u64)))
}

fn task_file(board: &Board, i: usize) -> PathBuf {
    board.root.join(&board.tasks[i].file)
}

fn claim(ctx: &Ctx, arg: &str, lease: Option<i64>) -> Result<Report> {
    let (board, i) = ctx.find(arg)?;
    let t = &board.tasks[i];
    let id = t.id.clone();
    let me = ctx.agent.as_str();
    let mine = t.status == "claimed" && t.owner.as_deref() == Some(me);
    if !mine {
        let refuse = |why: String, next: String| Ok(Report::no(&id, why, &next));
        match t.readiness(me, &board.tasks) {
            Readiness::Ready | Readiness::OwnStale(_) => {}
            Readiness::Stale { owner, idle } => {
                return refuse(
                    format!(
                        "{id} is claimed by {owner}, quiet here for {}: take it over instead",
                        clan_sdk::inbox::span(idle)
                    ),
                    format!("clan task takeover {id}"),
                )
            }
            Readiness::Blocked(needs) => {
                return refuse(
                    format!("{id} waits for {}: take another", needs.join(", ")),
                    "clan next".into(),
                )
            }
            Readiness::Barred(rule) => {
                return refuse(
                    format!("{id} is not for you (not_by: {rule}): take another"),
                    "clan next".into(),
                )
            }
            Readiness::Reserved(owner) => {
                return refuse(
                    format!("{id} is left to {owner}: take another"),
                    "clan next".into(),
                )
            }
            Readiness::NotOpen => {
                let owner = t.owner.clone().unwrap_or_else(|| "nobody".into());
                return refuse(
                    format!("{id} is {} (owner {owner}): take another", t.status),
                    "clan next".into(),
                );
            }
        }
    }
    #[cfg(feature = "sync")]
    let epoch = match log_op(ctx, "claim", &id, None, lease.or(t.lease_secs()))? {
        Ok(e) => e,
        Err(r) => return Ok(r),
    };
    #[cfg(not(feature = "sync"))]
    let epoch: Option<u64> = {
        let _ = lease;
        None
    };
    let file = task_file(&board, i);
    if !mine {
        ctx.set(
            &file,
            json!({"owner": me, "status": "claimed"}),
            format!("claimed {id}"),
            String::new(),
        )?;
    }
    let landing = ctx.land(
        &format!("{me}: claim {id}"),
        Some(&[file]),
        epoch.map(|e| (id.as_str(), e, false)),
    );
    let mut r = Report {
        task: id.clone(),
        epoch,
        lines: vec![match epoch {
            Some(e) => format!("{id} is yours (epoch {e})."),
            None => format!("{id} is yours."),
        }],
        next: vec![
            format!("read it: clan task show {id}"),
            format!("when it works: clan task done {id} -m \"how\""),
        ],
        ..Default::default()
    };
    r = r.with_landing(&landing);
    Ok(r)
}

fn beat(ctx: &Ctx, arg: &str, note: &str) -> Result<Report> {
    let (board, i) = ctx.find(arg)?;
    let id = board.tasks[i].id.clone();
    let epoch = match held(ctx, &board, i, "kept")? {
        Ok(e) => e,
        Err(r) => return Ok(r.with_next("stop, and take another: clan next")),
    };
    let file = task_file(&board, i);
    let note = one_line(note);
    ctx.set(
        &file,
        json!({ format!("progress_{}", ctx.agent): note }),
        format!("progress on {id}"),
        String::new(),
    )?;
    let landing = ctx.land(
        &format!("{}: progress on {id}", ctx.agent),
        Some(&[file]),
        epoch.map(|e| (id.as_str(), e, false)),
    );
    let r = Report {
        task: id.clone(),
        epoch,
        lines: vec![format!("{id} is still yours; its lease starts again.")],
        ..Default::default()
    };
    Ok(r.with_landing(&landing))
}

fn done(ctx: &Ctx, arg: &str, how: &str) -> Result<Report> {
    if how.trim().is_empty() {
        bail!("say how you did it. try: clan task done {arg} -m \"what you built, and anything surprising\"");
    }
    let (board, i) = ctx.find(arg)?;
    let t = &board.tasks[i];
    let id = t.id.clone();
    let epoch = match held(ctx, &board, i, "done")? {
        Ok(e) => e,
        Err(r) => return Ok(r),
    };
    let file = task_file(&board, i);
    ctx.decide(&file, format!("built {id}"), how.trim().to_string())?;
    let mut patch = json!({"status": "done"});
    if t.owner.as_deref() != Some(ctx.agent.as_str()) {
        patch["owner"] = json!(ctx.agent);
    }
    ctx.set(&file, patch, format!("{id} done"), String::new())?;
    let landing = ctx.land(
        &format!("{id}: {}", first_line(how)),
        None,
        epoch.map(|e| (id.as_str(), e, true)),
    );
    let r = Report {
        task: id.clone(),
        epoch,
        lines: vec![format!("{id} is done, by you.")],
        next: vec!["next task: clan next".into()],
        ..Default::default()
    };
    Ok(r.with_landing(&landing))
}

fn release(ctx: &Ctx, arg: &str, why: &str) -> Result<Report> {
    let (board, i) = ctx.find(arg)?;
    let id = board.tasks[i].id.clone();
    let epoch = match held(ctx, &board, i, "released")? {
        Ok(e) => e,
        Err(r) => return Ok(r),
    };
    let file = task_file(&board, i);
    ctx.set(
        &file,
        json!({"owner": "none", "status": "open"}),
        format!("released {id}"),
        one_line(why),
    )?;
    let landing = ctx.land(
        &format!("{}: release {id}", ctx.agent),
        Some(&[file]),
        epoch.map(|e| (id.as_str(), e, false)),
    );
    let mut r = Report {
        task: id.clone(),
        epoch,
        lines: vec![],
        next: vec!["next task: clan next".into()],
        ..Default::default()
    };
    #[cfg(feature = "sync")]
    if let (Some(e), Some(true)) = (epoch, landing.landed()) {
        if let Err(no) = log_op(ctx, "release", &id, Some(e), None)? {
            r.lines.push(format!(
                "{id}: the file says open, but the log release failed:"
            ));
            r.lines.extend(no.lines);
            r.code = no.code;
            return Ok(r.with_landing(&landing));
        }
    }
    r.lines.push(if landing.landed() == Some(false) {
        format!("{id} is NOT released.")
    } else {
        format!("{id} is open again; you no longer hold it.")
    });
    Ok(r.with_landing(&landing))
}

fn takeover(ctx: &Ctx, arg: &str) -> Result<Report> {
    let (board, i) = ctx.find(arg)?;
    let t = &board.tasks[i];
    let id = t.id.clone();
    let me = ctx.agent.as_str();
    match t.readiness(me, &board.tasks) {
        Readiness::Blocked(needs) => {
            return Ok(Report::no(
                &id,
                format!("{id} waits for {}", needs.join(", ")),
                "clan next",
            ))
        }
        Readiness::Barred(rule) => {
            return Ok(Report::no(
                &id,
                format!("{id} is not for you (not_by: {rule})"),
                "clan next",
            ))
        }
        _ => {}
    }
    if t.owner.as_deref() == Some(me) {
        return Ok(Report::no(
            &id,
            format!("{id} is already yours"),
            &format!("clan task beat {id}"),
        ));
    }
    let mut from = t.owner.clone().unwrap_or_default();
    let mut why = String::new();
    #[cfg(feature = "sync")]
    let epoch = if ctx.live() {
        let Some(l) = log_task(ctx, &id)? else {
            return Ok(Report::no(
                &id,
                format!("{id} was never claimed: claim it"),
                &format!("clan task claim {id}"),
            ));
        };
        match (&l.owner, l.done) {
            (Some(o), false) => {
                from = o.clone();
                why = format!("quiet {} s of its {} s lease", l.quiet, l.lease);
            }
            (_, true) => return Ok(Report::no(&id, format!("{id} is done"), "clan next")),
            (None, _) => {
                return Ok(Report::no(
                    &id,
                    format!("{id} is open: claim it"),
                    &format!("clan task claim {id}"),
                ))
            }
        }
        match log_op(ctx, "takeover", &id, Some(l.epoch), None)? {
            Ok(e) => e,
            Err(r) => return Ok(r),
        }
    } else {
        None
    };
    #[cfg(not(feature = "sync"))]
    let epoch: Option<u64> = None;
    if !ctx.live() {
        match t.readiness(me, &board.tasks) {
            Readiness::Stale { owner, idle } => {
                why = format!(
                    "no change here for {} (lease {})",
                    clan_sdk::inbox::span(idle),
                    clan_sdk::inbox::span(t.lease)
                );
                from = owner;
            }
            _ => {
                return Ok(Report::no(
                    &id,
                    format!(
                        "{id} is not stale (status {}, owner {from}): take another",
                        t.status
                    ),
                    "clan next",
                ))
            }
        }
    }
    let file = task_file(&board, i);
    ctx.set(
        &file,
        json!({"owner": me, "status": "claimed"}),
        format!("took over {id} from {from}"),
        why,
    )?;
    let landing = ctx.land(
        &format!("{me}: took over {id}"),
        Some(&[file]),
        epoch.map(|e| (id.as_str(), e, false)),
    );
    let r = Report {
        task: id.clone(),
        epoch,
        lines: vec![format!("{id} is yours now (taken over from {from}).")],
        next: vec![format!("read what {from} left: clan task show {id}")],
        ..Default::default()
    };
    Ok(r.with_landing(&landing))
}

fn close(ctx: &Ctx, arg: &str) -> Result<Report> {
    let (board, i) = ctx.find(arg)?;
    let id = board.tasks[i].id.clone();
    let file = task_file(&board, i);
    let dir = file.with_extension("");
    let mut branches: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|es| {
            es.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "clan"))
                .collect()
        })
        .unwrap_or_default();
    branches.sort();
    if branches.is_empty() {
        return Ok(Report::no(
            &id,
            format!(
                "{id} has no branches to fold in ({} has no .clan files)",
                dir.display()
            ),
            "nothing to close",
        ));
    }
    let mut files: Vec<ClanFile> = branches.iter().map(|b| open(b)).collect::<Result<_>>()?;
    if files.len() < 2 {
        // merge needs two: add an empty branch of the task file
        let parent = open(&file)?;
        let extra =
            clan_sdk::fork_with_contexts(&parent, &[format!("closer-{}", ctx.agent)], None)?;
        files.push(ClanFile::from_bytes(extra[0].1.clone())?);
    }
    let outcome =
        clan_sdk::merge(&files, clan_sdk::MergeOptions::default()).context("merge failed")?;
    crate::write_atomic(&file, &outcome.bytes)?;
    std::fs::remove_dir_all(&dir).with_context(|| format!("could not remove {}", dir.display()))?;
    ctx.decide(
        &file,
        format!("closed {id}"),
        format!("merged {} branches", branches.len()),
    )?;
    let mut paths = vec![file.clone()];
    paths.extend(branches.iter().cloned());
    let landing = ctx.land(&format!("{}: close {id}", ctx.agent), Some(&paths), None);
    let mut lines = vec![format!(
        "closed {id}: folded {} branches into {}",
        branches.len(),
        file.display()
    )];
    if outcome.report.unresolved > 0 {
        lines.push(format!(
            "{} contested keys: clan read report {}",
            outcome.report.unresolved,
            file.display()
        ));
    }
    let r = Report {
        task: id,
        lines,
        ..Default::default()
    };
    Ok(r.with_landing(&landing))
}

/// Fields of `clan task new` besides id, title and brief.
struct NewTask {
    needs: Option<String>,
    not_by: Option<String>,
    files: Option<String>,
    symbols: Option<String>,
    lease: Option<u64>,
}

fn new_task(
    ctx: &Ctx,
    id: &str,
    title: &str,
    brief: &str,
    f: NewTask,
    dir: Option<PathBuf>,
    no_submit: bool,
) -> Result<Report> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("a task id is letters, digits, - and _ (e.g. T9). try: clan task new T9 \"title\" --brief \"...\"");
    }
    let existing = ctx.board(None);
    if let Some(t) = existing.tasks.iter().find(|t| t.id == id) {
        bail!(
            "task {id} already exists ({}). try: another id; clan task list shows them",
            t.file
        );
    }
    let dir = dir.unwrap_or_else(|| ctx.root.join("tasks"));
    std::fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
    let path = dir.join(format!("{id}.clan"));
    if path.exists() {
        bail!("{} already exists. try: another id", path.display());
    }
    let tpl = clan_sdk::template::find("task", &path)?;
    let bytes = clan_sdk::create(clan_sdk::CreateOptions {
        title: format!("{id} {title}"),
        brief: brief.to_string(),
        document_type: Some("task".into()),
        no_render: true,
        schema: None,
    })?;
    let clan = ClanFile::from_bytes(bytes.clone())?;
    let bytes = clan_sdk::template::apply_in_place(&clan, &tpl)?.unwrap_or(bytes);
    let list = |s: Option<String>| {
        s.map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "none".into())
    };
    let mut data = json!({
        "task": id, "status": "open", "owner": "none",
        "needs": list(f.needs), "not_by": list(f.not_by),
    });
    if let Some(x) = f.files.filter(|s| !s.trim().is_empty()) {
        data["files"] = json!(x);
    }
    if let Some(x) = f.symbols.filter(|s| !s.trim().is_empty()) {
        data["symbols"] = json!(x);
    }
    if let Some(l) = f.lease {
        data["lease"] = json!(l);
    }
    let clan = ClanFile::from_bytes(bytes)?;
    let keys = data.as_object().map(|o| o.keys().cloned().collect());
    let opts = clan_sdk::pack::PatchDataOptions {
        append_keys: vec![],
        decision: Some(ctx.entry(format!("created {id}"), String::new(), keys)),
    };
    let bytes = clan_sdk::pack::patch_data_with(&clan, &data, opts, None)?;
    crate::write_atomic(&path, &bytes)?;
    let shown = path
        .strip_prefix(&ctx.root)
        .unwrap_or(&path)
        .display()
        .to_string();
    let mut r = Report {
        task: id.into(),
        lines: vec![format!("wrote {shown}: {id} {title} (open)")],
        next: vec![format!("see it: clan task show {id}")],
        ..Default::default()
    };
    if no_submit && ctx.live() {
        r.lines.push(
            "not submitted (--no-submit): clan sync submit -m \"new tasks\" --wait sends it".into(),
        );
        r.landed = Some(false);
        return Ok(r);
    }
    let landing = ctx.land(
        &format!("{}: new task {id}", ctx.agent),
        Some(&[path]),
        None,
    );
    Ok(r.with_landing(&landing))
}

fn list(ctx: &Ctx, hints: &crate::Hints) -> Result<i32> {
    let mut board = ctx.board(None);
    if board.agent.is_empty() {
        board.agent = "?".into();
    }
    for w in &board.warnings {
        eprintln!("warning: {w}");
    }
    if ctx.json {
        let tasks: Vec<Value> = board
            .tasks
            .iter()
            .map(|t| {
                json!({"task": t.id, "status": t.status, "owner": t.owner, "title": t.title,
                       "file": t.file, "needs": t.needs, "files": t.files, "symbols": t.symbols,
                       "ready": t.readiness(&board.agent, &board.tasks).label()})
            })
            .collect();
        println!("{}", json!(tasks));
    } else {
        for l in board.lines() {
            println!("{l}");
        }
    }
    let mut next = vec![];
    if ctx.agent.is_empty() {
        next.push("READY is for nobody: pass --agent, or export CLAN_AGENT".to_string());
    } else if let Some(t) = board.first_ready() {
        next.push(format!("clan task claim {}", t.id));
    }
    hints.emit(&next);
    Ok(YES)
}

fn show(ctx: &Ctx, arg: &str, all: bool) -> Result<i32> {
    let (board, i) = ctx.find(arg)?;
    let t = &board.tasks[i];
    let file = task_file(&board, i);
    let clan = open(&file)?;
    let (title, brief) = clan_sdk::template::render_fields(&clan);
    let data: serde_yaml::Value = clan
        .read_entry("shared/data.yaml")
        .ok()
        .and_then(|b| serde_yaml::from_slice(&b).ok())
        .unwrap_or(serde_yaml::Value::Null);
    let chain = clan
        .read_entry("agent/decision-chain.yaml")
        .ok()
        .and_then(|b| clan_sdk::DecisionChain::from_yaml(&b).ok())
        .map(|c| c.decisions)
        .unwrap_or_default();
    let mut steps: Vec<&clan_sdk::Decision> = chain.iter().collect();
    steps.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));
    let scalar = |v: &serde_yaml::Value| match v {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Null => String::new(),
        other => serde_yaml::to_string(other)
            .unwrap_or_default()
            .trim()
            .to_string(),
    };
    let mut fields = vec![];
    let mut messages = vec![];
    let mut other = vec![];
    if let Some(m) = data.as_mapping() {
        for (k, v) in m {
            let k = scalar(k);
            let v = scalar(v);
            if k.starts_with("msg_") {
                messages.push((k, v));
            } else if [
                "task", "status", "owner", "needs", "not_by", "files", "symbols", "lease",
            ]
            .contains(&k.as_str())
            {
                fields.push((k, v));
            } else if k != "$schema" {
                other.push((k, v));
            }
        }
    }
    #[cfg(feature = "sync")]
    let log = log_task(ctx, &t.id).ok().flatten();
    if ctx.json {
        let steps: Vec<Value> = steps
            .iter()
            .map(|d| json!({"at": d.timestamp, "agent": d.agent, "model": d.model, "action": d.action, "rationale": d.rationale}))
            .collect();
        #[allow(unused_mut)]
        let mut v = json!({
            "task": t.id, "title": title, "brief": brief, "file": t.file,
            "fields": fields.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<serde_json::Map<String, Value>>(),
            "data": other.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<serde_json::Map<String, Value>>(),
            "messages": messages.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<serde_json::Map<String, Value>>(),
            "steps": steps,
            "ready": if ctx.agent.is_empty() { Value::Null } else { json!(t.readiness(&ctx.agent, &board.tasks).label()) },
        });
        #[cfg(feature = "sync")]
        if let Some(l) = &log {
            v["log"] = json!({"owner": l.owner, "epoch": l.epoch, "done": l.done, "quiet": l.quiet, "lease": l.lease});
        }
        println!("{v}");
        return Ok(YES);
    }
    println!("{} {title}  [{}]  {}", t.id, t.status, t.file);
    if !brief.is_empty() {
        println!("brief: {brief}");
    }
    let f: Vec<String> = fields
        .iter()
        .filter(|(k, v)| k != "task" && k != "status" && !v.is_empty())
        .map(|(k, v)| format!("{k}: {v}"))
        .collect();
    if !f.is_empty() {
        println!("{}", f.join("   "));
    }
    #[cfg(feature = "sync")]
    if let Some(l) = &log {
        let holder = match (&l.owner, l.done) {
            (Some(o), true) => format!("done by {o}"),
            (Some(o), false) => format!("held by {o}, quiet {} s of {} s", l.quiet, l.lease),
            (None, _) => "open".into(),
        };
        println!("log: {holder} (epoch {})", l.epoch);
    }
    if !ctx.agent.is_empty() {
        let for_me = if t.owner.as_deref() == Some(ctx.agent.as_str()) && t.status == "claimed" {
            "you hold it".to_string()
        } else {
            format!(
                "can take it: {}",
                t.readiness(&ctx.agent, &board.tasks).label()
            )
        };
        println!("for {}: {for_me}", ctx.agent);
    }
    let shown = if all { steps.len() } else { steps.len().min(8) };
    if !steps.is_empty() {
        println!(
            "steps{}:",
            if shown < steps.len() {
                format!(" (last {shown} of {}; --all for every one)", steps.len())
            } else {
                String::new()
            }
        );
        for d in &steps[steps.len() - shown..] {
            let at = d.timestamp.get(11..16).unwrap_or("");
            let mut line = format!("  {at} {} {}", d.agent, d.action);
            if !d.rationale.is_empty() {
                line.push_str(&format!(": {}", first_line(&d.rationale)));
            }
            println!("{line}");
        }
    }
    if !messages.is_empty() {
        println!("messages:");
        for (k, v) in &messages {
            println!("  {k}: {v}");
        }
    }
    if !other.is_empty() {
        println!("data:");
        for (k, v) in &other {
            println!("  {k}: {}", first_line(v));
        }
    }
    Ok(YES)
}

fn first_line(s: &str) -> String {
    let l = s.trim().lines().next().unwrap_or("").trim();
    if l.chars().count() > 120 {
        format!("{}...", l.chars().take(117).collect::<String>())
    } else {
        l.to_string()
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Report {
    fn with_next(mut self, next: &str) -> Report {
        self.next = vec![next.into()];
        self
    }
}

#[cfg_attr(not(feature = "sync"), allow(dead_code))]
trait LeaseSecs {
    fn lease_secs(&self) -> Option<i64>;
}

impl LeaseSecs for clan_sdk::inbox::Task {
    /// The task's own `lease` key, if it differs from the default.
    fn lease_secs(&self) -> Option<i64> {
        let l = self.lease.as_secs() as i64;
        (self.lease != clan_sdk::inbox::DEFAULT_LEASE).then_some(l)
    }
}

// ---------------------------------------------------------------- messages

/// `clan msg TO TEXT`: a message key in a task file, or in your plan file.
pub fn msg(
    to: String,
    text: String,
    task: Option<String>,
    no_submit: bool,
    who: Who,
    hints: &crate::Hints,
) -> Result<i32> {
    let ctx = Ctx::open(&who, true)?;
    let to = to.trim().to_string();
    if to.is_empty()
        || !to
            .split(',')
            .all(|a| !a.trim().is_empty() && !a.contains(char::is_whitespace))
    {
        bail!("to whom? an agent id, several (a,b), or all. try: clan msg clan-sai \"text\" --task T9");
    }
    let text = one_line(&text);
    if text.is_empty() {
        bail!("an empty message. try: clan msg {to} \"what you need\"");
    }
    let (file, thread) = match &task {
        Some(arg) => {
            let (board, i) = ctx.find(arg)?;
            (task_file(&board, i), board.tasks[i].id.clone())
        }
        None => {
            let p = ctx
                .root
                .join("plan")
                .join("agents")
                .join(format!("{}.clan", ctx.agent));
            if !p.exists() {
                std::fs::create_dir_all(p.parent().unwrap_or(&ctx.root))?;
                let bytes = clan_sdk::create(clan_sdk::CreateOptions {
                    title: format!("{} plan", ctx.agent),
                    brief: format!("Plan and messages of {}", ctx.agent),
                    document_type: Some("plan".into()),
                    no_render: true,
                    schema: None,
                })?;
                crate::write_atomic(&p, &bytes)?;
            }
            (p, format!("plan of {}", ctx.agent))
        }
    };
    let clan = open(&file)?;
    let prefix = format!("msg_{}_", ctx.agent);
    let mut keys: Vec<String> = vec![];
    for member in ["shared/data.yaml".to_string()].into_iter().chain(
        clan.manifest()
            .fork_namespace()
            .map(|ns| format!("{ns}data.yaml")),
    ) {
        if let Some(m) = clan
            .read_entry(&member)
            .ok()
            .and_then(|b| serde_yaml::from_slice::<serde_yaml::Value>(&b).ok())
            .and_then(|v| v.as_mapping().cloned())
        {
            keys.extend(m.keys().filter_map(|k| k.as_str().map(String::from)));
        }
    }
    let n = keys
        .iter()
        .filter_map(|k| k.strip_prefix(&prefix)?.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    let key = format!("{prefix}{n:03}");
    let value = format!("{} to:{to} | {text}", chrono::Utc::now().format("%H:%MZ"));
    ctx.set(
        &file,
        json!({ &key: value }),
        format!("message to {to}"),
        String::new(),
    )?;
    let shown = file
        .strip_prefix(&ctx.root)
        .unwrap_or(&file)
        .display()
        .to_string();
    let mut r = Report {
        task: task.clone().unwrap_or_default(),
        lines: vec![format!("wrote {key} to {to} in {shown} ({thread})")],
        ..Default::default()
    };
    if no_submit && ctx.live() {
        r.lines.push("not submitted (--no-submit)".into());
        r.landed = Some(false);
    } else {
        let landing = ctx.land(
            &format!("{}: message to {to}", ctx.agent),
            Some(&[file]),
            None,
        );
        r = r.with_landing(&landing);
    }
    Ok(emit(&ctx, r, hints))
}

// ---------------------------------------------------------------- next

/// `clan next`: the one thing to do now. Exit 0 with a step; 1 when there is
/// nothing to do but wait.
pub fn next(who: Who) -> Result<i32> {
    let cwd = std::env::current_dir().context("no current folder")?;
    let h = guide::here(&cwd, who.agent.as_deref());
    let step = guide::next_step(&h);
    let me = h.agent.as_ref().map(|a| a.0.clone());
    // Messages, and claims lost or going stale, come before new work (not
    // while setting up: no session, not running, no agent id).
    let setting_up = step.as_ref().is_some_and(|(c, _)| {
        c.starts_with("clan sync") || c.starts_with("export") || c.starts_with("cd ")
    });
    let news = match (&me, &h.repo) {
        (Some(me), Some(r)) if !setting_up => clan_sdk::inbox(&clan_sdk::InboxOptions {
            agent: me.clone(),
            paths: guide::clan_files(&r.top),
            peek: true,
            ..Default::default()
        })
        .items
        .iter()
        .filter(|i| {
            matches!(
                i.kind,
                clan_sdk::ItemKind::Message
                    | clan_sdk::ItemKind::Claimed
                    | clan_sdk::ItemKind::OwnStale
            )
        })
        .count(),
        _ => 0,
    };
    let (cmd, why, code) = match (&step, &me) {
        (_, Some(me)) if news > 0 => (
            format!("clan inbox {me}"),
            format!("{news} new for you (messages, lost or stale claims); read them first"),
            YES,
        ),
        (Some((c, w)), _) => (c.clone(), w.clone(), YES),
        (None, _) => {
            let me = me.clone().unwrap_or_else(|| "<you>".into());
            (
                format!("clan inbox {me} --wait"),
                "nothing for you now: run it in the background; it returns when work or a message arrives".into(),
                NO,
            )
        }
    };
    if who.json {
        println!(
            "{}",
            json!({"next": cmd, "why": why, "agent": me, "ready": h.tasks.ready, "holding": h.tasks.mine, "news": news})
        );
    } else {
        println!("next: {cmd}   ({why})");
    }
    Ok(code)
}
