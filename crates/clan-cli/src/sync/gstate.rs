// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What clan sync v0.5 writes to git.
//!
//! - **`refs/clan/state`** (spec rule 1-3): the one ref clan writes. Each push
//!   writes a new commit whose message is the signed state (lease, member
//!   list, restore counters, log tip) and whose parents are the log tip and
//!   the previous valid state. So a fetch of the ref brings the log with it,
//!   and every reader can walk back to a state it trusts and check each step
//!   was signed by a member of the one before.
//! - **Log entries**: commits, each the first-parent child of the one before,
//!   with the clan metadata in a `Clan-Sync-Entry:` trailer. The genesis
//!   (entry 0) is where the branch was when the session started. `main` is a
//!   fast-forward mirror of the log.
//! - **`refs/clan/session`**: Python clansync's member list (v0.3). A v0.5
//!   session puts a marker there, so `clansync create` refuses to start a
//!   second, v0.3 session in the same repo.

use std::collections::BTreeMap;

use iroh::SecretKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::git::{Git, EMPTY_TREE};
use super::proto::{Ent, Lease, NewState};
use super::{pub_hex, pyjson, sign, verify, Res};

pub const PROTO: i64 = 2;
pub const R_STATE: &str = "refs/clan/state";
pub const R_MARK: &str = "refs/clan/session";
/// This clone's durable log.
pub const L_LOG: &str = "refs/clan-sync/log";
/// GitHub's state, as last fetched.
pub const L_STATE: &str = "refs/clan-sync/r/state";
pub const TRAILER: &str = "Clan-Sync-Entry: ";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogRef {
    pub n: usize,
    pub tip: String,
}

/// The signed message of a state commit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateObj {
    pub clan_sync: i64,
    pub id: String,
    pub branch: String,
    pub budget: i64,
    pub genesis: String,
    pub term: u64,
    pub leader: Option<String>,
    pub nonce: String,
    pub released: bool,
    pub members: Vec<(String, String)>,
    pub ctrs: BTreeMap<String, u64>,
    /// Which process of each member reported its counter.
    #[serde(default)]
    pub incs: BTreeMap<String, String>,
    /// Re-founded (rule 11) from this earlier session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub log: LogRef,
    /// Makes every push a new commit (rule 1).
    pub seq: String,
    pub at: i64,
    /// The signer's key.
    pub by: String,
    #[serde(default)]
    pub sig: String,
}

impl StateObj {
    pub fn lease(&self) -> Lease {
        Lease {
            term: self.term,
            leader: self.leader.clone(),
            nonce: self.nonce.clone(),
            released: self.released,
        }
    }

    fn body(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(m) = v.as_object_mut() {
            m.remove("sig");
        }
        v
    }

    pub fn sign(&mut self, sk: &SecretKey) {
        self.by = pub_hex(sk);
        self.sig = sign(sk, &[json!("state"), self.body()]);
    }

    /// Signed by `by`, and `by` is one of `keys`.
    pub fn signed_by_one_of(&self, keys: &[String]) -> bool {
        keys.contains(&self.by) && verify(&self.by, &self.sig, &[json!("state"), self.body()])
    }

    pub fn keys(&self) -> Vec<String> {
        self.members.iter().map(|x| x.1.clone()).collect()
    }

    /// A new state from the protocol core's swap, for this session.
    pub fn from_new(base: &StateObj, st: &NewState) -> StateObj {
        StateObj {
            clan_sync: PROTO,
            id: base.id.clone(),
            branch: base.branch.clone(),
            budget: base.budget,
            genesis: base.genesis.clone(),
            term: st.lease.term,
            leader: st.lease.leader.clone(),
            nonce: st.lease.nonce.clone(),
            released: st.lease.released,
            members: st.members.clone(),
            ctrs: st.ctrs.clone(),
            incs: st.incs.clone(),
            from: base.from.clone(),
            log: LogRef {
                n: st.log_len,
                tip: st.log_tip.clone(),
            },
            seq: super::token_hex(8),
            at: super::wall() as i64,
            by: String::new(),
            sig: String::new(),
        }
    }
}

/// Write a state commit: parents are the log tip and the previous valid state.
pub fn write_state(
    git: &Git,
    sk: &SecretKey,
    mut s: StateObj,
    prev: Option<&str>,
) -> Res<(String, StateObj)> {
    s.sign(sk);
    let msg = pyjson::dumps(&serde_json::to_value(&s)?);
    let mut parents: Vec<&str> = vec![s.log.tip.as_str()];
    if let Some(p) = prev.filter(|p| !p.is_empty() && *p != s.log.tip) {
        parents.push(p);
    }
    git.run_o(
        &["hash-object", "-t", "tree", "-w", "--stdin"],
        &super::git::Opt {
            inp: Some(b""),
            ..Default::default()
        },
    )?;
    let c = git.commit(EMPTY_TREE, &msg, &parents, None)?;
    Ok((c, s))
}

