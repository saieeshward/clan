// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `clan sync`: several people and their agents edit one git repo at the
//! same time, over the internet. Protocol v0.5 (`design/fast-path-v0.5.md`):
//! a leader holds a lease on GitHub's `refs/clan/state`, replicates a log of
//! changes and task events to every member, and answers once every member
//! has stored an entry (one round trip) or once GitHub holds it.
//!
//! v0.5 does not talk to v0.3 (Python clansync, and clan before v0.5): it
//! refuses their sessions, tickets and connections with a message that
//! says so, and they refuse its sessions (a marker in `refs/clan/session`).
//!
//! ```text
//! clan sync create --name sai              start a session in this git repo
//! clan sync invite                         let one more person in (needs clan sync run)
//! clan sync join TICKET --name shrey       join, inside your own clone of the same repo
//! clan sync run [--auto 5] [--check CMD]   stay connected and in sync; Ctrl-C to stop
//! clan sync submit -m "what I did" [--agent NAME] [--task T --epoch E [--done]] [--wait]
//! clan sync task claim|takeover|beat|done|release|status TASK [--epoch E] [--agent A]
//! clan sync status | resolve | leave [--force] | remove NAME | refound --name NAME
//! clan sync seat add AGENT [--path DIR]    one more folder, for a local agent
//! clan sync seat list | seat remove AGENT [--force]
//! ```

pub mod client;
pub mod daemon;
pub mod durable;
pub mod folders;
pub mod git;
pub mod gstate;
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

pub const ALPN: &[u8] = b"clan-sync/2";
pub const ALPN_JOIN: &[u8] = b"clan-sync-join/2";
/// What v0.3 (Python clansync) speaks; a v0.5 daemon refuses it by name.
pub const ALPN_V03: &[u8] = b"clan-sync/1";
pub const ALPN_JOIN_V03: &[u8] = b"clan-sync-join/1";
pub const MAX_FRAME: usize = 16 << 20;
pub const MAX_PATCH: usize = 8 << 20;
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
#[cfg(test)]
pub fn encode_ticket(ep: &str, k: &str, id: &str, v: Option<i64>) -> String {
    encode_ticket_ext(ep, k, id, v, &json!({}))
}

/// [`encode_ticket`] with more fields: `r`, the repo's address (so a joiner
/// without a clone can make one), and `i`, the invite whose other half of the
/// secret is on GitHub at `refs/clan/invite/<i>` (only someone who can read
/// the repo can use the ticket).
pub fn encode_ticket_ext(ep: &str, k: &str, id: &str, v: Option<i64>, more: &Value) -> String {
    use base64::Engine;
    let mut t = json!({"ep": ep, "k": k, "id": id});
    if let Some(v) = v {
        t["v"] = json!(v);
    }
    if let Some(m) = more.as_object() {
        for (key, val) in m {
            t[key] = val.clone();
        }
    }
    let t = serde_json::to_string(&t).unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE.encode(zlib(t.as_bytes(), 9))
}

/// (endpoint ticket, secret, session id, protocol: None for v0.3).
pub fn decode_ticket(t: &str) -> Res<(String, String, String, Option<i64>)> {
    let damaged = || err("that ticket is damaged; copy all of it");
    let v = ticket_fields(t)?;
    let f = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(damaged)
    };
    Ok((
        f("ep")?,
        f("k")?,
        f("id")?,
        v.get("v").and_then(Value::as_i64),
    ))
}

/// Every field of a ticket.
pub fn ticket_fields(t: &str) -> Res<Value> {
    use base64::Engine;
    let damaged = || err("that ticket is damaged; copy all of it");
    let t = t.trim();
    let raw = base64::engine::general_purpose::URL_SAFE
        .decode(t)
        .or_else(|_| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(t.trim_end_matches('='))
        })
        .map_err(|_| damaged())?;
    serde_json::from_slice(&unzlib(&raw, 1 << 20).map_err(|_| damaged())?).map_err(|_| damaged())
}

