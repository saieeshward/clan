// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `clan sync run` daemon: keeps this clone and its seats in sync,
//! exchanges changes with the members' daemons, and, while it holds the
//! lease, lands accepted changes on the branch.
//!
//! A port of Python clansync's `Daemon`, method by method. Python runs it on
//! asyncio with one lock; here one thread owns all the state and handles
//! events (messages from links, finished git pushes and fetches) one at a
//! time, so the parts Python runs under its lock run here in order too.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use iroh::endpoint::Connection;
use iroh::SecretKey;
use serde_json::{json, Value};

use super::git::{tail, Git, Opt};
use super::{
    err, fail, fetch, members, name_ok, preflight, pub_hex, push, pyjson, secretish, session_ok,
    sign, token_hex, verify, wall, Change, Home, Res, SeatState, StateFile, HB, LEASE, LOCAL,
    MAX_PATCH, RENEW, R_BOX, R_LEASE, SILENT,
};

pub struct RunArgs {
    pub auto: Option<f64>,
    pub check: Option<String>,
    pub git_only: bool,
}

/// What reaches the daemon from its network tasks and background git runs.
pub enum Ev {
    Msg {
        name: String,
        m: Value,
    },
    LinkUp {
        name: String,
        id: u64,
        tx: tokio::sync::mpsc::Sender<Value>,
        conn: Connection,
    },
    LinkDown {
        name: String,
        id: u64,
    },
    PollSoon,
    Stop,
    Fetched(Option<String>),
    LeasePushed {
        note: String,
        old: Option<String>,
        new_term: i64,
        release: bool,
        take: bool,
        sent: f64,
        err: Option<String>,
    },
    Landed {
        parent: String,
        note: String,
        old: String,
        l_old: Option<String>,
        sent: f64,
        err: Option<String>,
    },
    Published {
        state: String,
        err: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// A worker: submits, follows the sequencer's drafts.
    W,
    /// The sequencer: holds the lease and lands changes.
    S,
}

/// One working folder this daemon keeps in sync: the main clone (seat "")
/// or a seat, a linked worktree for one agent.
pub struct Folder {
    pub seat: String,
    pub path: String,
    git: Option<Git>,
    /// Open changes, oldest first; each has `base` and `tree`.
    pub pending: Vec<Change>,
    /// Tree the folder was last brought to.
    pub synced: Option<String>,
    pub blocked: Option<Vec<String>>,
    pub quiet: (Option<String>, f64),
    pub stuck: bool,
}

impl Folder {
    fn new(
        seat: &str,
        path: &str,
        pending: Vec<Change>,
        synced: Option<String>,
        git: Option<Git>,
    ) -> Folder {
        Folder {
            seat: seat.into(),
            path: path.into(),
            git,
            pending,
            synced,
            blocked: None,
            quiet: (None, 0.0),
            stuck: false,
        }
    }

