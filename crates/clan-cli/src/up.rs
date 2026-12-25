// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `clan start`, `clan join <ticket>`, `clan stop`: the whole set-up of a
//! live session in one command each.
//!
//! - `clan start` (in your clone): starts the session if there is none, runs
//!   the sync in the background, sets up git, makes one folder (seat) per
//!   worker, starts the worker launcher, tells agents about clan in
//!   CLAUDE.md, and prints the one line to send to the other person.
//! - `clan join <ticket>`: clones the repo if needed, joins, and does the
//!   same on that laptop.
//! - Worker agents start by themselves in the seats when tasks are ready
//!   for them (`clan sync workers`, in the background). How many: `--agents
//!   N` on start or join, per laptop (default 2; 0: none).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::guide::{self, Repo};
use crate::sync::{self, client};

/// Workers per laptop unless `--agents` says otherwise.
pub const DEFAULT_AGENTS: u32 = 2;

const NOTE_BEGIN: &str = "<!-- clan:begin -->";
const NOTE_END: &str = "<!-- clan:end -->";
const NOTE: &str = "\
## Live team sync (clan)

This repo is shared live with other people and their agents through `clan`.
Run `clan` first: it says where you stand and the one command to run next.

Asked to build something? You are the lead: do not build it alone. Split it
into tasks (`clan help lead`); worker agents on every laptop take them and
work in parallel. Build it yourself only if it is a one-line fix.

Your own edits are not sent until you run `clan sync submit -m \"what\" --wait`.
Never run git commit, push, pull, merge, rebase, stash, reset or checkout
here: clan sends and receives every change.
";

fn exe() -> Result<PathBuf> {
    std::env::current_exe().context("could not find this clan binary")
}

/// Run clan quietly in `dir`; its output, or an error that carries it.
fn clan(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(exe()?)
        .args(args)
        .current_dir(dir)
        .env("CLAN_NO_HINTS", "1")
        .env("CLAN_NO_BANNER", "1")
        .stdin(Stdio::null())
        .output()
        .context("could not run clan")?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        bail!("clan {} failed: {}", args.join(" "), text.trim());
    }
    Ok(text)
}