/// Where the GitHub half of invite `i`'s secret lives.
pub fn invite_ref(i: &str) -> String {
    format!("refs/clan/invite/{i}")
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
pub fn pid_alive(pid: i64) -> bool {
    // SAFETY: kill with signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(not(unix))]
pub fn pid_alive(_pid: i64) -> bool {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TaskOp {
    Claim,
    Takeover,
    Beat,
    Done,
    Release,
    Status,
}

#[derive(Subcommand, Debug)]
pub enum SyncCmd {
    /// Start a session in this git repo (you become its first member).
    ///
    /// The repo needs a remote called origin that every member can push to,
    /// with the current branch already on it. Then: clan sync run, and
    /// clan sync invite for each other person.
    Create {
        /// Your member name: lower-case letters, digits and dashes.
        #[arg(long)]
        name: String,
        /// Git pushes per minute (0 = no limit).
        #[arg(long, default_value_t = 6)]
        budget: i64,
    },
    /// Let one more person in; prints a ticket (needs clan sync run).
    ///
    /// Send the ticket privately. Keep this open until they have joined, and
    /// compare the 6-digit code with them by voice before typing y.
    Invite {
        #[arg(long, hide = true)]
        yes: bool,
        /// How long the ticket works, in hours.
        #[arg(long, hide = true, default_value_t = 1.0)]
        hours: f64,
        /// Also write {ticket, pid, until} here (clan start runs it in the background).
        #[arg(long, hide = true)]
        out: Option<PathBuf>,
    },
    /// Start worker agents in this clone's seats when tasks are ready for
    /// them (clan start runs it in the background).
    #[command(hide = true)]
    Workers,
    /// Join with a ticket, inside your own clone of the same repo.
    Join {
        /// The ticket a member's clan sync invite printed.
        ticket: String,
        /// Your member name: lower-case letters, digits and dashes.
        #[arg(long)]
        name: String,
    },
    /// Stay connected and in sync; keep it running (Ctrl-C to stop).
    ///
    /// One per clone, in its own terminal: it serves this clone and its
    /// seats. Ctrl-C hands the lease back and stops.
    Run {
        /// Submit by itself once your files have been quiet this long.
        #[arg(long, value_name = "SEC")]
        auto: Option<f64>,
        /// Run CMD before landing. It runs your teammates' code on this machine.
        #[arg(long, value_name = "CMD")]
        check: Option<String>,
        /// No peer connections (everything commits through GitHub).
        #[arg(long)]
        git_only: bool,
    },
    /// Send this folder's edits as one change (--wait: until committed).
    ///
    /// Prints `submitted <id> (<files>)`; with --wait then `committed <sha>
    /// (<ms> ms)`, or exits 1 with `refused: ...`. --only limits the change
    /// to some paths; the folder's other edits stay unsubmitted.
    Submit {
        /// What changed and why.
        #[arg(short = 'm', long = "message")]
        message: String,
        /// The agent that made the change (e.g. clan-sai-a).
        #[arg(long, default_value = "")]
        agent: String,
        /// Submit files that look like secrets (.env, keys) anyway.
        #[arg(long)]
        force: bool,
        /// Only these paths (files, relative to this folder).
        #[arg(long, value_name = "PATH", num_args = 1..)]
        only: Vec<String>,
        /// The change is work on this task (needs --epoch).
        #[arg(long)]
        task: Option<String>,
        /// The epoch the task is yours at (clan sync task claim prints it).
        #[arg(long)]
        epoch: Option<u64>,
        /// The change finishes the task.
        #[arg(long, requires = "task")]
        done: bool,
        /// Wait until the change is committed (or refused), and say how long it took.
        #[arg(long)]
        wait: bool,
    },
    /// The raw task log: claim, takeover, beat, done, release, status.
    ///
    /// Agents use `clan task`, which does the whole step (the log, the task
    /// file and the submit). Exit 0: yes. Exit 1: no (taken, or not yours).
    /// Exit 3: no answer in time; retry with the same --rid.
    Task {
        op: TaskOp,
        /// The task id (status: all tasks when left out).
        task: Option<String>,
        /// The epoch the task is yours at (takeover: the epoch you take over from).
        #[arg(long)]
        epoch: Option<u64>,
        /// The agent acting (default: your member name).
        #[arg(long, default_value = "")]
        agent: String,
        /// Claim: seconds of silence after which others may take over (default 600).
        #[arg(long)]
        lease: Option<i64>,
        /// Request id, to retry a request whose answer was lost: it is never done twice.
        #[arg(long)]
        rid: Option<String>,
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Take a member off the member list (the leader writes it to GitHub).
    Remove {
        /// The member's name.
        name: String,
    },
    /// Every member gone for good: start again from GitHub's clan log.
    ///
    /// Rule 11: the session is re-founded with you as its only member; the
    /// others join again. Entries confirmed but never pushed are lost.
    Refound {
        /// Your member name.
        #[arg(long)]
        name: String,
        /// Don't ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Show the session, leader, open changes and pauses.
    Status {
        /// Print the running daemon's whole status as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Bring a paused folder's conflicts into its files, to fix and submit.
    ///
    /// Text files get conflict markers; a .clan file is merged key by key; a
    /// binary file keeps your version (nothing of yours is lost) and
    /// --theirs takes the team's copy instead.
    Resolve {
        /// Take the team's copy of these files (e.g. a binary file both
        /// sides changed) instead of yours.
        #[arg(long, value_name = "PATH", num_args = 1..)]
        theirs: Vec<String>,
    },
    /// Leave the session; your files are unchanged.
    Leave {
        /// Also remove the seats, and any work in them.
        #[arg(long)]
        force: bool,
    },
    /// Folders for more agents on this laptop: seat add|list|remove NAME.
    ///
    /// A seat is a git worktree in the same membership and daemon; name it
    /// after the agent that works there (clan-<you>-a): in a seat, the seat's
    /// name is the agent id.
    Seat {
        op: SeatOp,
        /// The seat's name: the agent id that works there.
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
    let what = match &cmd {
        SyncCmd::Create { .. } => "create",
        SyncCmd::Invite { .. } => "invite",
        SyncCmd::Workers => "workers",
        SyncCmd::Join { .. } => "join",
        SyncCmd::Run { .. } => "run",
        SyncCmd::Submit { .. } => "submit",
        SyncCmd::Task { .. } => "task",
        SyncCmd::Remove { .. } => "remove",
        SyncCmd::Refound { .. } => "refound",
        SyncCmd::Status { .. } => "status",
        SyncCmd::Resolve { .. } => "resolve",
        SyncCmd::Leave { .. } => "leave",
        SyncCmd::Seat { .. } => "seat",
    };
    let code = match dispatch(cmd) {
        Ok(()) => 0,
        Err(e) => {
            let msg = e.to_string();
            eprintln!("clan sync: {msg}");
            // Errors teach (spec §27.2): name what to do next.
            if !msg.contains("try: ") && !msg.contains("clan ") && !msg.contains("clansync") {
                eprintln!("try: clan sync status, or clan sync {what} --help");
            }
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
        SyncCmd::Refound { .. } => Some("refound"),
        _ => None,
    };
    if let (true, Some(w)) = (h.git.linked, what) {
        return fail(format!(
            "this folder is a seat (or another git worktree); run clan sync {w} in the main clone"
        ));
    }
    match cmd {
        SyncCmd::Create { name, budget } => cmd_create(&h, &name, budget),
        SyncCmd::Invite { yes, hours, out } => {
            net::runtime()?.block_on(net::cmd_invite(&h, yes, hours, out))
        }
        SyncCmd::Workers => crate::up::workers(&h),
        SyncCmd::Join { ticket, name } => {
            net::runtime()?.block_on(net::cmd_join(&h, &ticket, &name))
        }
        SyncCmd::Run {
            auto,
            check,
            git_only,
        } => {
            if h.running().is_some() {
                return fail("clan sync is already running in this clone. try: clan sync status");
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
            only,
            task,
            epoch,
            done,
            wait,
        } => {
            if task.is_some() && epoch.is_none() {
                return fail("--task needs --epoch (the epoch task claim gave you). try: clan task, which tracks it");
            }
            let mut req = json!({"cmd": "submit", "msg": message, "agent": agent, "force": force});
            if !only.is_empty() {
                req["only"] = json!(rel_paths(&h, &only)?);
            }
            if let Some(t) = task {
                req["task"] = json!(t);
                req["epoch"] = json!(epoch);
                req["done"] = json!(done);
            }
            if wait {
                req["wait"] = json!(true);
                req["wait_secs"] = json!(300);
            }
            ask(&h, req)
        }
        SyncCmd::Task {
            op,
            task,
            epoch,
            agent,
            lease,
            rid,
            json,
        } => cmd_task(&h, op, task, epoch, &agent, lease, rid, json),
        SyncCmd::Remove { name } => ask(
            &h,
            json!({"cmd": "member_remove", "name": name, "wait_secs": 150}),
        ),
        SyncCmd::Refound { name, yes } => cmd_refound(&h, &name, yes),
        SyncCmd::Resolve { theirs } => {
            let rel = rel_paths(&h, &theirs)?;
            ask(&h, json!({"cmd": "resolve", "theirs": rel}))
        }
        SyncCmd::Status { json } => cmd_status(&h, json),
        SyncCmd::Seat {
            op,
            name,
            path,
            force,
        } => cmd_seat(&h, op, name, path, force),
        SyncCmd::Leave { force } => cmd_leave(&h, force),
    }
}

/// Paths given on the command line, relative to this folder's top.
fn rel_paths(h: &Home, paths: &[String]) -> Res<Vec<String>> {
    let top = std::fs::canonicalize(&h.git.top).unwrap_or_else(|_| h.git.top.clone());
    let mut rel = vec![];
    for p in paths {
        let abs = std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p));
        let abs = match (abs.parent(), abs.file_name()) {
            (Some(d), Some(n)) => std::fs::canonicalize(d).unwrap_or(d.to_path_buf()).join(n),
            _ => abs,
        };
        match abs.strip_prefix(&top) {
            Ok(r) => rel.push(r.to_string_lossy().replace('\\', "/")),
            Err(_) => return fail(format!("{p} is not in this folder ({})", top.display())),
        }
    }
    Ok(rel)
}

pub fn need_name(n: &str) -> Res<String> {
    if !name_ok(n) {
        return fail("--name must be lower-case letters, digits and dashes. try: --name sai");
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
        return fail("check out a branch first. try: git switch main");
    }
    if git
        .run_ok(&["remote", "get-url", "origin"], &[0, 1, 2, 128])?
        .0
        != 0
    {
        return fail("this repo needs a remote called origin that everybody can push to. try: git remote add origin <url>");
    }
    Ok(b)
}

fn cmd_create(h: &Home, name: &str, budget: i64) -> Res<()> {
    let git = &h.git;
    let name = need_name(name)?;
    let branch = preflight(git)?;
    if h.load("session.json").is_some() {
        return fail(net::V03_HERE);
    }
    if h.load(daemon::SESSION).is_some() {
        return fail(
            "this clone is already in a session. try: clan sync status (or clan sync leave)",
        );
    }
    fetch(git, &branch)?;
    refuse_other_sessions(git)?;
    let Some(genesis) = git.rev(&format!("{LOCAL}main")) else {
        return fail(format!(
            "origin has no branch '{branch}' yet; push it first (git push -u origin {branch})"
        ));
    };
    let head = git.rev("HEAD").unwrap_or_default();
    if head != genesis && !git.is_ancestor(&head, &genesis) {
        return fail(format!(
            "your '{branch}' has commits origin does not: push them first (git push), so the session starts from what everybody has"
        ));
    }
    let sk = h.key()?;
    let id = token_hex(8);
    let s = found(
        git, &sk, &name, &id, &branch, budget, &genesis, 1, None, None,
    )?;
    net::fresh_clone_state(h)?;
    h.save(
        daemon::SESSION,
        &daemon::Sess {
            v: gstate::PROTO,
            me: name,
            id,
            branch: branch.clone(),
            budget,
            genesis,
            rev: s,
        },
    )?;
    println!("Session created on branch '{branch}' (clan sync v0.5). Changes will land on origin/{branch}.\nNext: clan sync run, then clan sync invite");
    Ok(())
}

/// Refuse to start a session where one exists: v0.3 (refs/clan/session
/// without our marker) or v0.5 (refs/clan/state).
fn refuse_other_sessions(git: &Git) -> Res<()> {
    if let Some(r) = git.rev(&format!("{LOCAL}r/session")) {
        let note = git.read_note(&r).unwrap_or(Value::Null);
        if note.get("clan_sync") != Some(&json!(gstate::PROTO)) {
            return fail("this repo has a clan sync v0.3 session (Python clansync, or clan before protocol v0.5); this clan speaks v0.5 and cannot join it. Use clansync, or delete refs/clan/* on origin once that session is over");
        }
    }
    if git.rev(&format!("{LOCAL}r/state")).is_some() {
        return fail("this repo already has a session; ask a member for an invite (or, if every member is gone for good: clan sync refound)");
    }
    Ok(())
}

/// Write and push the first state of a session (create and refound).
#[allow(clippy::too_many_arguments)]
fn found(
    git: &Git,
    sk: &SecretKey,
    name: &str,
    id: &str,
    branch: &str,
    budget: i64,
    genesis: &str,
    term: u64,
    exp: Option<&str>,
    from: Option<String>,
) -> Res<String> {
    let obj = gstate::StateObj {
        clan_sync: gstate::PROTO,
        id: id.into(),
        branch: branch.into(),
        budget,
        genesis: genesis.into(),
        term,
        leader: None,
        nonce: String::new(),
        released: true,
        members: vec![(name.to_string(), pub_hex(sk))],
        ctrs: Default::default(),
        incs: Default::default(),
        from,
        log: gstate::LogRef {
            n: 0,
            tip: genesis.into(),
        },
        seq: token_hex(8),
        at: wall() as i64,
        by: String::new(),
        sig: String::new(),
    };
    let (c, _) = gstate::write_state(git, sk, obj, None)?;
    let mark_old = git.rev(&format!("{LOCAL}r/session"));
    let mark = match &mark_old {
        Some(m) => m.clone(),
        None => git.note(&gstate::marker(), &[])?,
    };
    let mut refs = vec![format!("{c}:{}", gstate::R_STATE)];
    let mut leases = vec![(gstate::R_STATE, exp)];
    if mark_old.is_none() {
        refs.push(format!("{mark}:{}", gstate::R_MARK));
        leases.push((gstate::R_MARK, None));
    }
    push(git, &refs, &leases)?;
    git.run(&["update-ref", gstate::L_STATE, &c])?;
    Ok(c)
}

/// Rule 11: re-found the session from GitHub's clan log.
fn cmd_refound(h: &Home, name: &str, yes: bool) -> Res<()> {
    let git = &h.git;
    let name = need_name(name)?;
    let branch = preflight(git)?;
    if h.running().is_some() {
        return fail("stop clan sync run first");
    }
    fetch(git, &branch)?;
    let actual = git.rev(&format!("{LOCAL}r/state"));
    // the newest state that parses, skipping garbage written over it
    let mut cur = actual.clone();
    let mut found_state = None;
    for _ in 0..1000 {
        let Some(r) = cur.clone() else { break };
        if let Some((obj, _)) = gstate::read_state(git, &r) {
            found_state = Some(obj);
            break;
        }
        cur = git
            .run(&["rev-parse", "-q", "--verify", &format!("{r}^2")])
            .ok();
    }
    let Some(old) = found_state else {
        return fail(
            "there is no clan sync v0.5 state on origin to re-found from; use clan sync create",
        );
    };
    let tip = old.log.tip.clone();
    git.run(&["cat-file", "-e", &format!("{tip}^{{commit}}")])
        .map_err(|_| err("the clan log on origin is not complete; cannot re-found from it"))?;
    let names: Vec<&str> = old.members.iter().map(|x| x.0.as_str()).collect();
    println!(
        "Re-founding the session on '{}' from GitHub's clan log ({} entries, at {}).\nThe members ({}) will have to join again. Entries they confirmed but never pushed to GitHub are lost.",
        old.branch,
        old.log.n,
        &tip[..tip.len().min(8)],
        names.join(", ")
    );
    if old.branch != branch {
        return fail(format!("check out '{}' first", old.branch));
    }
    if !yes {
        use std::io::Write;
        print!("Every member is gone for good? [y/N] ");
        let _ = std::io::stdout().flush();
        let mut l = String::new();
        let _ = std::io::stdin().read_line(&mut l);
        if l.trim().to_lowercase() != "y" {
            return fail("not re-founded");
        }
    }
    let sk = h.key()?;
    let id = token_hex(8);
    let rev = found(
        git,
        &sk,
        &name,
        &id,
        &branch,
        old.budget,
        &tip,
        old.term + 1,
        actual.as_deref(),
        Some(old.id.clone()),
    )?;
    let gm = git.rev(&format!("{LOCAL}main"));
    if gm.as_deref() != Some(tip.as_str()) && gm.as_deref().is_none_or(|m| git.is_ancestor(m, &tip))
    {
        let _ = push(
            git,
            &[format!("{tip}:refs/heads/{branch}")],
            &[(&format!("refs/heads/{branch}"), gm.as_deref())],
        );
    }
    let _ = std::fs::remove_file(h.path("session.json"));
    net::fresh_clone_state(h)?;
    h.save(
        daemon::SESSION,
        &daemon::Sess {
            v: gstate::PROTO,
            me: name,
            id,
            branch,
            budget: old.budget,
            genesis: tip,
            rev,
        },
    )?;
    println!("Re-founded. Next: clan sync run, then clan sync invite each member again");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_task(
    h: &Home,
    op: TaskOp,
    task: Option<String>,
    epoch: Option<u64>,
    agent: &str,
    lease: Option<i64>,
    rid: Option<String>,
    as_json: bool,
) -> Res<()> {
    if op == TaskOp::Status {
        return ask(
            h,
            json!({"cmd": "task_status", "task": task, "json": as_json}),
        );
    }
    let Some(task) = task else {
        return fail("which task? try: clan sync task claim T9");
    };
    let opname = match op {
        TaskOp::Claim => "claim",
        TaskOp::Takeover => "takeover",
        TaskOp::Beat => "beat",
        TaskOp::Done => "done",
        TaskOp::Release => "release",
        TaskOp::Status => unreachable!(),
    };
    let req = json!({"cmd": "task", "op": opname, "task": task, "epoch": epoch, "agent": agent, "lease": lease, "rid": rid, "wait_secs": 120});
    // Exit 0: yes. 1: no. 2: an error. 3: no answer in time (retry, same --rid).
    let out = match ask_raw(h, req, 140.0) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("clan sync: {e}");
            std::process::exit(2);
        }
    };
    if let Some(e) = out.get("err") {
        if as_json {
            println!("{out}");
        }
        eprintln!("clan sync: {}", e.as_str().unwrap_or("error"));
        std::process::exit(if out.get("unknown").is_some() { 3 } else { 2 });
    }
    if as_json {
        println!("{out}");
    } else {
        println!("{}", out.get("ok").and_then(Value::as_str).unwrap_or(""));
    }
    if out.get("yes").and_then(Value::as_bool) == Some(false) {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        std::process::exit(1);
    }
    Ok(())
}

/// Hand one command to the running daemon through its inbox; print its answer.
fn ask(h: &Home, req: Value) -> Res<()> {
    let secs = req
        .get("wait_secs")
        .and_then(Value::as_f64)
        .map(|s| s + 20.0)
        .unwrap_or(60.0);
    let out = ask_value(h, req, secs)?;
    println!("{}", out.as_str().unwrap_or(""));
    Ok(())
}

/// The daemon's `ok` answer, or its error.
pub fn ask_value(h: &Home, req: Value, secs: f64) -> Res<Value> {
    let out = ask_raw(h, req, secs)?;
    if let Some(e) = out.get("err") {
        return fail(e.as_str().unwrap_or("error").to_string());
    }
    Ok(out.get("ok").cloned().unwrap_or(json!("")))
}

/// The daemon's whole answer.
pub fn ask_raw(h: &Home, mut req: Value, secs: f64) -> Res<Value> {
    match h.running() {
        None => {
            return fail(
                "clan sync is not running here. try: clan sync run (in its own terminal; ask your human if you may not start it)",
            )
        }
        Some(st) if st.get("v") != Some(&json!(2)) => {
            return fail(
                "the clan sync running here is v0.3 (Python clansync); this clan speaks v0.5",
            )
        }
        _ => {}
    }
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    let n = format!("{ns}-{}", token_hex(3));
    req["top"] = json!(h.git.top.to_string_lossy());
    h.save(&format!("inbox/{n}.json"), &req)?;
    let end = std::time::Instant::now() + Duration::from_secs_f64(secs);
    let mut wait = Duration::from_millis(2);
    while std::time::Instant::now() < end {
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_millis(50));
        if let Some(out) = h.load(&format!("inbox/{n}.out")) {
            let _ = std::fs::remove_file(h.path(&format!("inbox/{n}.out")));
            return Ok(out);
        }
    }
    fail("no answer from the running clan sync. try: look at its window, then clan sync status")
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

fn cmd_status(h: &Home, json: bool) -> Res<()> {
    let st = h.running().ok_or_else(|| {
        err("clan sync is not running here. try: clan sync run (in its own terminal)")
    })?;
    if json {
        println!("{st}");
        return Ok(());
    }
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
    let leader = st
        .get("leader")
        .and_then(Value::as_str)
        .unwrap_or("none yet");
    let n = |k: &str| st.get(k).and_then(Value::as_u64).unwrap_or(0);
    println!(
        "leader: {leader}{} (term {})   log: {} entries, {} committed, {} on GitHub   members: {}",
        if s("role") == "L" { " (you)" } else { "" },
        n("term"),
        n("log"),
        n("commit"),
        n("g"),
        strs(st.get("members").unwrap_or(&Value::Null)).join(", ")
    );
    if s("role") == "L" {
        let fast = st.get("fast").and_then(Value::as_bool).unwrap_or(false);
        println!(
            "  commits: {}",
            if fast {
                "fast (every member acks)"
            } else {
                "slow (through GitHub)"
            }
        );
    }
    if let Some(r) = st.get("refused").and_then(Value::as_str) {
        println!("  ALARM: GitHub refuses the clan state: {r}");
    }
    if st.get("restored").and_then(Value::as_bool).unwrap_or(false) {
        println!("  restored from a backup or copy: syncing from a member before it acks or leads");
    }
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
            println!("    [{n}] PAUSED: a git commit was made there by hand, on a history clan does not know (git reset --soft HEAD~1 there)");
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
    /// change id -> the task it is a patch of ({task, epoch, done, agent})
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub tags: IndexMap<String, Value>,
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
    let d: StateFile = h.load_as("state.json").unwrap_or_default();
    if !d.seats.is_empty() && !force {
        let names: Vec<&str> = d.seats.keys().map(String::as_str).collect();
        return fail(format!(
            "this clone has seats ({}); remove them first (clan sync seat remove NAME), or: clan sync leave --force",
            names.join(", ")
        ));
    }
    let v05 = h.load(daemon::SESSION).is_some();
    if h.running().is_some() {
        if !v05 {
            return fail("stop clan sync run first");
        }
        println!("Taking you off the member list ...");
        ask(h, json!({"cmd": "leave", "wait_secs": 150}))?;
        for _ in 0..200 {
            if h.running().is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    } else if v05 && !force {
        return fail("start clan sync run first, so the others take you off the member list (or: clan sync leave --force, and a member runs clan sync remove NAME)");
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
    for f in [
        daemon::SESSION,
        "session.json",
        "state.json",
        "status.json",
        "key.json",
        daemon::FENCE,
    ] {
        let _ = std::fs::remove_file(h.path(f));
    }
    let _ = h.git.run_ok(&["update-ref", "-d", gstate::L_LOG], &[0, 1]);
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
        let t = encode_ticket("endpointabc", "k1", "id1", Some(2));
        assert_eq!(
            decode_ticket(&t).unwrap(),
            ("endpointabc".into(), "k1".into(), "id1".into(), Some(2))
        );
        assert_eq!(decode_ticket(&format!("  {t}\n")).unwrap().1, "k1");
        assert!(decode_ticket("not a ticket").is_err());
        assert!(decode_ticket(&t[..t.len() / 2]).is_err());
        // made by Python: base64.urlsafe_b64encode(zlib.compress(json.dumps(t).encode(), 9))
        assert_eq!(
            decode_ticket(PY_TICKET).unwrap(),
            ("endpointabc".into(), "k1".into(), "id1".into(), None)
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