    fn label(&self, cap: bool) -> String {
        if !self.seat.is_empty() {
            format!("seat {}", self.seat)
        } else if cap {
            "Your folder".into()
        } else {
            "your folder".into()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Draft {
    pub base: Option<String>,
    pub items: Vec<(String, i64)>,
    pub tree: Option<String>,
    pub at: f64,
    pub want: Option<String>,
}

struct Link {
    id: u64,
    tx: tokio::sync::mpsc::Sender<Value>,
    conn: Connection,
}

/// Where a new seat goes, and whether it may: it must not overlap the main
/// folder or another seat, and must be empty if it exists.
pub fn seat_path(
    top: &str,
    name: &str,
    path: Option<&str>,
    taken: &[(String, String)],
) -> Res<String> {
    if !name_ok(name) {
        return fail("a seat name must be lower-case letters, digits and dashes");
    }
    if let Some((_, p)) = taken.iter().find(|(n, _)| n == name) {
        return fail(format!("seat {name} already exists, at {p}"));
    }
    let raw = match path {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(format!("{top}.seats")).join(name),
    };
    let path = std::path::absolute(&raw).unwrap_or(raw);
    let real = real(&path);
    for (seat, fpath) in taken {
        let fp = real_str(fpath);
        if real == fp || real.starts_with(&fp) || fp.starts_with(&real) {
            let label = if seat.is_empty() {
                "your folder".to_string()
            } else {
                format!("seat {seat}")
            };
            return fail(format!(
                "{} overlaps {label} ({fpath}); seats need folders of their own{}",
                path.display(),
                if seat.is_empty() {
                    ", outside the main one"
                } else {
                    ""
                }
            ));
        }
    }
    if path.exists()
        && std::fs::read_dir(&path)
            .map(|mut d| d.next().is_some())
            .unwrap_or(true)
    {
        return fail(format!(
            "{} already exists and is not empty",
            path.display()
        ));
    }
    Ok(path.to_string_lossy().to_string())
}

/// Like Python's os.path.realpath: resolves what exists, keeps the rest.
fn real(p: &Path) -> PathBuf {
    if let Ok(r) = std::fs::canonicalize(p) {
        return r;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if parent != p => real(parent).join(name),
        _ => p.to_path_buf(),
    }
}

fn real_str(p: &str) -> PathBuf {
    real(Path::new(p))
}

fn say_line(msg: &str) {
    println!("{} {msg}", chrono::Local::now().format("%H:%M:%S "));
}

fn first_line(s: &str, n: usize) -> String {
    s.lines().next().unwrap_or("").chars().take(n).collect()
}

fn lterm(l: &Value) -> i64 {
    l.get("term").and_then(Value::as_i64).unwrap_or(0)
}

fn lleader(l: &Value) -> &str {
    l.get("leader").and_then(Value::as_str).unwrap_or("")
}

pub struct Daemon {
    pub h: Home,
    pub git: Git,
    pub a: RunArgs,
    pub sk: SecretKey,
    pub me: String,
    pub s: Value,
    pub srev: String,
    pub branch: String,
    pub folders: IndexMap<String, Folder>,
    /// change id -> signature
    pub tombs: IndexMap<String, String>,
    pub pool: HashMap<(String, i64), Change>,
    /// change id -> when I first saw it
    pub first: HashMap<String, f64>,
    pub main: Option<String>,
    pub landed: HashMap<String, String>,
    pub draft: Draft,
    pub next_draft: Option<Draft>,
    /// The sequencer's accepted changes, with the tree after each.
    pub acc: Vec<(Change, String)>,
    pub rejected: HashMap<(String, i64), String>,
    pub lease: Option<Value>,
    pub lease_rev: Option<String>,
    pub lease_first: f64,
    pub lease_seen: f64,
    pub role: Role,
    pub lease_ok: f64,
    pub last_hb: f64,
    pub last_git: f64,
    /// lease rev -> member -> signed "unreachable" note
    pub notes: HashMap<String, IndexMap<String, String>>,
    pub taking: bool,
    pub pushing: bool,
    pub fetching: bool,
    pub publishing: bool,
    pub again: bool,
    pub tokens: f64,
    pub tok_t: f64,
    pub pause: f64,
    pub pause_len: f64,
    links: HashMap<String, Link>,
    pub published: Option<String>,
    pub box_at: f64,
    pub seen_at: HashMap<String, f64>,
    box_seen: HashMap<String, String>,
    route_seen: HashMap<String, String>,
    pub dirty_main: bool,
    warned: HashSet<String>,
    pub stop: bool,
    start: Instant,
    /// Added to the clock, for tests.
    pub clock: f64,
    wall_last: Option<f64>,
    ev_tx: Sender<Ev>,
    ev_rx: Receiver<Ev>,
    shared: Option<Arc<super::net::Shared>>,
    rt: Option<tokio::runtime::Runtime>,
    ep: Option<iroh::Endpoint>,
    /// Lines said, kept for tests.
    pub said: Vec<String>,
}

impl Daemon {
    pub fn new(h: Home, a: RunArgs) -> Res<Daemon> {
        let st = h
            .load("session.json")
            .ok_or_else(|| err("no session here; run clan sync create or join first"))?;
        let sk = h.key()?;
        let me = st["me"].as_str().unwrap_or("").to_string();
        let s = st["s"].clone();
        let srev = st["rev"].as_str().unwrap_or("").to_string();
        let branch = s["branch"].as_str().unwrap_or("").to_string();
        let d: StateFile = h.load_as("state.json").unwrap_or_default();
        let git = h.git.clone();
        let mut folders = IndexMap::new();
        let top = git.top.to_string_lossy().to_string();
        folders.insert(
            String::new(),
            Folder::new("", &top, d.pending, d.synced, Some(git.clone())),
        );
        for (n, x) in d.seats {
            folders.insert(
                n.clone(),
                Folder::new(&n, &x.path, x.pending, x.synced, None),
            );
        }
        let (ev_tx, ev_rx) = channel();
        let mut me_ = Daemon {
            h,
            git,
            a,
            sk,
            me,
            s,
            srev,
            branch,
            folders,
            tombs: d.tombs,
            pool: HashMap::new(),
            first: HashMap::new(),
            main: None,
            landed: HashMap::new(),
            draft: Draft::default(),
            next_draft: None,
            acc: vec![],
            rejected: HashMap::new(),
            lease: None,
            lease_rev: None,
            lease_first: 0.0,
            lease_seen: 0.0,
            role: Role::W,
            lease_ok: 0.0,
            last_hb: 0.0,
            last_git: 0.0,
            notes: HashMap::new(),
            taking: false,
            pushing: false,
            fetching: false,
            publishing: false,
            again: false,
            tokens: 1.0,
            tok_t: 0.0,
            pause: 0.0,
            pause_len: 15.0,
            links: HashMap::new(),
            published: None,
            box_at: 0.0,
            seen_at: HashMap::new(),
            box_seen: HashMap::new(),
            route_seen: HashMap::new(),
            dirty_main: true,
            warned: HashSet::new(),
            stop: false,
            start: Instant::now(),
            clock: 0.0,
            wall_last: None,
            ev_tx,
            ev_rx,
            shared: None,
            rt: None,
            ep: None,
            said: vec![],
        };
        for c in me_.all_pending() {
            me_.pool.insert((c.cid.clone(), c.v), c.wire());
        }
        let now = me_.now();
        me_.last_hb = now;
        me_.tok_t = now;
        Ok(me_)
    }

    // ---- small helpers

    /// A monotonic clock in seconds. It starts high, like Python's
    /// time.monotonic(), so "never" (0) is long ago.
    pub fn now(&self) -> f64 {
        1.0e6 + self.start.elapsed().as_secs_f64() + self.clock
    }

    fn say(&mut self, msg: impl AsRef<str>) {
        let m = msg.as_ref();
        say_line(m);
        self.said.push(m.to_string());
    }

    fn once(&mut self, key: String, msg: impl AsRef<str>) {
        if self.warned.insert(key) {
            self.say(msg);
        }
    }

    pub fn save(&self) -> Res<()> {
        let m = &self.folders[""];
        let skip = self.tombs.len().saturating_sub(500);
        let st = StateFile {
            pending: m.pending.clone(),
            synced: m.synced.clone(),
            tombs: self
                .tombs
                .iter()
                .skip(skip)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            seats: self
                .folders
                .iter()
                .filter(|(n, _)| !n.is_empty())
                .map(|(n, f)| {
                    (
                        n.clone(),
                        SeatState {
                            path: f.path.clone(),
                            pending: f.pending.clone(),
                            synced: f.synced.clone(),
                        },
                    )
                })
                .collect(),
        };
        self.h.save("state.json", &st)
    }

    fn save_q(&mut self) {
        if let Err(e) = self.save() {
            self.once(format!("save|{e}"), format!("could not save state: {e}"));
        }
    }

    pub fn all_pending(&self) -> Vec<Change> {
        self.folders
            .values()
            .flat_map(|f| f.pending.iter().cloned())
            .collect()
    }

    fn member_key(&self, n: &str) -> Option<String> {
        self.s.get("members")?.get(n)?.as_str().map(String::from)
    }

    fn member_keys(&self) -> Vec<String> {
        members(&self.s).into_iter().map(|x| x.1).collect()
    }

    #[cfg(test)]
    fn order_override(&mut self, o: &[&str]) {
        self.s["order"] = json!(o);
    }

    fn order(&self) -> Vec<String> {
        self.s["order"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn budget(&self) -> f64 {
        self.s.get("budget").and_then(Value::as_f64).unwrap_or(0.0)
    }

    /// The folder a command was run in, from its git top level.
    fn folder_of(&self, top: Option<&str>) -> Res<String> {
        let Some(top) = top else {
            return Ok(String::new());
        };
        let rt = real_str(top);
        self.folders
            .values()
            .find(|f| real_str(&f.path) == rt)
            .map(|f| f.seat.clone())
            .ok_or_else(|| {
                err(format!(
                    "{top} is not a seat of this clan sync; make one with: clan sync seat add NAME"
                ))
            })
    }

    fn fgit(&mut self, seat: &str) -> Res<Git> {
        let f = self
            .folders
            .get_mut(seat)
            .ok_or_else(|| err(format!("no seat called {seat:?}")))?;
        if f.git.is_none() {
            if !Path::new(&f.path).is_dir() {
                return fail(format!(
                    "the folder of seat {} is gone ({}); run: clan sync seat remove {} --force",
                    f.seat, f.path, f.seat
                ));
            }
            f.git = Some(Git::new(
                Path::new(&f.path),
                &format!("seat-{}.index", f.seat),
            )?);
        }
        Ok(f.git.clone().expect("set above"))
    }

    fn f(&mut self, seat: &str) -> &mut Folder {
        self.folders.get_mut(seat).expect("a known folder")
    }

    fn main_tree(&self) -> Res<String> {
        let m = self
            .main
            .clone()
            .ok_or_else(|| err("main is not known yet"))?;
        self.git.tree(&m)
    }

    // ---- views: main, plus the sequencer's draft

    /// (tree, ids accepted in the draft)
    pub fn view(&mut self) -> Res<(String, HashSet<String>)> {
        let base = self.main_tree()?;
        if self.role == Role::S {
            return Ok(match self.acc.last() {
                Some((_, t)) => (
                    t.clone(),
                    self.acc.iter().map(|(c, _)| c.cid.clone()).collect(),
                ),
                None => (base, HashSet::new()),
            });
        }
        let now = self.now();
        let d = &self.draft;
        if d.base != self.main || d.items.is_empty() || now - d.at > 120.0 {
            return Ok((base, HashSet::new()));
        }
        if d.tree.is_none() {
            let mut t = base.clone();
            for (cid, v) in d.items.clone() {
                let next = self
                    .pool
                    .get(&(cid, v))
                    .and_then(|c| c.patch_bytes().ok())
                    .and_then(|p| self.git.apply(&t, &p));
                match next {
                    Some(n) => t = n,
                    None => return Ok((base, HashSet::new())),
                }
            }
            if Some(&t) != self.draft.want.as_ref() {
                let w = self.draft.want.clone().unwrap_or_default();
                self.once(
                    format!("draft|{w}"),
                    "draft does not match its changes; waiting for main instead",
                );
                return Ok((base, HashSet::new()));
            }
            self.draft.tree = Some(t);
        }
        Ok((
            self.draft.tree.clone().unwrap_or(base),
            self.draft.items.iter().map(|x| x.0.clone()).collect(),
        ))
    }

    // ---- my changes

    #[allow(clippy::too_many_arguments)]
    pub fn make(
        &self,
        base: &str,
        tree: &str,
        msg: &str,
        agent: &str,
        cid: Option<&str>,
        v: i64,
        after: Option<String>,
    ) -> Res<Change> {
        use base64::Engine;
        let patch = self.git.diff(base, tree)?;
        if patch.len() > MAX_PATCH {
            return fail("that change is too large (over 8 MB)");
        }
        let who: Vec<String> = ["name", "email"]
            .iter()
            .map(|k| {
                let v = self.git.config(&format!("user.{k}"));
                let v = if v.is_empty() { self.me.clone() } else { v };
                v.replace(['<', '>', '\n'], "")
            })
            .collect();
        let mut c = Change {
            cid: cid
                .map(String::from)
                .unwrap_or_else(|| format!("{}:{}", self.me, token_hex(8))),
            v,
            author: self.me.clone(),
            agent: agent.into(),
            msg: msg.into(),
            who,
            patch: base64::engine::general_purpose::STANDARD.encode(super::zlib(&patch, 6)),
            after,
            time: wall() as i64,
            sig: String::new(),
            base: None,
            tree: None,
        };
        c.sig = sign(&self.sk, &c.body());
        c.base = Some(base.into());
        c.tree = Some(tree.into());
        Ok(c)
    }

    fn offer(&mut self, c: &Change) {
        let now = self.now();
        self.pool.insert((c.cid.clone(), c.v), c.wire());
        self.first.entry(c.cid.clone()).or_insert(now);
        self.seen_at.insert(c.cid.clone(), now);
        self.cast(json!({"k": "SUBMIT", "c": c.wire_json()}));
    }

    pub fn submit(
        &mut self,
        seat: &str,
        msg: &str,
        agent: &str,
        force: bool,
    ) -> Res<(String, Vec<String>)> {
        let who = if seat.is_empty() { "you" } else { "this seat" };
        let clash = |b: &[String]| {
            err(format!(
                "a teammate changed the same lines as {who} in: {}. Run: clan sync resolve",
                b.join(", ")
            ))
        };
        if let Some(b) = &self.folders[seat].blocked {
            return Err(clash(b));
        }
        self.sync_folder(seat, &HashSet::new())?;
        if let Some(b) = &self.folders[seat].blocked {
            return Err(clash(b));
        }
        let fg = self.fgit(seat)?;
        let (tree, _) = fg.snapshot()?;
        let synced = self.folders[seat].synced.clone().unwrap_or_default();
        let files = fg.files(&synced, &tree)?;
        if files.is_empty() {
            return fail("nothing to submit");
        }
        let risky: Vec<&String> = files.iter().filter(|x| secretish(x)).collect();
        if !risky.is_empty() && !force {
            let r: Vec<&str> = risky.iter().map(|x| x.as_str()).collect();
            return fail(format!(
                "these look like secrets: {}. Add them to .gitignore, or use --force",
                r.join(", ")
            ));
        }
        let agent = if agent.is_empty() { seat } else { agent };
        let after = self.folders[seat].pending.last().map(|c| c.cid.clone());
        let c = self.make(&synced, &tree, msg, agent, None, 1, after)?;
        let f = self.f(seat);
        f.pending.push(c.clone());
        f.synced = Some(tree);
        self.save()?;
        self.offer(&c);
        let n = files.len();
        self.say(format!(
            "{} submitted {}: {msg} ({n} file{})",
            if seat.is_empty() {
                "you".to_string()
            } else {
                format!("seat {seat}")
            },
            c.cid,
            if n > 1 { "s" } else { "" }
        ));
        Ok((c.cid, files))
    }

    /// Take back change i of a folder and all its later ones: they become
    /// unsubmitted edits again. Nothing is lost.
    pub fn drop_changes(&mut self, seat: &str, i: usize, why: &str) -> Res<()> {
        let f = self.f(seat);
        let gone: Vec<Change> = f.pending.split_off(i);
        let synced = f.synced.clone().unwrap_or_default();
        let last_tree = gone.last().and_then(|c| c.tree.clone()).unwrap_or_default();
        let first_base = gone[0].base.clone().unwrap_or_default();
        // what the folder was synced to, minus the changes taken back
        let (back, bad) = self.git.merge(&last_tree, &synced, &first_base)?;
        self.f(seat).synced = Some(if bad.is_empty() { back } else { first_base });
        self.bury(gone.iter().map(|c| c.cid.clone()).collect());
        let label = self.folders[seat].label(false);
        for c in gone {
            self.say(format!(
                "TAKEN BACK {} \"{}\": {why}. The edits are still in {label}.",
                c.cid, c.msg
            ));
        }
        Ok(())
    }

    fn bury(&mut self, cids: Vec<String>) {
        let mut t = serde_json::Map::new();
        for c in cids {
            let s = sign(&self.sk, &[json!("tomb"), json!(c)]);
            self.tombs.insert(c.clone(), s.clone());
            t.insert(c, json!(s));
        }
        self.save_q();
        self.cast(json!({"k": "TOMB", "tombs": t}));
    }

    /// Bring every folder's open changes and files up to the current view.
    pub fn sync(&mut self, bump: &HashSet<String>) -> Res<()> {
        let names: Vec<String> = self.folders.keys().cloned().collect();
        for n in names {
            if !self.folders.contains_key(&n) {
                continue;
            }
            if self.folders[&n].stuck {
                self.move_seat(&n); // until the hand-made commit there is undone
                if self.folders[&n].stuck {
                    continue;
                }
            }
            if let Err(e) = self.sync_folder(&n, bump) {
                if n.is_empty() {
                    return Err(e);
                }
                let s = e.to_string();
                self.once(
                    format!("seat|{n}|{}", s.chars().take(80).collect::<String>()),
                    format!("seat {n}: {s}"),
                );
            }
        }
        Ok(())
    }

    /// Bring the open changes of one folder, and its files, up to the current view.
    pub fn sync_folder(&mut self, seat: &str, bump: &HashSet<String>) -> Res<()> {
        if self.folders[seat].synced.is_none() {
            let t = self.main_tree()?;
            self.f(seat).synced = Some(t);
        }
        let (view, acc) = self.view()?;
        let (mut target, mut prev) = (view, None::<String>);
        let landed = &self.landed;
        let open: Vec<Change> = self.folders[seat]
            .pending
            .iter()
            .filter(|c| !landed.contains_key(&c.cid))
            .cloned()
            .collect();
        if open.len() != self.folders[seat].pending.len() {
            self.f(seat).pending = open;
            self.save()?;
        }
        let mut i = 0;
        while i < self.folders[seat].pending.len() {
            let c = self.folders[seat].pending[i].clone();
            if acc.contains(&c.cid) {
                prev = Some(c.cid.clone());
                i += 1;
                continue;
            }
            let (tree, bad) = self.git.merge(
                c.base.as_deref().unwrap_or(""),
                c.tree.as_deref().unwrap_or(""),
                &target,
            )?;
            if !bad.is_empty() {
                if !acc.is_empty() {
                    return Ok(()); // only main may make me take work back; wait for it
                }
                self.drop_changes(
                    seat,
                    i,
                    &format!("it clashes with a teammate's change in {}", bad.join(", ")),
                )?;
                break;
            }
            if tree == target {
                // somebody else already made the same edit
                self.say(format!(
                    "{} \"{}\": a teammate already made the same edit",
                    c.cid, c.msg
                ));
                self.f(seat)
                    .pending
                    .retain(|x| x.cid != c.cid || x.v != c.v);
                self.bury(vec![c.cid.clone()]);
                return self.sync_folder(seat, &HashSet::new());
            }
            if c.base.as_deref() != Some(target.as_str())
                || c.after != prev
                || bump.contains(&c.cid)
            {
                let n = self.make(
                    &target,
                    &tree,
                    &c.msg,
                    &c.agent,
                    Some(&c.cid),
                    c.v + 1,
                    prev.clone(),
                )?;
                let same = n.patch == c.patch && c.after == prev && !bump.contains(&c.cid);
                let new = if same {
                    Change {
                        base: Some(target.clone()),
                        tree: Some(tree.clone()),
                        ..c.clone()
                    }
                } else {
                    n.clone()
                };
                self.f(seat).pending[i] = new;
                self.save()?;
                if !same {
                    self.offer(&n);
                }
            }
            target = tree;
            prev = Some(c.cid.clone());
            i += 1;
        }
        self.update_folder(seat, &target, false)?;
        Ok(())
    }

    pub fn update_folder(&mut self, seat: &str, target: &str, markers: bool) -> Res<bool> {
        if Some(target) == self.folders[seat].synced.as_deref() {
            self.f(seat).blocked = None;
            return Ok(true);
        }
        let fg = self.fgit(seat)?;
        let (mine, idx) = fg.snapshot()?;
        let synced = self.folders[seat].synced.clone().unwrap_or_default();
        let (tree, bad) = self.git.merge(&synced, &mine, target)?;
        if !bad.is_empty() && !markers {
            if self.folders[seat].blocked.as_ref() != Some(&bad) {
                let f = &self.folders[seat];
                let msg = format!(
                    "PAUSED{}: a teammate changed the same lines as the unsubmitted edits in {}.\n          The files are untouched. Run{}: clan sync resolve",
                    if f.seat.is_empty() { String::new() } else { format!(" seat {}", f.seat) },
                    bad.join(", "),
                    if f.seat.is_empty() { String::new() } else { format!(" in {}", f.path) }
                );
                self.say(msg);
            }
            self.f(seat).blocked = Some(bad);
            return Ok(false);
        }
        if tree != mine {
            // refuses to touch a file that changed since the snapshot
            if let Err(e) = fg.run_o(
                &["read-tree", "-m", "-u", &mine, &tree],
                &Opt {
                    index: Some(&idx),
                    ..Default::default()
                },
            ) {
                let label = self.folders[seat].label(false);
                self.once(
                    format!("busy|{seat}|{target}"),
                    format!("will retry updating {label}: {e}"),
                );
                return Ok(false);
            }
            let files = fg.files(&mine, &tree)?;
            let label = self.folders[seat].label(false);
            let shown: Vec<&str> = files.iter().take(6).map(String::as_str).collect();
            self.say(format!(
                "updated {label}: {}{}",
                shown.join(", "),
                if files.len() > 6 { " ..." } else { "" }
            ));
        }
        let f = self.f(seat);
        f.synced = Some(target.to_string());
        f.blocked = None;
        self.save()?;
        Ok(true)
    }

    pub fn resolve(&mut self, seat: &str) -> Res<String> {
        let Some(files) = self.folders[seat].blocked.clone() else {
            return Ok("nothing to resolve".into());
        };
        let (view, acc) = self.view()?;
        let mut want = view;
        for c in self.folders[seat].pending.clone() {
            if !acc.contains(&c.cid) {
                let (t, bad) = self.git.merge(
                    c.base.as_deref().unwrap_or(""),
                    c.tree.as_deref().unwrap_or(""),
                    &want,
                )?;
                want = t;
                if !bad.is_empty() {
                    return Ok(
                        "waiting for the current changes to land; try again in a moment".into(),
                    );
                }
            }
        }
        let base = self.folders[seat].synced.clone().unwrap_or_default();
        let (mine, _) = self.fgit(seat)?.snapshot()?;
        if !self.update_folder(seat, &want, true)? {
            return Ok("your files changed while merging; run it again".into());
        }
        let clans: Vec<String> = files
            .iter()
            .filter(|x| x.ends_with(".clan"))
            .cloned()
            .collect();
        let texts: Vec<String> = files
            .iter()
            .filter(|x| !x.ends_with(".clan"))
            .cloned()
            .collect();
        let mut out = vec![];
        if !texts.is_empty() {
            out.push(format!(
                "Conflict markers (<<<<<<<) are now in: {}. Edit them, then: clan sync submit -m \"...\"",
                texts.join(", ")
            ));
        }
        if !clans.is_empty() {
            out.push(self.resolve_clans(seat, &clans, &base, &mine, &want));
        }
        Ok(out.join("\n"))
    }

    /// A .clan is a zip: no conflict markers. Merge it again with the team's
    /// side as "ours", so what already landed (a teammate's claim, say) wins,
    /// and the values of mine that clashed are recorded in its merge report.
    /// Python clansync runs `clan merge3`; this calls the same code.
    fn resolve_clans(
        &mut self,
        seat: &str,
        paths: &[String],
        base: &str,
        mine: &str,
        team: &str,
    ) -> String {
        let (mut done, mut failed) = (vec![], vec![]);
        let fpath = PathBuf::from(&self.folders[seat].path);
        for p in paths {
            let blob = |tree: &str| -> Vec<u8> {
                match self.git.exec(
                    &["cat-file", "blob", &format!("{tree}:{p}")],
                    &Opt {
                        ok: &[0, 128],
                        ..Default::default()
                    },
                ) {
                    Ok((0, b)) => b,
                    _ => vec![],
                }
            };
            let r = (|| -> Res<()> {
                let (b, t, m) = (blob(base), blob(team), blob(mine));
                let base_f = if b.is_empty() {
                    None
                } else {
                    Some(clan_sdk::ClanFile::from_bytes(b)?)
                };
                let team_f = clan_sdk::ClanFile::from_bytes(t)?;
                let mine_f = clan_sdk::ClanFile::from_bytes(m)?;
                let out = clan_sdk::merge3(base_f.as_ref(), &team_f, &mine_f)?;
                std::fs::write(fpath.join(p), out.bytes)?;
                Ok(())
            })();
            match r {
                Ok(()) => done.push(p.clone()),
                Err(e) => failed.push(format!("{p} ({})", tail(&e.to_string(), 200))),
            }
        }
        let mut msg = vec![];
        if !done.is_empty() {
            msg.push(format!(
                "{}: kept what your teammates already landed. Your values that clashed are kept in the file's merge report: clan read report {}\n          Settle each key with clan patch-data (re-set yours only if the teammate's should be replaced), then: clan sync submit -m \"...\"",
                done.join(", "),
                done[0]
            ));
        }
        if !failed.is_empty() {
            msg.push(format!(
                "could not merge {}; each holds your version: check it before you submit",
                failed.join(", ")
            ));
        }
        msg.join("\n")
    }

    // ---- git in

    pub fn ingest(&mut self) -> Res<()> {
        self.last_git = self.now();
        let rev = self.git.rev(&format!("{LOCAL}r/session"));
        if let Some(rev) = rev.filter(|r| *r != self.srev) {
            if let Some(s) = self.session_chain(&rev) {
                let old: HashSet<String> = members(&self.s).into_iter().map(|x| x.0).collect();
                let new: Vec<String> = members(&s)
                    .into_iter()
                    .map(|x| x.0)
                    .filter(|n| !old.contains(n))
                    .collect();
                self.s = s.clone();
                self.srev = rev.clone();
                self.h
                    .save("session.json", &json!({"me": self.me, "rev": rev, "s": s}))?;
                if let Some(sh) = &self.shared {
                    if let Ok(mut m) = sh.members.write() {
                        *m = members(&self.s);
                    }
                }
                for n in new {
                    self.say(format!("{n} joined the session"));
                }
            } else {
                self.once(
                    format!("session|{rev}"),
                    "ALARM: the member list in git was changed by a non-member; ignoring it",
                );
            }
        }
        let main = self.git.rev(&format!("{LOCAL}main"));
        if let Some(main) = main.filter(|m| Some(m) != self.main.as_ref()) {
            if let Some(old) = &self.main {
                if !self.git.is_ancestor(old, &main) {
                    self.once(
                        format!("rewrite|{main}"),
                        format!("ALARM: {} was rewritten on the server (history changed). Stop and check.", self.branch),
                    );
                    return Ok(());
                }
            }
            let old = self.main.clone();
            self.audit(old.as_deref(), &main)?;
            self.main = Some(main.clone());
            self.dirty_main = true;
            let left: Vec<(String, i64)> = self
                .draft
                .items
                .iter()
                .filter(|x| !self.landed.contains_key(&x.0))
                .cloned()
                .collect();
            if self
                .next_draft
                .as_ref()
                .map(|d| d.base.as_deref() == Some(main.as_str()))
                .unwrap_or(false)
            {
                self.draft = self.next_draft.take().expect("checked");
            } else if !left.is_empty() {
                // its first items landed; the rest still stands on top (view() checks)
                let now = self.now();
                self.draft = Draft {
                    base: Some(main),
                    items: left,
                    tree: None,
                    at: now,
                    want: self.draft.want.clone(),
                };
            }
            if self.role == Role::S {
                self.redraft()?;
            }
        }
        let lr = self.git.rev(&format!("{LOCAL}r/lease"));
        let l = lr.as_ref().and_then(|r| self.git.read_note(r));
        self.see_lease(lr, l);
        for (n, _) in members(&self.s) {
            if n == self.me {
                continue;
            }
            let Some(r) = self.git.rev(&format!("{LOCAL}r/box/{n}")) else {
                continue;
            };
            if self.box_seen.get(&n) == Some(&r) {
                continue;
            }
            self.box_seen.insert(n.clone(), r.clone());
            let ok = (|| -> Option<()> {
                let b: Value = serde_json::from_str(
                    &self
                        .git
                        .run(&["cat-file", "blob", &format!("{r}:box.json")])
                        .ok()?,
                )
                .ok()?;
                let tombs = b.get("tombs")?.as_object()?.clone();
                let changes = b.get("changes")?.as_array()?.clone();
                self.take_tombs(&n, &tombs);
                for c in changes {
                    self.take_change(&c);
                }
                Some(())
            })();
            if ok.is_none() {
                self.once(
                    format!("box|{r}"),
                    format!("could not read {n}'s changes from git"),
                );
            }
        }
        Ok(())
    }

    /// The member list at `rev`, if every note from mine to it was signed by
    /// a member of the list before it. Python clansync checks only the newest
    /// note against the members it knows, so a member who missed one join
    /// rejects the next one if the newcomer signed it; walking the chain
    /// accepts that and still refuses anything a non-member signed.
    pub fn session_chain(&self, rev: &str) -> Option<Value> {
        if !self.git.is_ancestor(&self.srev, rev) {
            return None;
        }
        let out = self
            .git
            .run(&[
                "rev-list",
                "--reverse",
                "--first-parent",
                &format!("{}..{rev}", self.srev),
            ])
            .ok()?;
        let (mut known, mut n, mut last) =
            (self.member_keys(), self.s["n"].as_i64().unwrap_or(0), None);
        for c in out.lines().filter(|l| !l.is_empty()) {
            let s = self.git.read_note(c)?;
            let sn = s["n"].as_i64().unwrap_or(0);
            if !session_ok(&s, &known) || s["id"] != self.s["id"] || sn <= n {
                return None;
            }
            known = members(&s).into_iter().map(|x| x.1).collect();
            n = sn;
            last = Some(s);
        }
        last
    }

    pub fn audit(&mut self, old: Option<&str>, new: &str) -> Res<()> {
        let range = old.map(|o| format!("{o}..{new}"));
        let mut args = vec!["log", "--reverse", "--format=%H%x00%P%x00%T%x00%B%x01"];
        match &range {
            Some(r) => args.push(r),
            None => args.extend(["-n", "300", new]),
        }
        let out = self.git.run(&args)?;
        for rec in out.split('\u{1}') {
            if rec.trim().is_empty() {
                continue;
            }
            let rec = rec.trim_matches('\n');
            let mut parts = rec.splitn(4, '\0');
            let (sha, parents, tree, msg) = (
                parts.next().unwrap_or(""),
                parts.next().unwrap_or(""),
                parts.next().unwrap_or(""),
                parts.next().unwrap_or(""),
            );
            let trailer = msg.lines().find_map(|l| {
                l.strip_prefix("Clan-Sync: ")
                    .filter(|j| j.starts_with('{') && j.ends_with('}'))
            });
            let Some(trailer) = trailer else {
                if old.is_some() {
                    let first = if msg.trim().is_empty() {
                        String::new()
                    } else {
                        first_line(msg, 60)
                    };
                    self.say(format!(
                        "{} was pushed to {} directly, not through clan sync: {first}",
                        &sha[..sha.len().min(8)],
                        self.branch
                    ));
                }
                continue;
            };
            let checked = self.check_landed(trailer, parents, tree, old.is_some());
            let c = match checked {
                Ok(c) => c,
                Err(why) => {
                    let s8 = &sha[..sha.len().min(8)];
                    self.say(format!(
                        "ALARM: commit {s8} on {}: {why}. Check it by hand (git show {s8}).",
                        self.branch
                    ));
                    continue;
                }
            };
            let cid = c["cid"].as_str().unwrap_or("").to_string();
            self.landed.insert(cid, sha.to_string());
            if old.is_some() {
                let author = c["author"].as_str().unwrap_or("");
                let agent = c["agent"].as_str().unwrap_or("");
                let msg = c["msg"].as_str().unwrap_or("");
                let secs = wall() - c["time"].as_f64().unwrap_or(0.0);
                let line = format!(
                    "landed {} by {author}{}: {}{}",
                    &sha[..sha.len().min(8)],
                    if agent.is_empty() {
                        String::new()
                    } else {
                        format!("/{agent}")
                    },
                    first_line(msg, 70),
                    if author == self.me {
                        format!("  ({secs:.0} s after submit)")
                    } else {
                        String::new()
                    }
                );
                self.say(line);
            }
        }
        let landed = &self.landed;
        self.pool.retain(|k, _| !landed.contains_key(&k.0));
        Ok(())
    }

    /// Check one landed commit's trailer; its change, or why not.
    fn check_landed(
        &self,
        trailer: &str,
        parents: &str,
        tree: &str,
        live: bool,
    ) -> Result<Value, String> {
        let mut t: Value = serde_json::from_str(trailer)
            .map_err(|_| "it is malformed (JSONDecodeError)".to_string())?;
        let malformed = |k: &str| format!("it is malformed (KeyError: '{k}')");
        let ssig = t
            .as_object_mut()
            .and_then(|m| m.remove("seq_sig"))
            .ok_or_else(|| malformed("seq_sig"))?;
        let c = t.get("c").cloned().ok_or_else(|| malformed("c"))?;
        let seq = t.get("seq").and_then(Value::as_str).unwrap_or("");
        let seq_key = self.member_key(seq).unwrap_or_default();
        if !verify(
            &seq_key,
            ssig.as_str().unwrap_or(""),
            &[json!("commit"), json!(parents), json!(tree), t.clone()],
        ) {
            return Err("the sequencer signature is wrong".into());
        }
        let g = |k: &str| c.get(k).cloned().unwrap_or(Value::Null);
        let author_key = self
            .member_key(g("author").as_str().unwrap_or(""))
            .unwrap_or_default();
        let body = vec![
            json!("change"),
            g("cid"),
            g("v"),
            g("author"),
            g("agent"),
            g("msg"),
            g("who"),
            g("patch_sha"),
            g("after"),
            g("time"),
        ];
        if !verify(&author_key, g("sig").as_str().unwrap_or(""), &body) {
            return Err("the author's signature is wrong".into());
        }
        let cid = g("cid").as_str().unwrap_or("").to_string();
        if self.landed.contains_key(&cid) {
            return Err("the change had already landed".into());
        }
        if let (true, Some(v)) = (live, g("v").as_i64()) {
            if let Some(p) = self.pool.get(&(cid, v)) {
                let fits = p.patch_sha() == g("patch_sha").as_str().unwrap_or("")
                    && self
                        .git
                        .tree(parents)
                        .ok()
                        .and_then(|pt| p.patch_bytes().ok().and_then(|pb| self.git.apply(&pt, &pb)))
                        .as_deref()
                        == Some(tree);
                if !fits {
                    return Err("the commit is not what its author signed".into());
                }
            }
        }
        Ok(c)
    }

    /// Move the local branch to main without touching files (they are
    /// updated by sync).
    pub fn move_branch(&mut self) -> Res<()> {
        if !self.dirty_main {
            return Ok(());
        }
        let main = self.main.clone().unwrap_or_default();
        let head = self.git.rev("HEAD");
        if head.as_deref() != Some(main.as_str()) {
            let cur = self
                .git
                .run_ok(&["symbolic-ref", "--short", "HEAD"], &[0, 1])?
                .1;
            if cur != self.branch {
                return fail(format!(
                    "you switched away from '{}'; switch back and run clan sync run again",
                    self.branch
                ));
            }
            let head = head.unwrap_or_default();
            if self
                .git
                .run_ok(&["merge-base", "--is-ancestor", &head, &main], &[0, 1])?
                .0
                != 0
            {
                self.once(
                    format!("commit|{head}"),
                    "PAUSED: you made a git commit yourself. Undo it but keep the edits with:  git reset --soft HEAD~1\n          then use: clan sync submit -m \"...\"",
                );
                return Ok(());
            }
            self.git.run(&[
                "update-ref",
                &format!("refs/heads/{}", self.branch),
                &main,
                &head,
            ])?;
            self.git.run(&["read-tree", &main])?;
        }
        let seats: Vec<String> = self
            .folders
            .keys()
            .filter(|n| !n.is_empty())
            .cloned()
            .collect();
        for n in seats {
            self.move_seat(&n);
        }
        self.dirty_main = false;
        Ok(())
    }

    /// A seat has a detached HEAD: move it to main, and its index with it, so
    /// git status there looks like the main folder's.
    pub fn move_seat(&mut self, seat: &str) {
        let r = (|| -> Res<()> {
            let fg = self.fgit(seat)?;
            let main = self.main.clone().unwrap_or_default();
            let head = fg.rev("HEAD").unwrap_or_default();
            if head != main {
                if self
                    .git
                    .run_ok(&["merge-base", "--is-ancestor", &head, &main], &[0, 1])?
                    .0
                    != 0
                {
                    if !self.folders[seat].stuck {
                        let path = self.folders[seat].path.clone();
                        self.say(format!(
                            "PAUSED seat {seat}: a git commit was made there by hand. Undo it but keep the edits with:\n          git -C {path} reset --soft HEAD~1   then use: clan sync submit -m \"...\""
                        ));
                    }
                    self.f(seat).stuck = true;
                    return Ok(());
                }
                fg.run(&["update-ref", "--no-deref", "HEAD", &main, &head])?;
                fg.run(&["read-tree", &main])?;
            }
            self.f(seat).stuck = false;
            Ok(())
        })();
        if let Err(e) = r {
            let s = e.to_string();
            self.once(
                format!("seat|{seat}|{}", s.chars().take(80).collect::<String>()),
                format!("seat {seat}: {s}"),
            );
        }
    }

    pub fn take_change(&mut self, v: &Value) {
        let Some(c) = Change::parse_valid(v, &self.s) else {
            return;
        };
        let k = (c.cid.clone(), c.v);
        if self.pool.contains_key(&k)
            || self.landed.contains_key(&c.cid)
            || self.tombs.contains_key(&c.cid)
            || c.author == self.me
        {
            return;
        }
        self.pool.insert(k, c.clone());
        if !self.first.contains_key(&c.cid) {
            let now = self.now();
            self.first.insert(c.cid.clone(), now);
            self.say(format!(
                "{}{} submitted: {}",
                c.author,
                if c.agent.is_empty() {
                    String::new()
                } else {
                    format!("/{}", c.agent)
                },
                first_line(&c.msg, 70)
            ));
        }
    }

    pub fn take_tombs(&mut self, author: &str, tombs: &serde_json::Map<String, Value>) {
        let key = self.member_key(author).unwrap_or_default();
        for (cid, sig) in tombs {
            let sig = sig.as_str().unwrap_or("");
            if cid.split(':').next() == Some(author)
                && !self.tombs.contains_key(cid)
                && verify(&key, sig, &[json!("tomb"), json!(cid)])
            {
                self.tombs.insert(cid.clone(), sig.to_string());
            }
        }
    }

    // ---- lease

    pub fn see_lease(&mut self, rev: Option<String>, l: Option<Value>) {
        let now = self.now();
        self.lease_seen = now;
        if rev == self.lease_rev {
            return;
        }
        if let Some(lv) = &l {
            let leader = lleader(lv).to_string();
            let ok = self.member_key(&leader).map(|k| {
                let mut body = lv.clone();
                if let Some(m) = body.as_object_mut() {
                    m.remove("sig");
                }
                verify(
                    &k,
                    lv.get("sig").and_then(Value::as_str).unwrap_or(""),
                    &[json!("lease"), body],
                )
            });
            if ok != Some(true) {
                self.once(
                    format!("lease|{}", rev.unwrap_or_default()),
                    "ALARM: unsigned lease in git; ignoring it",
                );
                return;
            }
        }
        let old = self.lease.take();
        self.lease = l.clone();
        self.lease_rev = rev;
        self.lease_first = now;
        let changed = match (&old, &l) {
            (Some(o), Some(n)) => lterm(o) != lterm(n),
            _ => true,
        };
        if changed {
            self.last_hb = now;
            self.draft = Draft::default();
            self.next_draft = None;
            if let Some(l) = &l {
                if lleader(l) != self.me {
                    let leader = lleader(l).to_string();
                    self.say(format!("{leader} is landing changes (term {})", lterm(l)));
                    self.hello(&leader);
                }
            }
        }
        if self.role == Role::S && l.as_ref().map(|l| lleader(l) != self.me).unwrap_or(true) {
            self.role = Role::W;
            self.acc.clear();
        }
    }

    fn lease_note(&self, term: i64, released: bool, proof: Value) -> Value {
        let l = json!({"leader": self.me, "nonce": token_hex(4), "released": released, "term": term, "proof": proof});
        let sig = sign(&self.sk, &[json!("lease"), l.clone()]);
        let mut l = l;
        l["sig"] = json!(sig);
        l
    }

    pub fn push_failed(&mut self, e: &str) {
        let normal = [
            "stale info",
            "fetch first",
            "non-fast-forward",
            "failed to update ref",
            "cannot lock ref",
            "atomic",
        ];
        if normal.iter().any(|x| e.contains(x)) && !e.contains("denied") {
            return; // somebody else moved it: normal, look again
        }
        let now = self.now();
        self.pause = now + self.pause_len;
        self.pause_len = (self.pause_len * 2.0).min(60.0);
        self.say(format!(
            "git push failed, trying again in {:.0} s: {}",
            self.pause - now,
            tail(e, 250)
        ));
    }

    /// Take, renew or release the lease: one compare-and-swap push against
    /// the lease the decision was based on. Runs the push on another thread.
    fn set_lease(
        &mut self,
        new_term: i64,
        seen: Option<String>,
        release: bool,
        take: bool,
        wait: bool,
    ) -> bool {
        if self.lease_rev != seen {
            return false;
        }
        let old = self.lease_rev.clone();
        let note = match self
            .git
            .note(&self.lease_note(new_term, release, self.proof()), &[])
        {
            Ok(n) => n,
            Err(e) => {
                self.once(
                    format!("note|{e}"),
                    format!("could not write a lease note: {e}"),
                );
                return false;
            }
        };
        self.spend();
        let (git, tx) = (self.git.clone(), self.ev_tx.clone());
        let sent = self.now();
        let job = move || {
            let err = push(
                &git,
                &[format!("{note}:{R_LEASE}")],
                &[(R_LEASE, old.as_deref())],
            )
            .err()
            .map(|e| e.to_string());
            Ev::LeasePushed {
                note,
                old,
                new_term,
                release,
                take,
                sent,
                err,
            }
        };
        if wait {
            let ev = job();
            self.handle(ev);
        } else {
            std::thread::spawn(move || {
                let _ = tx.send(job());
            });
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn lease_pushed(
        &mut self,
        note: String,
        old: Option<String>,
        new_term: i64,
        release: bool,
        take: bool,
        sent: f64,
        e: Option<String>,
    ) {
        if take {
            self.taking = false;
        } else {
            self.pushing = false;
        }
        if let Some(e) = e {
            self.push_failed(&e);
            self.poll_soon();
            return;
        }
        self.last_git = self.now();
        self.pause_len = 15.0;
        let l = self.git.read_note(&note);
        if self.lease_rev == old
            || self
                .lease
                .as_ref()
                .map(|x| lterm(x) <= new_term)
                .unwrap_or(true)
        {
            self.see_lease(Some(note.clone()), l);
        }
        if release {
            self.role = Role::W;
        } else if self.lease_rev.as_deref() == Some(note.as_str()) {
            self.lease_ok = sent;
            if self.role != Role::S {
                self.role = Role::S;
                self.acc.clear();
                self.rejected.clear();
                self.say(format!("you are landing changes now (term {new_term})"));
                self.hello_all();
            }
            self.poll_soon();
        }
    }

    fn majority(&self) -> usize {
        members(&self.s).len() / 2 + 1
    }

    fn proof(&self) -> Value {
        let key = self.lease_rev.clone().unwrap_or_default();
        Value::Array(
            self.notes
                .get(&key)
                .map(|m| m.iter().map(|(n, s)| json!([n, s])).collect())
                .unwrap_or_default(),
        )
    }

    fn proof_len(&self) -> usize {
        self.notes
            .get(&self.lease_rev.clone().unwrap_or_default())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    /// Should I take the lease? Released, reported unreachable by a majority,
    /// or expired on my own clock.
    pub fn consider_lease(&mut self, now: f64) -> bool {
        if self.taking || now < self.pause || self.main.is_none() {
            return false;
        }
        let Some(l) = self.lease.clone() else {
            return true;
        };
        if lleader(&l) == self.me {
            return true;
        }
        let o = self.order();
        let pos = |n: &str| o.iter().position(|x| x == n).unwrap_or(0) as i64;
        let d = (pos(&self.me) - pos(lleader(&l))).rem_euclid(o.len().max(1) as i64) as f64;
        let (still, silent) = (now - self.lease_first, now - self.last_hb);
        let lr = self.lease_rev.clone().unwrap_or_default();
        let noted = self
            .notes
            .get(&lr)
            .map(|m| m.contains_key(&self.me))
            .unwrap_or(false);
        if silent > SILENT && still > SILENT && now - self.lease_seen < 6.0 && !noted {
            let s = sign(&self.sk, &[json!("unreach"), json!(self.lease_rev)]);
            self.notes
                .entry(lr)
                .or_default()
                .insert(self.me.clone(), s.clone());
            self.cast(json!({"k": "NOTE", "lease": self.lease_rev, "sig": s}));
        }
        let released = l.get("released").and_then(Value::as_bool).unwrap_or(false);
        let go = (released && still > 2.0 * (d - 1.0))
            || still > LEASE + 5.0 * (d - 1.0)
            || (self.proof_len() >= self.majority() && silent > SILENT + 2.0 * (d - 1.0));
        if (go || silent > SILENT) && now - self.lease_seen > 4.0 {
            self.poll_soon();
            return false;
        }
        go
    }

    // ---- sequencer

    fn spend(&mut self) {
        self.token_wait();
        self.tokens = (self.tokens - 1.0).max(-1.0);
    }

    /// Seconds until the push budget allows the next push.
    pub fn token_wait(&mut self) -> f64 {
        let now = self.now();
        let b = self.budget();
        if b == 0.0 {
            return (self.pause - now).max(0.0);
        }
        let rate = b * 2.0 / 3.0 / 60.0;
        self.tokens = (self.tokens + (now - self.tok_t) * rate).min(1.0);
        self.tok_t = now;
        (self.pause - now).max((1.0 - self.tokens) / rate).max(0.0)
    }

    fn redraft(&mut self) -> Res<()> {
        let keep = std::mem::take(&mut self.acc);
        let mut t = self.main_tree()?;
        let mut have = HashSet::new();
        for (c, _) in keep {
            let after_ok = match &c.after {
                None => true,
                Some(a) => {
                    self.landed.contains_key(a) || self.tombs.contains_key(a) || have.contains(a)
                }
            };
            if self.landed.contains_key(&c.cid) || self.tombs.contains_key(&c.cid) || !after_ok {
                continue;
            }
            if let Some(nt) = c.patch_bytes().ok().and_then(|p| self.git.apply(&t, &p)) {
                have.insert(c.cid.clone());
                self.acc.push((c, nt.clone()));
                t = nt;
            }
        }
        self.send_draft(None);
        Ok(())
    }

    fn check(&self, tree: &str) -> Res<Option<String>> {
        let Some(cmd) = &self.a.check else {
            return Ok(None);
        };
        let wt = self.h.path("check");
        let idx = self.h.path("check.index");
        std::fs::create_dir_all(&wt)?;
        let wts = wt.to_string_lossy().to_string();
        self.git.run_o(
            &["read-tree", "--reset", "-u", tree],
            &Opt {
                index: Some(&idx),
                env: &[("GIT_WORK_TREE", &wts)],
                ..Default::default()
            },
        )?;
        let mut c = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", cmd]);
            c
        } else {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", cmd]);
            c
        };
        let child = c
            .current_dir(&wt)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        match rx.recv_timeout(Duration::from_secs(600)) {
            Ok(Ok(o)) if o.status.success() => Ok(None),
            Ok(Ok(o)) => {
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                let t = tail(text.trim(), 500);
                Ok(Some(if t.is_empty() {
                    format!("exit code {}", o.status.code().unwrap_or(-1))
                } else {
                    t
                }))
            }
            Ok(Err(e)) => Ok(Some(e.to_string())),
            Err(_) => Ok(Some("the check took over 10 minutes".into())),
        }
    }

    /// Accept what fits on main plus the draft; tell authors at once about
    /// what does not.
    pub fn draft_step(&mut self) -> Res<()> {
        if self
            .acc
            .iter()
            .any(|(c, _)| self.tombs.contains_key(&c.cid))
            && !self.pushing
        {
            self.redraft()?;
        }
        let (mut changed, mut more) = (false, true);
        while more {
            more = false;
            let mut have: HashSet<String> = self.acc.iter().map(|(c, _)| c.cid.clone()).collect();
            let mut newest: HashMap<String, Change> = HashMap::new();
            for ((cid, v), c) in &self.pool {
                if !have.contains(cid)
                    && !self.landed.contains_key(cid)
                    && !self.tombs.contains_key(cid)
                    && *v >= newest.get(cid).map(|x| x.v).unwrap_or(c.v)
                {
                    newest.insert(cid.clone(), c.clone());
                }
            }
            let mut list: Vec<Change> = newest.into_values().collect();
            list.sort_by(|a, b| {
                let fa = self.first.get(&a.cid).copied().unwrap_or(0.0);
                let fb = self.first.get(&b.cid).copied().unwrap_or(0.0);
                fa.partial_cmp(&fb)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.cid.cmp(&b.cid))
            });
            for c in list {
                let after_ok = match &c.after {
                    None => true,
                    Some(a) => {
                        have.contains(a)
                            || self.landed.contains_key(a)
                            || self.tombs.contains_key(a)
                    }
                };
                if !after_ok {
                    continue;
                }
                let tip = match self.acc.last() {
                    Some((_, t)) => t.clone(),
                    None => self.main_tree()?,
                };
                if self.rejected.get(&(c.cid.clone(), c.v)) == Some(&tip) {
                    continue;
                }
                let t = c.patch_bytes().ok().and_then(|p| self.git.apply(&tip, &p));
                let fail_ = match &t {
                    Some(t) if *t != tip => self.check(t)?,
                    _ => None,
                };
                if let (Some(t), None) = (&t, &fail_) {
                    if *t != tip {
                        have.insert(c.cid.clone());
                        self.acc.push((c, t.clone()));
                        changed = true;
                        more = true;
                        continue;
                    }
                }
                self.rejected.insert((c.cid.clone(), c.v), tip);
                if changed {
                    self.send_draft(None);
                    changed = false;
                }
                let m = json!({"k": "REJECT", "cid": c.cid, "v": c.v, "check": fail_});
                if c.author == self.me {
                    self.on_reject(&m)?;
                } else {
                    self.tell(&c.author, m);
                }
            }
        }
        if changed {
            self.send_draft(None);
        }
        Ok(())
    }

    fn send_draft(&mut self, to: Option<&str>) {
        let items: Vec<Value> = self.acc.iter().map(|(c, _)| json!([c.cid, c.v])).collect();
        let m = json!({
            "k": "DRAFT",
            "term": self.lease.as_ref().map(lterm).unwrap_or(0),
            "base": self.main,
            "items": items,
            "want": self.acc.last().map(|x| x.1.clone()),
        });
        match to {
            Some(n) => self.tell(n, m),
            None => self.cast(m),
        }
    }

    /// Commit the accepted changes on main and push them with the lease.
    fn land(&mut self, wait: bool) -> Res<()> {
        let batch = self.acc.clone();
        let mut parent = self.main.clone().unwrap_or_default();
        let l_old = self.lease_rev.clone();
        let term = self.lease.as_ref().map(lterm).unwrap_or(0);
        let me_who: Vec<String> = ["name", "email"]
            .iter()
            .map(|k| {
                let v = self.git.config(&format!("user.{k}"));
                if v.is_empty() {
                    self.me.clone()
                } else {
                    v
                }
            })
            .collect();
        for (c, tree) in &batch {
            let meta = json!({
                "cid": c.cid, "v": c.v, "author": c.author, "agent": c.agent, "msg": c.msg, "who": c.who,
                "after": c.after, "time": c.time, "sig": c.sig, "patch_sha": c.patch_sha(),
            });
            let mut t = json!({"c": meta, "seq": self.me, "term": term});
            let ssig = sign(
                &self.sk,
                &[json!("commit"), json!(parent), json!(tree), t.clone()],
            );
            t["seq_sig"] = json!(ssig);
            let date = format!("{} +0000", c.time);
            let env = [
                ("GIT_AUTHOR_NAME", c.who[0].as_str()),
                ("GIT_AUTHOR_EMAIL", c.who[1].as_str()),
                ("GIT_AUTHOR_DATE", date.as_str()),
                ("GIT_COMMITTER_NAME", me_who[0].as_str()),
                ("GIT_COMMITTER_EMAIL", me_who[1].as_str()),
            ];
            let m = c.msg.trim();
            let msg = format!(
                "{}\n\nClan-Sync: {}\n",
                if m.is_empty() { "change" } else { m },
                pyjson::dumps(&t)
            );
            parent = self.git.commit(tree, &msg, &[&parent], Some(&env))?;
        }
        let note = self
            .git
            .note(&self.lease_note(term, false, json!([])), &[])?;
        let old = self.main.clone().unwrap_or_default();
        self.spend();
        let (git, tx, branch) = (self.git.clone(), self.ev_tx.clone(), self.branch.clone());
        let sent = self.now();
        let job = move || {
            let rf = format!("refs/heads/{branch}");
            let err = push(
                &git,
                &[format!("{parent}:{rf}"), format!("{note}:{R_LEASE}")],
                &[
                    (rf.as_str(), Some(old.as_str())),
                    (R_LEASE, l_old.as_deref()),
                ],
            )
            .err()
            .map(|e| e.to_string());
            Ev::Landed {
                parent,
                note,
                old,
                l_old,
                sent,
                err,
            }
        };
        if wait {
            let ev = job();
            self.handle(ev);
        } else {
            std::thread::spawn(move || {
                let _ = tx.send(job());
            });
        }
        Ok(())
    }

    fn landed_pushed(
        &mut self,
        parent: String,
        note: String,
        old: String,
        l_old: Option<String>,
        sent: f64,
        e: Option<String>,
    ) -> Res<()> {
        self.pushing = false;
        if let Some(e) = e {
            self.push_failed(&e);
            self.poll_soon();
            return Ok(());
        }
        self.last_git = self.now();
        self.pause_len = 15.0;
        self.lease_ok = sent;
        if self.lease_rev == l_old {
            let l = self.git.read_note(&note);
            self.see_lease(Some(note), l);
        }
        if self.main.as_deref() == Some(old.as_str()) {
            self.git
                .run(&["update-ref", &format!("{LOCAL}main"), &parent])?;
            self.audit(Some(&old), &parent)?;
            self.main = Some(parent.clone());
            self.dirty_main = true;
            self.redraft()?;
        }
        self.cast(json!({"k": "HEAD", "main": parent}));
        Ok(())
    }

    // ---- messages

    fn tell(&self, name: &str, m: Value) {
        if let Some(l) = self.links.get(name) {
            let _ = l.tx.try_send(m);
        }
    }

    fn cast(&self, m: Value) {
        for n in self.links.keys() {
            self.tell(n, m.clone());
        }
    }

    fn hello(&self, name: &str) {
        let have: Vec<Value> = self.pool.keys().map(|(c, v)| json!([c, v])).collect();
        let skip = self.tombs.len().saturating_sub(500);
        let tombs: Vec<&String> = self.tombs.keys().skip(skip).collect();
        self.tell(
            name,
            json!({"k": "HELLO", "main": self.main, "term": self.lease.as_ref().map(lterm).unwrap_or(0), "have": have, "tombs": tombs}),
        );
    }

    fn hello_all(&self) {
        for n in self.links.keys() {
            self.hello(n);
        }
    }

    fn on_reject(&mut self, m: &Value) -> Res<()> {
        let (cid, v) = (
            m["cid"].as_str().unwrap_or(""),
            m["v"].as_i64().unwrap_or(-1),
        );
        let names: Vec<String> = self.folders.keys().cloned().collect();
        for n in names {
            let pos = self.folders[&n]
                .pending
                .iter()
                .position(|c| c.cid == cid && c.v == v);
            if let Some(i) = pos {
                let check = m
                    .get("check")
                    .filter(|c| !c.is_null() && c.as_str() != Some(""));
                if let Some(chk) = check {
                    let text: String = chk
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| chk.to_string())
                        .chars()
                        .take(500)
                        .collect();
                    self.drop_changes(&n, i, &format!("the check failed:\n{text}\n"))?;
                } else {
                    let bump: HashSet<String> = [cid.to_string()].into();
                    self.sync(&bump)?;
                }
                return Ok(());
            }
        }
        Ok(())
    }

    fn on_msg(&mut self, src: &str, m: &Value) -> Result<(), String> {
        let key = |k: &str| format!("KeyError: '{k}'");
        let k = m.get("k").and_then(Value::as_str).unwrap_or("");
        let now = self.now();
        let lead = self.lease.as_ref().map(|l| lleader(l).to_string());
        let lterm_ = self.lease.as_ref().map(lterm);
        let mterm = || {
            m.get("term")
                .and_then(Value::as_i64)
                .ok_or_else(|| key("term"))
        };
        match k {
            "SUBMIT" => {
                let c = m.get("c").ok_or_else(|| key("c"))?;
                self.take_change(c);
            }
            "TOMB" => {
                let t = m
                    .get("tombs")
                    .and_then(Value::as_object)
                    .ok_or_else(|| key("tombs"))?
                    .clone();
                self.take_tombs(src, &t);
            }
            "HB" => {
                let t = mterm()?;
                if lead.as_deref() == Some(src) && Some(t) == lterm_ {
                    self.last_hb = now;
                } else if lterm_.map(|x| t > x).unwrap_or(true) {
                    self.poll_soon();
                }
            }
            "HEAD" => {
                if m.get("main").and_then(Value::as_str) != self.main.as_deref() {
                    self.poll_soon();
                }
            }
            "NOTE" => {
                let lease = m.get("lease").ok_or_else(|| key("lease"))?;
                let sig = m
                    .get("sig")
                    .and_then(Value::as_str)
                    .ok_or_else(|| key("sig"))?;
                let k = self.member_key(src).ok_or_else(|| key(src))?;
                if verify(&k, sig, &[json!("unreach"), lease.clone()]) {
                    let lk = lease.as_str().unwrap_or("").to_string();
                    self.notes
                        .entry(lk)
                        .or_default()
                        .insert(src.to_string(), sig.to_string());
                }
            }
            "DRAFT" => {
                let t = mterm()?;
                if lead.as_deref() == Some(src) && Some(t) == lterm_ {
                    let items = m
                        .get("items")
                        .and_then(Value::as_array)
                        .ok_or_else(|| key("items"))?;
                    let items: Vec<(String, i64)> = items
                        .iter()
                        .map(|x| {
                            (
                                x[0].as_str().unwrap_or("").to_string(),
                                x[1].as_i64().unwrap_or(0),
                            )
                        })
                        .collect();
                    let base = m.get("base").and_then(Value::as_str).map(String::from);
                    let mut d = Draft {
                        base: base.clone(),
                        items,
                        tree: None,
                        at: now,
                        want: m.get("want").and_then(Value::as_str).map(String::from),
                    };
                    if base == self.main {
                        if self.draft.base == base && !self.draft.items.is_empty() {
                            d.at = self.draft.at;
                        }
                        self.draft = d;
                    } else {
                        // keep the current view until that main is here
                        self.next_draft = Some(d);
                        self.poll_soon();
                    }
                }
            }
            "REJECT" => {
                if lead.as_deref() == Some(src) {
                    self.on_reject(m).map_err(|e| e.to_string())?;
                }
            }
            "HELLO" => {
                let have: HashSet<(String, i64)> = m
                    .get("have")
                    .and_then(Value::as_array)
                    .ok_or_else(|| key("have"))?
                    .iter()
                    .map(|x| {
                        (
                            x[0].as_str().unwrap_or("").to_string(),
                            x[1].as_i64().unwrap_or(0),
                        )
                    })
                    .collect();
                let send: Vec<Value> = self
                    .pool
                    .iter()
                    .filter(|(k, c)| !have.contains(k) && !self.tombs.contains_key(&c.cid))
                    .map(|(_, c)| json!({"k": "SUBMIT", "c": c.wire_json()}))
                    .collect();
                for x in send {
                    self.tell(src, x);
                }
                let theirs: HashSet<&str> = m
                    .get("tombs")
                    .and_then(Value::as_array)
                    .ok_or_else(|| key("tombs"))?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                let mine: serde_json::Map<String, Value> = self
                    .tombs
                    .iter()
                    .filter(|(c, _)| {
                        c.split(':').next() == Some(self.me.as_str())
                            && !theirs.contains(c.as_str())
                    })
                    .map(|(c, s)| (c.clone(), json!(s)))
                    .collect();
                if !mine.is_empty() {
                    self.tell(src, json!({"k": "TOMB", "tombs": mine}));
                }
                let their_term = mterm()?;
                if m.get("main").and_then(Value::as_str) != self.main.as_deref()
                    || their_term > lterm_.unwrap_or(0)
                {
                    self.poll_soon();
                }
                if self.role == Role::S {
                    self.send_draft(Some(src));
                }
            }
            _ => {}
        }
        Ok(())
    }

    // ---- the loop

    fn poll_soon(&mut self) {
        self.again = true;
    }

    fn start_fetch(&mut self) {
        self.fetching = true;
        self.again = false;
        let (git, tx, branch) = (self.git.clone(), self.ev_tx.clone(), self.branch.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Ev::Fetched(
                fetch(&git, &branch).err().map(|e| e.to_string()),
            ));
        });
    }

    fn fetched(&mut self, e: Option<String>) -> Res<()> {
        self.fetching = false;
        match e {
            Some(e) => {
                let k: String = tail(&e, 80);
                self.once(
                    format!("fetch|{k}"),
                    format!("cannot reach git: {}", tail(&e, 200)),
                );
            }
            None => {
                self.last_git = self.now();
                self.pause_len = 15.0;
                self.warned.retain(|w| !w.starts_with("fetch|"));
                self.ingest()?;
            }
        }
        Ok(())
    }

    /// Backstop: put my open changes in git when the peer path is not doing the job.
    fn publish(&mut self, now: f64) -> Res<()> {
        if self.publishing {
            return Ok(());
        }
        let near = self
            .lease
            .as_ref()
            .map(|l| self.links.contains_key(lleader(l)))
            .unwrap_or(false);
        let acc = if self.main.is_some() {
            self.view()?.1
        } else {
            HashSet::new()
        };
        let pending = self.all_pending();
        let due = pending.iter().any(|c| {
            !acc.contains(&c.cid)
                && now - self.seen_at.get(&c.cid).copied().unwrap_or(0.0)
                    > if near { 30.0 } else { 10.0 }
        });
        let prefix = format!("{}:", self.me);
        let mut mine: Vec<&String> = self
            .tombs
            .keys()
            .filter(|t| t.starts_with(&prefix))
            .collect();
        mine.sort();
        let state = pyjson::h(&[
            Value::Array(pending.iter().map(|c| json!([c.cid, c.v])).collect()),
            json!(mine),
        ]);
        if !due || Some(&state) == self.published.as_ref() {
            return Ok(());
        }
        let tombs: serde_json::Map<String, Value> = self
            .tombs
            .iter()
            .filter(|(k, _)| k.starts_with(&prefix))
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        let body = serde_json::to_vec(
            &json!({"changes": pending.iter().map(Change::wire_json).collect::<Vec<_>>(), "tombs": tombs}),
        )?;
        let blob = self.git.run_o(
            &["hash-object", "-w", "--stdin"],
            &Opt {
                inp: Some(&body),
                ..Default::default()
            },
        )?;
        let tree = self.git.run_o(
            &["mktree"],
            &Opt {
                inp: Some(format!("100644 blob {blob}\tbox.json\n").as_bytes()),
                ..Default::default()
            },
        )?;
        let c = self.git.commit(&tree, "outbox", &[], None)?;
        let b = self.budget();
        self.box_at = now + if b != 0.0 { 60.0 / (b / 3.0) } else { 2.0 };
        self.publishing = true;
        let (git, tx, me) = (self.git.clone(), self.ev_tx.clone(), self.me.clone());
        std::thread::spawn(move || {
            let err = git
                .run(&["push", "-q", "origin", &format!("+{c}:{R_BOX}{me}")])
                .err()
                .map(|e| e.to_string());
            let _ = tx.send(Ev::Published { state, err });
        });
        Ok(())
    }

    /// Everything that touches local git state, once per wake-up.
    pub fn local_step(&mut self, now: f64) -> Res<()> {
        if self.main.is_none() {
            return Ok(());
        }
        self.move_branch()?;
        if self.dirty_main {
            return Ok(()); // paused: a hand-made commit is in the way
        }
        let mut names: Vec<String> = std::fs::read_dir(self.h.path("inbox"))?
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().to_string()))
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let p = self.h.path(&format!("inbox/{n}"));
            let req = self.h.load(&format!("inbox/{n}"));
            let _ = std::fs::remove_file(&p);
            let out = match req
                .ok_or_else(|| err("bad request"))
                .and_then(|r| self.request(&r))
            {
                Ok(s) => json!({ "ok": s }),
                Err(e) => json!({ "err": e.to_string() }),
            };
            self.h
                .save(&format!("inbox/{}.out", &n[..n.len() - 5]), &out)?;
        }
        if self.role == Role::S {
            self.draft_step()?;
        }
        self.sync(&HashSet::new())?;
        if let Some(a) = self.a.auto.filter(|a| *a > 0.0) {
            let names: Vec<String> = self.folders.keys().cloned().collect();
            for n in names {
                let f = &self.folders[&n];
                if f.blocked.is_some() || f.stuck {
                    continue;
                }
                if let Err(e) = self.auto(&n, now, a) {
                    let what = if n.is_empty() {
                        String::new()
                    } else {
                        format!(" from seat {n}")
                    };
                    self.once(format!("auto|{n}|{e}"), format!("not submitted{what}: {e}"));
                }
            }
        }
        if self.role == Role::S {
            self.draft_step()?;
        }
        Ok(())
    }