/// A process that outlives this one and the terminal: a session of its
/// own, output appended to `log`.
fn detached(mut c: Command, dir: &Path, log: &Path) -> Result<Child> {
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .with_context(|| format!("could not open {}", log.display()))?;
    c.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(f.try_clone()?)
        .stderr(f)
        .env("CLAN_NO_BANNER", "1")
        .env("CLAN_NO_HINTS", "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe; nothing else runs here.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    Ok(c.spawn()?)
}

fn spawn_clan(dir: &Path, args: &[&str], log: &Path) -> Result<u32> {
    let mut c = Command::new(exe()?);
    c.args(args);
    Ok(detached(c, dir, log)?.id())
}

fn wait_for(secs: f64, mut ok: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    ok()
}

fn tail(path: &Path, n: usize) -> String {
    let t = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = t.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn home(r: &Repo) -> PathBuf {
    r.common.join("clan-sync")
}

fn pid_file_alive(path: &Path) -> Option<i64> {
    let pid: i64 = std::fs::read_to_string(path).ok()?.trim().parse().ok()?;
    sync::pid_alive(pid).then_some(pid)
}

/// A member name from the login name: lower-case letters, digits, dashes.
fn default_name() -> String {
    let raw = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    let mut n: String = raw
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    n = n.trim_matches('-').chars().take(24).collect();
    if sync::name_ok(&n) {
        n
    } else {
        "me".into()
    }
}

fn pick_name(name: Option<String>) -> Result<String> {
    let n = name.unwrap_or_else(default_name);
    if !sync::name_ok(&n) {
        bail!("--name must be lower-case letters, digits and dashes. try: --name sai");
    }
    Ok(n)
}

/// This laptop's settings: how many workers (kept for the next start).
fn agents(r: &Repo, given: Option<u32>) -> u32 {
    let path = home(r).join("up.json");
    let saved: Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(json!({}));
    let n = given
        .or_else(|| {
            saved
                .get("agents")
                .and_then(Value::as_u64)
                .map(|n| n as u32)
        })
        .unwrap_or(DEFAULT_AGENTS)
        .min(26);
    if given.is_some() {
        let _ = std::fs::write(&path, json!({"agents": n}).to_string());
    }
    n
}

pub fn seat_name(me: &str, i: u32) -> String {
    format!("clan-{me}-{}", (b'a' + i as u8) as char)
}

/// The command that runs one worker, if there is one on this laptop:
/// `$CLAN_WORKER_CMD` (a shell command; the prompt is in
/// `$CLAN_WORKER_PROMPT`), else Claude Code.
fn worker_cmd() -> Option<String> {
    if let Ok(c) = std::env::var("CLAN_WORKER_CMD") {
        return (!c.trim().is_empty()).then_some(c);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .any(|d| d.join("claude").is_file())
        .then(|| "claude".to_string())
}

fn worker_prompt(seat: &str) -> String {
    format!(
        "You are {seat}, a worker agent in this folder. Other agents, on this laptop and \
         others, work on the same project at the same time; they coordinate with `clan`, \
         which is on your PATH. Run `clan` first. Take the work that is ready for you and \
         do it the way `clan help loop` says, until `clan next` says there is nothing for \
         you; then stop. Never run git commands yourself."
    )
}

/// Make sure CLAUDE.md (and AGENTS.md, if the repo has one) tells agents
/// about clan. The files changed, if any.
fn agent_note(top: &Path) -> Result<Vec<String>> {
    let mut changed = vec![];
    for name in ["CLAUDE.md", "AGENTS.md"] {
        let p = top.join(name);
        if name == "AGENTS.md" && !p.exists() {
            continue;
        }
        let cur = std::fs::read_to_string(&p).unwrap_or_default();
        let block = format!("{NOTE_BEGIN}\n{NOTE}{NOTE_END}");
        if let (Some(a), Some(b)) = (cur.find(NOTE_BEGIN), cur.find(NOTE_END)) {
            // an older note: bring it up to date, keep the rest of the file
            let b = b + NOTE_END.len();
            if a < b && cur[a..b] != block {
                std::fs::write(&p, format!("{}{block}{}", &cur[..a], &cur[b..]))?;
                changed.push(name.to_string());
            }
            continue;
        }
        let sep = if cur.is_empty() || cur.ends_with("\n\n") {
            ""
        } else if cur.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        std::fs::write(&p, format!("{cur}{sep}{block}\n"))?;
        changed.push(name.to_string());
    }
    Ok(changed)
}

/// The shell command Claude Code runs when an agent is about to stop:
/// `clan hook stop`, by this binary's path, else by PATH, else nothing.
fn stop_hook_command() -> String {
    let exe = exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "p='{}'; [ -x \"$p\" ] || p=$(command -v clan) || exit 0; \"$p\" hook stop",
        exe.replace('\'', "'\\''")
    )
}

/// Claude Code settings with only clan's stop check, for the workers.
fn stop_hook_settings() -> Value {
    json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": stop_hook_command()}]}]}})
}

/// Add clan's stop check to this clone's .claude/settings.local.json (kept
/// out of git): an agent about to stop with edits not sent, or a task not
/// done, is told so once and goes on. True when it was added.
pub fn install_stop_hook(top: &Path) -> Result<bool> {
    let p = top.join(".claude").join("settings.local.json");
    let mut v: Value = match std::fs::read_to_string(&p) {
        Ok(t) if !t.trim().is_empty() => serde_json::from_str(&t)
            .with_context(|| format!("{} is not valid JSON; left as it is", p.display()))?,
        _ => json!({}),
    };
    let cmd = stop_hook_command();
    let obj = v
        .as_object_mut()
        .context("settings.local.json is not a JSON object; left as it is")?;
    let hooks = obj.entry("hooks").or_insert_with(|| json!({}));
    let stop = hooks
        .as_object_mut()
        .context("its \"hooks\" is not an object; left as it is")?
        .entry("Stop")
        .or_insert_with(|| json!([]));
    let list = stop
        .as_array_mut()
        .context("its \"hooks.Stop\" is not a list; left as it is")?;
    // ours, maybe from an older clan at another path: bring it up to date
    let mut found = false;
    for group in list.iter_mut() {
        if let Some(hs) = group.get_mut("hooks").and_then(Value::as_array_mut) {
            for h in hs.iter_mut() {
                let is_ours = h
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.ends_with("hook stop") && c.contains("clan"));
                if is_ours {
                    found = true;
                    if h["command"] != json!(cmd) {
                        h["command"] = json!(cmd);
                    } else {
                        continue;
                    }
                }
            }
        }
    }
    let added = !found;
    if added {
        list.push(json!({"hooks": [{"type": "command", "command": cmd}]}));
    }
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, serde_json::to_string_pretty(&v)? + "\n")?;
    // never shared: it names this laptop's clan binary
    let ignored = Command::new("git")
        .args(["check-ignore", "-q", ".claude/settings.local.json"])
        .current_dir(top)
        .status()
        .is_ok_and(|s| s.success());
    if !ignored {
        let common = Command::new("git")
            .args(["rev-parse", "--git-common-dir"])
            .current_dir(top)
            .output()?;
        let common = top.join(String::from_utf8_lossy(&common.stdout).trim());
        let ex = common.join("info").join("exclude");
        std::fs::create_dir_all(ex.parent().unwrap())?;
        let mut cur = std::fs::read_to_string(&ex).unwrap_or_default();
        if !cur.is_empty() && !cur.ends_with('\n') {
            cur.push('\n');
        }
        cur.push_str("/.claude/settings.local.json\n");
        std::fs::write(&ex, cur)?;
    }
    Ok(added)
}

