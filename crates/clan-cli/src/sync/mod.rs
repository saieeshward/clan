// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `clan sync`: several people and their agents edit one git repo at the
//! same time, over the internet. A port of Python clansync (CLAN sync
//! protocol v0.3) that talks to it: same wire protocol, tickets, signatures
//! and files on disk, so members may run either.
//!
//! ```text
//! clan sync create --name sai              start a session in this git repo
//! clan sync invite                         let one more person in
//! clan sync join TICKET --name shrey       join, inside your own clone of the same repo
//! clan sync run [--auto 5] [--check CMD]   stay connected and in sync; Ctrl-C to stop
//! clan sync submit -m "what I did" [--agent NAME]
//! clan sync status | resolve | leave [--force]
//! clan sync seat add AGENT [--path DIR]    one more folder, for a local agent
//! clan sync seat list | seat remove AGENT [--force]
//! ```

pub mod daemon;
pub mod durable;
pub mod git;
pub mod net;
pub mod proto;
pub mod pyjson;
pub mod tasks;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Subcommand, ValueEnum};
use indexmap::IndexMap;
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use git::Git;

pub type Res<T> = anyhow::Result<T>;

pub fn err(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::msg(msg.into())
}

pub fn fail<T>(msg: impl Into<String>) -> Res<T> {
    Err(err(msg))
}

pub const LEASE: f64 = 90.0;
pub const RENEW: f64 = 20.0;
pub const HB: f64 = 2.0;
pub const SILENT: f64 = 10.0;
pub const ALPN: &[u8] = b"clan-sync/1";
pub const ALPN_JOIN: &[u8] = b"clan-sync-join/1";
pub const MAX_FRAME: usize = 16 << 20;
pub const MAX_PATCH: usize = 8 << 20;
pub const R_LEASE: &str = "refs/clan/lease";
pub const R_SESSION: &str = "refs/clan/session";
pub const R_BOX: &str = "refs/clan/box/";
pub const LOCAL: &str = "refs/clan-sync/";

/// `[a-z0-9][a-z0-9-]{0,30}`, the whole string.
pub fn name_ok(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= 31
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// File names that look like secrets: refused by `submit` without `--force`.
pub fn secretish(path: &str) -> bool {
    // Python: (^|/)(\.env(\..*)?|id_(rsa|ed25519|ecdsa)|.*\.(pem|key|p12)|credentials(\.json)?|\.netrc)$
    let starts = std::iter::once(0).chain(path.match_indices('/').map(|(i, _)| i + 1));
    let one = |rest: &str| {
        rest == ".env"
            || rest.starts_with(".env.")
            || matches!(
                rest,
                "id_rsa"
                    | "id_ed25519"
                    | "id_ecdsa"
                    | "credentials"
                    | "credentials.json"
                    | ".netrc"
            )
            || [".pem", ".key", ".p12"].iter().any(|s| rest.ends_with(s))
    };
    starts.into_iter().any(|i| one(&path[i..]))
}

pub fn random(buf: &mut [u8]) {
    getrandom::fill(buf).expect("the system random source failed");
}

/// Python's `secrets.token_hex(n)`.
pub fn token_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    random(&mut b);
    hex::encode(b)
}

pub fn wall() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

// ---------------------------------------------------------------- keys and signatures

pub fn pub_hex(sk: &SecretKey) -> String {
    hex::encode(sk.public().as_bytes())
}

/// Sign `H(*body)`, as Python clansync's `sign(sk, *body)`.
pub fn sign(sk: &SecretKey, body: &[Value]) -> String {
    hex::encode(sk.sign(pyjson::h(body).as_bytes()).to_bytes())
}

pub fn verify(key: &str, sig: &str, body: &[Value]) -> bool {
    let (Ok(k), Ok(s)) = (hex::decode(key), hex::decode(sig)) else {
        return false;
    };
    let (Ok(k), Ok(s)) = (<[u8; 32]>::try_from(k), <[u8; 64]>::try_from(s)) else {
        return false;
    };
    let Ok(k) = PublicKey::from_bytes(&k) else {
        return false;
    };
    k.verify(pyjson::h(body).as_bytes(), &Signature::from_bytes(&s))
        .is_ok()
}