    fn auto(&mut self, seat: &str, now: f64, quiet_for: f64) -> Res<()> {
        let (tree, _) = self.fgit(seat)?.snapshot()?;
        let f = self.f(seat);
        if Some(&tree) == f.synced.as_ref() {
            f.quiet = (None, 0.0);
        } else if f.quiet.0.as_ref() != Some(&tree) {
            f.quiet = (Some(tree), now);
        } else if now - f.quiet.1 >= quiet_for {
            let synced = f.synced.clone().unwrap_or_default();
            f.quiet = (None, 0.0);
            let files = self.fgit(seat)?.files(&synced, &tree)?;
            let shown: Vec<&str> = files.iter().take(4).map(String::as_str).collect();
            let msg = format!(
                "edit {}{}",
                shown.join(", "),
                if files.len() > 4 { " ..." } else { "" }
            );
            let agent = if seat.is_empty() { "auto" } else { seat };
            self.submit(seat, &msg, agent, false)?;
        }
        Ok(())
    }

    /// One command from the CLI (submit, resolve, seat ...), run in the folder it names.
    pub fn request(&mut self, req: &Value) -> Res<String> {
        let s = |k: &str| req.get(k).and_then(Value::as_str).map(String::from);
        let cmd = s("cmd").ok_or_else(|| err("'cmd'"))?;
        if cmd == "seat_add" {
            return self.seat_add(&s("name").unwrap_or_default(), s("path").as_deref());
        }
        if cmd == "seat_remove" {
            return self.seat_remove(
                &s("name").unwrap_or_default(),
                req.get("force").and_then(Value::as_bool).unwrap_or(false),
            );
        }
        let seat = self.folder_of(s("top").as_deref())?;
        if self.folders[&seat].stuck {
            return fail(format!(
                "seat {seat} has a hand-made git commit; see the clan sync run window"
            ));
        }
        if cmd == "submit" {
            let (cid, files) = self.submit(
                &seat,
                &s("msg").ok_or_else(|| err("'msg'"))?,
                &s("agent").unwrap_or_default(),
                req.get("force").and_then(Value::as_bool).unwrap_or(false),
            )?;
            let shown: Vec<&str> = files.iter().take(8).map(String::as_str).collect();
            return Ok(format!(
                "submitted {cid} ({}{})",
                shown.join(", "),
                if files.len() > 8 { " ..." } else { "" }
            ));
        }
        self.resolve(&seat)
    }