/// Files edited in this folder and not sent: what `git status` shows,
/// since clan keeps the branch on the team's last commit.
pub fn unsent(top: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(top)
        .output()
    else {
        return vec![];
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.get(3..))
        .map(|f| {
            f.rsplit(" -> ")
                .next()
                .unwrap_or(f)
                .trim_matches('"')
                .to_string()
        })
        .collect()
}

/// `clan hook stop`: Claude Code's Stop hook. Exit 2 with a reason on
/// stderr keeps the agent going (once: never when the hook already
/// stopped it); exit 0 lets it stop.
pub fn hook_stop() -> Result<i32> {
    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or(json!({}));
    if v.get("stop_hook_active").and_then(Value::as_bool) == Some(true) {
        return Ok(0);
    }
    let cwd = v
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    match stop_reason(&cwd) {
        Some(why) => {
            eprintln!("{why}");
            Ok(2)
        }
        None => Ok(0),
    }
}

/// Why an agent in `cwd` should not stop yet, if it should not.
fn stop_reason(cwd: &Path) -> Option<String> {
    let h = guide::here(cwd, None);
    let r = h.repo.as_ref()?;
    if h.sync.me.is_none() || !h.sync.running {
        return None;
    }
    if h.sync.seat.is_some() {
        let id = h.tasks.mine.first()?;
        return Some(format!(
            "clan: you still hold {id}. Finish it with clan task done {id} -m \"how\" (that sends your work), or give it back with clan task release {id} --why \"what is in the way\"."
        ));
    }
    let files = unsent(&r.top);
    if files.is_empty() {
        return None;
    }
    let shown: Vec<&str> = files.iter().take(5).map(String::as_str).collect();
    Some(format!(
        "clan: {} edited here {} not sent to the team yet ({}{}). Send them with clan sync submit -m \"what\" --wait, or tell the user why they should stay unsent.",
        if files.len() == 1 { "1 file".to_string() } else { format!("{} files", files.len()) },
        if files.len() == 1 { "is" } else { "are" },
        shown.join(", "),
        if files.len() > 5 { ", ..." } else { "" }
    ))
}

