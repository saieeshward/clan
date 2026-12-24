// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The task state machine (spec rule 7): a deterministic function of the
//! committed log, so every member computes the same owners and the same
//! answers.
//!
//! - **CLAIM** is valid if the task has no owner; it starts a new epoch.
//!   A repeated claim by the owner is answered "yours" again.
//! - **TAKEOVER(task, from epoch)** is valid only if the task is claimed,
//!   not done, still at that epoch, and the owner has been quiet for the
//!   claim lease, measured by entry timestamps (CHK-8). It starts a new epoch.
//! - **PATCH** and **DONE** carry (task, epoch) and are valid only from the
//!   current owner at the current epoch (R1-F5, SIM). A valid one counts as
//!   the owner's activity.
//! - **RELEASE(task, epoch)** (an addition to the spec, for `release.sh`):
//!   valid from the owner at the current epoch, before DONE; the task is
//!   open again and the next claim starts a new epoch.
//!
//! Answers: an ownership question (CLAIM, TAKEOVER) is answered from the
//! **current** state, so a claim that was taken over since reads "lost"
//! (SIM cached-reply control). PATCH, DONE and RELEASE are answered with the
//! outcome recorded at their position (CHK-9), never judged again later.
//! A request id seen before is a retry: it changes nothing and gets the
//! answer of its first occurrence.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

/// Default claim lease, in seconds.
pub const TASK_LEASE: i64 = 600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Op {
    Claim {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease: Option<i64>,
    },
    Takeover {
        from: u64,
    },
    Patch {
        epoch: u64,
    },
    Done {
        epoch: u64,
    },
    Release {
        epoch: u64,
    },
}

/// One task request, as it sits in a log entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Req {
    pub task: String,
    pub agent: String,
    #[serde(flatten)]
    pub op: Op,
}

/// What a request did at its position in the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "out", rename_all = "lowercase")]
pub enum Outcome {
    /// Claim or takeover granted: the agent owns the task at `epoch`.
    Yours { epoch: u64 },
    /// Claim refused: somebody owns it.
    Taken { owner: String },
    /// Takeover refused.
    Denied { why: String },
    /// Patch accepted under `epoch`.
    Landed { epoch: u64 },
    /// Done accepted under `epoch`.
    Done { epoch: u64 },
    /// Release accepted.
    Released { epoch: u64 },
    /// Patch, done or release refused.
    Rejected { why: String },
}

impl Outcome {
    /// Did this request change the task (and, for a patch, may its edits land)?
    pub fn ok(&self) -> bool {
        matches!(
            self,
            Outcome::Yours { .. }
                | Outcome::Landed { .. }
                | Outcome::Done { .. }
                | Outcome::Released { .. }
        )
    }
}

/// The answer an agent gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Yours {
        epoch: u64,
    },
    /// It was yours at `epoch` but is not any more: taken over or released.
    Lost {
        epoch: u64,
        owner: Option<String>,
    },
    /// Yours at `epoch`, and you finished it.
    Finished {
        epoch: u64,
    },
    Recorded(Outcome),
}

impl Answer {
    pub fn ok(&self) -> bool {
        match self {
            Answer::Yours { .. } | Answer::Finished { .. } => true,
            Answer::Lost { .. } => false,
            Answer::Recorded(o) => o.ok(),
        }
    }