    // ---- seats: more folders for the same member, one per local agent

    pub fn seat_add(&mut self, name: &str, path: Option<&str>) -> Res<String> {
        let top = self.git.top.to_string_lossy().to_string();
        let taken: Vec<(String, String)> = self
            .folders
            .values()
            .map(|f| (f.seat.clone(), f.path.clone()))
            .collect();
        let path = seat_path(&top, name, path, &taken)?;
        if let Some(parent) = Path::new(&path).parent() {
            std::fs::create_dir_all(parent)?;
        }
        let main = self
            .main
            .clone()
            .ok_or_else(|| err("main is not known yet"))?;
        self.git
            .run(&["worktree", "add", "-q", "--detach", &path, &main])?;
        let t = self.git.tree(&main)?;
        self.folders.insert(
            name.to_string(),
            Folder::new(name, &path, vec![], Some(t), None),
        );
        self.save()?;
        self.say(format!("seat {name} added at {path}"));
        self.sync_folder(name, &HashSet::new())?; // bring it up to the view, accepted changes included
        Ok(format!("seat {name} is ready: {path}\nWork in that folder; clan sync submit there sends changes as {}/{name}.", self.me))
    }

    pub fn seat_remove(&mut self, name: &str, force: bool) -> Res<String> {
        if name.is_empty() || !self.folders.contains_key(name) {
            return fail(if name.is_empty() {
                "the main folder is not a seat".to_string()
            } else {
                format!("no seat called {name:?}")
            });
        }
        let mut why = vec![];
        let n = self.folders[name].pending.len();
        if n > 0 {
            why.push(format!(
                "{n} open change{} not landed yet",
                if n > 1 { "s" } else { "" }
            ));
        }
        if self.folders[name].blocked.is_some() {
            why.push("it is paused on a conflict".to_string());
        }
        if Path::new(&self.folders[name].path).is_dir() {
            if let Ok(g) = self.fgit(name) {
                if let Ok((tree, _)) = g.snapshot() {
                    if let Some(s) = self.folders[name].synced.clone() {
                        if g.files(&s, &tree).map(|f| !f.is_empty()).unwrap_or(false) {
                            why.push("it has unsubmitted edits".to_string());
                        }
                    }
                }
            }
        }
        if !why.is_empty() && !force {
            return fail(format!(
                "seat {name}: {}. Wait for it to land, or use --force to throw that work away",
                why.join("; ")
            ));
        }
        let cids: Vec<String> = self.folders[name]
            .pending
            .iter()
            .map(|c| c.cid.clone())
            .collect();
        if !cids.is_empty() {
            self.bury(cids); // withdraw them; one already being landed may still land
        }
        let f = self.folders.shift_remove(name).expect("checked");
        self.save()?;
        let (code, _) = self
            .git
            .run_ok(&["worktree", "remove", "--force", &f.path], &[0, 1, 128])?;
        if code != 0 {
            self.git.run(&["worktree", "prune"])?;
        }
        let _ = std::fs::remove_file(self.h.path(&format!("seat-{name}.index")));
        self.say(format!("seat {name} removed"));
        Ok(format!("seat {name} removed ({})", f.path))
    }