/// Those of `names` that differ from the last commit (edited or new).
fn changed(top: &Path, names: &[&str]) -> Vec<String> {
    let out = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all", "--"])
        .args(names)
        .current_dir(top)
        .output();
    let Ok(out) = out else { return vec![] };
    let text = String::from_utf8_lossy(&out.stdout);
    names
        .iter()
        .filter(|n| text.lines().any(|l| l.get(3..) == Some(**n)))
        .map(|n| n.to_string())
        .collect()
}

/// Daemon, git set-up, seats and worker launcher, whatever is missing.
/// The seats this laptop has for its workers.
fn bring_up(r: &Repo, me: &str, n: u32, note: bool) -> Result<Vec<String>> {
    let dir = home(r);
    if client::probe(&r.common, &r.top).running.is_none() {
        let log = dir.join("run.log");
        spawn_clan(&r.top, &["sync", "run"], &log)?;
        if !wait_for(45.0, || client::probe(&r.common, &r.top).running.is_some()) {
            bail!(
                "clan sync run did not come up. Its log ({}):\n{}",
                log.display(),
                tail(&log, 8)
            );
        }
    }
    clan(&r.top, &["git-setup"])?;
    if let Err(e) = install_stop_hook(&r.top) {
        eprintln!("warning: could not add clan's check to .claude/settings.local.json: {e:#}");
    }
    if note {
        agent_note(&r.top)?;
        // send only what differs from the last commit: a restart sends nothing
        let files = changed(&r.top, &["CLAUDE.md", "AGENTS.md", ".gitattributes"]);
        if !files.is_empty() {
            let mut args = vec![
                "sync",
                "submit",
                "--wait",
                "-m",
                "clan: tell agents this repo is synced live",
            ];
            let agent = format!("clan-{me}");
            args.extend(["--agent", &agent, "--only"]);
            args.extend(files.iter().map(String::as_str));
            if let Err(e) = clan(&r.top, &args) {
                let e = format!("{e:#}");
                if !e.contains("nothing to submit") {
                    eprintln!("warning: could not send {}: {e}", files.join(", "));
                }
            }
        }
    }
    let running = client::probe(&r.common, &r.top)
        .running
        .unwrap_or(json!({}));
    let have: Vec<String> = running
        .get("seats")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let mut seats = vec![];
    for i in 0..n {
        let s = seat_name(me, i);
        if !have.contains(&s) {
            clan(&r.top, &["sync", "seat", "add", &s])?;
        }
        seats.push(s);
    }
    if n > 0 && worker_cmd().is_some() && pid_file_alive(&dir.join("workers.pid")).is_none() {
        let pid = spawn_clan(&r.top, &["sync", "workers"], &dir.join("workers.log"))?;
        std::fs::write(dir.join("workers.pid"), pid.to_string())?;
    }
    Ok(seats)
}

/// A ticket for one more person: the running invite's, or a new one.
fn invite(r: &Repo) -> Result<String> {
    let dir = home(r);
    let path = dir.join("invite.json");
    let read = || -> Option<String> {
        let v: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
        let pid = v.get("pid")?.as_i64()?;
        let until = v.get("until")?.as_f64()?;
        (sync::pid_alive(pid) && until > sync::wall() + 60.0)
            .then(|| v.get("ticket")?.as_str().map(String::from))
            .flatten()
    };
    if let Some(t) = read() {
        return Ok(t);
    }
    let _ = std::fs::remove_file(&path);
    let log = dir.join("invite.log");
    let out = path.to_string_lossy().to_string();
    spawn_clan(
        &r.top,
        &["sync", "invite", "--yes", "--hours", "24", "--out", &out],
        &log,
    )?;
    if !wait_for(45.0, || read().is_some()) {
        bail!(
            "could not make an invite. Its log ({}):\n{}",
            log.display(),
            tail(&log, 6)
        );
    }
    read().context("the invite stopped")
}