fn without(v: &Value, key: &str) -> Value {
    match v {
        Value::Object(m) => {
            let mut m = m.clone();
            m.remove(key);
            Value::Object(m)
        }
        x => x.clone(),
    }
}

/// A session (the member list) signed by `sk`.
pub fn signed_session(sk: &SecretKey, s: &Value) -> Value {
    let mut s = without(s, "sig");
    s["by"] = json!(pub_hex(sk));
    let sig = sign(sk, std::slice::from_ref(&s));
    s["sig"] = json!(sig);
    s
}

/// Is `s` a session signed by one of `signers`?
pub fn session_ok(s: &Value, signers: &[String]) -> bool {
    let Some(by) = s.get("by").and_then(Value::as_str) else {
        return false;
    };
    let sig = s.get("sig").and_then(Value::as_str).unwrap_or("");
    s.is_object() && signers.iter().any(|k| k == by) && verify(by, sig, &[without(s, "sig")])
}

pub fn members(s: &Value) -> Vec<(String, String)> {
    s.get("members")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// The join proof a joiner sends: it knows the ticket's secret and owns its key.
pub fn join_proof(secret: &str, key: &str) -> String {
    pyjson::h(&[json!("join"), json!(secret), json!(key)])
}

/// The six-digit code both sides of a join read to each other.
pub fn join_code(inviter: &str, joiner: &str, nonce: &str) -> String {
    let h = pyjson::h(&[json!("code"), json!(inviter), json!(joiner), json!(nonce)]);
    let n = u64::from_str_radix(&h[..12], 16).unwrap_or(0) % 1_000_000;
    format!("{n:06}")
}

// ---------------------------------------------------------------- changes

/// One submitted change. On the wire and in the pool without `base`/`tree`;
/// an open change of this machine keeps them.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Change {
    pub cid: String,
    pub v: i64,
    pub author: String,
    pub agent: String,
    pub msg: String,
    pub who: Vec<String>,
    pub patch: String,
    pub after: Option<String>,
    pub time: i64,
    pub sig: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

impl Change {
    pub fn wire(&self) -> Change {
        Change {
            base: None,
            tree: None,
            ..self.clone()
        }
    }

    pub fn wire_json(&self) -> Value {
        serde_json::to_value(self.wire()).unwrap_or(Value::Null)
    }

    pub fn patch_sha(&self) -> String {
        pyjson::sha256_hex(self.patch.as_bytes())
    }

    /// What the author signs.
    pub fn body(&self) -> Vec<Value> {
        vec![
            json!("change"),
            json!(self.cid),
            json!(self.v),
            json!(self.author),
            json!(self.agent),
            json!(self.msg),
            json!(self.who),
            json!(self.patch_sha()),
            json!(self.after),
            json!(self.time),
        ]
    }

    /// The patch: base64 of zlib of a git diff.
    pub fn patch_bytes(&self) -> Res<Vec<u8>> {
        use base64::Engine;
        let z = base64::engine::general_purpose::STANDARD.decode(&self.patch)?;
        unzlib(&z, 4 * MAX_FRAME)
    }

    /// A well-formed change, signed by the member it names as author.
    pub fn parse_valid(v: &Value, s: &Value) -> Option<Change> {
        let c: Change = serde_json::from_value(v.clone()).ok()?;
        let key = s.get("members")?.get(&c.author)?.as_str()?.to_string();
        let bad = |x: &str| x.contains(['<', '>', '\n', '\0']);
        let ok = c.cid.split(':').next() == Some(c.author.as_str())
            && c.patch.len() <= 2 * MAX_PATCH
            && c.who.len() == 2
            && !bad(&(c.who.concat() + &c.agent + &c.cid))
            && verify(&key, &c.sig, &c.body());
        ok.then(|| c.wire())
    }
}

pub fn zlib(b: &[u8], level: u32) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
    let _ = e.write_all(b);
    e.finish().unwrap_or_default()
}

pub fn unzlib(b: &[u8], limit: usize) -> Res<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(b)
        .take(limit as u64 + 1)
        .read_to_end(&mut out)?;
    if out.len() > limit {
        return fail("peer sent an oversized message");
    }
    Ok(out)
}