/// A state commit's message and parents, if it is a v0.5 state at all
/// (the signature is checked by the caller, against members it trusts).
pub fn read_state(git: &Git, rev: &str) -> Option<(StateObj, Vec<String>)> {
    let c = git.commits(&[rev.to_string()]).ok()?.into_iter().next()?;
    let s: StateObj = serde_json::from_str(c.2.trim()).ok()?;
    (s.clan_sync == PROTO).then_some((s, c.1))
}

/// The commit message of a log entry.
pub fn entry_msg(subject: &str, meta: &Value) -> String {
    let s = subject.lines().next().unwrap_or("").trim();
    let s = if s.is_empty() { "clan sync entry" } else { s };
    let body = subject.split_once('\n').map(|x| x.1.trim()).unwrap_or("");
    let body = if body.is_empty() {
        String::new()
    } else {
        format!("{body}\n\n")
    };
    format!("{s}\n\n{body}{TRAILER}{}\n", pyjson::dumps(meta))
}

/// A log entry from a commit: its metadata, with `parent` (first parent) added.
pub fn parse_entry(sha: &str, parents: &[String], msg: &str) -> Option<Ent> {
    let line = msg.lines().rev().find_map(|l| l.strip_prefix(TRAILER))?;
    let mut meta: Value = serde_json::from_str(line).ok()?;
    let m = meta.as_object_mut()?;
    let term = m.get("t")?.as_u64()?;
    let rid = m.get("rid")?.as_str()?.to_string();
    let ts = m.get("ts")?.as_i64()?;
    m.get("i")?.as_u64()?;
    m.insert(
        "parent".into(),
        json!(parents.first().cloned().unwrap_or_default()),
    );
    Some(Ent {
        sha: sha.into(),
        term,
        rid,
        ts,
        meta,
    })
}

pub fn genesis_ent(sha: &str) -> Ent {
    Ent {
        sha: sha.into(),
        term: 0,
        rid: "genesis".into(),
        ts: 0,
        meta: json!({"i": 0}),
    }
}

/// The marker a v0.5 session leaves in `refs/clan/session`.
pub fn marker() -> Value {
    json!({
        "clan_sync": PROTO,
        "note": "This repo runs clan sync v0.5 (protocol 2; refs/clan/state). Python clansync and clan sync v0.3 cannot join it.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_signed_and_tampering_shows() {
        let sk = SecretKey::from_bytes(&[3u8; 32]);
        let mut s = StateObj {
            clan_sync: PROTO,
            id: "x".into(),
            branch: "main".into(),
            budget: 6,
            genesis: "g".into(),
            term: 4,
            leader: Some("sai".into()),
            nonce: "n".into(),
            released: false,
            members: vec![("sai".into(), pub_hex(&sk))],
            ctrs: BTreeMap::new(),
            incs: BTreeMap::new(),
            from: None,
            log: LogRef {
                n: 3,
                tip: "t".into(),
            },
            seq: "q".into(),
            at: 1,
            by: String::new(),
            sig: String::new(),
        };
        s.sign(&sk);
        assert!(s.signed_by_one_of(&s.keys()));
        assert!(!s.signed_by_one_of(&["zz".into()]));
        let mut t = s.clone();
        t.term = 5;
        assert!(!t.signed_by_one_of(&s.keys()));
        // round trip through JSON, as it sits in a commit message
        let back: StateObj =
            serde_json::from_str(&pyjson::dumps(&serde_json::to_value(&s).unwrap())).unwrap();
        assert!(back.signed_by_one_of(&s.keys()));
    }

    #[test]
    fn entries_round_trip_through_a_commit_message() {
        let meta = json!({"i": 2, "t": 3, "rid": "sai:1", "ts": 10, "k": "change"});
        let msg = entry_msg("fix the parser\n\nlonger text", &meta);
        assert!(
            msg.starts_with("fix the parser\n\nlonger text\n\nClan-Sync-Entry: {"),
            "{msg}"
        );
        let e = parse_entry("abc", &["p1".into(), "p2".into()], &msg).unwrap();
        assert_eq!((e.term, e.rid.as_str(), e.ts), (3, "sai:1", 10));
        assert_eq!(e.meta["parent"], json!("p1"));
        assert!(parse_entry("abc", &[], "no trailer").is_none());
    }
}
