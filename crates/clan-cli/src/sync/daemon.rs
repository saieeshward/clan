// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `clan sync run` daemon (protocol v0.5): runs the replication core
//! ([`super::proto`]) against git and the members' daemons, keeps this
//! clone and its seats in sync with the committed log, and, while it leads,
//! turns members' requests into log entries.
//!
//! One thread owns all the state and handles events one at a time
//! (messages, finished fetches and pushes); network I/O runs on tokio, and
//! git fetches and pushes on short-lived threads.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use iroh::endpoint::Connection;
use iroh::SecretKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::durable::{self, write_atomic};
use super::folders::{first_line, say_line, Folder};
use super::git::{tail, Git, Opt};
use super::gstate::{
    self, genesis_ent, parse_entry, read_state, StateObj, L_LOG, L_STATE, R_STATE,
};
use super::proto::{
    self, CasKind, CasResult, Cfg, Core, Durable, Ent, Members, Msg, NewState, Out, View,
};
use super::tasks::{self, Machine, Op, Req};
use super::{
    err, fail, fetch, preflight, pub_hex, verify, wall, Change, Home, Res, StateFile, LOCAL, R_BOX,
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
    Fetched {
        started: f64,
        err: Option<String>,
    },
    Cas {
        kind: CasKind,
        state: NewState,
        sent: f64,
        res: CasResult,
        rev: String,
        obj: Box<StateObj>,
    },
    Mirrored {
        tip: String,
        err: Option<String>,
    },
    Published {
        state: String,
        err: Option<String>,
    },
    /// A v0.3 daemon (Python clansync) with this key tried to connect.
    V03(String),
}

/// `session2.json`: this clone's membership in a v0.5 session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sess {
    pub v: i64,
    pub me: String,
    pub id: String,
    pub branch: String,
    pub budget: i64,
    pub genesis: String,
    /// The newest state this clone has checked: the root of its trust.
    pub rev: String,
}

pub const SESSION: &str = "session2.json";
pub const FENCE: &str = "fence.json";
/// GitHub refuses files over 100 MiB.
pub const MAX_BLOB: u64 = 95 << 20;
const PACK_MAX: usize = 10 << 20;

/// The durable side of the core: the fence file and the log ref.
struct GitStore {
    git: Git,
    fence: PathBuf,
}

impl proto::Store for GitStore {
    fn save(&mut self, d: &Durable) -> Res<()> {
        write_atomic(&self.fence, serde_json::to_string(d)?.as_bytes())
    }

    fn set_log(&mut self, log: &[Ent], _keep: usize) -> Res<()> {
        let tip = log.last().map(|e| e.sha.clone()).unwrap_or_default();
        self.git.run(&["update-ref", L_LOG, &tip])?;
        Ok(())
    }
}

struct Link {
    id: u64,
    tx: tokio::sync::mpsc::Sender<Value>,
    conn: Connection,
}

/// A change or task request waiting for the leader.
pub struct PoolItem {
    pub c: Change,
    pub task: Option<Value>,
    pub from: String,
    pub first: f64,
}

/// A command from the CLI waiting for the log.
#[derive(Debug)]
pub enum W {
    Task { rid: String, task: String },
    Change { cid: String, note: String },
    MemberAdd { name: String },
    MemberRemove { name: String, leave: bool },
}

pub struct Waiter {
    pub out: String,
    pub w: W,
    pub deadline: f64,
    pub t0: f64,
    /// Rounds its answer waited for the folders to catch up.
    pub held: u8,
}

fn env_f(k: &str, d: f64) -> f64 {
    std::env::var(k)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(d)
}

/// Protocol timing; `CLANSYNC_*` variables shorten it for tests.
pub fn cfg(budget: i64) -> Cfg {
    let d = Cfg::default();
    Cfg {
        lease: env_f("CLANSYNC_LEASE", d.lease),
        renew: env_f("CLANSYNC_RENEW", d.renew),
        margin: env_f("CLANSYNC_MARGIN", d.margin),
        hb: env_f("CLANSYNC_HB", d.hb),
        fast_wait: env_f("CLANSYNC_FAST_WAIT", d.fast_wait),
        lag_max: env_f("CLANSYNC_LAG_MAX", d.lag_max as f64) as usize,
        lag_secs: env_f("CLANSYNC_LAG_SECS", d.lag_secs),
        batch: d.batch,
        push_gap: env_f(
            "CLANSYNC_PUSH_GAP",
            if budget > 0 {
                60.0 / budget as f64
            } else {
                0.0
            },
        ),
        push_every: env_f("CLANSYNC_PUSH_EVERY", d.push_every),
    }
}

/// Read this clone's durable log: genesis, then the first-parent chain of `refs/clan-sync/log`.
pub fn load_log(git: &Git, genesis: &str) -> Res<Vec<Ent>> {
    let mut log = vec![genesis_ent(genesis)];
    let Some(tip) = git.rev(L_LOG) else {
        return Ok(log);
    };
    if tip == genesis {
        return Ok(log);
    }
    let mut chain = git.chain(&tip, Some(genesis), usize::MAX)?;
    chain.reverse();
    for (i, (sha, parents, msg)) in chain.iter().enumerate() {
        let e = parse_entry(sha, parents, msg)
            .ok_or_else(|| err(format!("log entry {sha} is damaged")))?;
        if e.meta["i"].as_u64() != Some(i as u64 + 1)
            || e.meta["parent"].as_str() != Some(log[i].sha.as_str())
        {
            return fail(format!("the clan log is damaged at entry {}", i + 1));
        }
        log.push(e);
    }
    Ok(log)
}

/// Push a new state with compare-and-swap; classify the result from
/// git's porcelain output (rule 10). A timeout is unknown, never failed.
pub fn cas_push(git: &Git, new: &str, exp: Option<&str>, refname: &str) -> CasResult {
    let lease = format!("--force-with-lease={refname}:{}", exp.unwrap_or(""));
    let spec = format!("{new}:{refname}");
    let o = Opt {
        timeout: Some(Duration::from_secs(60)),
        ..Default::default()
    };
    let r = match git.exec_raw(&["push", "--porcelain", &lease, "origin", &spec], &o) {
        Ok(r) => r,
        Err(e) => return CasResult::Unknown(e.to_string()),
    };
    let Some(code) = r.code else {
        return CasResult::Unknown("the push timed out".into());
    };
    let out = String::from_utf8_lossy(&r.out).to_string();
    let errs = String::from_utf8_lossy(&r.err).to_string();
    classify(code, &out, &errs, refname, new)
}

pub fn classify(code: i32, out: &str, errs: &str, refname: &str, new: &str) -> CasResult {
    for line in out.lines() {
        let mut p = line.splitn(3, '\t');
        let (flag, spec, summary) = (
            p.next().unwrap_or(""),
            p.next().unwrap_or(""),
            p.next().unwrap_or(""),
        );
        if !spec.ends_with(&format!(":{refname}")) {
            continue;
        }
        return match flag.chars().next().unwrap_or('?') {
            ' ' | '+' | '*' | '-' | '=' => CasResult::Ok {
                rev: new.to_string(),
            },
            '!' => {
                let s = summary.to_lowercase();
                let stale = [
                    "stale info",
                    "fetch first",
                    "non-fast-forward",
                    "already exists",
                    "failed to update ref",
                    "cannot lock ref",
                    "incorrect old value",
                ];
                if stale.iter().any(|x| s.contains(x)) {
                    CasResult::Stale
                } else {
                    CasResult::Refused(
                        format!("{summary} {}", tail(errs.trim(), 300))
                            .trim()
                            .to_string(),
                    )
                }
            }
            _ => CasResult::Unknown(line.to_string()),
        };
    }
    if code == 0 {
        CasResult::Ok {
            rev: new.to_string(),
        }
    } else {
        CasResult::Unknown(tail(errs.trim(), 300))
    }
}

pub struct Daemon {
    pub h: Home,
    pub git: Git,
    pub a: RunArgs,
    pub sk: SecretKey,
    pub me: String,
    pub sess: Sess,
    pub core: Core,
    pub members: Members,
    pub folders: IndexMap<String, Folder>,
    /// change id -> signature
    pub tombs: IndexMap<String, String>,
    /// change id -> task tag ({task, epoch, done, agent})
    pub tags: IndexMap<String, Value>,
    /// change id -> entry, for committed changes
    pub landed: HashMap<String, String>,
    /// The committed log tip.
    pub main: Option<String>,
    pub applied: usize,
    pub submitted: HashMap<String, f64>,
    pub seen_at: HashMap<String, f64>,
    pub pool: IndexMap<(String, i64), PoolItem>,
    pub ptasks: IndexMap<String, (Req, String)>,
    pub rejected: HashMap<(String, i64), String>,
    pub mops: Vec<Value>,
    known: HashMap<String, StateObj>,
    known_prev: HashMap<String, String>,
    pub last_valid: String,
    ext_cache: Option<(String, String, usize, Vec<Ent>)>,
    sess_saved: f64,
    pub fetching: bool,
    pub read_req: f64,
    pub again: bool,
    last_poll: f64,
    pub g_main: Option<String>,
    mirroring: bool,
    pub last_git: f64,
    pub publishing: bool,
    pub box_at: f64,
    pub published: Option<String>,
    box_seen: HashMap<String, String>,
    links: HashMap<String, Link>,
    pub shared: Option<Arc<super::net::Shared>>,
    rt: Option<tokio::runtime::Runtime>,
    ep: Option<iroh::Endpoint>,
    ev_tx: Sender<Ev>,
    ev_rx: Receiver<Ev>,
    /// task request id -> (what, when sent)
    out_reqs: IndexMap<String, (Value, f64)>,
    sent_change: HashMap<(String, i64), f64>,
    last_leader: Option<String>,
    pub waiters: Vec<Waiter>,
    mcache: Option<(usize, String, Machine)>,
    pack_cache: VecDeque<((String, String), String)>,
    /// Leader: when each entry was appended (wall clock), for latencies.
    appended: HashMap<usize, (f64, String)>,
    pub lat: VecDeque<Value>,
    pub dirty_main: bool,
    /// A hand-made git commit clan cannot undo is in the way.
    pub hand_paused: bool,
    warned: HashSet<String>,
    route_seen: HashMap<String, String>,
    pub stop: bool,
    pub dup: Option<String>,
    releasing: bool,
    pub clock: f64,
    wall_last: Option<f64>,
    pub said: Vec<String>,
    /// change id -> why it was taken back, for the submitter's answer
    pub back_why: HashMap<String, String>,
}