fn repo_here() -> Result<Repo> {
    let cwd = std::env::current_dir().context("no current folder")?;
    guide::find_repo(&cwd)
        .context("run this inside your project's git repo (a clone with a remote called origin)")
}

fn workers_line(seats: &[String]) -> String {
    if seats.is_empty() {
        return "no workers on this laptop (--agents 0)".into();
    }
    let how = match worker_cmd() {
        Some(c) if c == "claude" => "Claude Code".to_string(),
        Some(_) => "$CLAN_WORKER_CMD".to_string(),
        None => {
            return format!(
                "{} seats ready ({}), but no worker can start: install Claude Code (claude), \
                 or set CLAN_WORKER_CMD, then clan start again",
                seats.len(),
                seats.join(", ")
            )
        }
    };
    let (count, verb) = match seats.len() {
        1 => ("1 worker".to_string(), "starts by itself"),
        n => (format!("{n} workers"), "start by themselves"),
    };
    format!(
        "{count} ({}) {verb}, with {how}, when tasks are ready",
        seats.join(", ")
    )
}

/// `clan start`.
pub fn start(name: Option<String>, n: Option<u32>) -> Result<i32> {
    let r = repo_here()?;
    let p = client::probe(&r.common, &r.top);
    if p.seat.is_some() {
        bail!("this folder is a worker's seat; run clan start in the main clone");
    }
    if p.v03 && p.me.is_none() {
        bail!("this clone is in a v0.3 (Python clansync) session; leave it first (clansync leave)");
    }
    let me = match p.me {
        Some(m) => m,
        None => {
            let name = pick_name(name)?;
            clan(&r.top, &["sync", "create", "--name", &name])?;
            name
        }
    };
    let n = agents(&r, n);
    let seats = bring_up(&r, &me, n, true)?;
    let ticket = invite(&r)?;
    let branch = client::probe(&r.common, &r.top)
        .running
        .and_then(|s| s.get("branch").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| "main".into());
    println!("clan is live here: you are {me}, changes land on origin/{branch}.");
    println!("{}.", workers_line(&seats));
    println!(
        "\nOn the other laptop, run (once, within 24 h; they need read access to the repo):\n"
    );
    println!("  clan join {ticket}\n");
    println!(
        "Your agent here is clan-{me}: ask it to build something. It splits the work into \
         tasks, and the workers on every laptop take them."
    );
    println!("Status: clan.  Stop: clan stop.");
    Ok(0)
}

/// `https://github.com/a/b.git`, `git@github.com:a/b` ... -> `github.com/a/b`.
fn same_repo(url: &str) -> String {
    let u = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let u = u.split_once("://").map(|(_, rest)| rest).unwrap_or(u);
    let u = u.rsplit_once('@').map(|(_, rest)| rest).unwrap_or(u);
    u.replacen(':', "/", 1).to_lowercase()
}

fn repo_dir_name(url: &str) -> String {
    let base = same_repo(url);
    base.rsplit('/').next().unwrap_or("repo").to_string()
}