    pub fn text(&self, task: &str) -> String {
        match self {
            Answer::Yours { epoch } => format!("{task} is yours (epoch {epoch})"),
            Answer::Finished { epoch } => format!("{task} is done, by you (epoch {epoch})"),
            Answer::Lost { epoch, owner } => match owner {
                Some(o) => {
                    format!("{task} is not yours any more: {o} holds it (your epoch {epoch} ended)")
                }
                None => {
                    format!("{task} is not yours any more (your epoch {epoch} ended; it is open)")
                }
            },
            Answer::Recorded(o) => match o {
                Outcome::Yours { epoch } => format!("{task} is yours (epoch {epoch})"),
                Outcome::Taken { owner } => format!("{task} is taken by {owner}: take another"),
                Outcome::Denied { why } => format!("takeover of {task} refused: {why}"),
                Outcome::Landed { epoch } => format!("{task}: accepted (epoch {epoch})"),
                Outcome::Done { epoch } => format!("{task} marked done (epoch {epoch})"),
                Outcome::Released { epoch } => format!("{task} released (epoch {epoch} ended)"),
                Outcome::Rejected { why } => format!("{task}: refused: {why}"),
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Task {
    pub owner: Option<String>,
    pub epoch: u64,
    pub done: bool,
    /// Timestamp (ms) of the owner's last valid activity.
    pub act: i64,
    /// Claim lease in seconds.
    pub lease: i64,
}

/// Why a task file at `path` for task `id`, showing `status` and `owner`
/// (`none` for nobody), would say what the log state `t` does not; None when
/// it mirrors it. The leader refuses such a change: the log decides who
/// holds a task, files only mirror it.
pub fn mirror_refusal(path: &str, id: &str, status: &str, owner: &str, t: &Task) -> Option<String> {
    let (want_s, want_o, log) = match (&t.owner, t.done) {
        (Some(o), true) => ("done", o.clone(), format!("it is done by {o}")),
        (Some(o), false) => (
            "claimed",
            o.clone(),
            format!("{o} holds it (epoch {})", t.epoch),
        ),
        (None, _) if t.epoch == 0 => ("open", "none".into(), "it was never claimed".into()),
        (None, _) => (
            "open",
            "none".into(),
            format!("it is open (epoch {})", t.epoch),
        ),
    };
    if status == want_s && owner == want_o {
        return None;
    }
    let fix = match (&t.owner, t.done, status) {
        (Some(o), false, "done") if *o == owner => {
            format!("{o} finishes it with: clan task done {id} -m \"how\"")
        }
        (None, false, "claimed") => format!("claim it with: clan task claim {id}"),
        _ => format!(
            "set them back (clan patch-data {path} --set status={want_s} --set owner={want_o}) \
             and use clan task claim|done|release {id}"
        ),
    };
    Some(format!(
        "{path} says status {status}, owner {owner}, but the clan log says {log}. \
         The log decides who holds a task; task files only mirror it. try: {fix}"
    ))
}

/// The state machine, fed entry by entry.
#[derive(Clone, Debug, Default)]
pub struct Machine {
    pub tasks: BTreeMap<String, Task>,
    /// request id -> (its request, its outcome, log position of its first occurrence)
    pub out: HashMap<String, (Req, Outcome, usize)>,
}

impl Machine {
    /// Apply the request at log position `at`, stamped `ts` (ms). A request
    /// id seen before is a retry: no change, its first outcome is returned.
    pub fn apply(&mut self, at: usize, rid: &str, ts: i64, r: &Req) -> Outcome {
        if let Some((_, o, _)) = self.out.get(rid) {
            return o.clone();
        }
        let t = self.tasks.entry(r.task.clone()).or_default();
        let mine = t.owner.as_deref() == Some(r.agent.as_str());
        let o = match &r.op {
            Op::Claim { lease } => {
                if t.owner.is_none() && !t.done {
                    t.owner = Some(r.agent.clone());
                    t.epoch += 1;
                    t.act = ts;
                    t.lease = lease.filter(|l| *l >= 0).unwrap_or(TASK_LEASE);
                    Outcome::Yours { epoch: t.epoch }
                } else if mine && !t.done {
                    Outcome::Yours { epoch: t.epoch }
                } else {
                    Outcome::Taken {
                        owner: t.owner.clone().unwrap_or_default(),
                    }
                }
            }
            Op::Takeover { from } => {
                let quiet = ts - t.act;
                if t.owner.is_none() {
                    Outcome::Denied {
                        why: "it is not claimed; claim it".into(),
                    }
                } else if t.done {
                    Outcome::Denied {
                        why: "it is done".into(),
                    }
                } else if mine {
                    Outcome::Denied {
                        why: "it is already yours".into(),
                    }
                } else if t.epoch != *from {
                    Outcome::Denied {
                        why: format!("it is at epoch {}, not {from}", t.epoch),
                    }
                } else if quiet < t.lease * 1000 {
                    Outcome::Denied {
                        why: format!(
                            "{} has been quiet {} s of its {} s lease",
                            t.owner.as_deref().unwrap_or(""),
                            quiet / 1000,
                            t.lease
                        ),
                    }
                } else {
                    t.owner = Some(r.agent.clone());
                    t.epoch += 1;
                    t.act = ts;
                    Outcome::Yours { epoch: t.epoch }
                }
            }
            Op::Patch { epoch } | Op::Done { epoch } | Op::Release { epoch } => {
                if !mine {
                    Outcome::Rejected {
                        why: format!("not yours (owner {})", t.owner.as_deref().unwrap_or("none")),
                    }
                } else if *epoch != t.epoch {
                    Outcome::Rejected {
                        why: format!("epoch {epoch} ended; the task is at epoch {}", t.epoch),
                    }
                } else if t.done {
                    Outcome::Rejected {
                        why: "it is already done".into(),
                    }
                } else {
                    t.act = ts;
                    match r.op {
                        Op::Done { .. } => {
                            t.done = true;
                            Outcome::Done { epoch: t.epoch }
                        }
                        Op::Release { .. } => {
                            t.owner = None;
                            Outcome::Released { epoch: t.epoch }
                        }
                        _ => Outcome::Landed { epoch: t.epoch },
                    }
                }
            }
        };
        self.out.insert(rid.to_string(), (r.clone(), o.clone(), at));
        o
    }

    /// The answer to request `rid`, or None if it is not in the log.
    pub fn answer(&self, rid: &str) -> Option<Answer> {
        let (r, o, _) = self.out.get(rid)?;
        Some(match (&r.op, o) {
            (Op::Claim { .. } | Op::Takeover { .. }, Outcome::Yours { epoch }) => {
                let t = self.tasks.get(&r.task).cloned().unwrap_or_default();
                if t.owner.as_deref() == Some(r.agent.as_str()) && t.epoch == *epoch {
                    if t.done {
                        Answer::Finished { epoch: *epoch }
                    } else {
                        Answer::Yours { epoch: *epoch }
                    }
                } else {
                    Answer::Lost {
                        epoch: *epoch,
                        owner: t.owner,
                    }
                }
            }
            _ => Answer::Recorded(o.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(task: &str, agent: &str, op: Op) -> Req {
        Req {
            task: task.into(),
            agent: agent.into(),
            op,
        }
    }

    fn claim(a: &str) -> Req {
        req("T", a, Op::Claim { lease: Some(600) })
    }

    /// The cold-start trial: T3's file said done while the log said its
    /// owner still held it. Such a file is refused; one that mirrors is not.
    #[test]
    fn a_task_file_may_not_say_more_or_less_than_the_log() {
        let mut m = Machine::default();
        let p = "tasks/T3.clan";
        let t = |m: &Machine| m.tasks.get("T").cloned().unwrap_or_default();
        assert_eq!(mirror_refusal(p, "T", "open", "none", &t(&m)), None);
        let why = mirror_refusal(p, "T", "claimed", "a1", &t(&m)).unwrap();
        assert!(
            why.contains("never claimed") && why.contains("clan task claim T"),
            "{why}"
        );
        m.apply(1, "c1", 0, &claim("a1"));
        assert_eq!(mirror_refusal(p, "T", "claimed", "a1", &t(&m)), None);
        let why = mirror_refusal(p, "T", "done", "a1", &t(&m)).unwrap();
        assert!(
            why.contains("a1 holds it (epoch 1)") && why.contains("clan task done T"),
            "{why}"
        );
        assert!(mirror_refusal(p, "T", "open", "none", &t(&m)).is_some());
        assert!(mirror_refusal(p, "T", "claimed", "a2", &t(&m)).is_some());
        m.apply(2, "d1", 1, &req("T", "a1", Op::Done { epoch: 1 }));
        assert_eq!(mirror_refusal(p, "T", "done", "a1", &t(&m)), None);
        assert!(mirror_refusal(p, "T", "claimed", "a1", &t(&m)).is_some());
        let mut m = Machine::default();
        m.apply(1, "c1", 0, &claim("a1"));
        m.apply(2, "r1", 1, &req("T", "a1", Op::Release { epoch: 1 }));
        assert_eq!(mirror_refusal(p, "T", "open", "none", &t(&m)), None);
        assert!(mirror_refusal(p, "T", "claimed", "a1", &t(&m)).is_some());
    }

    #[test]
    fn claim_patch_done() {
        let mut m = Machine::default();
        assert_eq!(
            m.apply(1, "c1", 0, &claim("a1")),
            Outcome::Yours { epoch: 1 }
        );
        assert_eq!(
            m.apply(2, "c2", 1, &claim("a2")),
            Outcome::Taken { owner: "a1".into() }
        );
        assert_eq!(
            m.apply(3, "p1", 2, &req("T", "a1", Op::Patch { epoch: 1 })),
            Outcome::Landed { epoch: 1 }
        );
        assert_eq!(
            m.apply(4, "p2", 3, &req("T", "a2", Op::Patch { epoch: 1 })),
            Outcome::Rejected {
                why: "not yours (owner a1)".into()
            }
        );
        assert_eq!(
            m.apply(5, "d1", 4, &req("T", "a1", Op::Done { epoch: 1 })),
            Outcome::Done { epoch: 1 }
        );
        assert_eq!(m.answer("c1"), Some(Answer::Finished { epoch: 1 }));
        assert!(
            !m.apply(6, "c3", 5, &claim("a3")).ok(),
            "a done task cannot be claimed"
        );
        // a retry changes nothing and repeats the first answer
        assert_eq!(
            m.apply(7, "c2", 6, &claim("a2")),
            Outcome::Taken { owner: "a1".into() }
        );
        assert_eq!(m.answer("nope"), None);
    }

    /// CHK-8: a takeover is valid only once the owner has been quiet for the
    /// lease, by entry timestamps, and only from the epoch it names.
    #[test]
    fn chk8_takeover_needs_the_lease_to_run_out_and_the_right_epoch() {
        let mut m = Machine::default();
        m.apply(1, "c1", 0, &claim("a1"));
        m.apply(2, "p1", 500_000, &req("T", "a1", Op::Patch { epoch: 1 }));
        // 200 s after the owner's last patch: refused
        let o = m.apply(3, "k2", 700_000, &req("T", "a2", Op::Takeover { from: 1 }));
        assert!(matches!(o, Outcome::Denied { .. }), "{o:?}");
        // a fresh request id after the lease ran out: granted, new epoch
        assert_eq!(
            m.apply(
                4,
                "k2b",
                1_100_001,
                &req("T", "a2", Op::Takeover { from: 1 })
            ),
            Outcome::Yours { epoch: 2 }
        );
        // a third agent saw a1 as dead too, but names epoch 1: refused
        let o = m.apply(
            5,
            "k3",
            5_000_000,
            &req("T", "a3", Op::Takeover { from: 1 }),
        );
        assert!(matches!(o, Outcome::Denied { .. }), "{o:?}");
        // the zombie a1 comes back with an edit under epoch 1: rejected (R1-F5, I9)
        assert!(!m
            .apply(6, "p1b", 5_000_001, &req("T", "a1", Op::Patch { epoch: 1 }))
            .ok());
        assert!(!m
            .apply(7, "d1", 5_000_002, &req("T", "a1", Op::Done { epoch: 1 }))
            .ok());
        assert!(m
            .apply(8, "d2", 5_000_003, &req("T", "a2", Op::Done { epoch: 2 }))
            .ok());
    }

    /// CHK-9 and the SIM cached-reply control: ownership answers come from
    /// the current state; patch answers are the outcome at their position.
    #[test]
    fn chk9_answers_ownership_now_and_patches_as_recorded() {
        let mut m = Machine::default();
        m.apply(1, "c1", 0, &req("T", "a1", Op::Claim { lease: Some(0) }));
        m.apply(2, "p1", 1, &req("T", "a1", Op::Patch { epoch: 1 }));
        assert_eq!(m.answer("c1"), Some(Answer::Yours { epoch: 1 }));
        m.apply(3, "k2", 2, &req("T", "a2", Op::Takeover { from: 1 }));
        // the claim, asked again (a retry), is no longer "yours" (cached_reply is broken)
        assert_eq!(
            m.answer("c1"),
            Some(Answer::Lost {
                epoch: 1,
                owner: Some("a2".into())
            })
        );
        // p1 landed when it was made; it is never re-judged as rejected (evalnow is broken)
        assert_eq!(
            m.answer("p1"),
            Some(Answer::Recorded(Outcome::Landed { epoch: 1 }))
        );
        assert_eq!(m.answer("k2"), Some(Answer::Yours { epoch: 2 }));
    }

    #[test]
    fn release_reopens_with_a_new_epoch() {
        let mut m = Machine::default();
        m.apply(1, "c1", 0, &claim("a1"));
        assert!(
            !m.apply(2, "r0", 1, &req("T", "a2", Op::Release { epoch: 1 }))
                .ok(),
            "only the owner releases"
        );
        assert_eq!(
            m.apply(3, "r1", 2, &req("T", "a1", Op::Release { epoch: 1 })),
            Outcome::Released { epoch: 1 }
        );
        assert_eq!(
            m.answer("c1"),
            Some(Answer::Lost {
                epoch: 1,
                owner: None
            })
        );
        assert_eq!(
            m.apply(4, "c2", 3, &claim("a2")),
            Outcome::Yours { epoch: 2 }
        );
        assert!(!m
            .apply(5, "p", 4, &req("T", "a1", Op::Patch { epoch: 1 }))
            .ok());
    }

    /// R1-F5: a zombie of the same agent name, from an epoch that ended,
    /// is refused even after that agent holds the task again.
    #[test]
    fn a_patch_from_an_ended_epoch_of_the_same_agent_is_refused() {
        let mut m = Machine::default();
        m.apply(1, "c1", 0, &claim("a1"));
        m.apply(2, "r1", 1, &req("T", "a1", Op::Release { epoch: 1 }));
        assert_eq!(
            m.apply(3, "c2", 2, &claim("a1")),
            Outcome::Yours { epoch: 2 }
        );
        assert!(!m
            .apply(4, "p1", 3, &req("T", "a1", Op::Patch { epoch: 1 }))
            .ok());
        assert!(!m
            .apply(5, "d1", 4, &req("T", "a1", Op::Done { epoch: 1 }))
            .ok());
        assert_eq!(
            m.apply(6, "p2", 5, &req("T", "a1", Op::Patch { epoch: 2 })),
            Outcome::Landed { epoch: 2 }
        );
    }

    /// check.py's `sm` model, exhaustively: every log of up to 6 requests
    /// drawn (with repeats) from five, answered again after every entry.
    /// I1: a done/landed answer is never contradicted later.
    /// I2: never two agents told "yours" at the same epoch.
    /// I2b: nobody is told "yours" after the task was reported done.
    #[test]
    fn exhaustive_task_logs_keep_i1_i2_i2b() {
        let reqs: Vec<(&str, Req)> = vec![
            ("c1", req("T", "a1", Op::Claim { lease: Some(0) })),
            ("p1", req("T", "a1", Op::Patch { epoch: 1 })),
            ("d1", req("T", "a1", Op::Done { epoch: 1 })),
            ("k2", req("T", "a2", Op::Takeover { from: 1 })),
            ("k3", req("T", "a3", Op::Takeover { from: 1 })),
        ];
        let mut n = 0usize;
        let mut stack: Vec<Vec<usize>> = vec![vec![]];
        while let Some(log) = stack.pop() {
            if log.len() >= 6 {
                continue;
            }
            for k in 0..reqs.len() {
                let mut l2 = log.clone();
                l2.push(k);
                n += 1;
                // replay the log, answering every request in it after each entry
                let mut m = Machine::default();
                let mut told: Vec<(String, String, Answer)> = vec![]; // (rid, agent, answer)
                for (i, &j) in l2.iter().enumerate() {
                    let (rid, r) = &reqs[j];
                    m.apply(i + 1, rid, i as i64 + 1, r);
                    for (rid2, r2) in reqs.iter().filter(|(x, _)| m.out.contains_key(*x)) {
                        let a = m.answer(rid2).unwrap();
                        for (r0, _, a0) in &told {
                            if r0 == rid2 {
                                let was = matches!(
                                    a0,
                                    Answer::Recorded(Outcome::Done { .. } | Outcome::Landed { .. })
                                        | Answer::Finished { .. }
                                );
                                assert!(
                                    !was || a == *a0,
                                    "I1 on {l2:?}: {rid2} was told {a0:?}, now {a:?}"
                                );
                            }
                        }
                        if let Answer::Yours { epoch } = a {
                            for (_, ag0, a0) in &told {
                                if let Answer::Yours { epoch: e0 } = a0 {
                                    assert!(!(*e0 == epoch && *ag0 != r2.agent), "I2 on {l2:?}");
                                }
                                let done = matches!(
                                    a0,
                                    Answer::Recorded(Outcome::Done { .. })
                                        | Answer::Finished { .. }
                                );
                                assert!(!done, "I2b on {l2:?}: {} told yours after done", r2.agent);
                            }
                        }
                        told.push((rid2.to_string(), r2.agent.clone(), a));
                    }
                }
                stack.push(l2);
            }
        }
        assert!(n > 4000, "{n} logs");
    }
}
