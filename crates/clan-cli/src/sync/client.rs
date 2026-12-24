// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the rest of `clan` needs from `clan sync`: a cheap look at this
//! clone's session (file reads only: no git, no network), and a client for
//! the running daemon that `clan task` and `clan msg` use.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{ask_raw, daemon, fail, wall, Home, Res};

/// This clone's clan sync state, read from `<common git dir>/clan-sync`.
#[derive(Debug, Default, Clone)]
pub struct Probe {
    /// In a v0.3 (Python clansync) session, which this clan cannot speak.
    pub v03: bool,
    /// Joined a v0.5 session on this laptop, as this member.
    pub me: Option<String>,
    /// The running daemon's status, if one runs.
    pub running: Option<Value>,
    /// The seat this folder is, if it is one.
    pub seat: Option<String>,
}

impl Probe {
    pub fn leader(&self) -> Option<String> {
        self.running
            .as_ref()?
            .get("leader")?
            .as_str()
            .map(String::from)
    }

    pub fn members(&self) -> usize {
        self.running
            .as_ref()
            .and_then(|s| s.get("members"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    }

    /// The committed task state the running daemon last wrote, in a v0.5
    /// session: the log decides who holds a task. None when not in one, or
    /// the daemon does not say.
    pub fn log_tasks(&self) -> Option<LogTasks> {
        self.me.as_ref()?;
        log_tasks_of(self.running.as_ref()?)
    }

    /// Folders paused on conflicts (this one, `""`, or a seat's name).
    pub fn paused(&self) -> bool {
        let Some(st) = &self.running else {
            return false;
        };
        let nonempty =
            |v: Option<&Value>| v.and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        match &self.seat {
            Some(seat) => nonempty(
                st.get("seats")
                    .and_then(|s| s.get(seat))
                    .and_then(|s| s.get("blocked")),
            ),
            None => nonempty(st.get("blocked")),
        }
    }
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn load(dir: &Path, n: &str) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(dir.join(n)).ok()?).ok()
}

/// The status of a daemon running for the clone whose clan sync home is
/// `dir`, as `Home::running`.
fn running_at(dir: &Path) -> Option<Value> {
    let st = load(dir, "status.json")?;
    let at = st.get("at").and_then(Value::as_f64).unwrap_or(0.0);
    if wall() - at > 60.0 {
        return None;
    }
    let pid = st.get("pid").and_then(Value::as_i64)?;
    super::pid_alive(pid).then_some(st)
}

/// Look at the session of the clone whose common git dir is `common`, from
/// the folder `top` (the main clone or a seat).
pub fn probe(common: &Path, top: &Path) -> Probe {
    let dir = common.join("clan-sync");
    let me = load(&dir, daemon::SESSION)
        .and_then(|s| s.get("me").and_then(Value::as_str).map(String::from));
    let running = running_at(&dir);
    let top = canon(top);
    // The running daemon's view, else the saved state (a seat added a moment
    // ago may not be in status.json yet).
    let in_seats = |seats: Option<&Value>| {
        seats.and_then(Value::as_object).and_then(|m| {
            m.iter()
                .find(|(_, x)| {
                    x.get("path")
                        .and_then(Value::as_str)
                        .is_some_and(|p| canon(Path::new(p)) == top)
                })
                .map(|(n, _)| n.clone())
        })
    };
    let seat = in_seats(running.as_ref().and_then(|s| s.get("seats"))).or_else(|| {
        in_seats(
            load(&dir, "state.json")
                .as_ref()
                .and_then(|s| s.get("seats")),
        )
    });
    Probe {
        v03: dir.join("session.json").exists(),
        me,
        running,
        seat,
    }
}

/// Where a task stands in the clan log.
#[derive(Debug, Clone)]
pub struct LogTask {
    pub owner: Option<String>,
    pub epoch: u64,
    pub done: bool,
    pub quiet: i64,
    pub lease: i64,
    /// When the owner last acted, by the log's clock (ms); 0 if unknown.
    pub act: i64,
}

/// Task id -> where it stands in the clan log (tasks never claimed are absent).
pub type LogTasks = std::collections::BTreeMap<String, LogTask>;

fn log_task(t: &Value) -> LogTask {
    LogTask {
        owner: t.get("owner").and_then(Value::as_str).map(String::from),
        epoch: t.get("epoch").and_then(Value::as_u64).unwrap_or(0),
        done: t.get("done").and_then(Value::as_bool).unwrap_or(false),
        quiet: t.get("quiet").and_then(Value::as_i64).unwrap_or(0),
        lease: t.get("lease").and_then(Value::as_i64).unwrap_or(0),
        act: t.get("act").and_then(Value::as_i64).unwrap_or(0),
    }
}

fn log_tasks_of(status: &Value) -> Option<LogTasks> {
    let m = status.get("tasks")?.as_object()?;
    Some(m.iter().map(|(k, v)| (k.clone(), log_task(v))).collect())
}

impl LogTask {
    /// Seconds since the owner last acted, by this machine's clock.
    pub fn quiet_now(&self) -> i64 {
        if self.act <= 0 {
            return self.quiet;
        }
        let now = (wall() * 1000.0) as i64;
        ((now - self.act) / 1000).max(self.quiet)
    }

