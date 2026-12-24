// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Git, by running the `git` program, as Python clansync does.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{fail, pyjson, Res};

pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Options for one git run.
#[derive(Default)]
pub struct Opt<'a> {
    pub inp: Option<&'a [u8]>,
    pub index: Option<&'a Path>,
    /// Exit codes that are not an error (default: only 0).
    pub ok: &'a [i32],
    pub env: &'a [(&'a str, &'a str)],
    pub timeout: Option<Duration>,
}

/// What one git run printed.
pub struct Raw {
    pub code: Option<i32>,
    pub out: Vec<u8>,
    pub err: Vec<u8>,
}

/// One folder of a repository: the main clone or a linked worktree (a seat).
#[derive(Clone, Debug)]
pub struct Git {
    pub top: PathBuf,
    /// The clansync home, `<common git dir>/clan-sync`, shared by all seats.
    pub dir: PathBuf,
    /// A linked worktree, not the main clone.
    pub linked: bool,
    /// File name, in `dir`, of the index used to snapshot this folder.
    pub snap: String,
}

fn realpath(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

impl Git {
    pub fn new(cwd: &Path, snap: &str) -> Res<Git> {
        let r = Command::new("git")
            .args([
                "rev-parse",
                "--show-toplevel",
                "--absolute-git-dir",
                "--git-common-dir",
            ])
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output();
        let r = match r {
            Ok(r) if r.status.success() => r,
            _ => return fail("run this inside a git repository"),
        };
        let out = String::from_utf8_lossy(&r.stdout).to_string();
        let mut lines = out.split('\n');
        let top = lines.next().unwrap_or("").to_string();
        let gitdir = lines.next().unwrap_or("").to_string();
        let common = lines.next().unwrap_or("").to_string();
        let abs_cwd = std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let common = realpath(&abs_cwd.join(common));
        let linked = realpath(Path::new(&gitdir)) != common;
        let dir = common.join("clan-sync");
        std::fs::create_dir_all(dir.join("inbox"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            let _ =
                std::fs::set_permissions(dir.join("inbox"), std::fs::Permissions::from_mode(0o700));
        }
        Ok(Git {
            top: PathBuf::from(top),
            dir,
            linked,
            snap: snap.to_string(),
        })
    }

    /// Run git; returns (exit code, stdout).
    pub fn exec(&self, args: &[&str], o: &Opt) -> Res<(i32, Vec<u8>)> {
        let name = args.first().copied().unwrap_or("");
        let r = self.exec_raw(args, o)?;
        let Some(code) = r.code else {
            return fail(format!("git {name} timed out"));
        };
        let ok: &[i32] = if o.ok.is_empty() { &[0] } else { o.ok };
        if !ok.contains(&code) {
            let e = String::from_utf8_lossy(&r.err);
            return fail(format!("git {name}: {}", tail(e.trim(), 400)));
        }
        Ok((code, r.out))
    }

    /// Run git; exit code (None: killed after the timeout), stdout, stderr.
    ///
    /// Every run flushes what it writes to the disk before it returns
    /// (`core.fsync=committed,reference`, spec rule 9). On Linux the child
    /// dies with the thread that started it, so a push of a daemon killed
    /// with -9 does not land minutes later.
    pub fn exec_raw(&self, args: &[&str], o: &Opt) -> Res<Raw> {
        let mut cmd = Command::new("git");
        cmd.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.quotePath=false",
            "-c",
            "core.fsync=committed,reference",
            "-c",
            "core.fsyncMethod=fsync",
        ])
        .args(args)
        .current_dir(&self.top)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(if o.inp.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            cmd.env(
                "GIT_SSH_COMMAND",
                "ssh -o BatchMode=yes -o ConnectTimeout=10",
            );
        }
        for (k, v) in o.env {
            cmd.env(k, v);
        }
        if let Some(i) = o.index {
            cmd.env("GIT_INDEX_FILE", i);
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: prctl is async-signal-safe and touches only this child.
            unsafe {
                cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    Ok(())
                });
            }
        }
        let name = args.first().copied().unwrap_or("");
        let mut child = cmd
            .spawn()
            .map_err(|e| super::err(format!("git {name}: {e}")))?;
        let writer = o.inp.map(|b| {
            let mut stdin = child.stdin.take().expect("piped stdin");
            let b = b.to_vec();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&b);
            })
        });
        let mut so = child.stdout.take().expect("piped stdout");
        let mut se = child.stderr.take().expect("piped stderr");
        let t_out = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = so.read_to_end(&mut v);
            v
        });
        let t_err = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = se.read_to_end(&mut v);
            v
        });
        let limit = o.timeout.unwrap_or(Duration::from_secs(120));
        let start = Instant::now();
        let mut wait = Duration::from_micros(200);
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break Some(s);
            }
            if start.elapsed() > limit {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(wait);
            wait = (wait * 2).min(Duration::from_millis(5));
        };
        if let Some(w) = writer {
            let _ = w.join();
        }
        let out = t_out.join().unwrap_or_default();
        let err = t_err.join().unwrap_or_default();
        Ok(Raw {
            code: status.map(|s| s.code().unwrap_or(-1)),
            out,
            err,
        })
    }

    /// Run git, fail unless it exits 0; stdout as trimmed text.
    pub fn run(&self, args: &[&str]) -> Res<String> {
        Ok(text(&self.exec(args, &Opt::default())?.1))
    }

    pub fn run_o(&self, args: &[&str], o: &Opt) -> Res<String> {
        Ok(text(&self.exec(args, o)?.1))
    }

    /// Run git accepting the exit codes in `ok`; (code, trimmed stdout).
    pub fn run_ok(&self, args: &[&str], ok: &[i32]) -> Res<(i32, String)> {
        let (c, o) = self.exec(
            args,
            &Opt {
                ok,
                ..Default::default()
            },
        )?;
        Ok((c, text(&o)))
    }

    pub fn rev(&self, x: &str) -> Option<String> {
        match self.run_ok(&["rev-parse", "-q", "--verify", x], &[0, 1, 128]) {
            Ok((0, out)) => Some(out),
            _ => None,
        }
    }

    pub fn tree(&self, x: &str) -> Res<String> {
        self.run(&["rev-parse", &format!("{x}^{{tree}}")])
    }

    pub fn is_ancestor(&self, a: &str, b: &str) -> bool {
        matches!(
            self.run_ok(&["merge-base", "--is-ancestor", a, b], &[0, 1, 128]),
            Ok((0, _))
        )
    }

    /// `git config user.<k>`, or the empty string.
    pub fn config(&self, key: &str) -> String {
        self.run_ok(&["config", key], &[0, 1])
            .map(|x| x.1)
            .unwrap_or_default()
    }

    pub fn tmp_index(&self) -> PathBuf {
        let mut b = [0u8; 8];
        super::random(&mut b);
        self.dir.join(format!("idx{}", hex::encode(b)))
    }

    /// (tree of the working folder without ignored files, its index file).
    pub fn snapshot(&self) -> Res<(String, PathBuf)> {
        let idx = self.dir.join(&self.snap);
        let o = Opt {
            index: Some(&idx),
            ..Default::default()
        };
        self.run_o(&["add", "-A", "."], &o)?;
        Ok((self.run_o(&["write-tree"], &o)?, idx))
    }

    /// `base` with only `paths` taken from `from` (added, changed or
    /// removed): the tree of a submit limited to those paths.
    pub fn overlay(&self, base: &str, from: &str, paths: &[String]) -> Res<String> {
        let idx = self.tmp_index();
        let r = (|| -> Res<String> {
            let o = Opt {
                index: Some(&idx),
                ..Default::default()
            };
            self.run_o(&["read-tree", base], &o)?;
            for p in paths {
                let entry = self.run(&["ls-tree", "-z", from, "--", p])?;
                let entry = entry.trim_end_matches('\0');
                match entry.split_once('\t') {
                    Some((meta, _)) => {
                        let f: Vec<&str> = meta.split(' ').collect();
                        if f.len() != 3 || f[1] != "blob" {
                            return fail(format!("{p} is not a file"));
                        }
                        let info = format!("{},{},{p}", f[0], f[2]);
                        self.run_o(&["update-index", "--add", "--cacheinfo", &info], &o)?;
                    }
                    None => {
                        self.run_o(&["update-index", "--force-remove", "--", p], &o)?;
                    }
                }
            }
            self.run_o(&["write-tree"], &o)
        })();
        let _ = std::fs::remove_file(&idx);
        r
    }

    pub fn diff(&self, a: &str, b: &str) -> Res<Vec<u8>> {
        Ok(self
            .exec(
                &[
                    "diff-tree",
                    "-r",
                    "-p",
                    "--binary",
                    "--full-index",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    a,
                    b,
                ],
                &Opt::default(),
            )?
            .1)
    }

    pub fn files(&self, a: &str, b: &str) -> Res<Vec<String>> {
        let out = self.run(&["diff-tree", "-r", "--name-only", "--no-renames", "-z", a, b])?;
        Ok(out
            .split('\0')
            .filter(|f| !f.is_empty())
            .map(String::from)
            .collect())
    }

    /// tree + patch -> new tree, or None if it does not fit.
    pub fn apply(&self, tree: &str, patch: &[u8]) -> Option<String> {
        let idx = self.tmp_index();
        let r = (|| -> Res<Option<String>> {
            let o = Opt {
                index: Some(&idx),
                ..Default::default()
            };
            self.run_o(&["read-tree", tree], &o)?;
            let (code, _) = self.exec(
                &["apply", "--cached", "--3way", "--whitespace=nowarn", "-"],
                &Opt {
                    inp: Some(patch),
                    index: Some(&idx),
                    ok: &[0, 1, 128],
                    ..Default::default()
                },
            )?;
            if code == 0 {
                Ok(Some(self.run_o(&["write-tree"], &o)?))
            } else {
                Ok(None)
            }
        })();
        for p in [
            idx.clone(),
            PathBuf::from(format!("{}.lock", idx.display())),
        ] {
            let _ = std::fs::remove_file(p);
        }
        r.ok().flatten()
    }

    pub fn commit(
        &self,
        tree: &str,
        msg: &str,
        parents: &[&str],
        env: Option<&[(&str, &str)]>,
    ) -> Res<String> {
        const ID: &[(&str, &str)] = &[
            ("GIT_AUTHOR_NAME", "clansync"),
            ("GIT_AUTHOR_EMAIL", "clansync@localhost"),
            ("GIT_AUTHOR_DATE", "1700000000 +0000"),
            ("GIT_COMMITTER_NAME", "clansync"),
            ("GIT_COMMITTER_EMAIL", "clansync@localhost"),
            ("GIT_COMMITTER_DATE", "1700000000 +0000"),
        ];
        let mut args = vec!["commit-tree", tree];
        for p in parents {
            args.push("-p");
            args.push(p);
        }
        self.run_o(
            &args,
            &Opt {
                inp: Some(msg.as_bytes()),
                env: env.unwrap_or(ID),
                ..Default::default()
            },
        )
    }

    /// Three-way merge of trees -> (tree, conflicted files). On conflict the
    /// tree holds conflict markers.
    pub fn merge(&self, base: &str, ours: &str, theirs: &str) -> Res<(String, Vec<String>)> {
        if base == theirs || ours == theirs {
            return Ok((ours.to_string(), vec![]));
        }
        if base == ours {
            return Ok((theirs.to_string(), vec![]));
        }
        let b = self.commit(base, "base", &[], None)?;
        let o = self.commit(ours, "yours", &[&b], None)?;
        let t = self.commit(theirs, "team", &[&b], None)?;
        let (code, out) = self.run_ok(
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                &o,
                &t,
            ],
            &[0, 1],
        )?;
        let mut lines = out.split('\n');
        let tree = lines.next().unwrap_or("").to_string();
        let bad: Vec<String> = if code != 0 {
            lines
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        } else {
            vec![]
        };
        Ok((tree, bad))
    }

    /// A commit whose message is the JSON of `obj` (sessions, leases).
    pub fn note(&self, obj: &Value, parents: &[&str]) -> Res<String> {
        self.run_o(
            &["hash-object", "-t", "tree", "-w", "--stdin"],
            &Opt {
                inp: Some(b""),
                ..Default::default()
            },
        )?;
        self.commit(EMPTY_TREE, &pyjson::dumps(obj), parents, None)
    }

    pub fn read_note(&self, rev: &str) -> Option<Value> {
        let msg = self.run(&["log", "-1", "--format=%B", rev]).ok()?;
        serde_json::from_str(&msg).ok()
    }

    /// The objects reachable from `tip` and not from `base`, as one pack.
    pub fn pack(&self, tip: &str, base: &str) -> Res<Vec<u8>> {
        let inp = if base.is_empty() {
            format!("{tip}\n")
        } else {
            format!("{tip}\n^{base}\n")
        };
        Ok(self
            .exec(
                &["pack-objects", "--revs", "--stdout", "-q"],
                &Opt {
                    inp: Some(inp.as_bytes()),
                    ..Default::default()
                },
            )?
            .1)
    }

    /// Store the objects of a pack, flushed to the disk.
    pub fn unpack(&self, pack: &[u8]) -> Res<()> {
        self.exec(
            &["unpack-objects", "-q"],
            &Opt {
                inp: Some(pack),
                ..Default::default()
            },
        )?;
        Ok(())
    }

    /// (sha, parents, message) of commits: the ones named, in that order.
    pub fn commits(&self, shas: &[String]) -> Res<Vec<(String, Vec<String>, String)>> {
        let mut all = vec![];
        for part in shas.chunks(200) {
            let mut args = vec!["log", "--no-walk=unsorted", "--format=%H%x00%P%x00%B%x01"];
            args.extend(part.iter().map(String::as_str));
            all.extend(parse_log(&self.run_raw(&args)?));
        }
        Ok(all)
    }

    /// (sha, parents, message) along the first-parent chain of `tip`,
    /// newest first, at most `n`, stopping before `stop`.
    pub fn chain(
        &self,
        tip: &str,
        stop: Option<&str>,
        n: usize,
    ) -> Res<Vec<(String, Vec<String>, String)>> {
        let range = match stop {
            Some(s) => format!("{s}..{tip}"),
            None => tip.to_string(),
        };
        let n = format!("-n{}", n.min(i32::MAX as usize));
        Ok(parse_log(&self.run_raw(&[
            "log",
            "--first-parent",
            &n,
            "--format=%H%x00%P%x00%B%x01",
            &range,
        ])?))
    }

    fn run_raw(&self, args: &[&str]) -> Res<String> {
        Ok(String::from_utf8_lossy(&self.exec(args, &Opt::default())?.1).to_string())
    }
}

fn parse_log(out: &str) -> Vec<(String, Vec<String>, String)> {
    out.split('\u{1}')
        .filter(|r| !r.trim().is_empty())
        .map(|r| {
            let r = r.trim_start_matches('\n');
            let mut p = r.splitn(3, '\0');
            let sha = p.next().unwrap_or("").to_string();
            let parents = p
                .next()
                .unwrap_or("")
                .split_whitespace()
                .map(String::from)
                .collect();
            let msg = p.next().unwrap_or("").trim_end_matches('\n').to_string();
            (sha, parents, msg)
        })
        .collect()
}

/// Decoded, trimmed output, as Python's `.decode(errors='replace').strip()`.
pub fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim().to_string()
}

/// The last `n` characters of `s`.
pub fn tail(s: &str, n: usize) -> String {
    let c = s.chars().count();
    s.chars().skip(c.saturating_sub(n)).collect()
}