// ---------------------------------------------------------------- tickets

/// An invite ticket: urlsafe base64 (padded) of zlib of `{"ep", "k", "id"}`.
pub fn encode_ticket(ep: &str, k: &str, id: &str) -> String {
    use base64::Engine;
    let t = serde_json::to_string(&json!({"ep": ep, "k": k, "id": id})).unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE.encode(zlib(t.as_bytes(), 9))
}

/// (endpoint ticket, secret, session id).
pub fn decode_ticket(t: &str) -> Res<(String, String, String)> {
    use base64::Engine;
    let damaged = || err("that ticket is damaged; copy all of it");
    let t = t.trim();
    let raw = base64::engine::general_purpose::URL_SAFE
        .decode(t)
        .or_else(|_| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(t.trim_end_matches('='))
        })
        .map_err(|_| damaged())?;
    let v: Value = serde_json::from_slice(&unzlib(&raw, 1 << 20).map_err(|_| damaged())?)
        .map_err(|_| damaged())?;
    let f = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(damaged)
    };
    Ok((f("ep")?, f("k")?, f("id")?))
}

// ---------------------------------------------------------------- home: the state on disk

/// The clansync home: `<git common dir>/clan-sync`, shared with Python clansync.
pub struct Home {
    pub git: Git,
    pub dir: PathBuf,
}

impl Home {
    pub fn new(cwd: &Path) -> Res<Home> {
        let git = Git::new(cwd, "worktree.index")?;
        let dir = git.dir.clone();
        Ok(Home { git, dir })
    }

    pub fn path(&self, n: &str) -> PathBuf {
        self.dir.join(n)
    }

    pub fn load(&self, n: &str) -> Option<Value> {
        self.load_as(n)
    }

    pub fn load_as<T: serde::de::DeserializeOwned>(&self, n: &str) -> Option<T> {
        let b = std::fs::read(self.path(n)).ok()?;
        serde_json::from_slice(&b).ok()
    }

    /// Write atomically, readable by this user only.
    pub fn save<T: Serialize>(&self, n: &str, obj: &T) -> Res<()> {
        use std::io::Write;
        let tmp = self.path(&format!("{n}.tmp"));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(serde_json::to_string(obj)?.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        std::fs::rename(&tmp, self.path(n))?;
        Ok(())
    }

    pub fn key(&self) -> Res<SecretKey> {
        let hexkey = self
            .load("key.json")
            .and_then(|k| k.get("secret").and_then(Value::as_str).map(String::from));
        let hexkey = match hexkey {
            Some(k) => k,
            None => {
                let mut b = [0u8; 32];
                random(&mut b);
                let k = hex::encode(b);
                self.save("key.json", &json!({ "secret": k }))?;
                k
            }
        };
        let b: [u8; 32] = hex::decode(hexkey.trim())
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| err("key.json is damaged"))?;
        Ok(SecretKey::from_bytes(&b))
    }

    /// The status of a running daemon in this clone, if there is one.
    pub fn running(&self) -> Option<Value> {
        let st = self.load("status.json")?;
        let at = st.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        if wall() - at > 60.0 {
            return None;
        }
        let pid = st.get("pid").and_then(Value::as_i64)?;
        pid_alive(pid).then_some(st)
    }
}