    /// (status, owner) as a task file should mirror them.
    pub fn mirror(&self) -> (&'static str, Option<String>) {
        match (&self.owner, self.done) {
            (Some(o), true) => ("done", Some(o.clone())),
            (Some(o), false) => ("claimed", Some(o.clone())),
            (None, _) => ("open", None),
        }
    }
}

/// A client of the daemon running for this folder's clone.
pub struct Client {
    h: Home,
}

/// The not-running error, the same everywhere.
pub const NOT_RUNNING: &str = "clan sync is not running for this clone, so nothing can be sent. \
     try: clan sync run (in its own terminal; ask your human if you may not start it)";

/// A client when this folder is in a v0.5 session; None when it is in no
/// session. An error when it is in one but the daemon does not run.
pub fn connect(common: &Path, top: &Path) -> Res<Option<Client>> {
    let p = probe(common, top);
    if p.v03 && p.me.is_none() {
        return fail("this clone is in a clan sync v0.3 session (Python clansync); this clan speaks v0.5. try: clansync, or clan sync leave --force and join a v0.5 session");
    }
    if p.me.is_none() {
        return Ok(None);
    }
    if p.running.is_none() {
        return fail(NOT_RUNNING);
    }
    let h = Home::new(top)?;
    Ok(Some(Client { h }))
}

impl Client {
    /// Where `task` stands in the log; None if it was never claimed.
    pub fn task_info(&self, task: &str) -> Res<Option<LogTask>> {
        let out = ask_raw(
            &self.h,
            json!({"cmd": "task_status", "task": task, "json": true}),
            30.0,
        )?;
        if let Some(e) = out.get("err") {
            return fail(e.as_str().unwrap_or("error").to_string());
        }
        let all: Value = out
            .get("ok")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        Ok(all.get(task).map(log_task))
    }

    /// Every task's state in the log, as the daemon last wrote it (no
    /// round trip); asked of the daemon when its status does not say.
    pub fn log_tasks(&self) -> Res<LogTasks> {
        if let Some(t) = self.h.running().as_ref().and_then(log_tasks_of) {
            return Ok(t);
        }
        let out = ask_raw(&self.h, json!({"cmd": "task_status", "json": true}), 30.0)?;
        if let Some(e) = out.get("err") {
            return fail(e.as_str().unwrap_or("error").to_string());
        }
        let all: Value = out
            .get("ok")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        Ok(all
            .as_object()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), log_task(v))).collect())
            .unwrap_or_default())
    }

    /// This folder's unsubmitted edits: (path, why a whole-folder submit
    /// leaves it out: "generated", "new binary", or None).
    pub fn changed(&self) -> Res<Vec<(String, Option<String>)>> {
        let out = ask_raw(&self.h, json!({"cmd": "changed"}), 60.0)?;
        if let Some(e) = out.get("err") {
            return fail(e.as_str().unwrap_or("error").to_string());
        }
        let list: Vec<(String, Option<String>)> = out
            .get("ok")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        Ok(list)
    }

    /// One task operation (claim, takeover, beat, done, release); the
    /// daemon's whole answer: `ok`, `yes`, `epoch`, `rid`, or `err` (with
    /// `unknown` when it may still be committed).
    pub fn task_op(
        &self,
        op: &str,
        task: &str,
        epoch: Option<u64>,
        agent: &str,
        lease: Option<i64>,
    ) -> Res<Value> {
        ask_raw(
            &self.h,
            json!({"cmd": "task", "op": op, "task": task, "epoch": epoch, "agent": agent,
                   "lease": lease, "wait_secs": 120}),
            140.0,
        )
    }

    /// Submit this folder's edits (only `only`, if given: paths relative to
    /// the folder) and wait until they are committed or refused. The whole
    /// answer: `ok` and `commit`, or `err` (with `refused` or `unknown`).
    pub fn submit(
        &self,
        msg: &str,
        agent: &str,
        only: Option<Vec<String>>,
        task: Option<(&str, u64, bool)>,
    ) -> Res<Value> {
        let mut req = json!({"cmd": "submit", "msg": msg, "agent": agent, "force": false,
                             "wait": true, "wait_secs": 300});
        if let Some(only) = only {
            req["only"] = json!(only);
        }
        if let Some((t, e, done)) = task {
            req["task"] = json!(t);
            req["epoch"] = json!(e);
            req["done"] = json!(done);
        }
        ask_raw(&self.h, req, 320.0)
    }

    /// Whether this folder has open (submitted, not yet committed) changes.
    pub fn has_open(&self) -> bool {
        let Some(st) = self.h.running() else {
            return false;
        };
        let top = canon(&self.h.git.top);
        let open = |v: Option<&Value>| v.and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        if let Some(seats) = st.get("seats").and_then(Value::as_object) {
            for x in seats.values() {
                if x.get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|p| canon(Path::new(p)) == top)
                {
                    return open(x.get("pending"));
                }
            }
        }
        open(st.get("pending"))
    }

    /// The folder this client submits from.
    pub fn top(&self) -> &Path {
        &self.h.git.top
    }
}