    pub fn write_status(&mut self, now: f64) -> Res<()> {
        let mut peers = serde_json::Map::new();
        for n in self.order() {
            if n == self.me {
                continue;
            }
            let s = match self.links.get(&n) {
                Some(l) => super::net::route(&l.conn),
                None => "not connected".to_string(),
            };
            peers.insert(n, json!(s));
        }
        let open = |f: &Folder| -> Vec<Value> {
            f.pending
                .iter()
                .map(|c| json!([c.cid, c.v, c.msg]))
                .collect()
        };
        let seats: serde_json::Map<String, Value> = self
            .folders
            .iter()
            .filter(|(n, _)| !n.is_empty())
            .map(|(n, f)| (n.clone(), json!({"path": f.path, "pending": open(f), "blocked": f.blocked, "stuck": f.stuck})))
            .collect();
        let draft = if self.role == Role::S {
            self.acc.len()
        } else if self.draft.base == self.main {
            self.draft.items.len()
        } else {
            0
        };
        let m = &self.folders[""];
        self.h.save(
            "status.json",
            &json!({
                "at": wall(), "pid": std::process::id(), "me": self.me, "branch": self.branch, "peers": peers,
                "main": self.main, "leader": self.lease.as_ref().map(|l| lleader(l).to_string()),
                "role": if self.role == Role::S { "S" } else { "W" }, "draft": draft,
                "pending": open(m), "blocked": m.blocked, "seats": seats,
                "git_age": if self.last_git > 0.0 { json!((now - self.last_git).round() as i64) } else { Value::Null },
            }),
        )?;
        for (n, s) in peers {
            let s = s.as_str().unwrap_or("").to_string();
            let kind = s.split(',').next().unwrap_or("").to_string();
            if (s.starts_with("direct") || s.starts_with("relayed"))
                && self.route_seen.get(&n) != Some(&kind)
            {
                self.route_seen.insert(n.clone(), kind);
                self.say(format!("{n}: {s}"));
            }
        }
        Ok(())
    }