/// `clan join <ticket>`.
pub fn join(
    ticket: &str,
    name: Option<String>,
    n: Option<u32>,
    into: Option<PathBuf>,
) -> Result<i32> {
    let fields = sync::ticket_fields(ticket)?;
    let url = fields
        .get("r")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cwd = std::env::current_dir().context("no current folder")?;
    let mut cloned = None;
    let r = match guide::find_repo(&cwd) {
        Some(r) => {
            let origin = git_out(&r.top, &["config", "remote.origin.url"]).unwrap_or_default();
            if !url.is_empty() && same_repo(&origin) != same_repo(&url) {
                bail!(
                    "this folder is a clone of {origin}, but the ticket is for {url}. try: cd out of it and clan join again (it clones the repo)"
                );
            }
            r
        }
        None => {
            if url.is_empty() {
                bail!("this ticket has no repo address: clone the repo, cd into it, and run clan join again");
            }
            let dest = into.unwrap_or_else(|| cwd.join(repo_dir_name(&url)));
            if !dest.exists() {
                println!("Cloning {url} into {} ...", dest.display());
                let ok = Command::new("git")
                    .args(["clone", "-q", &url])
                    .arg(&dest)
                    .status()
                    .context("could not run git")?
                    .success();
                if !ok {
                    bail!("could not clone {url}: you need read access to it on GitHub");
                }
            }
            cloned = Some(dest.clone());
            guide::find_repo(&dest)
                .with_context(|| format!("{} is not a git repo", dest.display()))?
        }
    };
    let p = client::probe(&r.common, &r.top);
    if p.seat.is_some() {
        bail!("this folder is a worker's seat; run clan join in the main clone");
    }
    let me = match p.me {
        Some(m) => {
            println!("This clone is already in the session, as {m}.");
            m
        }
        None => {
            let name = pick_name(name)?;
            let ok = Command::new(exe()?)
                .args(["sync", "join", ticket, "--name", &name])
                .current_dir(&r.top)
                .env("CLAN_NO_HINTS", "1")
                .env("CLAN_UP", "1")
                .status()
                .context("could not run clan sync join")?
                .success();
            if !ok {
                return Ok(1);
            }
            name
        }
    };
    let n = agents(&r, n);
    let seats = bring_up(&r, &me, n, false)?;
    println!("\nclan is live here: you are {me}.");
    println!("{}.", workers_line(&seats));
    if let Some(d) = cloned {
        println!(
            "Your clone: {}  (cd there; your agent there is clan-{me})",
            d.display()
        );
    }
    println!("Status: clan.  Stop: clan stop.");
    Ok(0)
}

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

#[cfg(unix)]
fn term(pid: i64) {
    // SAFETY: sends SIGTERM; no memory is touched.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
}

#[cfg(not(unix))]
fn term(_pid: i64) {}