#[cfg(unix)]
fn pid_alive(pid: i64) -> bool {
    // SAFETY: kill with signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(not(unix))]
fn pid_alive(_pid: i64) -> bool {
    true
}

pub fn push(git: &Git, refspecs: &[String], leases: &[(&str, Option<&str>)]) -> Res<()> {
    // Never put '+' in these refspecs: it silently switches --force-with-lease
    // off, and with it the compare-and-swap.
    assert!(!refspecs.iter().any(|r| r.starts_with('+')));
    let mut args: Vec<String> = vec![
        "push".into(),
        "-q".into(),
        "--porcelain".into(),
        "--atomic".into(),
    ];
    for (r, old) in leases {
        args.push(format!("--force-with-lease={r}:{}", old.unwrap_or("")));
    }
    args.push("origin".into());
    args.extend(refspecs.iter().cloned());
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    git.run(&a)?;
    Ok(())
}

pub fn fetch(git: &Git, branch: &str) -> Res<()> {
    git.run(&[
        "fetch",
        "-q",
        "--no-tags",
        "--prune",
        "--no-write-fetch-head",
        "origin",
        &format!("+refs/heads/{branch}:{LOCAL}main"),
        &format!("+refs/clan/*:{LOCAL}r/*"),
    ])?;
    Ok(())
}

// ---------------------------------------------------------------- the command line

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SeatOp {
    Add,
    List,
    Remove,
}

#[derive(Subcommand, Debug)]
pub enum SyncCmd {
    /// Start a session in this git repo.
    Create {
        #[arg(long)]
        name: String,
        /// Git pushes per minute (0 = no limit).
        #[arg(long, default_value_t = 6)]
        budget: i64,
    },
    /// Let one more person in (keep it open until they have joined).
    Invite {
        #[arg(long, hide = true)]
        yes: bool,
    },
    /// Join, inside your own clone of the same repo.
    Join {
        ticket: String,
        #[arg(long)]
        name: String,
    },
    /// Stay connected and in sync; Ctrl-C to stop.
    Run {
        /// Submit by itself once your files have been quiet this long.
        #[arg(long, value_name = "SEC")]
        auto: Option<f64>,
        /// Run CMD before landing. It runs your teammates' code on this machine.
        #[arg(long, value_name = "CMD")]
        check: Option<String>,
        /// No peer connections.
        #[arg(long)]
        git_only: bool,
    },
    /// Send the whole folder's edits as one change.
    Submit {
        #[arg(short = 'm', long = "message")]
        message: String,
        #[arg(long, default_value = "")]
        agent: String,
        #[arg(long)]
        force: bool,
    },
    /// Show the session, open changes and pauses.
    Status,
    /// Bring a paused folder's conflicts into its files.
    Resolve,
    /// Leave the session; your files are unchanged.
    Leave {
        /// Also remove the seats, and any work in them.
        #[arg(long)]
        force: bool,
    },
    /// More folders for agents on this laptop, in the same membership.
    Seat {
        op: SeatOp,
        name: Option<String>,
        /// Folder for the seat (default: next to this one, in <folder>.seats/NAME).
        #[arg(long)]
        path: Option<PathBuf>,
        /// Remove even with open changes or unsubmitted edits (they are lost).
        #[arg(long)]
        force: bool,
    },
}

/// Run one `clan sync` command; errors are printed as `clan sync: ...`.
pub fn main(cmd: SyncCmd) -> ! {
    let code = match dispatch(cmd) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("clan sync: {e}");
            1
        }
    };
    use std::io::Write;
    let _ = std::io::stdout().flush();
    std::process::exit(code)
}

fn dispatch(cmd: SyncCmd) -> Res<()> {
    let h = Home::new(Path::new("."))?;
    let what = match &cmd {
        SyncCmd::Create { .. } => Some("create"),
        SyncCmd::Invite { .. } => Some("invite"),
        SyncCmd::Join { .. } => Some("join"),
        SyncCmd::Run { .. } => Some("run"),
        SyncCmd::Leave { .. } => Some("leave"),
        _ => None,
    };
    if let (true, Some(w)) = (h.git.linked, what) {
        return fail(format!(
            "this folder is a seat (or another git worktree); run clan sync {w} in the main clone"
        ));
    }
    match cmd {
        SyncCmd::Create { name, budget } => cmd_create(&h, &name, budget),
        SyncCmd::Invite { yes } => net::runtime()?.block_on(net::cmd_invite(&h, yes)),
        SyncCmd::Join { ticket, name } => {
            net::runtime()?.block_on(net::cmd_join(&h, &ticket, &name))
        }
        SyncCmd::Run {
            auto,
            check,
            git_only,
        } => {
            if h.running().is_some() {
                return fail("clan sync is already running in this clone");
            }
            daemon::Daemon::new(
                h,
                daemon::RunArgs {
                    auto,
                    check,
                    git_only,
                },
            )?
            .run()
        }
        SyncCmd::Submit {
            message,
            agent,
            force,
        } => ask(
            &h,
            json!({"cmd": "submit", "msg": message, "agent": agent, "force": force}),
        ),
        SyncCmd::Resolve => ask(&h, json!({"cmd": "resolve"})),
        SyncCmd::Status => cmd_status(&h),
        SyncCmd::Seat {
            op,
            name,
            path,
            force,
        } => cmd_seat(&h, op, name, path, force),
        SyncCmd::Leave { force } => cmd_leave(&h, force),
    }
}