    /// Handle one event from the network or a background git run.
    fn handle(&mut self, ev: Ev) {
        let r: Res<()> = match ev {
            Ev::Msg { name, m } => {
                if let Err(e) = self.on_msg(&name, &m) {
                    let kind = e.split(':').next().unwrap_or("Error").to_string();
                    self.once(
                        format!("msg|{name}|{kind}"),
                        format!(
                            "ignored a bad message from {name} ({}: {})",
                            kind,
                            e.chars().take(120).collect::<String>()
                        ),
                    );
                }
                Ok(())
            }
            Ev::LinkUp { name, id, tx, conn } => {
                self.links.insert(name.clone(), Link { id, tx, conn });
                self.say(format!("connected to {name}"));
                self.hello(&name);
                Ok(())
            }
            Ev::LinkDown { name, id } => {
                if self.links.get(&name).map(|l| l.id) == Some(id) {
                    self.links.remove(&name);
                    if !self.stop {
                        self.say(format!(
                            "lost the connection to {name}; working through git until it is back"
                        ));
                    }
                }
                Ok(())
            }
            Ev::PollSoon => {
                self.poll_soon();
                Ok(())
            }
            Ev::Stop => {
                self.stop = true;
                Ok(())
            }
            Ev::Fetched(e) => self.fetched(e),
            Ev::LeasePushed {
                note,
                old,
                new_term,
                release,
                take,
                sent,
                err,
            } => {
                self.lease_pushed(note, old, new_term, release, take, sent, err);
                Ok(())
            }
            Ev::Landed {
                parent,
                note,
                old,
                l_old,
                sent,
                err,
            } => self.landed_pushed(parent, note, old, l_old, sent, err),
            Ev::Published { state, err } => {
                self.publishing = false;
                match err {
                    Some(e) => self.push_failed(&e),
                    None => {
                        self.last_git = self.now();
                        self.pause_len = 15.0;
                        self.published = Some(state);
                        self.say("sent your open changes through git");
                    }
                }
                Ok(())
            }
        };
        if let Err(e) = r {
            self.once(format!("event|{e}"), format!("error: {e}"));
        }
    }