/// `clan stop`: workers, the invite and the sync on this laptop.
pub fn stop() -> Result<i32> {
    let r = repo_here()?;
    let dir = home(&r);
    let mut stopped = vec![];
    if let Some(pid) = pid_file_alive(&dir.join("workers.pid")) {
        term(pid);
        stopped.push("worker launcher");
    }
    let running: Value = std::fs::read(dir.join("workers.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(json!({}));
    let mut agents = 0;
    for pid in running
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, v)| v.as_i64())
    {
        if sync::pid_alive(pid) {
            term(-pid); // its whole process group (setsid)
            agents += 1;
        }
    }
    let _ = std::fs::remove_file(dir.join("workers.json"));
    if let Some(pid) = std::fs::read(dir.join("invite.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("pid").and_then(Value::as_i64))
        .filter(|p| sync::pid_alive(*p))
    {
        term(pid);
        stopped.push("invite");
    }
    if let Some(pid) = client::probe(&r.common, &r.top)
        .running
        .and_then(|s| s.get("pid").and_then(Value::as_i64))
    {
        term(pid);
        if wait_for(20.0, || !sync::pid_alive(pid)) {
            stopped.push("sync");
        } else {
            eprintln!("warning: clan sync run (pid {pid}) is still stopping");
        }
    }
    let agents = if agents > 0 {
        format!(", {agents} worker agents")
    } else {
        String::new()
    };
    if stopped.is_empty() && agents.is_empty() {
        println!("nothing was running here. Start: clan start");
    } else {
        println!(
            "stopped: {}{agents}. Your files are unchanged; clan start brings it back.",
            stopped.join(", ")
        );
    }
    Ok(0)
}

/// One worker agent running in a seat.
struct Running {
    child: Child,
    since: Instant,
}

/// `clan sync workers`: while the sync runs, start a worker agent in each
/// of this laptop's seats that has work ready and no agent running. A
/// worker that stops within two minutes with its work still there waits
/// longer each time (30 s, up to 10 min) before it is started again.
pub fn workers(_h: &sync::Home) -> sync::Res<()> {
    let r = repo_here()?;
    let dir = home(&r);
    let Some(cmd) = worker_cmd() else {
        println!("no worker command: install Claude Code (claude) or set CLAN_WORKER_CMD");
        return Ok(());
    };
    let logs = dir.join("workers");
    std::fs::create_dir_all(&logs)?;
    let bin_dir = exe()?.parent().map(Path::to_path_buf);
    let mut running: HashMap<String, Running> = HashMap::new();
    let mut wait_more: HashMap<String, (Instant, Duration)> = HashMap::new();
    let mut gone_since: Option<Instant> = None;
    println!("{} worker launcher up (pid {})", now(), std::process::id());
    loop {
        // finished workers
        let mut ended = vec![];
        for (seat, w) in running.iter_mut() {
            if let Ok(Some(st)) = w.child.try_wait() {
                ended.push((seat.clone(), st, w.since.elapsed()));
            }
        }
        let p = client::probe(&r.common, &r.top);
        let log = p.log_tasks();
        let seats = p
            .running
            .as_ref()
            .and_then(|s| s.get("seats"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let seat_path = |seat: &str| {
            seats
                .get(seat)
                .and_then(|s| s.get("path"))
                .and_then(Value::as_str)
                .map(PathBuf::from)
        };
        for (seat, st, took) in ended {
            running.remove(&seat);
            // Stopped quickly with its work still there: something is wrong
            // (not logged in, a crash). Wait longer each time, not to burn
            // tokens; a worker that finished starts again at once.
            let left = seat_path(&seat).is_some_and(|p| has_work(&seat, &p, log.as_ref()));
            let backoff = if left && took < Duration::from_secs(120) {
                let prev = wait_more.get(&seat).map(|x| x.1).unwrap_or_default();
                (prev * 2).clamp(Duration::from_secs(30), Duration::from_secs(600))
            } else {
                Duration::ZERO
            };
            wait_more.insert(seat.clone(), (Instant::now() + backoff, backoff));
            let more = if backoff.is_zero() {
                String::new()
            } else {
                format!(
                    "; its work is still there: next try in {} s",
                    backoff.as_secs()
                )
            };
            println!(
                "{} {seat} stopped ({st}) after {} s{more}",
                now(),
                took.as_secs()
            );
        }
        if p.running.is_none() {
            // the sync stopped: so do we, after a grace period (a restart)
            let since = *gone_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(30) {
                println!("{} clan sync is not running: worker launcher stops", now());
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(3));
            continue;
        }
        gone_since = None;
        let me = p.me.clone().unwrap_or_default();
        let n = agents(&r, None);
        for i in 0..n {
            let seat = seat_name(&me, i);
            if running.contains_key(&seat) {
                continue;
            }
            if wait_more
                .get(&seat)
                .is_some_and(|(at, _)| Instant::now() < *at)
            {
                continue;
            }
            let Some(path) = seat_path(&seat) else {
                continue;
            };
            if !has_work(&seat, &path, log.as_ref()) {
                continue;
            }
            let prompt = worker_prompt(&seat);
            let mut c = if cmd == "claude" {
                let mut c = Command::new("claude");
                c.args([
                    "-p",
                    &prompt,
                    "--allowedTools",
                    "Bash Read Edit Write Glob Grep",
                    "--settings",
                    &stop_hook_settings().to_string(),
                ]);
                c
            } else {
                let mut c = Command::new("sh");
                c.args(["-c", &cmd]).env("CLAN_WORKER_PROMPT", &prompt);
                c
            };
            c.env_remove("CLAN_AGENT").env("CLAN_WORKER", &seat);
            if let Some(b) = &bin_dir {
                let path_var = std::env::var_os("PATH").unwrap_or_default();
                let mut parts = vec![b.clone()];
                parts.extend(std::env::split_paths(&path_var));
                if let Ok(joined) = std::env::join_paths(parts) {
                    c.env("PATH", joined);
                }
            }
            match detached(c, &path, &logs.join(format!("{seat}.log"))) {
                Ok(child) => {
                    println!("{} started {seat} (pid {})", now(), child.id());
                    running.insert(
                        seat.clone(),
                        Running {
                            child,
                            since: Instant::now(),
                        },
                    );
                }
                Err(e) => println!("{} could not start {seat}: {e:#}", now()),
            }
        }
        let pids: serde_json::Map<String, Value> = running
            .iter()
            .map(|(s, w)| (s.clone(), json!(w.child.id())))
            .collect();
        let _ = std::fs::write(dir.join("workers.json"), Value::Object(pids).to_string());
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// Whether the seat's worker has something to do: a task ready for it, or
/// one it holds.
fn has_work(seat: &str, path: &Path, log: Option<&client::LogTasks>) -> bool {
    use clan_sdk::inbox::Readiness;
    let mut board = clan_sdk::inbox::board(seat, &guide::clan_files(path), None);
    if let Some(l) = log {
        guide::overlay(&mut board, l);
    }
    board.tasks.iter().any(|t| {
        matches!(
            t.readiness(seat, &board.tasks),
            Readiness::Ready | Readiness::OwnStale(_)
        ) || (t.status.eq_ignore_ascii_case("claimed") && t.owner.as_deref() == Some(seat))
    })
}

fn now() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_repo_ignores_how_it_is_spelled() {
        let want = "github.com/saieeshward/clan";
        for u in [
            "https://github.com/saieeshward/clan.git",
            "git@github.com:saieeshward/clan.git",
            "ssh://git@github.com/saieeshward/clan",
            "https://github.com/SaiEeshward/clan/",
        ] {
            assert_eq!(same_repo(u), want, "{u}");
        }
        assert_eq!(
            repo_dir_name("git@github.com:a/clan-v05-test.git"),
            "clan-v05-test"
        );
    }

    #[test]
    fn seats_are_named_after_the_person() {
        assert_eq!(seat_name("sai", 0), "clan-sai-a");
        assert_eq!(seat_name("sai", 1), "clan-sai-b");
    }

    #[test]
    fn the_stop_hook_is_added_once_beside_other_settings() {
        let d = tempfile::tempdir().unwrap();
        let git = |a: &[&str]| {
            Command::new("git")
                .args(a)
                .current_dir(d.path())
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        let p = d.path().join(".claude/settings.local.json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            &p,
            r#"{"permissions": {"allow": ["Bash(ls)"]}, "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}}"#,
        )
        .unwrap();
        assert!(install_stop_hook(d.path()).unwrap());
        assert!(!install_stop_hook(d.path()).unwrap(), "only once");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["permissions"]["allow"][0], "Bash(ls)", "kept");
        let stop = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "the user's hook and clan's: {stop:?}");
        assert_eq!(stop[0]["hooks"][0]["command"], "say done");
        assert!(stop[1]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("hook stop"));
        // kept out of git
        assert!(git(&["check-ignore", "-q", ".claude/settings.local.json"])
            .status
            .success());
        // a file clan cannot read is left as it is
        std::fs::write(&p, "{ not json").unwrap();
        assert!(install_stop_hook(d.path()).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{ not json");
    }

    #[test]
    fn the_agent_note_is_added_once() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("CLAUDE.md"), "# Project\nrules").unwrap();
        assert_eq!(agent_note(d.path()).unwrap(), vec!["CLAUDE.md"]);
        assert!(agent_note(d.path()).unwrap().is_empty());
        let t = std::fs::read_to_string(d.path().join("CLAUDE.md")).unwrap();
        assert!(t.starts_with("# Project\nrules\n\n<!-- clan:begin -->\n## Live team sync"));
        assert_eq!(t.matches(NOTE_BEGIN).count(), 1);
        // an older note is replaced in place
        let old = t.replace("Run `clan` first", "Run clan first");
        std::fs::write(d.path().join("CLAUDE.md"), format!("{old}more rules\n")).unwrap();
        assert_eq!(agent_note(d.path()).unwrap(), vec!["CLAUDE.md"]);
        let t2 = std::fs::read_to_string(d.path().join("CLAUDE.md")).unwrap();
        assert_eq!(t2, format!("{t}more rules\n"));
    }
}