pub fn need_name(n: &str) -> Res<String> {
    if !name_ok(n) {
        return fail("--name must be lower-case letters, digits and dashes");
    }
    Ok(n.to_string())
}

/// Checks before create, join and run; returns the checked-out branch.
pub fn preflight(git: &Git) -> Res<String> {
    let v = git.run(&["version"])?;
    let nums: Vec<u64> = v
        .split(|c: char| !c.is_ascii_digit())
        .filter(|x| !x.is_empty())
        .take(2)
        .map(|x| x.parse().unwrap_or(0))
        .collect();
    let (ma, mi) = (
        nums.first().copied().unwrap_or(0),
        nums.get(1).copied().unwrap_or(0),
    );
    if (ma, mi) < (2, 38) {
        return fail(format!(
            "git 2.38 or newer is needed, you have {ma}.{mi} (on a Mac: brew install git)"
        ));
    }
    let (code, b) = git.run_ok(&["symbolic-ref", "--short", "HEAD"], &[0, 1, 128])?;
    if code != 0 {
        return fail("check out a branch first");
    }
    if git
        .run_ok(&["remote", "get-url", "origin"], &[0, 1, 2, 128])?
        .0
        != 0
    {
        return fail("this repo needs a remote called origin that everybody can push to");
    }
    Ok(b)
}

fn cmd_create(h: &Home, name: &str, budget: i64) -> Res<()> {
    let git = &h.git;
    let name = need_name(name)?;
    let branch = preflight(git)?;
    if h.load("session.json").is_some() {
        return fail("this clone is already in a session (clan sync leave)");
    }
    fetch(git, &branch)?;
    if git.rev(&format!("{LOCAL}r/session")).is_some() {
        return fail("this repo already has a session; ask a member for an invite");
    }
    let sk = h.key()?;
    let mut members = Map::new();
    members.insert(name.clone(), json!(pub_hex(&sk)));
    let s = signed_session(
        &sk,
        &json!({"n": 1, "id": token_hex(8), "branch": branch, "budget": budget, "members": members, "order": [name]}),
    );
    let c = git.note(&s, &[])?;
    push(git, &[format!("{c}:{R_SESSION}")], &[(R_SESSION, None)])?;
    h.save("session.json", &json!({"me": name, "rev": c, "s": s}))?;
    println!("Session created on branch '{branch}'. Changes will land on origin/{branch}.\nNext: clan sync invite");
    Ok(())
}

/// Hand one command to the running daemon through its inbox; print its answer.
fn ask(h: &Home, mut req: Value) -> Res<()> {
    if h.running().is_none() {
        return fail("clan sync is not running here; start it in another terminal: clan sync run");
    }
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    let n = format!("{ns}-{}", token_hex(3));
    req["top"] = json!(h.git.top.to_string_lossy());
    h.save(&format!("inbox/{n}.json"), &req)?;
    for _ in 0..600 {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(out) = h.load(&format!("inbox/{n}.out")) {
            let _ = std::fs::remove_file(h.path(&format!("inbox/{n}.out")));
            if let Some(e) = out.get("err") {
                return fail(e.as_str().unwrap_or("error").to_string());
            }
            println!("{}", out.get("ok").and_then(Value::as_str).unwrap_or(""));
            return Ok(());
        }
    }
    fail("no answer from the running clan sync; see its window")
}