impl Daemon {
    pub fn new(h: Home, a: RunArgs) -> Res<Daemon> {
        let sess: Sess = match h.load_as(SESSION) {
            Some(s) => s,
            None if h.load("session.json").is_some() => {
                return fail(
                    "this clone is in a clan sync v0.3 session (Python clansync, or clan before protocol v0.5). This clan speaks v0.5, which cannot join it: run that session with clansync, or leave it (clansync leave) and start a v0.5 one",
                )
            }
            None => return fail("no session here; run clan sync create or join first"),
        };
        if sess.v != gstate::PROTO {
            return fail(format!(
                "{SESSION} is for protocol {}, this clan speaks {}",
                sess.v,
                gstate::PROTO
            ));
        }
        let sk = h.key()?;
        let me = sess.me.clone();
        let d: StateFile = h.load_as("state.json").unwrap_or_default();
        let git = h.git.clone();
        let mut folders = IndexMap::new();
        let top = git.top.to_string_lossy().to_string();
        // First run in this clone: its files are its checked-out commit plus
        // its edits. Note that commit now, before the branch is moved to the
        // log: GitHub's main may be ahead of a fresh clone, and its new files
        // must arrive here, not look deleted.
        let synced = d.synced.or_else(|| git.tree("HEAD").ok());
        folders.insert(
            String::new(),
            Folder::new("", &top, d.pending, synced, Some(git.clone())),
        );
        for (n, x) in d.seats {
            folders.insert(
                n.clone(),
                Folder::new(&n, &x.path, x.pending, x.synced, None),
            );
        }
        let durable: Durable = match std::fs::read(h.path(FENCE)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Durable::default(),
            Err(e) => return fail(format!("cannot read {FENCE}: {e}")),
            // a damaged fence must not quietly become term 0 (rule 2)
            Ok(b) => serde_json::from_slice(&b).map_err(|e| {
                err(format!(
                    "{FENCE} is damaged ({e}); not starting. Restore it, or leave and join again"
                ))
            })?,
        };
        let log = load_log(&git, &sess.genesis)?;
        let inc = super::token_hex(8);
        let store = GitStore {
            git: git.clone(),
            fence: h.path(FENCE),
        };
        let core = Core::new(&me, &inc, cfg(sess.budget), durable, log, Box::new(store))?;
        let (ev_tx, ev_rx) = channel();
        let mut known = HashMap::new();
        let mut members = vec![];
        if let Some((obj, _)) = read_state(&git, &sess.rev) {
            members = obj.members.clone();
            known.insert(sess.rev.clone(), obj);
        }
        Ok(Daemon {
            h,
            git,
            a,
            sk,
            me,
            last_valid: sess.rev.clone(),
            sess,
            core,
            members,
            folders,
            tombs: d.tombs,
            tags: d.tags,
            landed: HashMap::new(),
            main: None,
            applied: 0,
            submitted: HashMap::new(),
            seen_at: HashMap::new(),
            pool: IndexMap::new(),
            ptasks: IndexMap::new(),
            rejected: HashMap::new(),
            mops: vec![],
            known,
            known_prev: HashMap::new(),
            ext_cache: None,
            sess_saved: 0.0,
            fetching: false,
            read_req: 0.0,
            again: true,
            last_poll: 0.0,
            g_main: None,
            mirroring: false,
            last_git: 0.0,
            publishing: false,
            box_at: 0.0,
            published: None,
            box_seen: HashMap::new(),
            links: HashMap::new(),
            shared: None,
            rt: None,
            ep: None,
            ev_tx,
            ev_rx,
            out_reqs: IndexMap::new(),
            sent_change: HashMap::new(),
            last_leader: None,
            waiters: vec![],
            mcache: None,
            pack_cache: VecDeque::new(),
            appended: HashMap::new(),
            lat: VecDeque::new(),
            dirty_main: true,
            hand_paused: false,
            warned: HashSet::new(),
            route_seen: HashMap::new(),
            stop: false,
            dup: None,
            releasing: false,
            clock: 0.0,
            wall_last: None,
            said: vec![],
            back_why: HashMap::new(),
        })
    }

    // ---- small helpers

    /// Seconds on a clock that counts suspended time (rule 1).
    pub fn now(&self) -> f64 {
        1.0e6 + durable::now() + self.clock
    }

    pub fn say(&mut self, msg: impl AsRef<str>) {
        let m = msg.as_ref();
        say_line(m);
        self.said.push(m.to_string());
        if self.said.len() > 2000 {
            self.said.drain(..1000);
        }
    }

    pub fn once(&mut self, key: String, msg: impl AsRef<str>) {
        if self.warned.insert(key) {
            self.say(msg);
        }
    }