    fn inbox_waiting(&self) -> bool {
        std::fs::read_dir(self.h.path("inbox"))
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .any(|e| e.file_name().to_string_lossy().ends_with(".json"))
            })
            .unwrap_or(false)
    }

    /// Wait for an event, the inbox, or the timeout; handle what came.
    fn wait(&mut self, secs: f64) {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match self
                .ev_rx
                .recv_timeout(left.min(Duration::from_millis(100)))
            {
                Ok(ev) => {
                    self.handle(ev);
                    while let Ok(ev) = self.ev_rx.try_recv() {
                        self.handle(ev);
                    }
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.inbox_waiting() {
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn start_net(&mut self) -> Res<()> {
        let rt = super::net::runtime()?;
        let tx = self.ev_tx.clone();
        rt.spawn(async move {
            #[cfg(unix)]
            {
                let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending::<()>().await } } => {}
                }
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
            let _ = tx.send(Ev::Stop);
        });
        if !self.a.git_only {
            let ep = rt.block_on(super::net::bind(&self.sk, super::ALPN))?;
            let sh = Arc::new(super::net::Shared {
                me: self.me.clone(),
                members: std::sync::RwLock::new(members(&self.s)),
                linked: std::sync::Mutex::new(HashMap::new()),
                stop: std::sync::atomic::AtomicBool::new(false),
                next_id: std::sync::atomic::AtomicU64::new(0),
                ev: self.ev_tx.clone(),
            });
            rt.spawn(super::net::accept_loop(ep.clone(), sh.clone()));
            self.ep = Some(ep);
            self.shared = Some(sh);
        }
        self.rt = Some(rt);
        Ok(())
    }

    pub fn run(mut self) -> Res<()> {
        preflight(&self.git)?;
        let order = self.order().join(", ");
        self.say(format!(
            "session of {order}; you are {}; branch {}",
            self.me, self.branch
        ));
        self.start_net()?;
        let r = self.main_loop();
        self.shutdown();
        r
    }

    fn main_loop(&mut self) -> Res<()> {
        let mut dialing: HashSet<String> = HashSet::new();
        let (mut last_poll, mut last_hb, mut last_status) = (0.0f64, 0.0f64, 0.0f64);
        let mut last_tick = self.now();
        let mut last_hello = self.now();
        while !self.stop {
            let now = self.now();
            let gap = now - last_tick;
            last_tick = now;
            let w = wall();
            let wall_gap = w - self.wall_last.unwrap_or(w);
            self.wall_last = Some(w);
            if gap.max(wall_gap) > 20.0 && self.a.check.is_none() {
                self.say(format!(
                    "woke up after {:.0} s; checking git first",
                    gap.max(wall_gap)
                ));
                self.role = Role::W;
                self.acc.clear();
                self.lease_rev = None;
                self.lease_seen = 0.0;
                self.lease_first = now;
                if let (Some(rt), Some(ep)) = (&self.rt, &self.ep) {
                    let ep = ep.clone();
                    rt.spawn(async move { ep.network_change().await });
                }
                self.again = true;
                self.last_git = 0.0;
            }
            if let (Some(rt), Some(ep), Some(sh)) = (&self.rt, &self.ep, &self.shared) {
                let mine = pub_hex(&self.sk);
                for (n, k) in members(&self.s) {
                    // the lower key dials
                    if n != self.me && !dialing.contains(&n) && mine < k {
                        dialing.insert(n.clone());
                        rt.spawn(super::net::dial_loop(ep.clone(), sh.clone(), n));
                    }
                }
            }
            let near = self.role == Role::S
                || self
                    .lease
                    .as_ref()
                    .map(|l| self.links.contains_key(lleader(l)))
                    .unwrap_or(false);
            if !self.fetching && (self.again || now - last_poll > if near { 10.0 } else { 5.0 }) {
                last_poll = now;
                self.start_fetch();
            }
            self.local_step(now)?;
            if self.role == Role::S {
                let term = self.lease.as_ref().map(lterm).unwrap_or(0);
                if now - last_hb > HB && now - self.last_git < 25.0 {
                    last_hb = now;
                    self.cast(json!({"k": "HB", "term": term}));
                }
                if now - self.lease_ok > LEASE {
                    self.say("could not reach git for too long; no longer landing changes");
                    self.role = Role::W;
                    self.acc.clear();
                } else if !self.pushing {
                    let tw = self.token_wait();
                    if (!self.acc.is_empty() && tw <= 0.0)
                        || (now - self.lease_ok > RENEW && now > self.pause)
                    {
                        self.pushing = true;
                        let land = !self.acc.is_empty() && self.token_wait() <= 0.0;
                        if land {
                            if let Err(e) = self.land(false) {
                                self.pushing = false;
                                self.once(format!("land|{e}"), format!("could not land: {e}"));
                            }
                        } else {
                            let seen = self.lease_rev.clone();
                            if !self.set_lease(term, seen, false, false, false) {
                                self.pushing = false;
                            }
                        }
                    }
                }
            } else if self.last_git > 0.0 {
                if self.lease_seen > 0.0 && self.consider_lease(now) {
                    self.taking = true;
                    let take_over = self
                        .lease
                        .as_ref()
                        .map(|l| lleader(l) != self.me)
                        .unwrap_or(true);
                    let term = self.lease.as_ref().map(lterm).unwrap_or(0) + i64::from(take_over);
                    let seen = self.lease_rev.clone();
                    if !self.set_lease(term, seen, false, true, false) {
                        self.taking = false;
                    }
                } else if !self.all_pending().is_empty() && now > self.box_at.max(self.pause) {
                    self.publish(now)?;
                }
            }
            if now - last_hello > 30.0 {
                if let Some(l) = self.lease.clone() {
                    if lleader(&l) != self.me {
                        last_hello = now;
                        self.hello(lleader(&l));
                    }
                }
            }
            if now - last_status > 1.0 {
                last_status = now;
                self.write_status(now)?;
            }
            let t = if self.again && !self.fetching {
                0.05
            } else {
                1.0
            };
            self.wait(t);
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        self.stop = true;
        if let Some(sh) = &self.shared {
            sh.stop.store(true, Ordering::Relaxed);
        }
        if self.role == Role::S && self.lease.is_some() {
            self.say("handing over ...");
            let end = Instant::now() + Duration::from_secs(10);
            while self.pushing && Instant::now() < end {
                if let Ok(ev) = self.ev_rx.recv_timeout(Duration::from_millis(100)) {
                    self.handle(ev);
                }
            }
            if !self.acc.is_empty() && self.now() > self.pause && !self.pushing {
                self.pushing = true;
                if self.land(true).is_err() {
                    self.pushing = false;
                }
            }
            let term = self.lease.as_ref().map(lterm).unwrap_or(0);
            let seen = self.lease_rev.clone();
            self.set_lease(term, seen, true, false, true);
            self.cast(json!({"k": "HEAD", "main": "released"}));
            std::thread::sleep(Duration::from_millis(500));
        }
        if let (Some(rt), Some(ep)) = (self.rt.take(), self.ep.take()) {
            rt.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_secs(3), ep.close()).await;
            });
            rt.shutdown_timeout(Duration::from_secs(1));
        }
        let _ = self.save();
        let _ = self.h.save("status.json", &json!({"at": 0}));
        let left = self.all_pending().len();
        let msg = if left > 0 {
            format!("stopped. {left} of your changes are not on {} yet; they will be sent when you run again.", self.branch)
        } else {
            "stopped.".to_string()
        };
        self.say(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::signed_session;

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn lines(edits: &[(usize, &str)]) -> String {
        (0..20)
            .map(|i| {
                edits
                    .iter()
                    .find(|e| e.0 == i)
                    .map(|e| e.1.to_string())
                    .unwrap_or(format!("line {i}"))
                    + "\n"
            })
            .collect()
    }

    struct Fix {
        _tmp: tempfile::TempDir,
        clone: PathBuf,
        other: PathBuf,
        d: Daemon,
    }

    /// A bare remote, my clone with a session of members `me` and `bo`
    /// (and `cy` if `three`), and another clone to make commits on main.
    fn fixture(three: bool) -> Fix {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        git(root, &["clone", "-q", "remote.git", "me"]);
        let clone = root.join("me");
        for (k, v) in [("user.name", "Me"), ("user.email", "me@x")] {
            git(&clone, &["config", k, v]);
        }
        git(&clone, &["checkout", "-q", "-B", "main"]);
        std::fs::write(clone.join("app.txt"), lines(&[])).unwrap();
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "-qm", "start"]);
        git(&clone, &["push", "-q", "origin", "main"]);
        git(root, &["clone", "-q", "remote.git", "other"]);
        let other = root.join("other");
        for (k, v) in [("user.name", "Bo"), ("user.email", "bo@x")] {
            git(&other, &["config", k, v]);
        }
        let h = Home::new(&clone).unwrap();
        let sk = SecretKey::from_bytes(&[5u8; 32]);
        h.save("key.json", &json!({"secret": hex::encode(sk.to_bytes())}))
            .unwrap();
        let mut m = serde_json::Map::new();
        m.insert("me".into(), json!(pub_hex(&sk)));
        m.insert(
            "bo".into(),
            json!(pub_hex(&SecretKey::from_bytes(&[6u8; 32]))),
        );
        let mut order = vec!["me", "bo"];
        if three {
            m.insert(
                "cy".into(),
                json!(pub_hex(&SecretKey::from_bytes(&[7u8; 32]))),
            );
            order.push("cy");
        }
        let s = signed_session(
            &sk,
            &json!({"n": 2, "id": "t", "branch": "main", "budget": 0, "members": m, "order": order}),
        );
        h.save("session.json", &json!({"me": "me", "rev": "0", "s": s}))
            .unwrap();
        let mut d = Daemon::new(
            h,
            RunArgs {
                auto: None,
                check: None,
                git_only: true,
            },
        )
        .unwrap();
        d.main = Some(git(&clone, &["rev-parse", "HEAD"]));
        Fix {
            _tmp: tmp,
            clone,
            other,
            d,
        }
    }

    fn lease(leader: &str, released: bool) -> Option<Value> {
        Some(json!({"leader": leader, "term": 3, "released": released, "nonce": "n", "proof": []}))
    }

    #[test]
    fn lease_rules() {
        let mut f = fixture(true);
        let d = &mut f.d;
        let now = d.now();
        // nobody holds it, or I do: take (renew) it
        assert!(d.consider_lease(now));
        d.lease = lease("me", false);
        assert!(d.consider_lease(now));
        // bo holds it and is alive: leave it
        d.lease = lease("bo", false);
        d.lease_rev = Some("r1".into());
        d.lease_first = now - 5.0;
        d.last_hb = now;
        d.lease_seen = now;
        assert!(!d.consider_lease(now));
        // released: cy (two after bo in the order) waits 2 s more than the next one would
        d.lease = lease("bo", true);
        d.order_override(&["bo", "me", "cy"]);
        d.lease_first = now - 0.5;
        assert!(
            d.consider_lease(now),
            "next in order takes a released lease at once"
        );
        d.order_override(&["bo", "cy", "me"]);
        assert!(!d.consider_lease(now), "second in order waits");
        d.lease_first = now - 2.5;
        assert!(d.consider_lease(now));
        // expired on my clock, with git seen recently
        d.order_override(&["me", "bo", "cy"]);
        d.lease = lease("bo", false);
        d.lease_first = now - LEASE - 11.0;
        d.last_hb = now - 1.0;
        assert!(d.consider_lease(now), "d = 2: LEASE + 5 s");
        // expired, but git not seen for a while: fetch first, do not take yet
        d.lease_seen = now - 5.0;
        assert!(!d.consider_lease(now));
        assert!(d.again, "asks for a fetch");
        // a majority (2 of 3) reports the leader unreachable, and it is silent
        d.lease_seen = now;
        d.lease_first = now - 15.0;
        d.last_hb = now - SILENT - 3.0;
        d.notes.clear();
        assert!(!d.consider_lease(now), "only my own note so far");
        assert!(d.notes["r1"].contains_key("me"), "I noted it unreachable");
        d.notes
            .get_mut("r1")
            .unwrap()
            .insert("cy".into(), "sig".into());
        assert!(d.consider_lease(now));
        // paused after a failed push, or already taking: no
        d.pause = now + 10.0;
        assert!(!d.consider_lease(now));
        d.pause = 0.0;
        d.taking = true;
        assert!(!d.consider_lease(now));
    }

    #[test]
    fn push_budget() {
        let mut f = fixture(false);
        let d = &mut f.d;
        assert_eq!(d.token_wait(), 0.0, "budget 0: no limit");
        d.s["budget"] = json!(6);
        d.tokens = 1.0;
        d.tok_t = d.now();
        assert!(d.token_wait() <= 0.0);
        d.spend();
        // 6 a minute, two thirds of it for landing: one push every 15 s
        let w = d.token_wait();
        assert!((14.9..=15.0).contains(&w), "{w}");
        d.clock += 15.0;
        assert!(d.token_wait() <= 0.001);
    }

    fn change_on(
        d: &Daemon,
        base: &str,
        edits: &[(usize, &str)],
        msg: &str,
        after: Option<String>,
    ) -> Change {
        let g = &d.git;
        let blob = g
            .run_o(
                &["hash-object", "-w", "--stdin"],
                &Opt {
                    inp: Some(lines(edits).as_bytes()),
                    ..Default::default()
                },
            )
            .unwrap();
        let tree = g
            .run_o(
                &["mktree"],
                &Opt {
                    inp: Some(format!("100644 blob {blob}\tapp.txt\n").as_bytes()),
                    ..Default::default()
                },
            )
            .unwrap();
        d.make(base, &tree, msg, "", None, 1, after).unwrap()
    }

    #[test]
    fn sequencer_accepts_in_order_rejects_what_does_not_fit_and_lands() {
        let mut f = fixture(false);
        let d = &mut f.d;
        let base = d.main_tree().unwrap();
        let c1 = change_on(d, &base, &[(1, "one")], "first", None);
        let c2 = change_on(
            d,
            c1.tree.as_ref().unwrap(),
            &[(1, "one"), (2, "two")],
            "second",
            Some(c1.cid.clone()),
        );
        let c3 = change_on(d, &base, &[(1, "clash")], "clash", None);
        let now = d.now();
        for (c, seen) in [(&c2, now - 3.0), (&c3, now - 2.0), (&c1, now - 1.0)] {
            d.pool.insert((c.cid.clone(), c.v), c.wire());
            d.first.insert(c.cid.clone(), seen);
        }
        d.role = Role::S;
        d.lease = lease("me", false);
        d.draft_step().unwrap();
        let ids: Vec<&str> = d.acc.iter().map(|(c, _)| c.cid.as_str()).collect();
        // c2 was seen first but comes after c1; c3 was seen before c1 and fits on main, so
        // it is accepted first and c1 (and with it c2) no longer fits
        assert_eq!(ids, vec![c3.cid.as_str()]);
        assert!(d.rejected.contains_key(&(c1.cid.clone(), 1)));
        // without c3, the chain c1 -> c2 is accepted in order
        d.acc.clear();
        d.rejected.clear();
        d.pool.remove(&(c3.cid.clone(), 1));
        d.draft_step().unwrap();
        let ids: Vec<&str> = d.acc.iter().map(|(c, _)| c.cid.as_str()).collect();
        assert_eq!(ids, vec![c1.cid.as_str(), c2.cid.as_str()]);
        // land them on the bare remote, with the lease, and read them back
        d.pushing = true;
        d.land(true).unwrap();
        assert!(!d.pushing);
        assert!(
            d.landed.contains_key(&c1.cid) && d.landed.contains_key(&c2.cid),
            "{:?}",
            d.said
        );
        assert!(d.acc.is_empty() && d.pool.is_empty());
        let fetched = git(&f.clone, &["ls-remote", "origin", "refs/heads/main"]);
        assert!(fetched.starts_with(d.main.as_deref().unwrap()));
        let msg = git(
            &f.clone,
            &["log", "-1", "--format=%B", d.main.as_deref().unwrap()],
        );
        assert!(msg.starts_with("second\n\nClan-Sync: {\"c\": {"), "{msg}");
        // a second daemon would accept these commits: audit them from scratch
        d.landed.clear();
        let main = d.main.clone().unwrap();
        d.audit(None, &main).unwrap();
        assert!(d.landed.contains_key(&c2.cid), "{:?}", d.said);
        assert!(!d.said.iter().any(|s| s.contains("ALARM")), "{:?}", d.said);
    }

    #[test]
    fn a_clash_with_main_takes_the_change_back_and_pauses_the_folder() {
        let mut f = fixture(false);
        let d = &mut f.d;
        // my submitted change: line 5
        std::fs::write(f.clone.join("app.txt"), lines(&[(5, "mine")])).unwrap();
        let (tree, _) = d.git.snapshot().unwrap();
        let base = d.main_tree().unwrap();
        let c = d.make(&base, &tree, "mine", "", None, 1, None).unwrap();
        d.folders[""].pending.push(c.clone());
        d.folders[""].synced = Some(tree);
        // a teammate's change to the same line lands on main first
        git(&f.other, &["checkout", "-q", "main"]);
        std::fs::write(f.other.join("app.txt"), lines(&[(5, "theirs")])).unwrap();
        git(&f.other, &["commit", "-qam", "theirs"]);
        git(&f.other, &["push", "-q", "origin", "main"]);
        git(&f.clone, &["fetch", "-q", "origin"]);
        let main1 = git(&f.clone, &["rev-parse", "origin/main"]);

        // while the sequencer's draft holds other accepted changes, wait for main
        d.role = Role::S;
        let other = change_on(d, &base, &[(5, "theirs")], "draft", None);
        let t = other.tree.clone().unwrap();
        d.acc = vec![(other, t)];
        d.sync_folder("", &HashSet::new()).unwrap();
        assert_eq!(
            d.folders[""].pending.len(),
            1,
            "not taken back while a draft is pending"
        );

        // once it is on main, take it back; the files stay mine, the folder pauses
        d.role = Role::W;
        d.acc.clear();
        d.main = Some(main1);
        d.sync_folder("", &HashSet::new()).unwrap();
        assert!(d.folders[""].pending.is_empty());
        assert!(d.tombs.contains_key(&c.cid));
        assert!(
            d.said
                .iter()
                .any(|s| s.starts_with(&format!("TAKEN BACK {}", c.cid))),
            "{:?}",
            d.said
        );
        assert!(
            d.said
                .iter()
                .any(|s| s.starts_with("PAUSED: a teammate changed the same lines")),
            "{:?}",
            d.said
        );
        assert_eq!(d.folders[""].blocked, Some(vec!["app.txt".to_string()]));
        assert!(std::fs::read_to_string(f.clone.join("app.txt"))
            .unwrap()
            .contains("mine\n"));
        let e = d.submit("", "again", "", false).unwrap_err().to_string();
        assert!(e.contains("Run: clan sync resolve"), "{e}");
        // resolve puts conflict markers in the file
        let out = d.resolve("").unwrap();
        assert!(
            out.starts_with("Conflict markers (<<<<<<<) are now in: app.txt"),
            "{out}"
        );
        let text = std::fs::read_to_string(f.clone.join("app.txt")).unwrap();
        assert!(
            text.contains("<<<<<<<") && text.contains("mine") && text.contains("theirs"),
            "{text}"
        );
    }

    #[test]
    fn member_list_changes_must_chain_from_known_members() {
        let mut f = fixture(false);
        let d = &mut f.d;
        let me = SecretKey::from_bytes(&[5u8; 32]);
        let cy = SecretKey::from_bytes(&[7u8; 32]);
        let eve = SecretKey::from_bytes(&[8u8; 32]);
        let s2 = d.s.clone();
        let r2 = d.git.note(&s2, &[]).unwrap();
        d.srev = r2.clone();
        let next = |s: &Value, n: i64, name: &str, key: &SecretKey, by: &SecretKey| {
            let mut x = s.clone();
            x["n"] = json!(n);
            x["members"][name] = json!(pub_hex(key));
            signed_session(by, &x)
        };
        // I let cy in (n=3); while I was away, cy let eve in (n=4), signed by cy
        let s3 = next(&s2, 3, "cy", &cy, &me);
        let r3 = d.git.note(&s3, &[&r2]).unwrap();
        let s4 = next(&s3, 4, "eve", &eve, &cy);
        let r4 = d.git.note(&s4, &[&r3]).unwrap();
        let got = d
            .session_chain(&r4)
            .expect("a chain of member signatures is accepted");
        assert_eq!(got["n"], json!(4));
        // eve, not a member, writes a list of her own on top of the n=2 one
        let forged = next(&s2, 3, "eve", &eve, &eve);
        let rf = d.git.note(&forged, &[&r2]).unwrap();
        assert!(d.session_chain(&rf).is_none());
        // and one that skips over a forged step
        let after = next(&forged, 4, "zed", &eve, &me);
        let ra = d.git.note(&after, &[&rf]).unwrap();
        assert!(d.session_chain(&ra).is_none());
        // a list that does not descend from mine is refused
        let side = d.git.note(&s3, &[]).unwrap();
        assert!(d.session_chain(&side).is_none());
    }

    #[test]
    fn seat_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("repo");
        std::fs::create_dir_all(&top).unwrap();
        let top_s = top.to_string_lossy().to_string();
        let taken = vec![(String::new(), top_s.clone())];
        let p = seat_path(&top_s, "w1", None, &taken).unwrap();
        assert_eq!(PathBuf::from(&p), tmp.path().join("repo.seats").join("w1"));
        assert!(seat_path(&top_s, "W1", None, &taken)
            .unwrap_err()
            .to_string()
            .contains("lower-case"));
        let inside = top.join("sub").to_string_lossy().to_string();
        let e = seat_path(&top_s, "w1", Some(&inside), &taken)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("overlaps your folder") && e.contains("outside the main one"),
            "{e}"
        );
        let mut taken2 = taken.clone();
        taken2.push(("w1".into(), p.clone()));
        assert!(seat_path(&top_s, "w1", None, &taken2)
            .unwrap_err()
            .to_string()
            .contains("already exists, at"));
        let nested = PathBuf::from(&p)
            .join("deeper")
            .to_string_lossy()
            .to_string();
        assert!(seat_path(&top_s, "w2", Some(&nested), &taken2)
            .unwrap_err()
            .to_string()
            .contains("overlaps seat w1"));
        let full = tmp.path().join("full");
        std::fs::create_dir_all(&full).unwrap();
        std::fs::write(full.join("x"), "x").unwrap();
        let e = seat_path(&top_s, "w2", Some(&full.to_string_lossy()), &taken2)
            .unwrap_err()
            .to_string();
        assert!(e.contains("already exists and is not empty"), "{e}");
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(seat_path(&top_s, "w2", Some(&empty.to_string_lossy()), &taken2).is_ok());
    }

    #[test]
    fn state_file_round_trips_python_layout() {
        // the layout Python clansync writes: tombs in insertion order, seats with path/pending/synced
        let py = r#"{"pending": [], "synced": "abc", "tombs": {"me:2": "s2", "me:1": "s1"},
                     "seats": {"w1": {"path": "/x/w1", "pending": [], "synced": null}}}"#;
        let st: StateFile = serde_json::from_str(py).unwrap();
        assert_eq!(st.tombs.keys().collect::<Vec<_>>(), vec!["me:2", "me:1"]);
        assert_eq!(st.seats["w1"].path, "/x/w1");
        let back: Value = serde_json::to_value(&st).unwrap();
        assert_eq!(back["seats"]["w1"]["synced"], Value::Null);
        assert_eq!(back["synced"], json!("abc"));
    }
}