fn realpath_str(p: &str) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p))
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|x| x.as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn cmd_status(h: &Home) -> Res<()> {
    let st = h
        .running()
        .ok_or_else(|| err("clan sync is not running here"))?;
    let top = realpath_str(&h.git.top.to_string_lossy());
    let empty = Map::new();
    let seats = st.get("seats").and_then(Value::as_object).unwrap_or(&empty);
    let here = seats
        .iter()
        .find(|(_, x)| realpath_str(x.get("path").and_then(Value::as_str).unwrap_or("")) == top)
        .map(|(n, _)| n.clone());
    let s = |k: &str| st.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let main = st.get("main").and_then(Value::as_str).unwrap_or("?");
    let age = st
        .get("git_age")
        .map(|v| {
            if v.is_null() {
                "None".to_string()
            } else {
                v.to_string()
            }
        })
        .unwrap_or_default();
    println!(
        "you: {}{}   branch: {} at {}   git: {age} s ago",
        s("me"),
        here.as_ref()
            .map(|x| format!(" (in seat {x})"))
            .unwrap_or_default(),
        s("branch"),
        &main[..main.len().min(8)]
    );
    let leader = st.get("leader").and_then(Value::as_str).unwrap_or("None");
    println!(
        "landing changes: {leader}{}   accepted, about to land: {}",
        if s("role") == "S" { " (you)" } else { "" },
        st.get("draft").cloned().unwrap_or(json!(0))
    );
    if let Some(p) = st.get("peers").and_then(Value::as_object) {
        for (n, x) in p {
            println!("  {n}: {}", x.as_str().unwrap_or(""));
        }
    }
    let open = |v: Option<&Value>| -> Vec<(String, String, String)> {
        v.and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|x| {
                        (
                            x[0].as_str().unwrap_or("").to_string(),
                            x[1].to_string(),
                            x[2].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    for (cid, v, msg) in open(st.get("pending")) {
        println!("  open: {cid} v{v} {msg}");
    }
    let blocked = st.get("blocked").map(strs).unwrap_or_default();
    if !blocked.is_empty() {
        println!(
            "  PAUSED on conflicts in {}: run clan sync resolve",
            blocked.join(", ")
        );
    }
    for (n, x) in seats {
        let path = x.get("path").and_then(Value::as_str).unwrap_or("");
        println!(
            "  seat {n}{}: {path}",
            if Some(n) == here.as_ref() {
                " (here)"
            } else {
                ""
            }
        );
        for (cid, v, msg) in open(x.get("pending")) {
            println!("    [{n}] open: {cid} v{v} {msg}");
        }
        let b = x.get("blocked").map(strs).unwrap_or_default();
        if !b.is_empty() {
            println!(
                "    [{n}] PAUSED on conflicts in {}: run clan sync resolve in {path}",
                b.join(", ")
            );
        }
        if x.get("stuck").and_then(Value::as_bool).unwrap_or(false) {
            println!("    [{n}] PAUSED: a git commit was made there by hand (git reset --soft HEAD~1 there)");
        }
    }
    Ok(())
}

/// What `state.json` holds; the same file Python clansync writes.
#[derive(Serialize, Deserialize, Default, Debug)]
pub struct StateFile {
    #[serde(default)]
    pub pending: Vec<Change>,
    #[serde(default)]
    pub synced: Option<String>,
    #[serde(default)]
    pub tombs: IndexMap<String, String>,
    #[serde(default)]
    pub seats: IndexMap<String, SeatState>,
}

#[derive(Serialize, Deserialize, Default, Debug, Clone)]
pub struct SeatState {
    pub path: String,
    #[serde(default)]
    pub pending: Vec<Change>,
    #[serde(default)]
    pub synced: Option<String>,
}

fn cmd_seat(
    h: &Home,
    op: SeatOp,
    name: Option<String>,
    path: Option<PathBuf>,
    force: bool,
) -> Res<()> {
    if op == SeatOp::List {
        let live = h
            .running()
            .and_then(|s| s.get("seats").cloned())
            .unwrap_or(json!({}));
        let st: StateFile = h.load_as("state.json").unwrap_or_default();
        if st.seats.is_empty() {
            println!("no seats; add one with: clan sync seat add NAME");
            return Ok(());
        }
        for (n, x) in &st.seats {
            let blocked = live
                .get(n)
                .and_then(|s| s.get("blocked"))
                .map(strs)
                .unwrap_or_default();
            let what = if !blocked.is_empty() {
                "PAUSED".to_string()
            } else if !x.pending.is_empty() {
                format!("{} open", x.pending.len())
            } else {
                "idle".to_string()
            };
            println!("{n}\t{}\t{what}", x.path);
        }
        return Ok(());
    }
    let opname = if op == SeatOp::Add { "add" } else { "remove" };
    let Some(name) = name else {
        return fail(format!("which seat? clan sync seat {opname} NAME"));
    };
    if op == SeatOp::Add {
        let p = path.map(|p| {
            std::path::absolute(&p)
                .unwrap_or(p)
                .to_string_lossy()
                .to_string()
        });
        ask(h, json!({"cmd": "seat_add", "name": name, "path": p}))
    } else {
        ask(
            h,
            json!({"cmd": "seat_remove", "name": name, "force": force}),
        )
    }
}

fn cmd_leave(h: &Home, force: bool) -> Res<()> {
    if h.running().is_some() {
        return fail("stop clan sync run first");
    }
    let d: StateFile = h.load_as("state.json").unwrap_or_default();
    if !d.seats.is_empty() && !force {
        let names: Vec<&str> = d.seats.keys().map(String::as_str).collect();
        return fail(format!(
            "this clone has seats ({}); remove them first (clan sync seat remove NAME), or: clan sync leave --force",
            names.join(", ")
        ));
    }
    for (n, x) in &d.seats {
        let (code, _) = h
            .git
            .run_ok(&["worktree", "remove", "--force", &x.path], &[0, 1, 128])?;
        if code == 0 {
            println!("removed seat {n} ({})", x.path);
        } else {
            println!("seat {n}: could not remove {}; delete it by hand", x.path);
        }
        let _ = std::fs::remove_file(h.path(&format!("seat-{n}.index")));
    }
    h.git.run(&["worktree", "prune"])?;
    if !d.pending.is_empty() || d.seats.values().any(|x| !x.pending.is_empty()) {
        println!("Note: you had changes that never landed. Your files still contain them.");
    }
    for f in ["session.json", "state.json", "status.json", "key.json"] {
        let _ = std::fs::remove_file(h.path(f));
    }
    println!("This clone left the session. Your files are unchanged.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(name_ok("sai") && name_ok("w1") && name_ok("a-b") && name_ok("0x"));
        assert!(
            !name_ok("") && !name_ok("-a") && !name_ok("Sai") && !name_ok("a_b") && !name_ok("a b")
        );
        assert!(name_ok(&"a".repeat(31)) && !name_ok(&"a".repeat(32)));
    }

    #[test]
    fn secrets_are_spotted() {
        for p in [
            ".env",
            "a/.env",
            ".env.local",
            "id_rsa",
            "x/id_ed25519",
            "k.pem",
            "a/b.key",
            "c.p12",
            "credentials",
            "credentials.json",
            ".netrc",
        ] {
            assert!(secretish(p), "{p}");
        }
        for p in [
            "env",
            "src/main.rs",
            "id_rsa.pub",
            "keys.txt",
            "my.env",
            "credentials.yaml",
            ".envrc",
        ] {
            assert!(!secretish(p), "{p}");
        }
    }

    #[test]
    fn signatures_round_trip_and_reject_tampering() {
        let sk = SecretKey::from_bytes(&[7u8; 32]);
        let body = vec![json!("tomb"), json!("sai:00")];
        let sig = sign(&sk, &body);
        assert!(verify(&pub_hex(&sk), &sig, &body));
        assert!(!verify(
            &pub_hex(&sk),
            &sig,
            &[json!("tomb"), json!("sai:01")]
        ));
        assert!(!verify("zz", &sig, &body));
    }

    /// Generated by Python clansync with iroh 2.0.0: a secret key, its public
    /// key and its signature of H("tomb", "sai:00").
    #[test]
    fn python_signature_verifies() {
        let sk = SecretKey::from_bytes(&[1u8; 32]);
        assert_eq!(pub_hex(&sk), PY_PUB);
        assert!(verify(PY_PUB, PY_SIG, &[json!("tomb"), json!("sai:00")]));
        assert_eq!(sign(&sk, &[json!("tomb"), json!("sai:00")]), PY_SIG);
    }

    const PY_PUB: &str = "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c";
    const PY_SIG: &str = "a39c3147a989cde1428961d1caf57b6ceebf47073df8ff43c3bab8f7937110c536c15dbd11a89a44793867398a4e96b5df5b07a8735f6c26e40e92285db65407";

    #[test]
    fn membership_is_signed_by_a_known_member() {
        let a = SecretKey::from_bytes(&[2u8; 32]);
        let b = SecretKey::from_bytes(&[3u8; 32]);
        let s = signed_session(
            &a,
            &json!({"n": 1, "id": "x", "branch": "main", "budget": 6,
            "members": {"sai": pub_hex(&a)}, "order": ["sai"]}),
        );
        assert!(session_ok(&s, &[pub_hex(&a)]));
        assert!(!session_ok(&s, &[pub_hex(&b)]), "signed by a non-member");
        let mut forged = s.clone();
        forged["members"]["eve"] = json!(pub_hex(&b));
        assert!(
            !session_ok(&forged, &[pub_hex(&a)]),
            "changed after signing"
        );
        // a member adds one more; the result is signed by that member
        let mut m = s["members"].clone();
        m["shrey"] = json!(pub_hex(&b));
        let s2 = signed_session(
            &a,
            &json!({"n": 2, "id": "x", "branch": "main", "budget": 6,
            "members": m, "order": ["sai", "shrey"], "by": "ignored", "sig": "ignored"}),
        );
        assert_eq!(s2["by"], json!(pub_hex(&a)));
        assert!(session_ok(
            &s2,
            &members(&s).into_iter().map(|x| x.1).collect::<Vec<_>>()
        ));
    }

    #[test]
    fn join_proof_and_code_match_python() {
        // values from CPython: H('join', 'k', 'pk') and the code formula
        assert_eq!(
            join_proof("00ff", "abcd"),
            "e40ad968879409f70d21d09848521bedc4560a8bcd991eb419689871272cbdbb"
        );
        assert_eq!(join_code("aa", "bb", "cc"), PY_CODE);
    }

    const PY_CODE: &str = "515159";

    #[test]
    fn tickets_round_trip_and_read_python_ones() {
        let t = encode_ticket("endpointabc", "k1", "id1");
        assert_eq!(
            decode_ticket(&t).unwrap(),
            ("endpointabc".into(), "k1".into(), "id1".into())
        );
        assert_eq!(decode_ticket(&format!("  {t}\n")).unwrap().1, "k1");
        assert!(decode_ticket("not a ticket").is_err());
        assert!(decode_ticket(&t[..t.len() / 2]).is_err());
        // made by Python: base64.urlsafe_b64encode(zlib.compress(json.dumps(t).encode(), 9))
        assert_eq!(
            decode_ticket(PY_TICKET).unwrap(),
            ("endpointabc".into(), "k1".into(), "id1".into())
        );
    }

    const PY_TICKET: &str = "eNqrVkotULJSUErNSynIz8wrSUxKVtJRUMoGiWUbgpiZKSB2ZoqhUi0AL30MZQ==";

    #[test]
    fn changes_check_author_and_signature() {
        let sk = SecretKey::from_bytes(&[4u8; 32]);
        let s = json!({"members": {"sai": pub_hex(&sk)}});
        let mut c = Change {
            cid: "sai:01".into(),
            v: 1,
            author: "sai".into(),
            agent: "w1".into(),
            msg: "m".into(),
            who: vec!["Sai".into(), "s@x".into()],
            patch: "eJwDAAAAAAE=".into(),
            after: None,
            time: 1,
            sig: String::new(),
            base: Some("b".into()),
            tree: Some("t".into()),
        };
        c.sig = sign(&sk, &c.body());
        let w = c.wire_json();
        assert!(w.get("base").is_none() && w.get("after").unwrap().is_null());
        assert_eq!(Change::parse_valid(&w, &s), Some(c.wire()));
        let mut bad = w.clone();
        bad["msg"] = json!("other");
        assert!(Change::parse_valid(&bad, &s).is_none(), "tampered");
        let mut bad = w.clone();
        bad["cid"] = json!("eve:01");
        assert!(
            Change::parse_valid(&bad, &s).is_none(),
            "cid of another author"
        );
        let mut bad = w.clone();
        bad["v"] = json!(true);
        assert!(Change::parse_valid(&bad, &s).is_none(), "v must be an int");
        assert_eq!(c.patch_bytes().unwrap(), b"");
    }
}