    pub fn save(&self) -> Res<()> {
        let m = &self.folders[""];
        let skip = self.tombs.len().saturating_sub(500);
        let open: HashSet<&String> = self
            .folders
            .values()
            .flat_map(|f| f.pending.iter().map(|c| &c.cid))
            .collect();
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
                        super::SeatState {
                            path: f.path.clone(),
                            pending: f.pending.clone(),
                            synced: f.synced.clone(),
                        },
                    )
                })
                .collect(),
            tags: self
                .tags
                .iter()
                .filter(|(k, _)| open.contains(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        };
        self.h.save("state.json", &st)
    }

    pub fn save_q(&mut self) {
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
        self.members.iter().find(|x| x.0 == n).map(|x| x.1.clone())
    }

    fn members_json(&self) -> Value {
        let m: serde_json::Map<String, Value> = self
            .members
            .iter()
            .map(|(n, k)| (n.clone(), json!(k)))
            .collect();
        json!({ "members": m })
    }

    /// The folder a command was run in, from its git top level.
    fn folder_of(&self, top: Option<&str>) -> Res<String> {
        let Some(top) = top else {
            return Ok(String::new());
        };
        let rt = super::folders::real_str(top);
        self.folders
            .values()
            .find(|f| super::folders::real_str(&f.path) == rt)
            .map(|f| f.seat.clone())
            .ok_or_else(|| {
                err(format!(
                    "{top} is not a seat of this clan sync; make one with: clan sync seat add NAME"
                ))
            })
    }

    // ---- the task state machine over the log

    /// The task state machine after entries 1..=k.
    pub fn machine(&mut self, k: usize) -> Machine {
        let k = k.min(self.core.last());
        let usable = self.mcache.as_ref().is_some_and(|(ck, sha, _)| {
            *ck <= k && self.core.log.get(*ck).map(|e| &e.sha) == Some(sha)
        });
        let (mut at, mut m) = if usable {
            let (ck, _, m) = self.mcache.take().expect("checked");
            (ck, m)
        } else {
            (0, Machine::default())
        };
        while at < k {
            at += 1;
            let e = &self.core.log[at];
            if let Some(r) = entry_req(e) {
                m.apply(at, &e.rid, e.ts, &r);
            }
        }
        self.mcache = Some((k, self.core.log[k].sha.clone(), m.clone()));
        m
    }

    // ---- reading GitHub's state

    fn start_fetch(&mut self) {
        self.fetching = true;
        self.again = false;
        let started = self.now();
        let (git, tx, branch) = (
            self.git.clone(),
            self.ev_tx.clone(),
            self.sess.branch.clone(),
        );
        std::thread::spawn(move || {
            let _ = tx.send(Ev::Fetched {
                started,
                err: fetch(&git, &branch).err().map(|e| e.to_string()),
            });
        });
    }

    fn fetched(&mut self, started: f64, e: Option<String>) -> Res<()> {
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
                self.warned.retain(|w| !w.starts_with("fetch|"));
                let fresh = started >= self.read_req;
                self.ingest(fresh)?;
            }
        }
        Ok(())
    }

    /// Check the state chain from a trusted state to `rev`: each step
    /// signed by a member of the one before, the log only growing.
    fn verify_chain(&mut self, rev: &str) -> Result<(), String> {
        let mut path = vec![];
        let mut cur = rev.to_string();
        for _ in 0..5000 {
            if self.known.contains_key(&cur) {
                break;
            }
            let (obj, parents) = read_state(&self.git, &cur)
                .ok_or_else(|| "not a clan sync v0.5 state".to_string())?;
            let prev = parents.get(1).cloned();
            path.push((cur.clone(), obj, prev.clone()));
            cur = prev.ok_or_else(|| {
                "it does not descend from any state this clone trusts".to_string()
            })?;
        }
        let Some(mut prev_obj) = self.known.get(&cur).cloned() else {
            return Err("it does not descend from any state this clone trusts".into());
        };
        let mut prev_rev = cur;
        for (r, obj, _) in path.into_iter().rev() {
            if obj.id != self.sess.id || obj.genesis != self.sess.genesis {
                return Err("it belongs to another session".into());
            }
            if !obj.signed_by_one_of(&prev_obj.keys()) {
                return Err("it is not signed by a member".into());
            }
            if obj.log.n < prev_obj.log.n
                || (obj.log.tip != prev_obj.log.tip
                    && !self.git.is_ancestor(&prev_obj.log.tip, &obj.log.tip))
            {
                return Err("it rewrites the clan log".into());
            }
            if obj.term < prev_obj.term {
                return Err("its term goes backwards".into());
            }
            self.known.insert(r.clone(), obj.clone());
            self.known_prev.insert(r.clone(), prev_rev);
            prev_obj = obj;
            prev_rev = r;
        }
        Ok(())
    }

    /// G's log relative to mine: the last shared index and G's entries after it.
    fn g_ext(&mut self, tip: &str, n: usize) -> (usize, Vec<Ent>) {
        if n <= self.core.last() && self.core.log[n].sha == tip {
            return (n, vec![]);
        }
        let mine = self.core.tip().to_string();
        if let Some((t, m, f, e)) = &self.ext_cache {
            if t == tip && *m == mine {
                return (*f, e.clone());
            }
        }
        let index: HashMap<&str, usize> = self
            .core
            .log
            .iter()
            .enumerate()
            .map(|(i, e)| (e.sha.as_str(), i))
            .collect();
        let mut ext = vec![];
        let mut fork = None;
        if let Ok(chain) = self.git.chain(tip, None, n + 1) {
            for (sha, parents, msg) in chain {
                if let Some(i) = index.get(sha.as_str()) {
                    fork = Some(*i);
                    break;
                }
                match parse_entry(&sha, &parents, &msg) {
                    Some(e) => ext.push(e),
                    None => break,
                }
            }
        }
        ext.reverse();
        let ok = fork.is_some_and(|f| {
            ext.iter()
                .enumerate()
                .all(|(j, e)| e.meta["i"].as_u64() == Some((f + 1 + j) as u64))
        });
        let r = if ok {
            (fork.unwrap_or(0), ext)
        } else {
            (0, vec![])
        };
        self.ext_cache = Some((tip.to_string(), mine, r.0, r.1.clone()));
        r
    }

    fn prior(&self, rev: &str) -> Vec<String> {
        let mut v = vec![];
        let mut cur = rev.to_string();
        while let Some(p) = self.known_prev.get(&cur) {
            v.push(p.clone());
            cur = p.clone();
            if v.len() >= 64 {
                break;
            }
        }
        v
    }

    /// Turn the fetched `refs/clan/state` into a view for the core.
    pub fn state_view(&mut self, fresh: bool) -> View {
        let rev = self.git.rev(L_STATE);
        let mut valid = false;
        if let Some(r) = &rev {
            if let Some((obj, _)) = read_state(&self.git, r) {
                if obj.id != self.sess.id
                    && obj.from.as_deref() == Some(self.sess.id.as_str())
                    && obj.signed_by_one_of(&obj.keys())
                {
                    // rule 11: a human re-founded the session from GitHub's log
                    let who: Vec<&str> = obj.members.iter().map(|x| x.0.as_str()).collect();
                    let why = format!(
                        "this session was re-founded on GitHub (by {}): its log goes on there without this clone. Run clan sync leave --force, then ask for an invite",
                        who.join(", ")
                    );
                    self.say(format!("ALARM: {why}"));
                    self.dup = Some(why);
                    self.stop = true;
                    return View {
                        rev,
                        valid: false,
                        fresh,
                        ..Default::default()
                    };
                }
            }
            match self.verify_chain(r) {
                Ok(()) => valid = true,
                Err(why) => self.once(
                    format!("state|{r}"),
                    format!("ALARM: refs/clan/state on GitHub holds {} which no member wrote ({why}); the next leader will replace it", &r[..r.len().min(8)]),
                ),
            }
        }
        if valid {
            let r = rev.clone().unwrap_or_default();
            let newer = self
                .known
                .get(&self.last_valid)
                .map(|o| o.log.n)
                .unwrap_or(0)
                <= self.known[&r].log.n;
            if newer {
                self.last_valid = r;
            }
        }
        let base_rev = if valid {
            rev.clone().unwrap_or_default()
        } else {
            self.last_valid.clone()
        };
        let Some(obj) = self.known.get(&base_rev).cloned() else {
            return View {
                rev,
                valid: false,
                fresh,
                ..Default::default()
            };
        };
        let (fork, ext) = self.g_ext(&obj.log.tip, obj.log.n);
        View {
            prior: if valid { self.prior(&base_rev) } else { vec![] },
            rev,
            valid,
            lease: obj.lease(),
            members: obj.members.clone(),
            ctrs: obj.ctrs.clone(),
            incs: obj.incs.clone(),
            log_len: obj.log.n,
            log_tip: obj.log.tip.clone(),
            fork,
            ext,
            fresh,
        }
    }

    pub fn ingest(&mut self, fresh: bool) -> Res<()> {
        let v = self.state_view(fresh);
        let now = self.now();
        if v.valid {
            self.set_members(v.members.clone());
            let r = v.rev.clone().unwrap_or_default();
            if r != self.sess.rev
                && (now - self.sess_saved > 30.0
                    || self.known.get(&self.sess.rev).map(|o| &o.members) != Some(&v.members))
            {
                self.sess.rev = r;
                self.sess_saved = now;
                self.h.save(SESSION, &self.sess)?;
            }
        }
        self.core.on_view(v, now);
        self.process();
        if self.stop {
            return Ok(());
        }
        if self.main.is_none() && self.core.fenced {
            // the folders follow the committed log from the first read on
            self.on_commit(self.core.commit);
        }
        self.g_main = self.git.rev(&format!("{LOCAL}main"));
        if self.core.is_leader() {
            self.leader_git()?;
        }
        Ok(())
    }

    fn set_members(&mut self, m: Members) {
        if m == self.members || m.is_empty() {
            return;
        }
        let old: HashSet<String> = self.members.iter().map(|x| x.0.clone()).collect();
        let new: HashSet<String> = m.iter().map(|x| x.0.clone()).collect();
        for n in new.difference(&old) {
            if *n != self.me {
                self.say(format!("{n} joined the session"));
            }
        }
        for n in old.difference(&new) {
            if *n != self.me {
                self.say(format!("{n} left the session"));
            }
        }
        self.members = m;
        if let Some(sh) = &self.shared {
            if let Ok(mut w) = sh.members.write() {
                *w = self.members.clone();
            }
        }
        if !new.contains(&self.me)
            && !self
                .waiters
                .iter()
                .any(|w| matches!(w.w, W::MemberRemove { leave: true, .. }))
        {
            self.say("you are no longer a member of this session (removed by the others); stopping. clan sync leave cleans up this clone");
            self.dup = Some("this clone was removed from the session".into());
            self.stop = true;
        }
    }

    // ---- carrying out what the core asks for

    pub fn process(&mut self) {
        loop {
            let outs = self.core.take_out();
            if outs.is_empty() {
                return;
            }
            for o in outs {
                match o {
                    Out::Send(to, m) => self.send_msg(&to, m),
                    Out::Read => {
                        self.read_req = self.now();
                        self.again = true;
                    }
                    Out::Cas { kind, exp, state } => self.start_cas(kind, exp, state),
                    Out::Committed(k) => self.on_commit(k),
                    Out::Members(m) => self.set_members(m),
                    Out::Say(s) => self.say(s),
                    Out::Alarm(s) => self.once(format!("alarm|{s}"), format!("ALARM: {s}")),
                    Out::Duplicate(why) => {
                        self.say(format!(
                            "ALARM: {why}. Stopping. Keep one copy: in the other, run clan sync leave, then join again with a new invite"
                        ));
                        self.dup = Some(why);
                        self.stop = true;
                    }
                }
            }
        }
    }

    fn start_cas(&mut self, kind: CasKind, exp: Option<String>, state: NewState) {
        let Some(base) = self.known.get(&self.last_valid).cloned() else {
            self.once(
                "nobase".into(),
                "ALARM: no valid state to build on; fetching",
            );
            return;
        };
        let prev = match &exp {
            Some(e) if self.known.contains_key(e) => Some(e.clone()),
            _ => Some(self.last_valid.clone()),
        };
        let obj = StateObj::from_new(&base, &state);
        let (rev, obj) = match gstate::write_state(&self.git, &self.sk, obj, prev.as_deref()) {
            Ok(x) => x,
            Err(e) => {
                self.once(
                    format!("state|{e}"),
                    format!("could not write a state commit: {e}"),
                );
                let now = self.now();
                match kind {
                    CasKind::Take => self.core.on_take(CasResult::Unknown(e.to_string()), now),
                    CasKind::Push => {
                        self.core
                            .on_push(CasResult::Unknown(e.to_string()), &state, now, now)
                    }
                }
                return;
            }
        };
        if let Some(p) = &prev {
            self.known_prev.insert(rev.clone(), p.clone());
        }
        let sent = self.now();
        let (git, tx) = (self.git.clone(), self.ev_tx.clone());
        std::thread::spawn(move || {
            let res = cas_push(&git, &rev, exp.as_deref(), R_STATE);
            let _ = tx.send(Ev::Cas {
                kind,
                state,
                sent,
                res,
                rev,
                obj: Box::new(obj),
            });
        });
    }

    fn cas_done(
        &mut self,
        kind: CasKind,
        state: NewState,
        sent: f64,
        res: CasResult,
        rev: String,
        obj: StateObj,
    ) {
        let now = self.now();
        if let CasResult::Ok { .. } = &res {
            self.last_git = now;
            self.known.insert(rev.clone(), obj);
            self.last_valid = rev.clone();
            let _ = self.git.run(&["update-ref", L_STATE, &rev]);
        }
        if let CasResult::Refused(why) = &res {
            self.once(
                format!("refused|{}", tail(why, 60)),
                format!("git refused the push: {}", tail(why, 300)),
            );
        }
        let ok = matches!(res, CasResult::Ok { .. });
        match kind {
            CasKind::Take => self.core.on_take(res, sent),
            CasKind::Push => self.core.on_push(res, &state, sent, now),
        }
        self.process();
        if ok && self.core.is_leader() {
            let _ = self.mirror();
        }
        if self.releasing {
            self.stop = true;
        }
    }

    // ---- messages

    fn tell(&self, name: &str, m: Value) {
        if let Some(l) = self.links.get(name) {
            let _ = l.tx.try_send(m);
        }
    }

    pub fn cast(&self, m: Value) {
        for n in self.links.keys() {
            self.tell(n, m.clone());
        }
    }

    fn pack_b64(&mut self, tip: &str, base: &str) -> Res<String> {
        let key = (tip.to_string(), base.to_string());
        if let Some((_, p)) = self.pack_cache.iter().find(|(k, _)| *k == key) {
            return Ok(p.clone());
        }
        use base64::Engine;
        let p = base64::engine::general_purpose::STANDARD.encode(self.git.pack(tip, base)?);
        self.pack_cache.push_back((key, p.clone()));
        if self.pack_cache.len() > 8 {
            self.pack_cache.pop_front();
        }
        Ok(p)
    }

    /// Entries with the objects they need, trimmed to fit one message.
    fn ents_wire(&mut self, prev_sha: &str, ents: &[Ent]) -> Res<(Vec<Value>, Option<String>)> {
        if ents.is_empty() {
            return Ok((vec![], None));
        }
        let mut n = ents.len();
        loop {
            let p = self.pack_b64(&ents[n - 1].sha, prev_sha)?;
            if p.len() <= PACK_MAX || n == 1 {
                return Ok((ents[..n].iter().map(|e| json!(e.sha)).collect(), Some(p)));
            }
            n = n.div_ceil(2);
        }
    }

    fn send_msg(&mut self, to: &str, m: Msg) {
        if to == self.me {
            return;
        }
        let v = match m {
            Msg::Accept {
                term,
                prev,
                ph,
                ents,
                commit,
            } => match self.ents_wire(&ph, &ents) {
                Ok((shas, pack)) => {
                    if shas.len() < ents.len() {
                        self.core.trimmed(to, prev + shas.len());
                    }
                    json!({"k": "ACCEPT", "term": term, "prev": prev, "ph": ph, "ents": shas, "commit": commit, "pack": pack})
                }
                Err(e) => {
                    self.once(format!("pack|{e}"), format!("could not pack entries: {e}"));
                    return;
                }
            },
            Msg::SyncReply { prev, ph, ents } => match self.ents_wire(&ph, &ents) {
                Ok((shas, pack)) => {
                    json!({"k": "SYNCREPLY", "prev": prev, "ph": ph, "ents": shas, "pack": pack})
                }
                Err(_) => return,
            },
            Msg::Ack {
                term,
                n,
                h,
                inc,
                ctr,
            } => json!({"k": "ACK", "term": term, "n": n, "h": h, "inc": inc, "ctr": ctr}),
            Msg::Nack {
                term,
                have,
                hterm,
                inc,
            } => json!({"k": "NACK", "term": term, "have": have, "hterm": hterm, "inc": inc}),
            Msg::Hello { inc, n, tip, hterm } => {
                json!({"k": "HELLO", "inc": inc, "n": n, "tip": tip, "hterm": hterm})
            }
            Msg::Sync { n, tip } => json!({"k": "SYNC", "n": n, "tip": tip}),
            Msg::Dup { incs } => json!({"k": "DUP", "incs": incs}),
        };
        self.tell(to, v);
    }

    /// Entries a member sent: store their objects, read them back from
    /// git, and check they chain from `ph`.
    fn recv_ents(&mut self, m: &Value, prev: usize, ph: &str) -> Result<Vec<Ent>, String> {
        let shas: Vec<String> = m
            .get("ents")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if shas.is_empty() {
            return Ok(vec![]);
        }
        if let Some(p) = m.get("pack").and_then(Value::as_str) {
            use base64::Engine;
            let b = base64::engine::general_purpose::STANDARD
                .decode(p)
                .map_err(|e| e.to_string())?;
            self.git.unpack(&b).map_err(|e| e.to_string())?;
        }
        let cs = self.git.commits(&shas).map_err(|e| e.to_string())?;
        let mut parent = ph.to_string();
        let mut out = vec![];
        for (j, (sha, parents, msg)) in cs.into_iter().enumerate() {
            let e = parse_entry(&sha, &parents, &msg).ok_or("an entry without clan metadata")?;
            if e.meta["parent"].as_str() != Some(parent.as_str())
                || e.meta["i"].as_u64() != Some((prev + 1 + j) as u64)
            {
                return Err("entries that do not chain".into());
            }
            parent = sha;
            out.push(e);
        }
        Ok(out)
    }

    fn on_msg(&mut self, src: &str, m: &Value) -> Result<(), String> {
        let k = m.get("k").and_then(Value::as_str).unwrap_or("");
        let now = self.now();
        let u = |key: &str| {
            m.get(key)
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("KeyError: '{key}'"))
        };
        let s = |key: &str| {
            m.get(key)
                .and_then(Value::as_str)
                .map(String::from)
                .ok_or_else(|| format!("KeyError: '{key}'"))
        };
        let msg = match k {
            "ACCEPT" => {
                let (prev, ph) = (u("prev")? as usize, s("ph")?);
                if u("term")? < self.core.d.hterm {
                    Some(Msg::Accept {
                        term: u("term")?,
                        prev,
                        ph,
                        ents: vec![],
                        commit: 0,
                    })
                } else {
                    let ents = self.recv_ents(m, prev, &ph)?;
                    Some(Msg::Accept {
                        term: u("term")?,
                        prev,
                        ph,
                        ents,
                        commit: u("commit")? as usize,
                    })
                }
            }
            "SYNCREPLY" => {
                let (prev, ph) = (u("prev")? as usize, s("ph")?);
                let ents = self.recv_ents(m, prev, &ph)?;
                Some(Msg::SyncReply { prev, ph, ents })
            }
            "ACK" => Some(Msg::Ack {
                term: u("term")?,
                n: u("n")? as usize,
                h: s("h")?,
                inc: s("inc")?,
                ctr: u("ctr")?,
            }),
            "NACK" => Some(Msg::Nack {
                term: u("term")?,
                have: u("have")? as usize,
                hterm: u("hterm")?,
                inc: s("inc")?,
            }),
            "HELLO" => Some(Msg::Hello {
                inc: s("inc")?,
                n: u("n")? as usize,
                tip: s("tip")?,
                hterm: u("hterm")?,
            }),
            "SYNC" => Some(Msg::Sync {
                n: u("n")? as usize,
                tip: s("tip")?,
            }),
            "DUP" => Some(Msg::Dup {
                incs: m
                    .get("incs")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default(),
            }),
            "REQ" => {
                self.on_req(src, m);
                None
            }
            "REJECT" => {
                if self.core.leader().as_deref() == Some(src) {
                    self.on_reject(m).map_err(|e| e.to_string())?;
                }
                None
            }
            "TOMB" => {
                let t = m
                    .get("tombs")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                self.take_tombs(src, &t);
                None
            }
            _ => None,
        };
        if let Some(msg) = msg {
            self.core.on_msg(src, msg, now);
            self.process();
        }
        Ok(())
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

    // ---- requests: changes, tasks and member changes, to the leader

    /// Send one of my changes to the leader (or take it, if I lead).
    pub fn send_change(&mut self, c: &Change) {
        let what = json!({"k": "change", "c": c.wire_json(), "task": self.tags.get(&c.cid)});
        let now = self.now();
        self.sent_change.insert((c.cid.clone(), c.v), now);
        self.route(&c.cid, what);
    }

    fn route(&mut self, rid: &str, what: Value) {
        let me = self.me.clone();
        match self.core.leader() {
            Some(l) if l == me && self.core.is_leader() => self.lead_take(&what, &me),
            Some(l) if l != me => {
                self.tell(&l, json!({"k": "REQ", "rid": rid, "what": what, "hops": 0}))
            }
            _ => {}
        }
    }

    fn on_req(&mut self, src: &str, m: &Value) {
        let Some(what) = m.get("what") else { return };
        if self.core.is_leader() {
            self.lead_take(what, src);
            return;
        }
        let hops = m.get("hops").and_then(Value::as_u64).unwrap_or(9);
        if let Some(l) = self.core.leader() {
            if l != self.me && l != src && hops < 2 {
                let mut f = m.clone();
                f["hops"] = json!(hops + 1);
                self.tell(&l, f);
            }
        }
    }

    /// The leader takes a request into its pool.
    fn lead_take(&mut self, what: &Value, from: &str) {
        let now = self.now();
        match what.get("k").and_then(Value::as_str).unwrap_or("") {
            "change" => {
                let Some(c) = Change::parse_valid(&what["c"], &self.members_json()) else {
                    return;
                };
                if self.core.rids.contains_key(&c.cid) || self.tombs.contains_key(&c.cid) {
                    return;
                }
                let first = self
                    .pool
                    .values()
                    .filter(|p| p.c.cid == c.cid)
                    .map(|p| p.first)
                    .fold(now, f64::min);
                let task = what.get("task").filter(|t| !t.is_null()).cloned();
                self.pool.retain(|k, _| k.0 != c.cid || k.1 > c.v);
                if !self.pool.keys().any(|k| k.0 == c.cid) {
                    self.pool.insert(
                        (c.cid.clone(), c.v),
                        PoolItem {
                            c,
                            task,
                            from: from.to_string(),
                            first,
                        },
                    );
                }
            }
            "task" => {
                let Some(rid) = what.get("rid").and_then(Value::as_str) else {
                    return;
                };
                let Ok(r) = serde_json::from_value::<Req>(what["req"].clone()) else {
                    return;
                };
                if !self.core.rids.contains_key(rid) {
                    self.ptasks
                        .entry(rid.to_string())
                        .or_insert((r, from.to_string()));
                }
            }
            "members" if !self.mops.contains(what) => self.mops.push(what.clone()),
            _ => {}
        }
    }

    /// Leader: turn pooled requests into log entries.
    pub fn lead_step(&mut self) -> Res<()> {
        if !self.core.is_leader() {
            return Ok(());
        }
        // member changes: one at a time, each a push (rule 6)
        while !self.mops.is_empty() {
            let op = self.mops.remove(0);
            let mut list = self.core.latest_members();
            let name = op["name"].as_str().unwrap_or("").to_string();
            match op["op"].as_str() {
                Some("add") => {
                    let key = op["key"].as_str().unwrap_or("").to_string();
                    if super::name_ok(&name)
                        && !list.iter().any(|x| x.0 == name || x.1 == key)
                        && !key.is_empty()
                    {
                        list.push((name, key));
                    }
                }
                Some("remove") => list.retain(|x| x.0 != name),
                _ => {}
            }
            if !list.is_empty() && list != self.core.latest_members() {
                self.core.change_members(list);
            }
        }
        let rids: Vec<String> = self.ptasks.keys().cloned().collect();
        for rid in rids {
            let Some((r, _)) = self.ptasks.shift_remove(&rid) else {
                continue;
            };
            if !self.core.rids.contains_key(&rid) {
                self.append_task(&rid, &r)?;
            }
        }
        let (mut more, mut rounds) = (true, 0);
        while more && rounds < 50 {
            more = false;
            rounds += 1;
            let mut keys: Vec<(String, i64)> = self.pool.keys().cloned().collect();
            keys.sort_by(|a, b| {
                self.pool[a]
                    .first
                    .partial_cmp(&self.pool[b].first)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for k in keys {
                let Some(it) = self.pool.get(&k) else {
                    continue;
                };
                let c = it.c.clone();
                if self.core.rids.contains_key(&c.cid) || self.tombs.contains_key(&c.cid) {
                    self.pool.shift_remove(&k);
                    continue;
                }
                let after_ok = match &c.after {
                    None => true,
                    Some(a) => self.core.rids.contains_key(a) || self.tombs.contains_key(a),
                };
                if !after_ok {
                    continue;
                }
                let tip = self.core.tip().to_string();
                if self.rejected.get(&k) == Some(&tip) {
                    continue;
                }
                if self.append_change(&k)? {
                    more = true;
                }
            }
        }
        Ok(())
    }

    fn entry_commit(
        &self,
        subject: &str,
        tree: &str,
        parents: &[&str],
        meta: &Value,
        who: Option<(&[String], i64)>,
    ) -> Res<String> {
        let ts = meta["ts"].as_i64().unwrap_or(0) / 1000;
        let date = format!("{ts} +0000");
        let (an, ae, ad) = match who {
            Some((w, t)) => (w[0].clone(), w[1].clone(), format!("{t} +0000")),
            None => (
                "clan sync".to_string(),
                "clan-sync@localhost".to_string(),
                date.clone(),
            ),
        };
        let env = [
            ("GIT_AUTHOR_NAME", an.as_str()),
            ("GIT_AUTHOR_EMAIL", ae.as_str()),
            ("GIT_AUTHOR_DATE", ad.as_str()),
            ("GIT_COMMITTER_NAME", "clan sync"),
            ("GIT_COMMITTER_EMAIL", super::folders::CLAN_COMMITTER),
            ("GIT_COMMITTER_DATE", date.as_str()),
        ];
        self.git
            .commit(tree, &gstate::entry_msg(subject, meta), parents, Some(&env))
    }

    fn append(
        &mut self,
        subject: &str,
        tree: &str,
        extra: &[&str],
        mut meta: Value,
        who: Option<(&[String], i64)>,
    ) -> Res<bool> {
        let tip = self.core.tip().to_string();
        let i = self.core.last() + 1;
        let ts = self.core.next_ts((wall() * 1000.0) as i64);
        meta["i"] = json!(i);
        meta["t"] = json!(self.core.term());
        meta["ts"] = json!(ts);
        let mut parents = vec![tip.as_str()];
        parents.extend_from_slice(extra);
        let sha = self.entry_commit(subject, tree, &parents, &meta, who)?;
        let rid = meta["rid"].as_str().unwrap_or("").to_string();
        meta["parent"] = json!(tip);
        let e = Ent {
            sha: sha.clone(),
            term: self.core.term(),
            rid,
            ts,
            meta,
        };
        let now = self.now();
        let ok = self.core.append(e, now);
        if ok {
            self.appended.insert(i, (wall(), sha));
        }
        self.process();
        Ok(ok)
    }

    fn append_task(&mut self, rid: &str, r: &Req) -> Res<bool> {
        let k = self.core.last();
        let ts = self.core.next_ts((wall() * 1000.0) as i64);
        let out = self.machine(k).apply(k + 1, rid, ts, r);
        let tree = self.git.tree(self.core.tip())?;
        let subject = format!(
            "{}: {} {} -> {}",
            r.task,
            r.agent,
            op_name(&r.op),
            out_name(&out)
        );
        let meta = json!({"rid": rid, "k": "task", "task": r, "out": out});
        self.append(&subject, &tree, &[], meta, None)
    }

    /// Try to append one pooled change; false if it does not fit (its author is told).
    fn append_change(&mut self, k: &(String, i64)) -> Res<bool> {
        let it = self.pool.get(k).expect("pooled");
        let (c, task, from) = (it.c.clone(), it.task.clone(), it.from.clone());
        let tip = self.core.tip().to_string();
        let tip_tree = self.git.tree(&tip)?;
        let new = c
            .patch_bytes()
            .ok()
            .and_then(|p| self.git.apply(&tip_tree, &p));
        let mut why = None;
        let mut check = None;
        match &new {
            None => why = Some("it does not apply to the log".to_string()),
            Some(t) if *t == tip_tree => why = Some("it changes nothing on the log".to_string()),
            Some(t) => {
                if let Some(big) = self.too_big(&tip_tree, t)? {
                    why = Some(big);
                } else if let Some(f) = self.check(t)? {
                    check = Some(f);
                }
            }
        }
        if why.is_some() || check.is_some() {
            self.rejected.insert(k.clone(), tip);
            let m = json!({"k": "REJECT", "cid": c.cid, "v": c.v, "check": check, "why": why});
            if from == self.me {
                self.on_reject(&m)?;
            } else {
                self.tell(&from, m);
            }
            return Ok(false);
        }
        let mut tree = new.expect("checked");
        let mut meta = json!({"rid": c.cid, "k": "change", "c": {
            "cid": c.cid, "v": c.v, "author": c.author, "agent": c.agent, "msg": c.msg, "who": c.who,
            "after": c.after, "time": c.time, "sig": c.sig, "patch_sha": c.patch_sha(),
        }});
        // The log decides who holds a task; task files only mirror it. A
        // change that would make a task file's status or owner disagree with
        // the log (after this entry) is refused, whoever sent it.
        let kk = self.core.last();
        let mut m = self.machine(kk);
        let tagged = task.as_ref().map(|t| {
            let epoch = t["epoch"].as_u64().unwrap_or(0);
            let op = if t["done"].as_bool().unwrap_or(false) {
                Op::Done { epoch }
            } else {
                Op::Patch { epoch }
            };
            let agent = t["agent"]
                .as_str()
                .filter(|a| !a.is_empty())
                .unwrap_or(&c.agent)
                .to_string();
            let r = Req {
                task: t["task"].as_str().unwrap_or("").to_string(),
                agent,
                op,
            };
            let ts = self.core.next_ts((wall() * 1000.0) as i64);
            let out = m.apply(kk + 1, &c.cid, ts, &r);
            (r, out)
        });
        if tagged.as_ref().is_none_or(|(_, o)| o.ok()) {
            if let Some(why) = self.mirror_lie(&tip_tree, &tree, &m)? {
                self.rejected.insert(k.clone(), tip);
                let m = json!({"k": "REJECT", "cid": c.cid, "v": c.v, "why": why, "final": true});
                if from == self.me {
                    self.on_reject(&m)?;
                } else {
                    self.tell(&from, m);
                }
                return Ok(false);
            }
        }
        if let Some((r, out)) = tagged {
            if !out.ok() {
                tree = tip_tree; // the zombie's edits do not land (rule 7)
            }
            meta["task"] = json!(r);
            meta["out"] = json!(out);
        }
        self.pool.shift_remove(k);
        self.append(&c.msg, &tree, &[], meta, Some((&c.who, c.time)))
    }

    /// Why the change `base` -> `tree` makes a task file claim what the task
    /// state `m` does not (status or owner), if it does. Only task files whose
    /// status or owner the change touches are looked at.
    fn mirror_lie(&self, base: &str, tree: &str, m: &Machine) -> Res<Option<String>> {
        let fields = |b: Option<Vec<u8>>| -> Option<(String, String, String)> {
            let f = clan_sdk::ClanFile::from_bytes(b?).ok()?;
            let d: serde_yaml::Value =
                serde_yaml::from_slice(&f.read_entry("shared/data.yaml").ok()?).ok()?;
            let s = |k: &str| match d.get(k) {
                Some(serde_yaml::Value::String(s)) => s.trim().to_string(),
                Some(serde_yaml::Value::Null) | None => String::new(),
                Some(v) => serde_yaml::to_string(v)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            };
            let task = s("task");
            if task.is_empty() {
                return None;
            }
            let owner = match s("owner").as_str() {
                "" | "none" | "~" | "null" => "none".to_string(),
                o => o.to_string(),
            };
            Some((task, s("status").to_lowercase(), owner))
        };
        for p in self.git.files(base, tree)? {
            if !p.ends_with(".clan") {
                continue;
            }
            let Some((id, status, owner)) = fields(self.blob(tree, &p)) else {
                continue;
            };
            let before = fields(self.blob(base, &p));
            if before
                .as_ref()
                .is_some_and(|(i, s, o)| *i == id && *s == status && *o == owner)
            {
                continue;
            }
            let t = m.tasks.get(&id).cloned().unwrap_or_default();
            if let Some(why) = tasks::mirror_refusal(&p, &id, &status, &owner, &t) {
                return Ok(Some(why));
            }
        }
        Ok(None)
    }

    /// Rule 10: a change whose files GitHub would refuse is refused here.
    fn too_big(&self, base: &str, tree: &str) -> Res<Option<String>> {
        let out = self
            .git
            .run(&["diff-tree", "-r", "-z", "--no-renames", base, tree])?;
        let mut it = out.split('\0');
        while let (Some(meta), Some(path)) = (it.next(), it.next()) {
            let blob = meta.split_whitespace().nth(3).unwrap_or("");
            if blob.chars().all(|c| c == '0') || blob.is_empty() {
                continue;
            }
            let n: u64 = self
                .git
                .run(&["cat-file", "-s", blob])
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            if n > MAX_BLOB {
                return Ok(Some(format!(
                    "{path} is {} MB; GitHub refuses files over 100 MB",
                    n >> 20
                )));
            }
        }
        Ok(None)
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
                let why = m.get("why").and_then(Value::as_str).unwrap_or("");
                if let Some(chk) = check {
                    let text: String = chk
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| chk.to_string())
                        .chars()
                        .take(500)
                        .collect();
                    self.drop_changes(&n, i, &format!("the check failed:\n{text}\n"))?;
                } else if why.contains("GitHub refuses")
                    || m.get("final").and_then(Value::as_bool) == Some(true)
                {
                    self.drop_changes(&n, i, why)?;
                } else {
                    let bump: HashSet<String> = [cid.to_string()].into();
                    self.sync(&bump)?;
                }
                return Ok(());
            }
        }
        Ok(())
    }

    /// Leader, after each fetch: import foreign commits on main, mirror the
    /// log to main, read members' boxes.
    fn leader_git(&mut self) -> Res<()> {
        if let Some(gm) = self.g_main.clone() {
            let tip = self.core.tip().to_string();
            let ours = gm == tip
                || self.core.rids.contains_key(&format!("main:{gm}"))
                || self.git.is_ancestor(&gm, &tip);
            if !ours {
                self.import_foreign(&gm)?;
            }
        }
        self.mirror()?;
        let names: Vec<String> = self
            .members
            .iter()
            .map(|x| x.0.clone())
            .filter(|n| *n != self.me)
            .collect();
        for n in names {
            let Some(r) = self.git.rev(&format!("{LOCAL}r/box/{n}")) else {
                continue;
            };
            if self.box_seen.get(&n) == Some(&r) {
                continue;
            }
            self.box_seen.insert(n.clone(), r.clone());
            let b: Option<Value> = self
                .git
                .run(&["cat-file", "blob", &format!("{r}:box.json")])
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok());
            let Some(b) = b.filter(|b| b["v"] == json!(2)) else {
                continue;
            };
            if let Some(t) = b.get("tombs").and_then(Value::as_object).cloned() {
                self.take_tombs(&n, &t);
            }
            for w in b
                .get("reqs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                self.lead_take(&w, &n);
            }
        }
        Ok(())
    }

    /// A commit somebody pushed to main directly becomes a log entry: a
    /// merge of it into the log. Committed entries are never dropped (RW-S1).
    fn import_foreign(&mut self, gm: &str) -> Res<()> {
        let tip = self.core.tip().to_string();
        let Some(base) = self
            .git
            .run_ok(&["merge-base", &tip, gm], &[0, 1])
            .ok()
            .filter(|x| x.0 == 0)
            .map(|x| x.1)
        else {
            self.once(
                format!("unrelated|{gm}"),
                format!(
                    "ALARM: {} on GitHub has history unrelated to the clan log; not importing it",
                    self.sess.branch
                ),
            );
            return Ok(());
        };
        let (tt, gt, bt) = (
            self.git.tree(&tip)?,
            self.git.tree(gm)?,
            self.git.tree(&base)?,
        );
        let (merged, bad) = self.git.merge(&bt, &tt, &gt)?;
        let tree = if bad.is_empty() {
            merged
        } else {
            self.say(format!(
                "ALARM: a commit pushed to {} directly ({}) clashes with the clan log in {}; the log's version of those files is kept",
                self.sess.branch,
                &gm[..gm.len().min(8)],
                bad.join(", ")
            ));
            tt
        };
        let subj = self
            .git
            .run(&["log", "-1", "--format=%s", gm])
            .unwrap_or_default();
        let meta = json!({"rid": format!("main:{gm}"), "k": "foreign", "main": gm, "clash": bad});
        let subject = format!(
            "import {} pushed to {}: {}",
            &gm[..gm.len().min(8)],
            self.sess.branch,
            first_line(&subj, 60)
        );
        if self.append(&subject, &tree, &[gm], meta, None)? {
            self.say(format!(
                "imported {} (pushed to {} directly)",
                &gm[..gm.len().min(8)],
                self.sess.branch
            ));
        }
        Ok(())
    }

    /// Fast-forward main on GitHub to the part of the log GitHub holds.
    fn mirror(&mut self) -> Res<()> {
        let Some(l) = &self.core.lead else {
            return Ok(());
        };
        let k = l.g_len.min(self.core.commit).min(self.core.last());
        let target = self.core.log[k].sha.clone();
        if self.mirroring || self.g_main.as_deref() == Some(target.as_str()) {
            return Ok(());
        }
        if let Some(gm) = &self.g_main {
            if !self.git.is_ancestor(gm, &target) {
                return Ok(()); // foreign commits first, or main is ahead: the next fetch sorts it out
            }
        }
        self.mirroring = true;
        let (git, tx, exp) = (self.git.clone(), self.ev_tx.clone(), self.g_main.clone());
        let rf = format!("refs/heads/{}", self.sess.branch);
        std::thread::spawn(move || {
            let r = cas_push(&git, &target, exp.as_deref(), &rf);
            let err = match r {
                CasResult::Ok { .. } => None,
                CasResult::Stale => Some("stale".to_string()),
                CasResult::Refused(e) | CasResult::Unknown(e) => Some(e),
            };
            let _ = tx.send(Ev::Mirrored { tip: target, err });
        });
        Ok(())
    }

    // ---- the committed log

    /// The committed prefix grew to `k`: land changes, answer requests,
    /// move the folders.
    fn on_commit(&mut self, k: usize) {
        let k = k.min(self.core.last());
        if k <= self.applied && self.main.is_some() {
            return;
        }
        let start = if self.main.is_none() {
            1
        } else {
            self.applied + 1
        };
        let live = self.main.is_some();
        for i in start..=k {
            let e = self.core.log[i].clone();
            self.committed_entry(i, &e, live);
        }
        self.applied = k;
        let sha = self.core.log[k].sha.clone();
        if self.main.as_deref() != Some(sha.as_str()) {
            self.main = Some(sha);
            self.dirty_main = true;
        }
        let landed = &self.landed;
        self.pool.retain(|kk, _| !landed.contains_key(&kk.0));
        self.out_reqs
            .retain(|r, _| !self.core.rids.get(r).is_some_and(|i| *i <= k));
    }

    fn committed_entry(&mut self, i: usize, e: &Ent, live: bool) {
        let kind = e.meta["k"].as_str().unwrap_or("");
        if let Some((t0, sha)) = self.appended.remove(&i) {
            if sha == e.sha {
                let ms = (wall() - t0) * 1000.0;
                self.push_lat(
                    json!({"at": "leader", "rid": e.rid, "ms": ms.round(), "how": self.core.how}),
                );
            }
        }
        match kind {
            "change" => {
                let c = &e.meta["c"];
                let cid = c["cid"].as_str().unwrap_or("").to_string();
                let author = c["author"].as_str().unwrap_or("").to_string();
                let agent = c["agent"].as_str().unwrap_or("");
                let msg = c["msg"].as_str().unwrap_or("");
                let ok = e
                    .meta
                    .get("out")
                    .map(|o| o["out"] != json!("rejected"))
                    .unwrap_or(true);
                if live {
                    let key = self.member_key(&author).unwrap_or_default();
                    let body = vec![
                        json!("change"),
                        c["cid"].clone(),
                        c["v"].clone(),
                        c["author"].clone(),
                        c["agent"].clone(),
                        c["msg"].clone(),
                        c["who"].clone(),
                        c["patch_sha"].clone(),
                        c["after"].clone(),
                        c["time"].clone(),
                    ];
                    if !verify(&key, c["sig"].as_str().unwrap_or(""), &body) {
                        self.say(format!(
                            "ALARM: entry {} carries a change {author} did not sign",
                            &e.sha[..8]
                        ));
                    }
                }
                if !ok && author == self.me {
                    let why = e.meta["out"]["why"]
                        .as_str()
                        .unwrap_or("not yours")
                        .to_string();
                    let task = e.meta["task"]["task"].as_str().unwrap_or("").to_string();
                    let names: Vec<String> = self.folders.keys().cloned().collect();
                    for n in names {
                        if let Some(p) = self.folders[&n].pending.iter().position(|x| x.cid == cid)
                        {
                            let _ = self.drop_changes(
                                &n,
                                p,
                                &format!("the task {task} refused it ({why})"),
                            );
                            break;
                        }
                    }
                }
                self.landed.insert(cid.clone(), e.sha.clone());
                if live {
                    let mut line = format!(
                        "{} {} by {author}{}: {}",
                        if ok { "committed" } else { "refused" },
                        &e.sha[..8],
                        if agent.is_empty() {
                            String::new()
                        } else {
                            format!("/{agent}")
                        },
                        first_line(msg, 70)
                    );
                    if author == self.me {
                        if let Some(t0) = self.submitted.remove(&cid) {
                            let ms = (wall() - t0) * 1000.0;
                            line += &format!("  ({ms:.0} ms after submit)");
                            self.push_lat(json!({"at": "author", "rid": cid, "ms": ms.round()}));
                        }
                    }
                    self.say(line);
                }
            }
            "task" if live => {
                let subj = format!(
                    "task {}: {} {} -> {}",
                    e.meta["task"]["task"].as_str().unwrap_or(""),
                    e.meta["task"]["agent"].as_str().unwrap_or(""),
                    e.meta["task"]["op"].as_str().unwrap_or(""),
                    e.meta["out"]["out"].as_str().unwrap_or("")
                );
                self.say(subj);
            }
            _ => {}
        }
    }

    fn push_lat(&mut self, v: Value) {
        self.lat.push_back(v);
        if self.lat.len() > 200 {
            self.lat.pop_front();
        }
    }

    // ---- commands from the CLI

    fn wait_for(&mut self, out: &str, w: W, secs: f64) {
        let now = self.now();
        self.waiters.push(Waiter {
            out: out.to_string(),
            w,
            deadline: now + secs,
            t0: wall(),
            held: 0,
        });
    }

    fn answer(&self, out: &str, v: Value) {
        let _ = self.h.save(&format!("inbox/{out}.out"), &v);
    }

    /// Answer the commands whose entries are now committed.
    fn check_waiters(&mut self) {
        if self.waiters.is_empty() {
            return;
        }
        let now = self.now();
        let k = self.core.commit;
        let ws = std::mem::take(&mut self.waiters);
        let mut keep = vec![];
        for mut w in ws {
            // committed, but the folders are not on it yet (that is the next
            // local step, a moment away): answer after, so the files the
            // caller sees match the answer
            if self.dirty_main && !self.hand_paused && w.held < 20 {
                w.held += 1;
                keep.push(w);
                continue;
            }
            let done: Option<Value> = match &w.w {
                W::Task { rid, task } => match self.core.rids.get(rid) {
                    Some(i) if *i <= k => {
                        let m = self.machine(k);
                        m.answer(rid).map(|a| {
                            let epoch = match &a {
                                tasks::Answer::Yours { epoch } | tasks::Answer::Finished { epoch } => json!(epoch),
                                tasks::Answer::Recorded(
                                    tasks::Outcome::Yours { epoch }
                                    | tasks::Outcome::Landed { epoch }
                                    | tasks::Outcome::Done { epoch },
                                ) => json!(epoch),
                                _ => Value::Null,
                            };
                            let ms = ((wall() - w.t0) * 1000.0).round();
                            json!({"ok": a.text(task), "yes": a.ok(), "epoch": epoch, "rid": rid, "ms": ms})
                        })
                    }
                    _ => None,
                },
                W::Change { cid, note } => {
                    if let Some(sha) = self.landed.get(cid) {
                        let i = self.core.rids.get(cid).copied().unwrap_or(0);
                        let ok = self
                            .core
                            .log
                            .get(i)
                            .map(|e| {
                                e.meta
                                    .get("out")
                                    .map(|o| o["out"] != json!("rejected"))
                                    .unwrap_or(true)
                            })
                            .unwrap_or(true);
                        let ms = ((wall() - w.t0) * 1000.0).round();
                        Some(if ok {
                            json!({"ok": format!("{note}\ncommitted {} ({ms} ms)", &sha[..8]), "yes": true, "ms": ms, "cid": cid, "commit": sha})
                        } else {
                            json!({"err": format!("{note}\nrefused: {}", self.core.log[i].meta["out"]["why"].as_str().unwrap_or("not yours")), "refused": true, "cid": cid})
                        })
                    } else if self.tombs.contains_key(cid)
                        && !self.all_pending().iter().any(|c| c.cid == *cid)
                    {
                        let why = match self.back_why.get(cid) {
                            Some(w) => format!("refused: {w}"),
                            None => "see the clan sync run window".to_string(),
                        };
                        Some(
                            json!({"err": format!("{note}\n{cid} was taken back ({why}); its edits are still in your folder"), "refused": true, "cid": cid}),
                        )
                    } else {
                        None
                    }
                }
                W::MemberAdd { name } => {
                    let v = self.known.get(&self.last_valid);
                    v.filter(|o| o.members.iter().any(|x| x.0 == *name)).map(|o| {
                        json!({"ok": serde_json::to_string(&json!({"rev": self.last_valid, "s": o})).unwrap_or_default()})
                    })
                }
                W::MemberRemove { name, leave } => {
                    let v = self.known.get(&self.last_valid);
                    let gone = v.is_some_and(|o| !o.members.iter().any(|x| x.0 == *name));
                    if gone && *leave {
                        self.stop = true;
                    }
                    gone.then(|| json!({"ok": format!("{name} is no longer a member")}))
                }
            };
            match done {
                Some(v) => self.answer(&w.out, v),
                None if now > w.deadline => {
                    let rid = match &w.w {
                        W::Task { rid, .. } => format!(" Retry with --rid {rid}: it is answered from the log, never done twice."),
                        _ => String::new(),
                    };
                    self.answer(&w.out, json!({"err": format!("no answer yet: it may still be committed.{rid}"), "unknown": true}));
                }
                None => keep.push(w),
            }
        }
        keep.extend(std::mem::take(&mut self.waiters));
        self.waiters = keep;
        if self
            .waiters
            .iter()
            .any(|w| matches!(w.w, W::MemberAdd { .. } | W::MemberRemove { .. }))
            && now - self.last_poll > 1.0
        {
            self.again = true;
        }
    }

    /// Re-send what the leader has not taken yet: on a new leader at once,
    /// otherwise now and then.
    fn resend(&mut self) {
        let now = self.now();
        let leader = self.core.leader();
        // a new leader, or the same one after a restart (a new term): what
        // the old one had not committed may be gone with it
        let key = leader
            .as_ref()
            .map(|l| format!("{l}@{}", self.core.d.hterm));
        let force = key != self.last_leader;
        if force {
            self.last_leader = key;
        }
        if leader.is_none() {
            return;
        }
        for c in self.all_pending() {
            if self.landed.contains_key(&c.cid) || self.core.rids.contains_key(&c.cid) {
                continue;
            }
            let last = self
                .sent_change
                .get(&(c.cid.clone(), c.v))
                .copied()
                .unwrap_or(0.0);
            if force || now - last > 15.0 {
                self.send_change(&c);
            }
        }
        let due: Vec<(String, Value)> = self
            .out_reqs
            .iter()
            .filter(|(r, (_, t))| !self.core.rids.contains_key(*r) && (force || now - t > 5.0))
            .map(|(r, (w, _))| (r.clone(), w.clone()))
            .collect();
        for (rid, what) in due {
            self.out_reqs.insert(rid.clone(), (what.clone(), now));
            self.route(&rid, what);
        }
    }

    /// One command from the CLI; None when the answer comes later.
    pub fn request(&mut self, out: &str, req: &Value) -> Res<Option<String>> {
        let s = |k: &str| req.get(k).and_then(Value::as_str).map(String::from);
        let cmd = s("cmd").ok_or_else(|| err("'cmd'"))?;
        let secs = req
            .get("wait_secs")
            .and_then(Value::as_f64)
            .unwrap_or(120.0);
        match cmd.as_str() {
            "seat_add" => {
                return self
                    .seat_add(&s("name").unwrap_or_default(), s("path").as_deref())
                    .map(Some)
            }
            "seat_remove" => {
                return self
                    .seat_remove(
                        &s("name").unwrap_or_default(),
                        req.get("force").and_then(Value::as_bool).unwrap_or(false),
                    )
                    .map(Some)
            }
            "members" => return Ok(Some(serde_json::to_string(&self.members)?)),
            "member_add" | "member_remove" | "leave" => {
                let name = if cmd == "leave" {
                    self.me.clone()
                } else {
                    s("name").unwrap_or_default()
                };
                let add = cmd == "member_add";
                if add {
                    let key = s("key").unwrap_or_default();
                    if !super::name_ok(&name) {
                        return fail("a name must be lower-case letters, digits and dashes");
                    }
                    if self.members.iter().any(|x| x.0 == name || x.1 == key) {
                        return fail(format!("{name:?} (or that key) is already a member"));
                    }
                } else if !self.members.iter().any(|x| x.0 == name) {
                    return fail(format!("{name} is not a member"));
                }
                if !add && self.members.len() == 1 {
                    return fail("you are the only member; clan sync leave --force removes this clone's files");
                }
                let rid = format!("members:{}", super::token_hex(6));
                let what = json!({"k": "members", "op": if add { "add" } else { "remove" }, "name": name, "key": s("key")});
                self.out_reqs
                    .insert(rid.clone(), (what.clone(), self.now()));
                self.route(&rid, what);
                let w = if add {
                    W::MemberAdd { name }
                } else {
                    W::MemberRemove {
                        name,
                        leave: cmd == "leave",
                    }
                };
                self.wait_for(out, w, secs);
                return Ok(None);
            }
            "task_status" if req.get("json").and_then(Value::as_bool) == Some(true) => {
                return self.task_status_json(s("task").as_deref()).map(Some)
            }
            "task_status" => return self.task_status(s("task").as_deref()).map(Some),
            "task" => {
                let task = s("task").ok_or_else(|| err("which task?"))?;
                let agent = s("agent")
                    .filter(|a| !a.is_empty())
                    .unwrap_or_else(|| self.me.clone());
                let epoch = req.get("epoch").and_then(Value::as_u64);
                let need = || {
                    epoch.ok_or_else(|| {
                        err("--epoch is needed (the epoch you were told the task is yours at)")
                    })
                };
                let op = match s("op").as_deref() {
                    Some("claim") => Op::Claim {
                        lease: req.get("lease").and_then(Value::as_i64),
                    },
                    Some("takeover") => Op::Takeover { from: need()? },
                    Some("done") => Op::Done { epoch: need()? },
                    Some("release") => Op::Release { epoch: need()? },
                    Some("beat") | Some("patch") => Op::Patch { epoch: need()? },
                    _ => return fail("unknown task operation"),
                };
                let rid = s("rid")
                    .filter(|r| !r.is_empty())
                    .unwrap_or_else(|| format!("{}:{}", self.me, super::token_hex(8)));
                let r = Req {
                    task: task.clone(),
                    agent,
                    op,
                };
                let what = json!({"k": "task", "rid": rid, "req": r});
                if !self.core.rids.contains_key(&rid) {
                    self.out_reqs
                        .insert(rid.clone(), (what.clone(), self.now()));
                    self.route(&rid, what);
                }
                self.wait_for(out, W::Task { rid, task }, secs);
                return Ok(None);
            }
            _ => {}
        }
        let seat = self.folder_of(s("top").as_deref())?;
        if self.folders[&seat].stuck {
            return fail(format!(
                "seat {seat} has a hand-made git commit; see the clan sync run window"
            ));
        }
        if cmd == "submit" {
            let task = s("task").map(|t| {
                json!({"task": t, "epoch": req.get("epoch").and_then(Value::as_u64).unwrap_or(0), "done": req.get("done").and_then(Value::as_bool).unwrap_or(false)})
            });
            let only: Option<Vec<String>> = req.get("only").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            });
            let (cid, files, skipped) = self.submit(
                &seat,
                &s("msg").ok_or_else(|| err("'msg'"))?,
                &s("agent").unwrap_or_default(),
                req.get("force").and_then(Value::as_bool).unwrap_or(false),
                task,
                only.as_deref(),
            )?;
            let shown: Vec<&str> = files.iter().take(8).map(String::as_str).collect();
            let mut text = format!(
                "submitted {cid} ({}{})",
                shown.join(", "),
                if files.len() > 8 { " ..." } else { "" }
            );
            if !skipped.is_empty() {
                text = format!("{}\n{text}", super::folders::not_sent(&skipped));
            }
            if req.get("wait").and_then(Value::as_bool).unwrap_or(false) {
                self.wait_for(out, W::Change { cid, note: text }, secs);
                return Ok(None);
            }
            return Ok(Some(text));
        }
        if cmd == "changed" {
            return self.changed(&seat).map(Some);
        }
        let theirs: Vec<String> = req
            .get("theirs")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        if !theirs.is_empty() {
            return self.take_theirs(&seat, &theirs).map(Some);
        }
        self.resolve(&seat).map(Some)
    }

    /// `task_status` for programs: `{task: {owner, epoch, done, quiet, lease, stale}}`.
    fn task_status_json(&mut self, task: Option<&str>) -> Res<String> {
        Ok(serde_json::to_string(&self.task_map(task))?)
    }

    /// The committed task state: `{task: {owner, epoch, done, quiet, lease, stale}}`.
    fn task_map(&mut self, task: Option<&str>) -> serde_json::Map<String, Value> {
        let k = self.core.commit;
        let m = self.machine(k);
        let last_ts = self.core.log.get(k).map(|e| e.ts).unwrap_or(0);
        let mut all = serde_json::Map::new();
        for (name, t) in &m.tasks {
            if task.is_some_and(|x| x != name) {
                continue;
            }
            let quiet = (last_ts - t.act) / 1000;
            all.insert(
                name.clone(),
                json!({"owner": t.owner, "epoch": t.epoch, "done": t.done, "quiet": quiet, "lease": t.lease, "act": t.act,
                       "stale": t.owner.is_some() && !t.done && quiet >= t.lease}),
            );
        }
        all
    }

    fn task_status(&mut self, task: Option<&str>) -> Res<String> {
        let k = self.core.commit;
        let m = self.machine(k);
        let last_ts = self.core.log.get(k).map(|e| e.ts).unwrap_or(0);
        let mut lines = vec![];
        for (name, t) in &m.tasks {
            if task.is_some_and(|x| x != name) {
                continue;
            }
            let state = match (&t.owner, t.done) {
                (Some(o), true) => format!("done by {o} (epoch {})", t.epoch),
                (Some(o), false) => {
                    let quiet = (last_ts - t.act) / 1000;
                    format!(
                        "{o} holds it (epoch {}), quiet {quiet} s of its {} s lease{}",
                        t.epoch,
                        t.lease,
                        if quiet >= t.lease { ": STALE" } else { "" }
                    )
                }
                (None, _) => format!("open (epoch {})", t.epoch),
            };
            lines.push(format!("{name}: {state}"));
        }
        if lines.is_empty() {
            lines.push(match task {
                Some(t) => format!("{t}: open (never claimed)"),
                None => "no tasks in the log yet".to_string(),
            });
        }
        Ok(lines.join("\n"))
    }

    /// Everything that touches local git state, once per wake-up.
    pub fn local_step(&mut self, now: f64) -> Res<()> {
        if self.main.is_none() {
            return Ok(());
        }
        self.move_branch()?;
        // paused (a hand-made commit clan cannot undo is in the way): answer
        // every request with why, so no command waits for an answer
        let paused = self.hand_paused;
        let mut names: Vec<String> = std::fs::read_dir(self.h.path("inbox"))?
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().to_string()))
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let p = self.h.path(&format!("inbox/{n}"));
            let req = self.h.load(&format!("inbox/{n}"));
            let _ = std::fs::remove_file(&p);
            let stem = n[..n.len() - 5].to_string();
            let out = match req.ok_or_else(|| err("bad request")).and_then(|r| {
                if paused {
                    fail("PAUSED: a git commit made by hand is in the way; clan sync status (or its log) says how to undo it")
                } else {
                    self.request(&stem, &r)
                }
            }) {
                Ok(Some(s)) => json!({ "ok": s }),
                Ok(None) => continue,
                Err(e) => json!({ "err": e.to_string() }),
            };
            self.h.save(&format!("inbox/{stem}.out"), &out)?;
        }
        if self.dirty_main {
            // paused, or main has not caught up with this clone yet: leave
            // the folders alone
            return Ok(());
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
        Ok(())
    }

    /// Move the local branch to the committed log without touching files
    /// (they are updated by sync).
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
            if cur != self.sess.branch {
                return fail(format!(
                    "you switched away from '{}'; switch back and run clan sync run again",
                    self.sess.branch
                ));
            }
            let head = head.unwrap_or_default();
            let git = self.git.clone();
            match super::folders::ahead(&git, &head, &main)? {
                super::folders::Ahead::Behind => {
                    git.run(&[
                        "update-ref",
                        &format!("refs/heads/{}", self.sess.branch),
                        &main,
                        &head,
                    ])?;
                    git.run(&["read-tree", &main])?;
                }
                // main has not caught up with this clone yet: leave the
                // folders alone until it has
                super::folders::Ahead::Waiting => return Ok(()),
                super::folders::Ahead::Hand(base, n) => {
                    let branch = self.sess.branch.clone();
                    let what =
                        self.undo_hand_commit("", &git, (&base, n, &head), &main, Some(&branch))?;
                    self.say(format!(
                        "{what}. Send them with: clan sync submit -m \"...\"  (never git commit here)"
                    ));
                }
                super::folders::Ahead::Unknown => {
                    self.hand_paused = true;
                    self.once(
                        format!("commit|{head}"),
                        "PAUSED: you made a git commit yourself, on a history clan does not know. Undo it but keep the edits with:  git reset --soft HEAD~1\n          then use: clan sync submit -m \"...\"",
                    );
                    return Ok(());
                }
            }
        }
        self.hand_paused = false;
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

    /// Backstop: put my open requests in git when I cannot reach the leader.
    fn publish(&mut self, now: f64) -> Res<()> {
        if self.publishing || now < self.box_at {
            return Ok(());
        }
        let near = self
            .core
            .leader()
            .is_some_and(|l| self.links.contains_key(&l) || l == self.me);
        let pending: Vec<Change> = self
            .all_pending()
            .into_iter()
            .filter(|c| !self.core.rids.contains_key(&c.cid))
            .collect();
        let due = !near
            && pending
                .iter()
                .any(|c| now - self.seen_at.get(&c.cid).copied().unwrap_or(0.0) > 10.0);
        let prefix = format!("{}:", self.me);
        let mut mine: Vec<&String> = self
            .tombs
            .keys()
            .filter(|t| t.starts_with(&prefix))
            .collect();
        mine.sort();
        let state = super::pyjson::h(&[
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
        let reqs: Vec<Value> = pending
            .iter()
            .map(|c| json!({"k": "change", "c": c.wire_json(), "task": self.tags.get(&c.cid)}))
            .collect();
        let body = serde_json::to_vec(&json!({"v": 2, "reqs": reqs, "tombs": tombs}))?;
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
        let b = self.sess.budget as f64;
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

    pub fn write_status(&mut self, now: f64) -> Res<()> {
        let mut peers = serde_json::Map::new();
        for (n, _) in &self.members {
            if *n == self.me {
                continue;
            }
            let s = match self.links.get(n) {
                Some(l) => super::net::route(&l.conn),
                None => "not connected".to_string(),
            };
            peers.insert(n.clone(), json!(s));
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
        let g_len = match &self.core.lead {
            Some(l) => l.g_len,
            None => self.core.view.as_ref().map(|v| v.log_len).unwrap_or(0),
        };
        let leader = self.core.leader();
        let lv = self
            .core
            .view
            .as_ref()
            .map(|v| v.lease.clone())
            .unwrap_or_default();
        // the committed task state, for clan task list, clan next and clan
        // board (the log decides; task files only mirror it)
        let tasks = if self.main.is_some() {
            Value::Object(self.task_map(None))
        } else {
            Value::Null
        };
        let m = &self.folders[""];
        self.h.save(
            "status.json",
            &json!({
                "v": 2, "at": wall(), "pid": std::process::id(), "me": self.me, "branch": self.sess.branch, "peers": peers,
                "main": self.main, "leader": leader, "role": if self.core.is_leader() { "L" } else { "F" },
                "term": if self.core.is_leader() { self.core.term() } else { lv.term }, "hterm": self.core.d.hterm,
                "log": self.core.last(), "commit": self.core.commit, "g": g_len,
                "fast": self.core.is_leader() && self.core.fast_ok(now),
                "refused": self.core.lead.as_ref().and_then(|l| l.refused.clone()),
                "members": self.members.iter().map(|x| x.0.clone()).collect::<Vec<_>>(),
                "restored": self.core.restored && !self.core.synced,
                "pending": open(m), "blocked": m.blocked, "seats": seats, "lat": self.lat,
                "tasks": tasks, "tasks_commit": self.core.commit,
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
                            "ignored a bad message from {name} ({kind}: {})",
                            e.chars().take(120).collect::<String>()
                        ),
                    );
                }
                Ok(())
            }
            Ev::LinkUp { name, id, tx, conn } => {
                self.links.insert(name.clone(), Link { id, tx, conn });
                self.core.linked.insert(name.clone());
                self.say(format!("connected to {name}"));
                let h = self.core.hello();
                self.send_msg(&name, h);
                self.last_leader = None; // re-send what is waiting
                Ok(())
            }
            Ev::LinkDown { name, id } => {
                if self.links.get(&name).map(|l| l.id) == Some(id) {
                    self.links.remove(&name);
                    self.core.linked.remove(&name);
                    if !self.stop {
                        self.say(format!(
                            "lost the connection to {name}; working through git until it is back"
                        ));
                    }
                }
                Ok(())
            }
            Ev::PollSoon => {
                self.again = true;
                Ok(())
            }
            Ev::V03(key) => {
                let who = self
                    .members
                    .iter()
                    .find(|x| x.1 == key)
                    .map(|x| x.0.clone())
                    .unwrap_or_else(|| format!("{}...", &key[..key.len().min(8)]));
                self.once(format!("v03|{key}"), format!("{who} runs clan sync v0.3 (Python clansync), which cannot talk to v0.5: they need clan with protocol v0.5"));
                Ok(())
            }
            Ev::Stop => {
                self.stop = true;
                Ok(())
            }
            Ev::Fetched { started, err } => self.fetched(started, err),
            Ev::Cas {
                kind,
                state,
                sent,
                res,
                rev,
                obj,
            } => {
                self.cas_done(kind, state, sent, res, rev, *obj);
                Ok(())
            }
            Ev::Mirrored { tip, err } => {
                self.mirroring = false;
                match err {
                    None => {
                        self.g_main = Some(tip.clone());
                        let _ = self.git.run(&["update-ref", &format!("{LOCAL}main"), &tip]);
                    }
                    Some(e) if e == "stale" => self.again = true,
                    Some(e) => self.once(
                        format!("mirror|{}", tail(&e, 60)),
                        format!(
                            "could not update {} on GitHub: {}",
                            self.sess.branch,
                            tail(&e, 200)
                        ),
                    ),
                }
                Ok(())
            }
            Ev::Published { state, err } => {
                self.publishing = false;
                match err {
                    Some(e) => self.once(
                        format!("box|{}", tail(&e, 60)),
                        format!("could not send open changes through git: {}", tail(&e, 200)),
                    ),
                    None => {
                        self.last_git = self.now();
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
            match self.ev_rx.recv_timeout(left.min(Duration::from_millis(10))) {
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
            let ep = rt.block_on(super::net::bind_alpns(
                &self.sk,
                &[super::ALPN, super::ALPN_V03],
            ))?;
            let sh = Arc::new(super::net::Shared {
                me: self.me.clone(),
                members: std::sync::RwLock::new(self.members.clone()),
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
        // a first read of GitHub before anything else (rule 2: the fence)
        let started = self.now();
        let e = fetch(&self.git, &self.sess.branch)
            .err()
            .map(|e| e.to_string());
        if let Some(e) = &e {
            println!(
                "cannot reach git yet ({}); retrying in the background",
                tail(e, 120)
            );
        }
        if !self.known.contains_key(&self.sess.rev) {
            if let Some((obj, _)) = read_state(&self.git, &self.sess.rev) {
                self.members = obj.members.clone();
                self.known.insert(self.sess.rev.clone(), obj);
            } else {
                return fail("the session's state is not in this clone; check the remote (origin) and try again");
            }
        }
        let names: Vec<String> = self.members.iter().map(|x| x.0.clone()).collect();
        self.say(format!(
            "session of {}; you are {}; branch {} (clan sync protocol v0.5)",
            names.join(", "),
            self.me,
            self.sess.branch
        ));
        self.start_net()?;
        if e.is_none() {
            self.fetching = true;
            self.fetched(started, None)?;
        }
        let r = self.main_loop();
        self.shutdown();
        r?;
        match self.dup.take() {
            Some(why) => fail(why),
            None => Ok(()),
        }
    }

    fn main_loop(&mut self) -> Res<()> {
        let mut dialing: HashSet<String> = HashSet::new();
        let mut last_status = 0.0f64;
        let mut status_commit = usize::MAX;
        let mut last_tick = self.now();
        while !self.stop {
            let now = self.now();
            let gap = now - last_tick;
            last_tick = now;
            let w = wall();
            let wall_gap = w - self.wall_last.unwrap_or(w);
            self.wall_last = Some(w);
            if gap.max(wall_gap) > 20.0 {
                self.say(format!(
                    "woke up after {:.0} s; checking git first",
                    gap.max(wall_gap)
                ));
                if let (Some(rt), Some(ep)) = (&self.rt, &self.ep) {
                    let ep = ep.clone();
                    rt.spawn(async move { ep.network_change().await });
                }
                self.again = true;
            }
            if let (Some(rt), Some(ep), Some(sh)) = (&self.rt, &self.ep, &self.shared) {
                let mine = pub_hex(&self.sk);
                for (n, k) in self.members.clone() {
                    // the lower key dials
                    if n != self.me && !dialing.contains(&n) && mine < k {
                        dialing.insert(n.clone());
                        rt.spawn(super::net::dial_loop(ep.clone(), sh.clone(), n));
                    }
                }
            }
            let poll = 5.0;
            if !self.fetching && (self.again || now - self.last_poll > poll) {
                self.last_poll = now;
                self.start_fetch();
            }
            if let Err(e) = self.local_step(now) {
                self.once(format!("local|{e}"), format!("error: {e}"));
            }
            self.core.tick(now);
            self.process();
            if let Err(e) = self.lead_step() {
                self.once(format!("lead|{e}"), format!("could not append: {e}"));
            }
            self.resend();
            // the status (and its task state) first, so a command answered
            // below reads the state its answer is about
            if now - last_status > 1.0 || self.core.commit != status_commit {
                last_status = now;
                status_commit = self.core.commit;
                self.write_status(now)?;
            }
            self.check_waiters();
            if !self.all_pending().is_empty() {
                self.publish(now)?;
            }
            let t = if self.again && !self.fetching {
                0.02
            } else {
                0.1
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
        if self.core.is_leader() && self.dup.is_none() {
            self.say("handing over ...");
            let end = Instant::now() + Duration::from_secs(10);
            while self.core.lead.as_ref().is_some_and(|l| l.inflight) && Instant::now() < end {
                if let Ok(ev) = self.ev_rx.recv_timeout(Duration::from_millis(100)) {
                    self.handle(ev);
                }
            }
            let now = self.now();
            if self.core.release(now) {
                self.process();
                self.releasing = true;
                while self.releasing && Instant::now() < end + Duration::from_secs(5) {
                    match self.ev_rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(ev @ Ev::Cas { .. }) => {
                            self.handle(ev);
                            self.releasing = false;
                        }
                        Ok(ev) => self.handle(ev),
                        Err(_) => {}
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(300));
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
            format!("stopped. {left} of your changes are not committed yet; they will be sent when you run again.")
        } else {
            "stopped.".to_string()
        };
        self.say(msg);
    }
}

/// The task request an entry carries, if any.
pub fn entry_req(e: &Ent) -> Option<Req> {
    serde_json::from_value(e.meta.get("task")?.clone()).ok()
}

fn op_name(op: &Op) -> String {
    match op {
        Op::Claim { .. } => "claim".into(),
        Op::Takeover { from } => format!("takeover from epoch {from}"),
        Op::Patch { epoch } => format!("patch (epoch {epoch})"),
        Op::Done { epoch } => format!("done (epoch {epoch})"),
        Op::Release { epoch } => format!("release (epoch {epoch})"),
    }
}

fn out_name(o: &tasks::Outcome) -> String {
    use tasks::Outcome::*;
    match o {
        Yours { epoch } => format!("yours (epoch {epoch})"),
        Taken { owner } => format!("taken by {owner}"),
        Denied { why } => format!("denied: {why}"),
        Landed { epoch } => format!("landed (epoch {epoch})"),
        Done { epoch } => format!("done (epoch {epoch})"),
        Released { epoch } => format!("released (epoch {epoch})"),
        Rejected { why } => format!("rejected: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_push_results_are_classified_per_ref() {
        let r = "refs/clan/state";
        assert_eq!(
            classify(
                0,
                "To ../g\n \tabc:refs/clan/state\t[new reference]\nDone\n",
                "",
                r,
                "abc"
            ),
            CasResult::Ok { rev: "abc".into() }
        );
        assert_eq!(
            classify(
                0,
                "To ../g\n+\tabc:refs/clan/state\t1..2 (forced update)\nDone\n",
                "",
                r,
                "abc"
            ),
            CasResult::Ok { rev: "abc".into() }
        );
        assert_eq!(
            classify(
                1,
                "To ../g\n!\tabc:refs/clan/state\t[rejected] (stale info)\nDone\n",
                "",
                r,
                "abc"
            ),
            CasResult::Stale
        );
        assert!(matches!(
            classify(1, "To ../g\n!\tabc:refs/clan/state\t[remote rejected] (pre-receive hook declined)\nDone\n", "remote: no", r, "abc"),
            CasResult::Refused(_)
        ));
        // another ref's line does not decide this one
        assert!(matches!(
            classify(
                128,
                "!\tx:refs/heads/main\t[rejected] (stale info)\n",
                "fatal: the remote end hung up",
                r,
                "abc"
            ),
            CasResult::Unknown(_)
        ));
        assert!(matches!(
            classify(128, "", "fatal: unable to access", r, "abc"),
            CasResult::Unknown(_)
        ));
    }
}
