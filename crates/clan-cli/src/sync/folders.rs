// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The folders a daemon keeps in sync: the main clone and its seats. Their
//! open changes are rebased onto the committed log as it grows; a change
//! that no longer fits is taken back (its edits stay in the folder), and a
//! folder whose unsubmitted edits clash pauses until `clan sync resolve`.
//! Unchanged from the v0.3 port, apart from the view, which is now the
//! committed log.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::Duration;

use serde_json::{json, Value};

use super::daemon::Daemon;
use super::git::{tail, Git, Opt};
use super::{err, fail, name_ok, secretish, sign, token_hex, wall, Change, Res, MAX_PATCH};

/// Files a whole-folder submit left out, with why ("generated", "new binary").
pub type Skipped = Vec<(String, &'static str)>;

pub struct Folder {
    pub seat: String,
    pub path: String,
    pub git: Option<Git>,
    /// Open changes, oldest first; each has `base` and `tree`.
    pub pending: Vec<Change>,
    /// Tree the folder was last brought to.
    pub synced: Option<String>,
    pub blocked: Option<Vec<String>>,
    pub quiet: (Option<String>, f64),
    pub stuck: bool,
}

impl Folder {
    pub fn new(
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

    pub fn label(&self, cap: bool) -> String {
        if !self.seat.is_empty() {
            format!("seat {}", self.seat)
        } else if cap {
            "Your folder".into()
        } else {
            "your folder".into()
        }
    }
}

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

pub fn real_str(p: &str) -> PathBuf {
    real(Path::new(p))
}

pub fn say_line(msg: &str) {
    println!("{} {msg}", chrono::Local::now().format("%H:%M:%S "));
}

/// A file a tool generates (bytecode, dependencies, build output, OS
/// litter): a whole-folder submit never sends it, and a clash on it is
/// settled by taking the team's copy. A `.clan` file never is.
pub fn generated(path: &str) -> bool {
    const DIRS: &[&str] = &[
        "__pycache__",
        "node_modules",
        "target",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
        ".tox",
        ".venv",
        ".gradle",
    ];
    const NAMES: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];
    const EXTS: &[&str] = &["pyc", "pyo", "class", "o", "obj"];
    if path.ends_with(".clan") {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    parts[..parts.len().saturating_sub(1)]
        .iter()
        .any(|d| DIRS.contains(d))
        || NAMES.contains(&name)
        || name
            .rsplit_once('.')
            .is_some_and(|(stem, x)| !stem.is_empty() && EXTS.contains(&x))
}

/// The note on files a whole-folder submit left out, one line per kind.
pub fn not_sent(skipped: &[(String, &'static str)]) -> String {
    let mut out = vec![];
    for kind in ["generated", "new binary"] {
        let ps: Vec<&str> = skipped
            .iter()
            .filter(|(_, k)| *k == kind)
            .map(|(p, _)| p.as_str())
            .collect();
        if ps.is_empty() {
            continue;
        }
        let shown = ps.iter().take(6).copied().collect::<Vec<_>>().join(", ");
        let more = if ps.len() > 6 { " ..." } else { "" };
        out.push(if kind == "generated" {
            format!("not sent (generated, add to .gitignore): {shown}{more}")
        } else {
            format!(
                "not sent (new binary file): {shown}{more}. On purpose? clan sync submit --only {} -m \"...\"",
                ps[0]
            )
        });
    }
    out.join("\n")
}

/// Whether bytes look binary, by git's rule: a NUL in the first 8000.
pub fn binary(b: &[u8]) -> bool {
    b.iter().take(8000).any(|&c| c == 0)
}

/// Whether text holds unresolved conflict markers (a `<<<<<<< ` line, then
/// `=======`, then `>>>>>>> `).
pub fn has_markers(b: &[u8]) -> bool {
    let s = String::from_utf8_lossy(b);
    let mut stage = 0;
    for l in s.lines() {
        stage = match stage {
            0 if l.starts_with("<<<<<<< ") || l == "<<<<<<<" => 1,
            1 if l == "=======" => 2,
            2 if l.starts_with(">>>>>>> ") || l == ">>>>>>>" => return true,
            s => s,
        };
    }
    false
}

pub fn first_line(s: &str, n: usize) -> String {
    s.lines().next().unwrap_or("").chars().take(n).collect()
}

/// Where a folder's HEAD stands against the log's main, when it is not on it.
#[derive(Debug, PartialEq)]
pub enum Ahead {
    /// Behind main, or on it: move it forward.
    Behind,
    /// Commits clan made that this clone's main has not caught up with yet
    /// (just after a restart): wait.
    Waiting,
    /// Commits made by hand on top of `base`, the newest commit main has.
    Hand(String, usize),
    /// No commit in common with main: clan cannot tell what to keep.
    Unknown,
}

/// The committer of every commit clan makes on the branch.
pub const CLAN_COMMITTER: &str = "clan-sync@localhost";

/// Walk HEAD's first parents back to a commit main has: hand-made commits
/// on the way are undone (keeping their edits); a commit clan made means
/// main has not caught up with this folder yet.
pub fn ahead(fg: &Git, head: &str, main: &str) -> Res<Ahead> {
    if fg.is_ancestor(head, main) {
        return Ok(Ahead::Behind);
    }
    let out = fg.run(&[
        "log",
        "--first-parent",
        "-n",
        "500",
        "--format=%H %ce",
        head,
    ])?;
    for (hand, line) in out.lines().enumerate() {
        let (c, email) = line.split_once(' ').unwrap_or((line, ""));
        if fg.is_ancestor(c, main) {
            return Ok(if hand == 0 {
                Ahead::Behind
            } else {
                Ahead::Hand(c.to_string(), hand)
            });
        }
        if email == CLAN_COMMITTER {
            return Ok(Ahead::Waiting);
        }
    }
    Ok(Ahead::Unknown)
}

impl Daemon {
    pub fn fgit(&mut self, seat: &str) -> Res<Git> {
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

    pub fn f(&mut self, seat: &str) -> &mut Folder {
        self.folders.get_mut(seat).expect("a known folder")
    }

    /// The bytes of `path` in `tree`, if it is there.
    pub fn blob(&self, tree: &str, path: &str) -> Option<Vec<u8>> {
        match self.git.exec(
            &["cat-file", "blob", &format!("{tree}:{path}")],
            &Opt {
                ok: &[0, 128],
                ..Default::default()
            },
        ) {
            Ok((0, b)) => Some(b),
            _ => None,
        }
    }

    /// The files of the change `synced` -> `tree` that a whole-folder submit
    /// leaves out, with why: generated files added or changed, and binary
    /// files that are new. Removing one is still sent.
    pub fn junk(&self, synced: &str, tree: &str) -> Res<Skipped> {
        let out = self.git.run(&[
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            "--name-status",
            synced,
            tree,
        ])?;
        let mut it = out.split('\0').filter(|x| !x.is_empty());
        let mut added = vec![];
        let mut skip = vec![];
        while let (Some(st), Some(path)) = (it.next(), it.next()) {
            if st == "D" {
                continue;
            }
            if generated(path) {
                skip.push((path.to_string(), "generated"));
            } else if st == "A" && !path.ends_with(".clan") {
                added.push(path.to_string());
            }
        }
        for p in added {
            if self.blob(tree, &p).is_some_and(|b| binary(&b)) {
                skip.push((p, "new binary"));
            }
        }
        Ok(skip)
    }

    /// The folder's unsubmitted edits: `[[path, why it is left out of a
    /// whole-folder submit, or null], ...]`, as JSON.
    pub fn changed(&mut self, seat: &str) -> Res<String> {
        self.sync_folder(seat, &HashSet::new())?;
        let fg = self.fgit(seat)?;
        let (tree, _) = fg.snapshot()?;
        let synced = match self.folders[seat].synced.clone() {
            Some(s) => s,
            None => self.main_tree()?,
        };
        let junk = self.junk(&synced, &tree)?;
        let list: Vec<Value> = fg
            .files(&synced, &tree)?
            .into_iter()
            .map(|p| {
                let why = junk.iter().find(|(j, _)| *j == p).map(|(_, w)| *w);
                json!([p, why])
            })
            .collect();
        Ok(serde_json::to_string(&list)?)
    }

    pub fn main_tree(&self) -> Res<String> {
        let m = self
            .main
            .clone()
            .ok_or_else(|| err("main is not known yet"))?;
        self.git.tree(&m)
    }

    // ---- the view: the committed log

    /// (tree of the committed log, ids of changes in my log past the
    /// committed prefix). A folder shows only committed entries; a change
    /// of mine already in the log is not taken back on a clash.
    pub fn view(&mut self) -> Res<(String, HashSet<String>)> {
        let base = self.main_tree()?;
        let k = self.core.commit;
        let ahead = self
            .core
            .log
            .iter()
            .skip(k + 1)
            .filter_map(|e| {
                e.meta
                    .get("c")
                    .and_then(|c| c.get("cid"))
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .collect();
        Ok((base, ahead))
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
        self.seen_at.insert(c.cid.clone(), now);
        self.submitted.entry(c.cid.clone()).or_insert_with(wall);
        self.send_change(c);
    }

    pub fn submit(
        &mut self,
        seat: &str,
        msg: &str,
        agent: &str,
        force: bool,
        task: Option<Value>,
        only: Option<&[String]>,
    ) -> Res<(String, Vec<String>, Skipped)> {
        let who = if seat.is_empty() { "you" } else { "this seat" };
        let clash = |b: &[String]| {
            err(format!(
                "PAUSED: a teammate changed the same lines as {who} in: {}. try: clan sync resolve",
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
        // --only: just those paths; the folder's other edits stay unsubmitted
        // the whole folder: never generated files, nor new binary files,
        // unless named with --only (.gitignore is respected by the snapshot)
        let skipped = match only {
            Some(_) => vec![],
            None => self.junk(&synced, &tree)?,
        };
        let tree = match only {
            Some(paths) => fg.overlay(&synced, &tree, paths)?,
            None if skipped.is_empty() => tree,
            None => {
                let keep: Vec<String> = fg
                    .files(&synced, &tree)?
                    .into_iter()
                    .filter(|p| !skipped.iter().any(|(s, _)| s == p))
                    .collect();
                fg.overlay(&synced, &tree, &keep)?
            }
        };
        let files = fg.files(&synced, &tree)?;
        if files.is_empty() {
            return fail(match only {
                Some(p) => format!("nothing to submit in {}", p.join(", ")),
                None if !skipped.is_empty() => format!(
                    "nothing to submit: {}",
                    not_sent(&skipped).replace("\n", " ")
                ),
                None => "nothing to submit: no edits since your last submit".to_string(),
            });
        }
        if !force {
            let marked: Vec<&String> = files
                .iter()
                .filter(|p| !p.ends_with(".clan"))
                .filter(|p| {
                    self.blob(&tree, p)
                        .is_some_and(|b| !binary(&b) && has_markers(&b))
                })
                .collect();
            if !marked.is_empty() {
                let m: Vec<&str> = marked.iter().map(|x| x.as_str()).collect();
                return fail(format!(
                    "not sent: {} still {} conflict markers (<<<<<<<). Edit them out, keeping both \
                     intents, then submit again (--force if they are meant to be there)",
                    m.join(", "),
                    if m.len() > 1 { "have" } else { "has" }
                ));
            }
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
        if let Some(mut t) = task {
            t["agent"] = json!(agent);
            self.tags.insert(c.cid.clone(), t);
        }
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
        Ok((c.cid, files, skipped))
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
            self.back_why.insert(c.cid.clone(), why.trim().to_string());
            self.say(format!(
                "TAKEN BACK {} \"{}\": {why}. The edits are still in {label}.",
                c.cid, c.msg
            ));
        }
        Ok(())
    }

    pub fn bury(&mut self, cids: Vec<String>) {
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
            // a seat made a moment ago: its files are its checked-out commit
            let head = self.fgit(seat).ok().and_then(|g| g.tree("HEAD").ok());
            let t = match head {
                Some(t) => t,
                None => self.main_tree()?,
            };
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
        // A clash on a generated file is no clash: take the team's copy (the
        // tool makes it again). Only real files pause the folder.
        let (gen, bad): (Vec<String>, Vec<String>) = bad.into_iter().partition(|p| generated(p));
        let tree = if gen.is_empty() {
            tree
        } else {
            self.git.overlay(&tree, target, &gen)?
        };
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
        if !gen.is_empty() {
            let label = self.folders[seat].label(false);
            self.say(format!(
                "{label}: took the team's copy of generated {} (your tools make it again)",
                gen.join(", ")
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
        // Say what is really in each file now: markers only where there are.
        let fpath = PathBuf::from(&self.folders[seat].path);
        let (mut texts, mut bins, mut other) = (vec![], vec![], vec![]);
        for x in files.iter().filter(|x| !x.ends_with(".clan")) {
            match std::fs::read(fpath.join(x)) {
                Ok(b) if !binary(&b) && has_markers(&b) => texts.push(x.clone()),
                Ok(b) if binary(&b) => bins.push(x.clone()),
                _ if self.blob(&mine, x).is_some_and(|b| binary(&b)) => bins.push(x.clone()),
                _ => other.push(x.clone()),
            }
        }
        let mut out = vec![];
        if !texts.is_empty() {
            out.push(format!(
                "Conflict markers (<<<<<<<) are now in: {}. Edit them, keeping both intents, then: clan sync submit -m \"...\"",
                texts.join(", ")
            ));
        }
        for b in &bins {
            out.push(format!(
                "{b} is binary: no conflict markers can go in it, and both sides changed it. \
                 Your version is kept in your folder (nothing of yours was lost).\n          \
                 Keep yours: submit as usual. Take the team's: clan sync resolve --theirs {b}"
            ));
        }
        if !other.is_empty() {
            out.push(format!(
                "{}: changed on one side and deleted on the other; your folder holds the changed \
                 version (or none). Check it; clan sync resolve --theirs <file> takes the team's",
                other.join(", ")
            ));
        }
        if !clans.is_empty() {
            out.push(self.resolve_clans(seat, &clans, &base, &mine, &want));
        }
        if out.is_empty() {
            out.push("resolved: the folder is up to date".into());
        }
        Ok(out.join("\n"))
    }

    /// `clan sync resolve --theirs PATH...`: put the team's copy (the
    /// committed log's) of each path into the folder, then resolve.
    pub fn take_theirs(&mut self, seat: &str, paths: &[String]) -> Res<String> {
        let main = self.main_tree()?;
        let fpath = PathBuf::from(&self.folders[seat].path);
        let mut took = vec![];
        for p in paths {
            let p = p.trim_start_matches("./");
            if p.is_empty() || p.split('/').any(|c| c == "..") {
                return fail(format!("{p:?} is not a path in this folder"));
            }
            let dest = fpath.join(p);
            match self.blob(&main, p) {
                Some(b) => {
                    if let Some(d) = dest.parent() {
                        std::fs::create_dir_all(d)?;
                    }
                    std::fs::write(&dest, b)?;
                    took.push(format!("{p} (the team's copy)"));
                }
                None => {
                    let _ = std::fs::remove_file(&dest);
                    took.push(format!("{p} (removed: the team has none)"));
                }
            }
        }
        let rest = self.resolve(seat)?;
        let mut out = format!("took {}", took.join(", "));
        if rest != "nothing to resolve" {
            out.push('\n');
            out.push_str(&rest);
        }
        Ok(out)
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

    /// A seat has a detached HEAD: move it to main, and its index with it, so
    /// git status there looks like the main folder's.
    pub fn move_seat(&mut self, seat: &str) {
        let r = (|| -> Res<()> {
            let fg = self.fgit(seat)?;
            let main = self.main.clone().unwrap_or_default();
            let head = fg.rev("HEAD").unwrap_or_default();
            if head != main {
                match ahead(&fg, &head, &main)? {
                    Ahead::Behind => {
                        fg.run(&["update-ref", "--no-deref", "HEAD", &main, &head])?;
                        fg.run(&["read-tree", &main])?;
                    }
                    Ahead::Waiting => return Ok(()),
                    Ahead::Hand(base, n) => {
                        let what =
                            self.undo_hand_commit(seat, &fg, (&base, n, &head), &main, None)?;
                        self.say(format!(
                            "seat {seat}: {what}; clan task done (or clan sync submit) sends them"
                        ));
                    }
                    Ahead::Unknown => {
                        if !self.folders[seat].stuck {
                            let path = self.folders[seat].path.clone();
                            self.say(format!(
                                "PAUSED seat {seat}: a git commit was made there by hand, on a history clan does not know. Undo it but keep the edits with:\n          git -C {path} reset --soft HEAD~1   then use: clan sync submit -m \"...\""
                            ));
                        }
                        self.f(seat).stuck = true;
                        return Ok(());
                    }
                }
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

    /// Undo the hand-made commits `Ahead::Hand` found in a folder, but keep
    /// every edit in them, as if they had never been committed: the edits
    /// stay in the folder, not yet sent, and the commits stay in git.
    /// `branch` is the branch to move (the main clone), or None for a seat
    /// (a detached HEAD). Returns what happened, for the log.
    pub fn undo_hand_commit(
        &mut self,
        seat: &str,
        fg: &Git,
        (base, n, head): (&str, usize, &str),
        main: &str,
        branch: Option<&str>,
    ) -> Res<String> {
        let base_tree = fg.tree(base)?;
        let subject = fg
            .run(&["log", "-1", "--format=%s", head])
            .unwrap_or_default();
        match branch {
            Some(b) => fg.run(&["update-ref", &format!("refs/heads/{b}"), main, head])?,
            None => fg.run(&["update-ref", "--no-deref", "HEAD", main, head])?,
        };
        fg.run(&["read-tree", main])?;
        // the folder's files are now its last synced commit plus the edits
        // (committed or not), so sync brings in main around them
        self.f(seat).synced = Some(base_tree);
        self.save()?;
        let short = &head[..head.len().min(8)];
        let what = if n > 1 {
            format!("{n} git commits made by hand (the last: {short} \"{subject}\")")
        } else {
            format!("a git commit made by hand ({short} \"{subject}\")")
        };
        Ok(format!(
            "{what}: clan undid it and kept its edits in the folder, not sent yet (the commit is still in git: git show {short})"
        ))
    }

    pub fn check(&self, tree: &str) -> Res<Option<String>> {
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
    pub fn auto(&mut self, seat: &str, now: f64, quiet_for: f64) -> Res<()> {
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
            self.submit(seat, &msg, agent, false, None, None)?;
        }
        Ok(())
    }

    /// One command from the CLI (submit, resolve, seat ...), run in the folder it names.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Which commits a folder's HEAD has that main lacks: clan's own (wait),
    /// made by hand (undo them, back to the newest commit main has), or on
    /// a history main does not share (pause).
    #[test]
    fn hand_made_commits_are_told_from_clans() {
        let d = tempfile::tempdir().unwrap();
        let run = |env: &[(&str, &str)], a: &[&str]| {
            let o = Command::new("git")
                .args(a)
                .current_dir(d.path())
                .envs(env.iter().copied())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "{a:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let me = [
            ("GIT_AUTHOR_NAME", "me"),
            ("GIT_AUTHOR_EMAIL", "me@x"),
            ("GIT_COMMITTER_NAME", "me"),
            ("GIT_COMMITTER_EMAIL", "me@x"),
        ];
        let clan = [
            ("GIT_AUTHOR_NAME", "me"),
            ("GIT_AUTHOR_EMAIL", "me@x"),
            ("GIT_COMMITTER_NAME", "clan sync"),
            ("GIT_COMMITTER_EMAIL", CLAN_COMMITTER),
        ];
        let commit = |env: &[(&str, &str)], m: &str| {
            run(env, &["commit", "-q", "--allow-empty", "-m", m]);
            run(env, &["rev-parse", "HEAD"])
        };
        run(&me, &["init", "-q", "-b", "main"]);
        let g = Git::new(d.path(), "snap").unwrap();
        let c1 = commit(&clan, "c1");
        let c2 = commit(&clan, "c2");
        assert_eq!(ahead(&g, &c1, &c2).unwrap(), Ahead::Behind);
        assert_eq!(ahead(&g, &c2, &c2).unwrap(), Ahead::Behind);
        // main lags this clone (just after a restart): wait for it
        assert_eq!(ahead(&g, &c2, &c1).unwrap(), Ahead::Waiting);
        let h1 = commit(&me, "by hand");
        let h2 = commit(&me, "by hand again");
        assert_eq!(ahead(&g, &h2, &c2).unwrap(), Ahead::Hand(c2.clone(), 2));
        assert_eq!(ahead(&g, &h1, &c2).unwrap(), Ahead::Hand(c2.clone(), 1));
        // hand-made on top of clan's commits main lacks yet: wait first
        assert_eq!(ahead(&g, &h2, &c1).unwrap(), Ahead::Waiting);
        // a history main does not share
        run(&me, &["checkout", "-q", "--orphan", "other"]);
        let o = commit(&me, "elsewhere");
        assert_eq!(ahead(&g, &o, &c2).unwrap(), Ahead::Unknown);
    }

    #[test]
    fn generated_files_are_known_by_name_and_clan_files_never_are() {
        for p in [
            "textkit/__pycache__/__init__.cpython-312.pyc",
            "__pycache__/x.txt",
            "a/b.pyc",
            "web/node_modules/left-pad/index.js",
            "target/debug/clan",
            "crates/x/target/release/y",
            ".DS_Store",
            "docs/.DS_Store",
            "Main.class",
            "src/x.o",
            ".pytest_cache/v/cache",
        ] {
            assert!(generated(p), "{p}");
        }
        for p in [
            "textkit/__init__.py",
            "tasks/T3.clan",
            "target/T3.clan",
            "src/target.rs",
            "targets/x.py",
            "logo.png",
            ".pyc",
            "docs/node_modules.md",
        ] {
            assert!(!generated(p), "{p}");
        }
    }

    #[test]
    fn markers_need_all_three_lines_and_binary_is_a_nul() {
        let m = b"a\n<<<<<<< 1234abcd\nmine\n=======\ntheirs\n>>>>>>> 9876fedc\nb\n";
        assert!(has_markers(m));
        assert!(!has_markers(b"a\n<<<<<<< not a conflict\nb\n"));
        assert!(!has_markers(b"=======\n>>>>>>> x\n"));
        assert!(binary(b"\x00\x01pyc"));
        assert!(!binary(b"plain text\n"));
    }

    #[test]
    fn the_not_sent_note_names_the_files_and_how_to_send_one() {
        let note = not_sent(&[
            ("a/__pycache__/x.pyc".into(), "generated"),
            ("logo.png".into(), "new binary"),
        ]);
        assert!(note.contains("not sent (generated, add to .gitignore): a/__pycache__/x.pyc"));
        assert!(note.contains("clan sync submit --only logo.png"), "{note}");
        assert_eq!(not_sent(&[]), "");
    }
}
