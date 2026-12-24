// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The replication protocol of clan sync v0.5 (`design/fast-path-v0.5.md`),
//! as a deterministic state machine with no git and no network in it.
//!
//! The daemon feeds it events (a read of GitHub's `refs/clan/state`, the
//! result of a compare-and-swap push, a message from a member, a tick of the
//! clock) and carries out what it asks for in [`Out`]: messages to send,
//! reads and pushes to run. Everything that must be on disk before the next
//! step goes through [`Store`], synchronously, so "persist, then act" is
//! the order of the code.
//!
//! The rules, by the spec's numbers (and the attack each one answers):
//! 1. leases: [`Core::maybe_acquire`], [`Core::lease_expired`] (RW-L3, SIM,
//!    CHK-1, CHK-2, CHK-7, RW-S4)
//! 2. fencing: [`Core::take`], [`Core::resolve_attempt`], [`Core::on_view`]
//!    (R1, CHK-10, CHK-3, CHK-5, RW-S3, RW-S5)
//! 3. replication: [`Core::on_accept`], [`Core::on_ack`] (R1-F2, CHK-4,
//!    CHK-6, RW-S5)
//! 4. commit: [`Core::advance`], [`Core::on_push`] (R1-F7)
//! 5. recovery: the base of a takeover (R1-F1, SIM)
//! 6. members: [`Core::change_members`], [`Core::quorum`] (SIM, CHK-1)
//! 8. restores and duplicates: [`Core::on_view`], [`Core::on_sync_reply`]
//!    (RW-S4, RW-S5, SIM)
//! 10. GitHub lag and refusals: [`Core::fast_ok`] (RW-L2)

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type Term = u64;

/// After GitHub refuses a push, the next try waits this long (seconds).
pub const REFUSED_BACKOFF: f64 = 10.0;
/// name -> public key, in the session's order.
pub type Members = Vec<(String, String)>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub term: Term,
    pub leader: Option<String>,
    /// The leader's process nonce: a restarted or copied process has another.
    pub nonce: String,
    #[serde(default)]
    pub released: bool,
}

impl Lease {
    /// The same grant: term, leader and process.
    pub fn same(&self, o: &Lease) -> bool {
        self.term == o.term && self.leader == o.leader && self.nonce == o.nonce
    }
}

/// One log entry: a commit in the clan log. Index 0 is the genesis commit
/// (where `main` was when the session was created).
#[derive(Clone, Debug, PartialEq)]
pub struct Ent {
    pub sha: String,
    pub term: Term,
    pub rid: String,
    /// Leader timestamp, ms; never decreasing along the log.
    pub ts: i64,
    pub meta: Value,
}

/// One read of `refs/clan/state` on GitHub.
#[derive(Clone, Debug, Default)]
pub struct View {
    /// The ref's actual value, valid or not (None: no such ref).
    pub rev: Option<String>,
    /// Signed by a member, well formed, and its log extends the last valid one.
    pub valid: bool,
    /// For an invalid value, these hold the last valid state seen.
    pub lease: Lease,
    pub members: Members,
    pub ctrs: BTreeMap<String, u64>,
    pub incs: BTreeMap<String, String>,
    pub log_len: usize,
    pub log_tip: String,
    /// Earlier valid states this one descends from (newest first).
    pub prior: Vec<String>,
    /// G's log relative to mine: the last index we share, and G's entries after it.
    pub fork: usize,
    pub ext: Vec<Ent>,
    /// The read started after the core last asked for one (`Out::Read`).
    pub fresh: bool,
}

/// A compare-and-swap of `refs/clan/state`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewState {
    pub lease: Lease,
    pub members: Members,
    pub ctrs: BTreeMap<String, u64>,
    /// Which process of each member reported its counter (rule 8: duplicates).
    pub incs: BTreeMap<String, String>,
    pub log_len: usize,
    pub log_tip: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub term: Term,
    /// The highest term before this attempt.
    pub old_h: Term,
    /// The value the compare-and-swap expects.
    pub exp: Option<String>,
    pub base_len: usize,
    pub base_tip: String,
    pub nonce: String,
    /// One of its pushes timed out: it may still land.
    #[serde(default)]
    pub unknown: bool,
}

impl Attempt {
    fn lease(&self, me: &str) -> Lease {
        Lease {
            term: self.term,
            leader: Some(me.to_string()),
            nonce: self.nonce.clone(),
            released: false,
        }
    }
}

/// What must survive a crash, written with one fsync (`fence.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Durable {
    /// The highest term seen: older terms are ignored (rule 2).
    pub hterm: Term,
    pub attempt: Option<Attempt>,
    /// The restore counter (rule 8).
    pub ctr: u64,
    /// Process nonces of this clone's own earlier runs.
    pub nonces: Vec<String>,
}

pub trait Store {
    /// Write the fence file and flush it to the disk.
    fn save(&mut self, d: &Durable) -> super::Res<()>;
    /// Make `log` the durable log (its entries' objects are already stored).
    fn set_log(&mut self, log: &[Ent], keep: usize) -> super::Res<()>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Accept {
        term: Term,
        prev: usize,
        ph: String,
        ents: Vec<Ent>,
        commit: usize,
    },
    Ack {
        term: Term,
        n: usize,
        h: String,
        inc: String,
        ctr: u64,
    },
    Nack {
        term: Term,
        have: usize,
        hterm: Term,
        inc: String,
    },
    Hello {
        inc: String,
        n: usize,
        tip: String,
        hterm: Term,
    },
    Sync {
        n: usize,
        tip: String,
    },
    SyncReply {
        prev: usize,
        ph: String,
        ents: Vec<Ent>,
    },
    Dup {
        incs: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum CasKind {
    Take,
    Push,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Send(String, Msg),
    /// Read `refs/clan/state` now.
    Read,
    Cas {
        kind: CasKind,
        exp: Option<String>,
        state: NewState,
    },
    /// The committed prefix grew to this index.
    Committed(usize),
    /// The confirmed member list changed.
    Members(Members),
    Say(String),
    Alarm(String),
    /// Another process runs with this member's key: stop.
    Duplicate(String),
}

/// How a compare-and-swap push ended.
#[derive(Clone, Debug, PartialEq)]
pub enum CasResult {
    Ok {
        rev: String,
    },
    /// Refused because the ref was not what we expected: it did not land.
    Stale,
    /// Refused by GitHub (a hook, a size limit, a permission): it did not land.
    Refused(String),
    /// No clear answer (timeout, lost connection): it may land later.
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct Cfg {
    /// A lease unchanged this long on my clock has expired.
    pub lease: f64,
    /// The leader renews this often.
    pub renew: f64,
    /// The leader stops this long before the lease would run out.
    pub margin: f64,
    pub hb: f64,
    /// An entry not fast-committed in this long rides a push.
    pub fast_wait: f64,
    /// Fast-committed entries not on GitHub yet: at most this many ...
    pub lag_max: usize,
    /// ... and none older than this.
    pub lag_secs: f64,
    /// Entries per ACCEPT.
    pub batch: usize,
    /// Seconds between pushes (the push budget).
    pub push_gap: f64,
    /// Push fast-committed entries to GitHub at least this often.
    pub push_every: f64,
}

impl Default for Cfg {
    fn default() -> Cfg {
        Cfg {
            lease: 90.0,
            renew: 20.0,
            margin: 10.0,
            hb: 2.0,
            fast_wait: 1.0,
            lag_max: 500,
            lag_secs: 300.0,
            batch: 64,
            push_gap: 0.0,
            push_every: 20.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Lead {
    pub term: Term,
    pub lease: Lease,
    /// What I believe `refs/clan/state` holds, and its log length.
    pub g_rev: String,
    pub g_len: usize,
    pub members: Members,
    pub pend: Option<Members>,
    /// Member changes waiting their turn.
    pub queue: Vec<Members>,
    pub match_: HashMap<String, usize>,
    pub nxt: HashMap<String, usize>,
    pub incs: HashMap<String, String>,
    pub ctrs: BTreeMap<String, u64>,
    pub inflight: bool,
    /// The last push of mine had no clear answer.
    pub unsure: bool,
    /// After a refused push: read G and check whether my own earlier push landed.
    pub checking: bool,
    /// My clock when the push that last renewed the lease was sent.
    pub lease_from: f64,
    pub last_push: f64,
    pub push_now: bool,
    /// When each entry was appended (my clock), for the lag cap.
    pub added: BTreeMap<usize, f64>,
    /// GitHub refused my last push (rule 10): no fast commits until one lands.
    pub refused: Option<String>,
    pub lag_alarm: bool,
    pub sent_commit: HashMap<String, usize>,
    pub sent_at: HashMap<String, f64>,
    pub sent_upto: HashMap<String, usize>,
}

pub struct Core {
    pub me: String,
    /// This process's nonce (incarnation).
    pub inc: String,
    pub cfg: Cfg,
    pub d: Durable,
    pub log: Vec<Ent>,
    pub rids: HashMap<String, usize>,
    pub lead: Option<Lead>,
    pub view: Option<View>,
    /// The state value I see, and since when (my clock).
    pub seen: (Option<String>, f64),
    /// G's lease is in my name from one of my earlier runs: (value, since, changes seen).
    pub own: Option<(Option<String>, f64, u32)>,
    /// Raised my fence from a read of G since starting (rule 2).
    pub fenced: bool,
    /// My restore counter is below G's record of it (rule 8).
    pub restored: bool,
    pub synced: bool,
    /// A fresh read was asked for, to take the lease.
    pub want_take: bool,
    /// A take compare-and-swap is in flight, sent at `cas_sent`.
    pub cas: bool,
    pub cas_sent: f64,
    /// My restore counter when this process started.
    pub ctr0: u64,
    /// A counter report on G from another process of mine: (its nonce, value).
    pub other_rec: Option<(String, u64)>,
    /// GitHub refused my take: no new try before this (rule 10: no loop).
    pub take_after: f64,
    pub commit: usize,
    /// How the last commit came: "fast" (every member acked) or "slow" (a push).
    pub how: &'static str,
    /// Members I have a live link to.
    pub linked: BTreeSet<String>,
    pub leader_hint: Option<String>,
    /// Per member: incarnations seen, newest last, with when.
    incs_seen: HashMap<String, Vec<(String, f64)>>,
    pub stopped: Option<String>,
    last_sync_ask: f64,
    pub out: Vec<Out>,
    pub store: Box<dyn Store>,
}

fn tip_of(log: &[Ent]) -> &str {
    log.last().map(|e| e.sha.as_str()).unwrap_or("")
}

impl Core {
    /// A core after a (re)start: never a leader, not fenced until it reads G.
    pub fn new(
        me: &str,
        inc: &str,
        cfg: Cfg,
        mut d: Durable,
        log: Vec<Ent>,
        store: Box<dyn Store>,
    ) -> super::Res<Core> {
        if !d.nonces.iter().any(|n| n == inc) {
            d.nonces.push(inc.to_string());
            let k = d.nonces.len().saturating_sub(64);
            d.nonces.drain(..k);
        }
        let mut store = store;
        store.save(&d)?;
        let ctr0 = d.ctr;
        let rids = log
            .iter()
            .enumerate()
            .map(|(i, e)| (e.rid.clone(), i))
            .collect();
        Ok(Core {
            me: me.into(),
            inc: inc.into(),
            cfg,
            d,
            log,
            rids,
            lead: None,
            view: None,
            seen: (None, 0.0),
            own: None,
            fenced: false,
            restored: false,
            synced: false,
            want_take: false,
            cas: false,
            cas_sent: 0.0,
            take_after: 0.0,
            ctr0,
            other_rec: None,
            commit: 0,
            how: "",
            linked: BTreeSet::new(),
            leader_hint: None,
            incs_seen: HashMap::new(),
            stopped: None,
            last_sync_ask: -1e9,
            out: vec![],
            store,
        })
    }

    pub fn last(&self) -> usize {
        self.log.len().saturating_sub(1)
    }

    pub fn tip(&self) -> &str {
        tip_of(&self.log)
    }

    pub fn is_leader(&self) -> bool {
        self.lead.is_some()
    }

    pub fn term(&self) -> Term {
        self.lead.as_ref().map(|l| l.term).unwrap_or(0)
    }

    pub fn take_out(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    fn save(&mut self) -> bool {
        match self.store.save(&self.d) {
            Ok(()) => true,
            Err(e) => {
                self.out
                    .push(Out::Alarm(format!("could not write the fence file: {e}")));
                false
            }
        }
    }

    fn set_log(&mut self, log: Vec<Ent>, keep: usize) -> bool {
        if let Err(e) = self.store.set_log(&log, keep) {
            self.out
                .push(Out::Alarm(format!("could not store the log: {e}")));
            return false;
        }
        for e in self.log.iter().skip(keep + 1) {
            if self.rids.get(&e.rid).is_some_and(|i| *i > keep) {
                self.rids.remove(&e.rid);
            }
        }
        for (i, e) in log.iter().enumerate().skip(keep + 1) {
            self.rids.entry(e.rid.clone()).or_insert(i);
        }
        self.log = log;
        self.commit = self.commit.min(self.last());
        true
    }

    fn raise(&mut self, t: Term) -> bool {
        if t > self.d.hterm {
            self.d.hterm = t;
            return self.save();
        }
        true
    }

    fn say(&mut self, s: impl Into<String>) {
        self.out.push(Out::Say(s.into()));
    }

    pub fn members(&self) -> Members {
        if let Some(l) = &self.lead {
            return l.members.clone();
        }
        self.view
            .as_ref()
            .map(|v| v.members.clone())
            .unwrap_or_default()
    }

    fn in_members(&self, m: &Members) -> bool {
        m.iter().any(|(n, _)| *n == self.me)
    }

    /// Members whose ACKs a fast commit needs: the confirmed list, and while
    /// a change is unconfirmed the old and new lists together (rule 6).
    pub fn quorum(&self) -> BTreeSet<String> {
        let Some(l) = &self.lead else {
            return BTreeSet::new();
        };
        let mut q: BTreeSet<String> = l.members.iter().map(|x| x.0.clone()).collect();
        if let Some(p) = &l.pend {
            q.extend(p.iter().map(|x| x.0.clone()));
        }
        q
    }

    // ------------------------------------------------------------ reading G

    /// A read of `refs/clan/state`.
    pub fn on_view(&mut self, v: View, now: f64) {
        if self.stopped.is_some() {
            return;
        }
        if v.rev != self.seen.0 {
            self.seen = (v.rev.clone(), now);
        }
        // rule 2: after a restart, raise the fence to G's term before acking anything
        if v.valid && !self.raise(v.lease.term) {
            return;
        }
        self.fenced = true;
        self.view = Some(v.clone());
        if v.valid {
            self.check_own_lease(&v, now);
            if self.stopped.is_some() {
                return;
            }
            self.restore_check(&v);
        }
        if let Some(att) = self.d.attempt.clone() {
            if !self.cas && v.fresh {
                self.resolve_attempt(&att, &v, now);
            }
        }
        if self.lead.is_some() {
            self.leader_sees(&v);
        }
        if self.lead.is_none() && self.d.attempt.is_none() && !self.cas && v.valid {
            self.adopt_g_log(&v);
        }
        if v.valid
            && v.log_len <= self.last()
            && self.log[v.log_len].sha == v.log_tip
            && v.log_len > self.commit
        {
            // in a state G accepted: committed (rule 4b)
            self.commit = v.log_len;
            self.out.push(Out::Committed(v.log_len));
        }
        if self.want_take && v.fresh {
            self.want_take = false;
            self.take(now);
        }
    }

    /// Rule 8: the lease names me with a nonce of another process. One of my
    /// own earlier runs (it may still have a push in flight) or a copy of
    /// this clone running elsewhere.
    fn check_own_lease(&mut self, v: &View, now: f64) {
        let l = &v.lease;
        if l.leader.as_deref() != Some(self.me.as_str()) || l.nonce == self.inc {
            self.own = None;
            return;
        }
        if !self.d.nonces.contains(&l.nonce) {
            self.stop(format!(
                "another clan sync process holds the lease as {} (process {}), not one of this clone's runs. Two copies of this clone (a copied folder, a restored backup) are running with one key",
                self.me, l.nonce
            ));
            return;
        }
        match &mut self.own {
            Some((rev, since, changes)) if *rev != v.rev => {
                *changes += 1;
                *rev = v.rev.clone();
                *since = now;
                if *changes >= 2 {
                    let n = l.nonce.clone();
                    self.stop(format!(
                        "the lease in my name (process {n}) keeps being renewed by another process: a copy of this clone is running with this key"
                    ));
                }
            }
            Some(_) => {}
            None => self.own = Some((v.rev.clone(), now, 0)),
        }
    }

    fn stop(&mut self, why: String) {
        if self.stopped.is_none() {
            self.stopped = Some(why.clone());
            self.lead = None;
            self.out.push(Out::Duplicate(why));
        }
    }

    /// Rule 8: G records every member's restore counter. Below it: this disk
    /// was restored from a backup or copied; sync from another member before
    /// leading or acking. Equal: G has seen it, move on.
    fn restore_check(&mut self, v: &View) {
        let rec = v.ctrs.get(&self.me).copied().unwrap_or(0);
        // GitHub holds a counter one of my earlier processes reported after
        // this one started (a process writes its counter to disk before it
        // reports it). Once could be a restore from a backup taken while that
        // process ran; a second, higher report means it still runs: this
        // folder was copied (rule 8: two processes never share a key).
        if let Some(i) = v.incs.get(&self.me).filter(|i| **i != self.inc) {
            if rec > self.ctr0 && self.d.nonces.iter().any(|n| n == i) {
                match &self.other_rec {
                    Some((oi, orec)) if oi == i && rec > *orec => {
                        self.stopped = Some("duplicate".into());
                        self.out.push(Out::Duplicate(format!(
                            "another process runs with this member's key (it keeps reporting to the leader: counter {orec}, then {rec}): this folder was copied, or restored while the original runs"
                        )));
                        return;
                    }
                    _ => self.other_rec = Some((i.clone(), rec)),
                }
            }
        }
        if self.d.ctr < rec {
            if !self.restored {
                self.restored = true;
                self.synced = false;
                self.out.push(Out::Alarm(format!(
                    "this clone's state is older than GitHub's record of it (counter {} < {rec}): restored from a backup, or copied? Syncing from another member before taking part",
                    self.d.ctr
                )));
            }
        } else {
            if self.d.ctr == rec {
                self.d.ctr += 1;
                self.save();
            }
            if !self.restored {
                self.synced = true;
            }
        }
    }

    /// A timed-out or refused take, or one left from before a restart.
    fn resolve_attempt(&mut self, att: &Attempt, v: &View, now: f64) {
        let mine = att.nonce == self.inc;
        if v.valid && v.lease.same(&att.lease(&self.me)) {
            self.d.attempt = None;
            if mine && v.log_len == att.base_len && v.log_tip == att.base_tip {
                // it landed: lead (only in the process that made it: rule 1)
                let rev = v.rev.clone().unwrap_or_default();
                self.become_leader(
                    att.clone(),
                    rev,
                    v.members.clone(),
                    v.ctrs.clone(),
                    self.cas_sent,
                );
            } else {
                self.save();
            }
            return;
        }
        if v.rev == att.exp {
            if mine && self.lead.is_none() {
                // no answer yet: send the same compare-and-swap again
                self.send_take(att.clone(), v, now);
            } else {
                // after a restart: never resume the attempt; keep the fence
                self.d.attempt = None;
                self.save();
            }
            return;
        }
        // G moved on. Lower the fence only if it shows another lease with a
        // lower term, and, when a push of this attempt may still land (it
        // timed out, or the process that sent it is gone), a value that
        // descends from the one it expected.
        let sure = mine && !att.unknown;
        let later = sure || v.prior.iter().any(|p| Some(p) == att.exp.as_ref());
        if !later && mine && now - self.cas_sent < self.cfg.lease {
            // a stale read, or my swap may still land: wait for a clearer read
            return;
        }
        if v.valid && v.lease.term < att.term && later && self.d.hterm == att.term {
            self.d.hterm = att.old_h.max(v.lease.term);
        }
        self.d.attempt = None;
        self.save();
    }

    /// Rule 5 for followers: G's log is committed. Mine either extends it,
    /// or its entries past where they part were never committed.
    fn adopt_g_log(&mut self, v: &View) {
        if v.log_len <= self.last() && self.log[v.log_len].sha == v.log_tip {
            return; // mine extends G's
        }
        if v.fork > self.last() || v.ext.is_empty() || v.fork + v.ext.len() != v.log_len {
            return;
        }
        if v.fork < self.commit {
            self.out.push(Out::Alarm(format!(
                "GitHub's clan log parts from my committed log at entry {} (committed {}): not adopting it",
                v.fork + 1,
                self.commit
            )));
            return;
        }
        let mut log = self.log[..=v.fork].to_vec();
        log.extend(v.ext.iter().cloned());
        self.set_log(log, v.fork);
    }

    // ------------------------------------------------------------ taking the lease

    fn stagger(&self, v: &View, step: f64) -> f64 {
        let names: Vec<&String> = v.members.iter().map(|x| &x.0).collect();
        let pos = |n: &str| names.iter().position(|x| x.as_str() == n).unwrap_or(0) as i64;
        let k = names.len().max(1) as i64;
        let d = match &v.lease.leader {
            Some(l) if names.contains(&l) => (pos(&self.me) - pos(l)).rem_euclid(k),
            _ => pos(&self.me) + 1,
        };
        step * (d.max(1) - 1) as f64
    }

    /// Is the lease in this read expired, by my clock (rule 1)?
    pub fn lease_expired(&self, v: &View, now: f64) -> bool {
        let still = now - self.seen.1;
        if !v.valid {
            return still >= self.stagger(v, 2.0);
        }
        let l = &v.lease;
        match l.leader.as_deref() {
            None => still >= self.stagger(v, 2.0),
            Some(x) if x == self.me => {
                if l.nonce == self.inc {
                    // mine, from this process, but I no longer lead: like anyone's
                    return self.lead.is_none() && still > self.cfg.lease;
                }
                // my own earlier run: never resume it, take a new term once it is quiet
                match &self.own {
                    Some((_, since, _)) => now - since >= self.cfg.renew + self.cfg.margin,
                    None => false,
                }
            }
            Some(_) if l.released => still >= self.stagger(v, 2.0),
            Some(_) => still > self.cfg.lease + self.stagger(v, 5.0),
        }
    }

    /// Ask for a fresh read if the lease looks takeable.
    pub fn maybe_acquire(&mut self, now: f64) {
        if self.lead.is_some()
            || now < self.take_after
            || self.cas
            || self.want_take
            || self.d.attempt.is_some()
            || self.stopped.is_some()
        {
            return;
        }
        let Some(v) = self.view.clone() else { return };
        if !self.fenced
            || (self.restored && !self.synced)
            || !self.in_members(&v.members)
            || !self.lease_expired(&v, now)
        {
            return;
        }
        self.want_take = true;
        self.out.push(Out::Read);
    }

    /// The fresh read is in: fence, record the attempt, then compare-and-swap.
    fn take(&mut self, now: f64) {
        let Some(v) = self.view.clone() else { return };
        if self.lead.is_some() || self.cas || self.d.attempt.is_some() || self.stopped.is_some() {
            return;
        }
        if (self.restored && !self.synced)
            || !self.in_members(&v.members)
            || !self.lease_expired(&v, now)
        {
            return;
        }
        // rule 5: my log must extend G's (after adopt_g_log it does, or I wait)
        if !(v.log_len <= self.last() && self.log[v.log_len].sha == v.log_tip) {
            return;
        }
        // rule 1: the term in the very value being swapped (the last valid one if it is not)
        let term = self.d.hterm.max(v.lease.term) + 1;
        let att = Attempt {
            term,
            old_h: self.d.hterm,
            exp: v.rev.clone(),
            base_len: self.last(),
            base_tip: self.tip().to_string(),
            nonce: self.inc.clone(),
            unknown: false,
        };
        // rule 2: fence and attempt on disk, in one fsync, before the swap is sent
        self.d.hterm = term;
        self.d.attempt = Some(att.clone());
        if !self.save() {
            return;
        }
        self.send_take(att, &v, now);
    }

    fn send_take(&mut self, att: Attempt, v: &View, now: f64) {
        self.cas = true;
        self.cas_sent = now;
        let mut ctrs = v.ctrs.clone();
        ctrs.insert(self.me.clone(), self.d.ctr);
        let mut incs = v.incs.clone();
        incs.insert(self.me.clone(), self.inc.clone());
        self.out.push(Out::Cas {
            kind: CasKind::Take,
            exp: att.exp.clone(),
            state: NewState {
                lease: att.lease(&self.me),
                members: v.members.clone(),
                ctrs,
                incs,
                log_len: att.base_len,
                log_tip: att.base_tip.clone(),
            },
        });
    }

    /// The take compare-and-swap ended.
    pub fn on_take(&mut self, r: CasResult, sent: f64) {
        self.cas = false;
        let Some(mut att) = self.d.attempt.clone() else {
            return;
        };
        match r {
            CasResult::Ok { rev } => {
                self.d.attempt = None;
                let v = self.view.clone().unwrap_or_default();
                let mut ctrs = v.ctrs.clone();
                ctrs.insert(self.me.clone(), self.d.ctr);
                self.become_leader(att, rev, v.members, ctrs, sent);
            }
            CasResult::Stale => {
                // it did not land; whether an earlier try did, a read will tell
                self.out.push(Out::Read);
            }
            CasResult::Refused(why) => {
                // it did not land (GitHub said so): drop the attempt, keep the
                // fence, and wait before the next try; at once would only loop
                self.d.attempt = None;
                self.save();
                self.take_after = sent + REFUSED_BACKOFF;
                self.out.push(Out::Alarm(format!(
                    "GitHub refused the clan state push: {why}"
                )));
                self.out.push(Out::Read);
            }
            CasResult::Unknown(_) => {
                att.unknown = true;
                self.d.attempt = Some(att);
                self.save();
                self.out.push(Out::Read);
            }
        }
    }

    fn become_leader(
        &mut self,
        att: Attempt,
        rev: String,
        members: Members,
        ctrs: BTreeMap<String, u64>,
        sent: f64,
    ) {
        if self.tip() != att.base_tip || self.last() != att.base_len {
            // cannot happen: nothing changes my log while I attempt
            self.out.push(Out::Alarm(
                "my log changed during a takeover; not leading".into(),
            ));
            return;
        }
        self.d.hterm = self.d.hterm.max(att.term);
        self.d.attempt = None;
        self.save();
        let lease = att.lease(&self.me);
        self.commit = self.commit.max(att.base_len);
        self.out.push(Out::Committed(self.commit));
        let names: Vec<String> = members.iter().map(|x| x.0.clone()).collect();
        let last = self.last();
        self.lead = Some(Lead {
            term: att.term,
            lease,
            g_rev: rev,
            g_len: att.base_len,
            members,
            pend: None,
            queue: vec![],
            match_: HashMap::new(),
            nxt: names.iter().map(|n| (n.clone(), last + 1)).collect(),
            incs: HashMap::new(),
            ctrs,
            inflight: false,
            unsure: false,
            checking: false,
            lease_from: sent,
            last_push: sent,
            push_now: false,
            added: BTreeMap::new(),
            refused: None,
            lag_alarm: false,
            sent_commit: HashMap::new(),
            sent_at: HashMap::new(),
            sent_upto: HashMap::new(),
        });
        self.leader_hint = Some(self.me.clone());
        self.say(format!("you lead now (term {})", att.term));
    }

    pub fn step_down(&mut self, why: &str) {
        if let Some(l) = self.lead.take() {
            self.say(format!("no longer leading (term {}): {why}", l.term));
        }
    }

    // ------------------------------------------------------------ the leader

    fn leader_sees(&mut self, v: &View) {
        let Some(l) = self.lead.as_ref() else { return };
        let (term, lease, checking) = (l.term, l.lease.clone(), l.checking && v.fresh);
        if !v.valid {
            if checking {
                self.step_down("the state on GitHub is not one a member wrote");
            }
            return;
        }
        if v.lease.same(&lease) {
            // my own push, maybe one I had no answer for
            if v.rev.as_deref() != Some(self.lead.as_ref().map(|l| l.g_rev.as_str()).unwrap_or(""))
            {
                let ok = v.log_len <= self.last() && self.log[v.log_len].sha == v.log_tip;
                if !ok {
                    self.out.push(Out::Alarm(
                        "GitHub holds a log of mine that is not a prefix of my log".into(),
                    ));
                    self.step_down("my log does not match GitHub's");
                    return;
                }
                let l = self.lead.as_mut().expect("leading");
                if v.log_len >= l.g_len {
                    l.g_rev = v.rev.clone().unwrap_or_default();
                    l.g_len = v.log_len;
                    if l.pend.as_ref() == Some(&v.members) {
                        l.pend = None;
                        l.members = v.members.clone();
                        let m = v.members.clone();
                        self.out.push(Out::Members(m));
                    }
                }
                if v.log_len > self.commit {
                    self.commit = v.log_len;
                    self.out.push(Out::Committed(v.log_len));
                }
            }
            if let Some(l) = self.lead.as_mut() {
                l.checking = false;
                l.unsure = false;
            }
        } else if v.lease.term > term || (v.lease.term == term && !v.lease.same(&lease)) || checking
        {
            self.step_down("another lease is on GitHub");
        }
    }

    /// Append an entry made by the daemon on my log tip. Durable before it
    /// is sent or counted.
    pub fn append(&mut self, e: Ent, now: f64) -> bool {
        let Some(term) = self.lead.as_ref().map(|l| l.term) else {
            return false;
        };
        if e.term != term
            || self.rids.contains_key(&e.rid)
            || e.meta
                .get("parent")
                .and_then(Value::as_str)
                .is_some_and(|p| p != self.tip())
        {
            return false;
        }
        let mut log = self.log.clone();
        log.push(e);
        let keep = self.last();
        if !self.set_log(log, keep) {
            return false;
        }
        let i = self.last();
        let q = self.quorum();
        let me = self.me.clone();
        let behind = {
            let l = self.lead.as_mut().expect("leading");
            l.added.insert(i, now);
            q.iter()
                .filter(|m| **m != me)
                .any(|m| l.match_.get(m).copied().unwrap_or(0) < i - 1)
        };
        let unlinked = q.iter().any(|m| *m != me && !self.linked.contains(m));
        if behind || unlinked {
            // R1-F7: somebody missed its last ACK: do not wait for the fast path
            self.lead.as_mut().expect("leading").push_now = true;
        }
        self.send_accepts(now, true);
        self.advance(now);
        true
    }

    pub fn next_ts(&self, wall_ms: i64) -> i64 {
        wall_ms.max(self.log.last().map(|e| e.ts).unwrap_or(0))
    }

    /// Fast commits are allowed: GitHub took my last push and is not too far behind (rule 10).
    pub fn fast_ok(&self, now: f64) -> bool {
        let Some(l) = &self.lead else { return false };
        if l.refused.is_some() {
            return false;
        }
        let lag = self.commit.saturating_sub(l.g_len);
        let oldest = if self.commit > l.g_len {
            l.added
                .range(l.g_len + 1..=self.commit)
                .next()
                .map(|(_, t)| now - t)
        } else {
            None
        };
        let oldest = oldest.unwrap_or(0.0);
        lag <= self.cfg.lag_max && oldest <= self.cfg.lag_secs
    }

    /// Count ACKs: every member of the quorum holds the prefix (rule 4a).
    fn advance(&mut self, now: f64) {
        let Some(l) = &self.lead else { return };
        let fast = self.fast_ok(now);
        let me = self.me.clone();
        let k = self
            .quorum()
            .iter()
            .filter(|m| **m != me)
            .map(|m| l.match_.get(m).copied().unwrap_or(0))
            .min()
            .unwrap_or(self.last())
            .min(self.last());
        if !fast {
            let l = self.lead.as_mut().expect("leading");
            if !l.lag_alarm && (self.commit > l.g_len || l.refused.is_some()) {
                l.lag_alarm = true;
                l.push_now = true;
                let why = match &l.refused {
                    Some(r) => format!("GitHub refused the clan log ({r})"),
                    None => format!(
                        "GitHub is {} entries behind",
                        self.commit.saturating_sub(l.g_len)
                    ),
                };
                self.out.push(Out::Alarm(format!("{why}: fast commits are paused until GitHub catches up. Check the repo's push rules and size limits")));
            }
            return;
        }
        if k > self.commit {
            self.commit = k;
            self.how = "fast";
            self.out.push(Out::Committed(k));
            self.send_accepts(now, false);
        }
    }

    /// Send each member what it is missing, and the commit index.
    fn send_accepts(&mut self, now: f64, force: bool) {
        let Some(l) = &self.lead else { return };
        let me = self.me.clone();
        let (term, last, commit, batch) = (l.term, self.last(), self.commit, self.cfg.batch);
        let mut sends = vec![];
        for m in self.quorum() {
            if m == me {
                continue;
            }
            let l = self.lead.as_ref().expect("leading");
            let nxt = l
                .nxt
                .get(&m)
                .copied()
                .unwrap_or(last + 1)
                .clamp(1, last + 1);
            let upto = (nxt + batch - 1).min(last);
            let new = nxt <= last && l.sent_upto.get(&m).copied().unwrap_or(0) < upto;
            let stale = now - l.sent_at.get(&m).copied().unwrap_or(-1e9) >= self.cfg.hb;
            let commit_news = l.sent_commit.get(&m).copied().unwrap_or(0) < commit;
            if !(new || stale || commit_news || (force && nxt <= last)) {
                continue;
            }
            let prev = nxt - 1;
            let ents = if nxt <= last {
                self.log[nxt..=upto].to_vec()
            } else {
                vec![]
            };
            sends.push((m.clone(), prev, ents, upto.max(prev)));
        }
        for (m, prev, ents, upto) in sends {
            let ph = self.log[prev].sha.clone();
            let l = self.lead.as_mut().expect("leading");
            l.sent_at.insert(m.clone(), now);
            l.sent_commit.insert(m.clone(), commit);
            l.sent_upto.insert(m.clone(), upto);
            self.out.push(Out::Send(
                m,
                Msg::Accept {
                    term,
                    prev,
                    ph,
                    ents,
                    commit,
                },
            ));
        }
    }

    /// For a push: which process of each member reported its counter.
    fn incs_for(&self, members: &Members) -> BTreeMap<String, String> {
        let mut incs = self
            .view
            .as_ref()
            .map(|v| v.incs.clone())
            .unwrap_or_default();
        if let Some(l) = &self.lead {
            for (k, i) in &l.incs {
                incs.insert(k.clone(), i.clone());
            }
        }
        incs.insert(self.me.clone(), self.inc.clone());
        incs.retain(|k, _| members.iter().any(|m| m.0 == *k));
        incs
    }

    /// The member list once every queued change is through.
    pub fn latest_members(&self) -> Members {
        match &self.lead {
            Some(l) => l
                .queue
                .last()
                .or(l.pend.as_ref())
                .unwrap_or(&l.members)
                .clone(),
            None => self.members(),
        }
    }

    /// An ACCEPT to `to` carried entries only up to `upto` (it was too big).
    pub fn trimmed(&mut self, to: &str, upto: usize) {
        if let Some(l) = self.lead.as_mut() {
            l.sent_upto.insert(to.to_string(), upto);
        }
    }

    /// On a clean stop: hand the lease back with a push of a released
    /// state, so another member takes over at once. False if there is
    /// nothing to release (not leading, or a push is still in flight).
    pub fn release(&mut self, _now: f64) -> bool {
        let Some(l) = self.lead.as_ref() else {
            return false;
        };
        if l.inflight || l.checking {
            return false;
        }
        let incs = {
            let members = l.pend.as_ref().unwrap_or(&l.members);
            self.incs_for(members)
        };
        let Some(l) = self.lead.as_mut() else {
            return false;
        };
        let mut lease = l.lease.clone();
        lease.released = true;
        let members = l.pend.clone().unwrap_or_else(|| l.members.clone());
        let mut ctrs = l.ctrs.clone();
        if let Some(v) = &self.view {
            for (k, c) in &v.ctrs {
                let e = ctrs.entry(k.clone()).or_insert(0);
                *e = (*e).max(*c);
            }
        }
        ctrs.insert(self.me.clone(), self.d.ctr);
        ctrs.retain(|k, _| members.iter().any(|m| m.0 == *k));
        // the whole log: the push commits what is not committed yet (rule 4b)
        let n = self.log.len() - 1;
        let state = NewState {
            lease,
            members,
            ctrs,
            incs,
            log_len: n,
            log_tip: self.log[n].sha.clone(),
        };
        let exp = Some(l.g_rev.clone());
        l.inflight = true;
        self.out.push(Out::Cas {
            kind: CasKind::Push,
            exp,
            state,
        });
        true
    }

    /// Queue a member list change (rule 6: only the leader, by a push).
    pub fn change_members(&mut self, new: Members) -> bool {
        let Some(l) = self.lead.as_mut() else {
            return false;
        };
        l.queue.push(new);
        true
    }

    /// Once a tick: lease, accepts, member changes, pushes.
    pub fn tick(&mut self, now: f64) {
        if self.stopped.is_some() {
            return;
        }
        if self.restored && !self.synced && now - self.last_sync_ask > 3.0 {
            self.last_sync_ask = now;
            let (n, tip) = (self.last(), self.tip().to_string());
            let others: Vec<String> = self
                .members()
                .into_iter()
                .map(|x| x.0)
                .filter(|x| *x != self.me)
                .collect();
            if others.is_empty() {
                self.sync_done();
            }
            for m in others {
                self.out.push(Out::Send(
                    m,
                    Msg::Sync {
                        n,
                        tip: tip.clone(),
                    },
                ));
            }
        }
        let Some(l) = &self.lead else {
            self.maybe_acquire(now);
            return;
        };
        if now - l.lease_from > self.cfg.lease - self.cfg.margin {
            self.step_down("could not renew the lease on GitHub in time");
            return;
        }
        let l = self.lead.as_mut().expect("leading");
        if l.pend.is_none() && !l.queue.is_empty() {
            let next = l.queue.remove(0);
            if next != l.members {
                let mut nxt = l.nxt.clone();
                for (n, _) in &next {
                    nxt.entry(n.clone()).or_insert(1);
                }
                l.nxt = nxt;
                l.pend = Some(next);
                l.push_now = true;
            }
        }
        self.send_accepts(now, false);
        self.advance(now);
        self.maybe_push(now);
    }

    fn maybe_push(&mut self, now: f64) {
        let last = self.last();
        let commit = self.commit;
        let me = self.me.clone();
        let (cfg_renew, gap, every, fast_wait) = (
            self.cfg.renew,
            self.cfg.push_gap,
            self.cfg.push_every,
            self.cfg.fast_wait,
        );
        let l = self.lead.as_ref().expect("leading");
        if l.inflight || l.checking || now - l.last_push < gap {
            return;
        }
        let ahead = last > l.g_len;
        let slow = l
            .added
            .range(commit + 1..)
            .next()
            .is_some_and(|(_, t)| now - t >= fast_wait);
        let due = l.push_now && (ahead || l.pend.is_some())
            || now - l.lease_from >= cfg_renew
            || (ahead && (slow || now - l.last_push >= every || l.refused.is_some()));
        if !due {
            return;
        }
        let members = l.pend.clone().unwrap_or_else(|| l.members.clone());
        let mut ctrs = self
            .view
            .as_ref()
            .map(|v| v.ctrs.clone())
            .unwrap_or_default();
        for (k, v) in &l.ctrs {
            let e = ctrs.entry(k.clone()).or_insert(0);
            *e = (*e).max(*v);
        }
        ctrs.insert(me, self.d.ctr);
        ctrs.retain(|k, _| members.iter().any(|m| m.0 == *k));
        let incs = self.incs_for(&members);
        let l = self.lead.as_ref().expect("leading");
        let state = NewState {
            lease: l.lease.clone(),
            members,
            ctrs,
            incs,
            log_len: last,
            log_tip: self.tip().to_string(),
        };
        let exp = Some(l.g_rev.clone());
        let l = self.lead.as_mut().expect("leading");
        l.inflight = true;
        l.push_now = false;
        l.last_push = now;
        self.out.push(Out::Cas {
            kind: CasKind::Push,
            exp,
            state,
        });
    }

    /// A push of the leader ended; `state` is what it carried, `sent` when.
    pub fn on_push(&mut self, r: CasResult, state: &NewState, sent: f64, now: f64) {
        let Some(l) = self.lead.as_mut() else { return };
        if !state.lease.same(&l.lease) {
            return;
        }
        l.inflight = false;
        match r {
            CasResult::Ok { rev } => {
                l.g_rev = rev;
                l.g_len = l.g_len.max(state.log_len);
                l.lease_from = sent;
                l.unsure = false;
                let was = l.refused.take();
                if l.pend.as_ref() == Some(&state.members) {
                    l.pend = None;
                }
                if l.members != state.members && l.pend.is_none() {
                    l.members = state.members.clone();
                    let names: BTreeSet<&String> = state.members.iter().map(|x| &x.0).collect();
                    l.match_.retain(|k, _| names.contains(k));
                    l.nxt.retain(|k, _| names.contains(k));
                    self.out.push(Out::Members(state.members.clone()));
                }
                let g_len = l.g_len;
                l.added.retain(|i, _| *i > g_len);
                if l.lag_alarm && self.commit.saturating_sub(g_len) == 0 {
                    l.lag_alarm = false;
                    self.out
                        .push(Out::Say("GitHub caught up: fast commits again".into()));
                }
                if was.is_some() {
                    self.out
                        .push(Out::Say("GitHub took the clan log again".into()));
                }
                if state.ctrs.get(&self.me) == Some(&self.d.ctr) {
                    self.d.ctr += 1;
                    self.save();
                }
                if state.log_len > self.commit {
                    // rule 4b: in a state G accepted under my lease
                    self.commit = state.log_len;
                    self.how = "slow";
                    self.out.push(Out::Committed(state.log_len));
                    self.send_accepts(now, false);
                }
            }
            CasResult::Stale => {
                // somebody moved it, or my own earlier push landed: read and see
                l.checking = true;
                self.out.push(Out::Read);
            }
            CasResult::Refused(why) => {
                if l.refused.is_none() {
                    self.out.push(Out::Alarm(format!(
                        "GitHub refused the clan state push: {why}"
                    )));
                }
                l.refused = Some(why);
                l.lag_alarm = false;
                l.last_push = now + REFUSED_BACKOFF;
            }
            CasResult::Unknown(_) => {
                l.unsure = true;
                self.out.push(Out::Read);
            }
        }
    }

    // ------------------------------------------------------------ members' messages

    pub fn on_msg(&mut self, src: &str, m: Msg, now: f64) {
        if self.stopped.is_some() {
            return;
        }
        match m {
            Msg::Accept {
                term,
                prev,
                ph,
                ents,
                commit,
            } => self.on_accept(src, term, prev, &ph, ents, commit),
            Msg::Ack {
                term,
                n,
                h,
                inc,
                ctr,
            } => self.on_ack(src, term, n, &h, &inc, ctr, now),
            Msg::Nack {
                term,
                have,
                hterm,
                inc,
            } => {
                self.saw_inc(src, &inc, now);
                if let Some(l) = self.lead.as_mut() {
                    if hterm > l.term {
                        self.step_down("a member has seen a newer term");
                    } else if term == l.term {
                        let e = l.nxt.entry(src.to_string()).or_insert(have + 1);
                        *e = (*e).min(have + 1).max(1);
                        l.sent_upto.remove(src);
                        self.send_accepts(now, true);
                    }
                }
            }
            Msg::Hello { inc, n, tip, .. } => {
                self.saw_inc(src, &inc, now);
                let last = self.last();
                if let Some(l) = self.lead.as_mut() {
                    let at = if n <= last && self.log[n].sha == tip {
                        n + 1
                    } else {
                        n.min(last)
                    };
                    l.nxt.insert(src.to_string(), at.max(1));
                    l.sent_upto.remove(src);
                    l.sent_at.remove(src);
                    self.send_accepts(now, true);
                }
            }
            Msg::Sync { n, tip } => {
                // a restored member asks for my log (rule 8); this is not an ACCEPT and gets no ACK
                let (prev, ents) = if n <= self.last() && self.log[n].sha == tip {
                    (
                        n,
                        self.log[n + 1..]
                            .iter()
                            .take(self.cfg.batch * 4)
                            .cloned()
                            .collect(),
                    )
                } else {
                    (n, vec![])
                };
                let ph = if ents.is_empty() {
                    String::new()
                } else {
                    self.log[prev].sha.clone()
                };
                self.out.push(Out::Send(
                    src.to_string(),
                    Msg::SyncReply { prev, ph, ents },
                ));
            }
            Msg::SyncReply { prev, ph, ents } => self.on_sync_reply(prev, &ph, ents),
            Msg::Dup { incs } => {
                if incs.contains(&self.inc) {
                    self.stop(format!("{src} sees two processes running as {}: this clone was copied, or restored while the original runs", self.me));
                }
            }
        }
    }

    /// Track members' process nonces: a nonce that comes back after another
    /// one replaced it means two processes share one key (rule 8).
    fn saw_inc(&mut self, src: &str, inc: &str, now: f64) {
        let v = self.incs_seen.entry(src.to_string()).or_default();
        if v.last().map(|x| x.0.as_str()) == Some(inc) {
            v.last_mut().expect("nonempty").1 = now;
            return;
        }
        // a restart is one switch (two, if old messages arrive late); two
        // live processes switch back and forth
        v.push((inc.to_string(), now));
        if v.len() > 8 {
            v.remove(0);
        }
        let recent: Vec<&(String, f64)> = v.iter().filter(|(_, t)| now - t < 120.0).collect();
        let back =
            recent.len() >= 5 && recent.iter().map(|x| &x.0).collect::<BTreeSet<_>>().len() == 2;
        if back {
            let incs: Vec<String> = v
                .iter()
                .map(|x| x.0.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            self.out.push(Out::Alarm(format!(
                "two processes are running as {src}; telling them to stop"
            )));
            self.out.push(Out::Send(src.to_string(), Msg::Dup { incs }));
        }
    }

    fn on_accept(
        &mut self,
        src: &str,
        term: Term,
        prev: usize,
        ph: &str,
        ents: Vec<Ent>,
        commit: usize,
    ) {
        // rule 2: no ACK before the fence is raised from G after a start
        if !self.fenced {
            return;
        }
        if term < self.d.hterm {
            let (have, hterm, inc) = (self.last(), self.d.hterm, self.inc.clone());
            self.out.push(Out::Send(
                src.to_string(),
                Msg::Nack {
                    term,
                    have,
                    hterm,
                    inc,
                },
            ));
            return;
        }
        if !self.raise(term) {
            return;
        }
        if self.lead.as_ref().is_some_and(|l| term > l.term) {
            self.step_down("a newer leader is replicating");
        }
        if self.lead.is_some() || self.cas || self.d.attempt.is_some() || self.want_take {
            return;
        }
        self.leader_hint = Some(src.to_string());
        let last = self.last();
        if prev > last || self.log[prev].sha != ph {
            let have = if prev > last {
                last
            } else {
                prev.saturating_sub(1)
            };
            let (hterm, inc) = (self.d.hterm, self.inc.clone());
            self.out.push(Out::Send(
                src.to_string(),
                Msg::Nack {
                    term,
                    have,
                    hterm,
                    inc,
                },
            ));
            return;
        }
        // entries must chain from the parent the leader named
        let mut parent = ph.to_string();
        for e in &ents {
            if e.meta
                .get("parent")
                .and_then(Value::as_str)
                .is_some_and(|p| p != parent)
            {
                return;
            }
            parent = e.sha.clone();
        }
        let n = prev + ents.len();
        let mut merged: Vec<Ent> = self.log[..=prev].to_vec();
        merged.extend(ents);
        // R1-F2, CHK-4: never truncate when the prefix already matches
        let same = self.log.len() >= merged.len()
            && self.log[..merged.len()]
                .iter()
                .zip(&merged)
                .all(|(a, b)| a.sha == b.sha);
        if !same {
            let keep = (prev..merged.len())
                .find(|&i| i > self.last() || self.log[i].sha != merged[i].sha)
                .unwrap_or(merged.len())
                - 1;
            if keep < self.commit {
                self.out.push(Out::Alarm(format!(
                    "{src} sent entries that contradict my committed log; ignored"
                )));
                return;
            }
            if !self.set_log(merged, keep) {
                return;
            }
        }
        if self.restored && !self.synced {
            self.sync_done();
        }
        let c = commit.min(n);
        if c > self.commit {
            self.commit = c;
            self.out.push(Out::Committed(c));
        }
        let h = self.log[n].sha.clone();
        let (inc, ctr) = (self.inc.clone(), self.d.ctr);
        self.out.push(Out::Send(
            src.to_string(),
            Msg::Ack {
                term,
                n,
                h,
                inc,
                ctr,
            },
        ));
    }

    #[allow(clippy::too_many_arguments)]
    fn on_ack(&mut self, src: &str, term: Term, n: usize, h: &str, inc: &str, ctr: u64, now: f64) {
        self.saw_inc(src, inc, now);
        let last = self.last();
        let Some(l) = self.lead.as_mut() else { return };
        if term != l.term {
            return;
        }
        // CHK-6: count it only if the acknowledged prefix is my prefix
        if n > last || self.log[n].sha != h {
            return;
        }
        // RW-S5: a restarted member proves again what it holds
        if l.incs.get(src).map(String::as_str) != Some(inc) {
            l.incs.insert(src.to_string(), inc.to_string());
            l.match_.insert(src.to_string(), 0);
        }
        let mt = l.match_.entry(src.to_string()).or_insert(0);
        *mt = (*mt).max(n);
        let nx = l.nxt.entry(src.to_string()).or_insert(n + 1);
        *nx = (*nx).max(n + 1);
        let c = l.ctrs.entry(src.to_string()).or_insert(0);
        *c = (*c).max(ctr);
        self.advance(now);
        self.send_accepts(now, false);
    }

    fn on_sync_reply(&mut self, prev: usize, ph: &str, ents: Vec<Ent>) {
        if !(self.restored && !self.synced)
            || self.lead.is_some()
            || self.cas
            || self.d.attempt.is_some()
        {
            return;
        }
        if !ents.is_empty() && prev == self.last() && self.log[prev].sha == ph {
            let mut log = self.log.clone();
            log.extend(ents);
            let keep = self.last();
            if !self.set_log(log, keep) {
                return;
            }
        }
        self.sync_done();
    }

    /// Synced from another member after a restore: move the counter past G's record.
    fn sync_done(&mut self) {
        let rec = self
            .view
            .as_ref()
            .and_then(|v| v.ctrs.get(&self.me).copied())
            .unwrap_or(0);
        self.d.ctr = self.d.ctr.max(rec) + 1;
        if self.save() {
            self.restored = false;
            self.synced = true;
            self.say("synced from another member");
        }
    }

    /// The hello a member sends when a link comes up.
    pub fn hello(&self) -> Msg {
        Msg::Hello {
            inc: self.inc.clone(),
            n: self.last(),
            tip: self.tip().to_string(),
            hterm: self.d.hterm,
        }
    }

    /// Where to send a request: the leader, as far as I know.
    pub fn leader(&self) -> Option<String> {
        if self.lead.is_some() {
            return Some(self.me.clone());
        }
        let v = self.view.as_ref()?;
        if let Some(h) = &self.leader_hint {
            return Some(h.clone());
        }
        v.lease.leader.clone().filter(|_| !v.lease.released)
    }
}

// ================================================================ tests

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// What a store saw, in order: ("save", hterm) or ("log", len).
    #[derive(Default)]
    pub struct Rec {
        pub ops: Vec<(String, u64)>,
        pub d: Durable,
        pub log: Vec<String>,
    }

    pub struct Mem(pub Rc<RefCell<Rec>>);

    impl Store for Mem {
        fn save(&mut self, d: &Durable) -> crate::sync::Res<()> {
            let mut r = self.0.borrow_mut();
            r.ops.push(("save".into(), d.hterm));
            r.d = d.clone();
            Ok(())
        }
        fn set_log(&mut self, log: &[Ent], _keep: usize) -> crate::sync::Res<()> {
            let mut r = self.0.borrow_mut();
            r.ops.push(("log".into(), log.len() as u64));
            r.log = log.iter().map(|e| e.sha.clone()).collect();
            Ok(())
        }
    }

    fn genesis() -> Ent {
        Ent {
            sha: "g0".into(),
            term: 0,
            rid: "genesis".into(),
            ts: 0,
            meta: Value::Null,
        }
    }

    /// A state value on the simulated GitHub.
    #[derive(Clone, Debug)]
    struct GState {
        rev: String,
        valid: bool,
        st: NewState,
        prior: Vec<String>,
    }

    /// GitHub, in memory: one ref with compare-and-swap, every entry ever made.
    struct G {
        cur: Option<GState>,
        n: u64,
        ents: HashMap<String, Ent>,
        /// sha -> parent sha
        parent: HashMap<String, String>,
    }

    impl G {
        fn new(members: &[&str]) -> G {
            let mut g = G {
                cur: None,
                n: 0,
                ents: HashMap::new(),
                parent: HashMap::new(),
            };
            g.ents.insert("g0".into(), genesis());
            let st = NewState {
                lease: Lease::default(),
                members: members
                    .iter()
                    .map(|m| (m.to_string(), format!("k{m}")))
                    .collect(),
                ctrs: BTreeMap::new(),
                incs: BTreeMap::new(),
                log_len: 0,
                log_tip: "g0".into(),
            };
            g.cur = Some(GState {
                rev: "s0".into(),
                valid: true,
                st,
                prior: vec![],
            });
            g
        }

        fn entry(&mut self, parent: &str, term: Term, rid: &str) -> Ent {
            let sha = format!("{rid}{term}");
            let e = Ent {
                sha: sha.clone(),
                term,
                rid: rid.into(),
                ts: 0,
                meta: serde_json::json!({"parent": parent}),
            };
            self.ents.insert(sha.clone(), e.clone());
            self.parent.insert(sha, parent.into());
            e
        }

        fn chain(&self, tip: &str) -> Vec<String> {
            let mut v = vec![tip.to_string()];
            let mut t = tip.to_string();
            while let Some(p) = self.parent.get(&t) {
                v.push(p.clone());
                t = p.clone();
            }
            v.reverse();
            v
        }

        fn view_for(&self, c: &Core) -> View {
            let s = self.cur.clone().expect("a state");
            let glog = self.chain(&s.st.log_tip);
            let mut fork = 0;
            for (i, sha) in glog.iter().enumerate() {
                if i <= c.last() && c.log[i].sha == *sha {
                    fork = i;
                } else {
                    break;
                }
            }
            let ext = glog[fork + 1..]
                .iter()
                .map(|s| self.ents[s].clone())
                .collect();
            View {
                rev: Some(s.rev.clone()),
                valid: s.valid,
                lease: s.st.lease.clone(),
                members: s.st.members.clone(),
                ctrs: s.st.ctrs.clone(),
                incs: s.st.incs.clone(),
                log_len: s.st.log_len,
                log_tip: s.st.log_tip.clone(),
                prior: s.prior.clone(),
                fork,
                ext,
                fresh: true,
            }
        }

        fn cas(&mut self, exp: &Option<String>, st: &NewState) -> CasResult {
            let cur = self.cur.clone();
            if cur.as_ref().map(|c| c.rev.clone()) != *exp {
                return CasResult::Stale;
            }
            self.n += 1;
            let rev = format!("s{}", self.n);
            let mut prior = vec![];
            if let Some(c) = cur.filter(|c| c.valid) {
                prior.push(c.rev.clone());
                prior.extend(c.prior.iter().take(30).cloned());
            }
            self.cur = Some(GState {
                rev: rev.clone(),
                valid: true,
                st: st.clone(),
                prior,
            });
            CasResult::Ok { rev }
        }

        fn forge(&mut self, rev: &str) {
            let mut c = self.cur.clone().unwrap();
            c.rev = rev.into();
            c.valid = false;
            c.st.lease.term = u64::MAX;
            self.cur = Some(c);
        }
    }

    fn cfg() -> Cfg {
        Cfg {
            lease: 10.0,
            renew: 3.0,
            margin: 2.0,
            hb: 1.0,
            fast_wait: 1.0,
            lag_max: 3,
            lag_secs: 60.0,
            batch: 8,
            push_gap: 0.0,
            push_every: 5.0,
        }
    }

    struct Node {
        c: Core,
        rec: Rc<RefCell<Rec>>,
    }

    fn node(me: &str, inc: &str) -> Node {
        let rec = Rc::new(RefCell::new(Rec::default()));
        let c = Core::new(
            me,
            inc,
            cfg(),
            Durable::default(),
            vec![genesis()],
            Box::new(Mem(rec.clone())),
        )
        .unwrap();
        Node { c, rec }
    }

    /// Restart from what the store holds: a new process, same disk.
    fn restart(n: &Node, g: &G, inc: &str) -> Node {
        let r = n.rec.borrow();
        let log: Vec<Ent> = r
            .log
            .iter()
            .map(|s| g.ents.get(s).cloned().unwrap_or_else(genesis))
            .collect();
        let log = if log.is_empty() { vec![genesis()] } else { log };
        let rec = Rc::new(RefCell::new(Rec {
            ops: vec![],
            d: r.d.clone(),
            log: r.log.clone(),
        }));
        let c = Core::new(
            &n.c.me,
            inc,
            cfg(),
            r.d.clone(),
            log,
            Box::new(Mem(rec.clone())),
        )
        .unwrap();
        Node { c, rec }
    }

    fn see(n: &mut Node, g: &G, now: f64) {
        let v = g.view_for(&n.c);
        n.c.on_view(v, now);
    }

    /// My clock says the lease I see ran out long ago (clocks are liveness
    /// only: the model lets anyone try at any time).
    fn expire(n: &mut Node) {
        n.c.seen.1 = -1e6;
    }

    /// Take the lease: read, CAS, result.
    fn take(n: &mut Node, g: &mut G, now: f64) -> bool {
        see(n, g, now);
        expire(n);
        n.c.maybe_acquire(now);
        let outs = n.c.take_out();
        if !outs.contains(&Out::Read) {
            return false;
        }
        see(n, g, now);
        let outs = n.c.take_out();
        let Some(Out::Cas { exp, state, .. }) =
            outs.iter().find(|o| matches!(o, Out::Cas { .. })).cloned()
        else {
            return false;
        };
        let r = g.cas(&exp, &state);
        n.c.on_take(r, now);
        n.c.is_leader()
    }

    fn append(n: &mut Node, g: &mut G, rid: &str, now: f64) -> Ent {
        let t = n.c.term();
        let e = g.entry(n.c.tip(), t, rid);
        assert!(n.c.append(e.clone(), now));
        e
    }

    /// Deliver every message from `from` to `to` that is waiting in from's outbox.
    fn deliver(from: &mut Node, to: &mut Node, now: f64) -> usize {
        let outs = from.c.take_out();
        let mut k = 0;
        for o in outs {
            match o {
                Out::Send(dst, m) if dst == to.c.me => {
                    to.c.on_msg(&from.c.me.clone(), m, now);
                    k += 1;
                }
                other => from.c.out.push(other),
            }
        }
        k
    }

    fn drop_sends(n: &mut Node) {
        n.c.out.retain(|o| !matches!(o, Out::Send(..)));
    }

    fn committed(n: &Node) -> usize {
        n.c.commit
    }

    /// Two members up: a fast commit is one ACCEPT and one ACK, no push.
    #[test]
    fn fast_commit_needs_every_member_and_no_push() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b) = (node("a", "ia"), node("b", "ib"));
        see(&mut b, &g, 0.0);
        assert!(take(&mut a, &mut g, 0.0));
        a.c.linked.insert("b".into());
        a.c.take_out();
        let e = append(&mut a, &mut g, "x", 0.1);
        assert_eq!(committed(&a), 0, "not before b acks");
        deliver(&mut a, &mut b, 0.1);
        assert_eq!(b.c.log.last().unwrap().sha, e.sha);
        deliver(&mut b, &mut a, 0.1);
        assert_eq!(committed(&a), 1);
        a.c.tick(0.2);
        assert!(
            !a.c.out.iter().any(|o| matches!(o, Out::Cas { .. })),
            "no push was needed"
        );
        // b learns the commit index from the accept sent when it advanced
        deliver(&mut a, &mut b, 0.2);
        assert_eq!(committed(&b), 1);
    }

    /// R1-F7: a member that missed its ACK makes the leader push at once, and
    /// the entry commits slowly when GitHub takes it.
    #[test]
    fn a_member_down_means_push_now_and_slow_commit() {
        let mut g = G::new(&["a", "b"]);
        let mut a = node("a", "ia");
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        append(&mut a, &mut g, "x", 0.1); // b is not linked
        drop_sends(&mut a);
        a.c.tick(0.15);
        let outs = a.c.take_out();
        let Some(Out::Cas {
            exp,
            state,
            kind: CasKind::Push,
        }) = outs.iter().find(|o| matches!(o, Out::Cas { .. })).cloned()
        else {
            panic!("no push: {outs:?}")
        };
        assert_eq!(state.log_len, 1);
        assert_eq!(committed(&a), 0);
        let r = g.cas(&exp, &state);
        a.c.on_push(r, &state, 0.15, 0.6);
        assert_eq!(committed(&a), 1, "committed through GitHub");
    }

    /// CHK-10 (late fence): the fence and the attempt are on disk before the
    /// compare-and-swap is sent, and the term is the swapped value's + 1.
    #[test]
    fn chk10_fence_is_durable_before_the_cas() {
        let mut g = G::new(&["a", "b"]);
        let mut a = node("a", "ia");
        see(&mut a, &g, 0.0);
        a.c.maybe_acquire(0.0);
        a.c.take_out();
        a.rec.borrow_mut().ops.clear();
        see(&mut a, &g, 0.0);
        let outs = a.c.take_out();
        let cas = outs
            .iter()
            .find(|o| matches!(o, Out::Cas { .. }))
            .cloned()
            .expect("a cas");
        let r = a.rec.borrow();
        assert!(
            r.ops.iter().any(|(k, t)| k == "save" && *t == 1),
            "{:?}",
            r.ops
        );
        assert_eq!(r.d.attempt.as_ref().map(|x| x.term), Some(1));
        let Out::Cas { exp, .. } = cas else {
            unreachable!()
        };
        assert_eq!(exp, Some("s0".into()));
        drop(r);
        // between the fence and the answer, an ACCEPT of the old term 0 is refused
        a.c.on_msg(
            "b",
            Msg::Accept {
                term: 0,
                prev: 0,
                ph: "g0".into(),
                ents: vec![],
                commit: 0,
            },
            0.1,
        );
        assert!(matches!(
            a.c.take_out().as_slice(),
            [Out::Send(_, Msg::Nack { .. })]
        ));
        let _ = &mut g;
    }

    /// CHK-1/CHK-2 (and SIM's remove_no_check): the swap expects the whole
    /// state, member list included. A member removed while its take is in
    /// flight loses; a non-member never tries.
    #[test]
    fn chk1_chk2_members_are_part_of_the_swapped_value() {
        let mut g = G::new(&["a", "b", "c"]);
        let (mut a, mut c) = (node("a", "ia"), node("c", "ic"));
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        // c (a member) decides a's lease ran out and builds its swap against s1
        see(&mut c, &g, 0.0);
        expire(&mut c);
        c.c.maybe_acquire(0.0);
        c.c.take_out();
        see(&mut c, &g, 0.0);
        let Some(Out::Cas { exp, state, .. }) =
            c.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }))
        else {
            panic!()
        };
        // ... but before it lands, a removes c
        a.c.change_members(vec![("a".into(), "ka".into()), ("b".into(), "kb".into())]);
        a.c.tick(0.5);
        let Some(Out::Cas {
            exp: e2, state: s2, ..
        }) =
            a.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }))
        else {
            panic!()
        };
        let r = g.cas(&e2, &s2);
        a.c.on_push(r, &s2, 0.5, 0.6);
        assert_eq!(a.c.members().len(), 2);
        // c's swap expected s1, G holds s2: refused
        let r = g.cas(&exp, &state);
        assert_eq!(r, CasResult::Stale);
        c.c.on_take(r, 1.0);
        see(&mut c, &g, 1.0);
        assert!(
            c.c.d.attempt.is_none() && c.c.d.hterm == 1,
            "fence lowered: the attempt is known lost"
        );
        c.c.take_out();
        expire(&mut c);
        c.c.maybe_acquire(1.0);
        assert!(
            !c.c.take_out().contains(&Out::Read),
            "a removed member does not try"
        );
        // and a node that was never a member does not either
        let mut z = node("z", "iz");
        see(&mut z, &g, 0.0);
        expire(&mut z);
        z.c.maybe_acquire(0.0);
        assert!(z.c.take_out().is_empty());
    }

    /// While a member change is unconfirmed, fast commits need the old and
    /// the new members (SIM no_union).
    #[test]
    fn member_change_needs_old_and_new_acks_until_confirmed() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b, mut c) = (node("a", "ia"), node("b", "ib"), node("c", "ic"));
        see(&mut b, &g, 0.0);
        see(&mut c, &g, 0.0);
        assert!(take(&mut a, &mut g, 0.0));
        a.c.linked.extend(["b".to_string(), "c".to_string()]);
        a.c.change_members(vec![
            ("a".into(), "ka".into()),
            ("b".into(), "kb".into()),
            ("c".into(), "kc".into()),
        ]);
        a.c.tick(0.1);
        let push =
            a.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }));
        assert!(push.is_some(), "the change is a push");
        // the push is in flight; an entry acked by b only is not committed
        append(&mut a, &mut g, "x", 0.2);
        let outs = a.c.take_out();
        for o in outs {
            if let Out::Send(to, m) = o {
                if to == "b" {
                    b.c.on_msg("a", m, 0.2);
                } else if to == "c" {
                    c.c.on_msg("a", m, 0.2);
                }
            }
        }
        deliver(&mut b, &mut a, 0.2);
        assert_eq!(committed(&a), 0, "c (new) has not acked");
        deliver(&mut c, &mut a, 0.2);
        assert_eq!(committed(&a), 1);
    }

    /// F4 (rule 3, raft_trunc2 vs doc2): a divergent uncommitted suffix is
    /// replaced when the parent matches and the entry differs.
    #[test]
    fn f4_conflicting_suffix_is_truncated() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b) = (node("a", "ia"), node("b", "ib"));
        see(&mut b, &g, 0.0);
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        append(&mut a, &mut g, "a", 0.1); // a1, never reaches b, never committed
        a.c.take_out();
        // a crashes; b takes term 2 (base: G's empty log), appends b2
        assert!(take(&mut b, &mut g, 0.0));
        b.c.take_out();
        b.c.linked.insert("a".into());
        let mut a2 = restart(&a, &g, "ia2");
        see(&mut a2, &g, 1.0);
        a2.c.take_out();
        assert_eq!(
            a2.c.log.len(),
            2,
            "a still holds its own a1 (it extends G's empty log)"
        );
        let e = append(&mut b, &mut g, "b", 1.1);
        deliver(&mut b, &mut a2, 1.1);
        assert_eq!(a2.c.log.last().unwrap().sha, e.sha, "a1 replaced by b2");
        deliver(&mut a2, &mut b, 1.1);
        assert_eq!(committed(&b), 1);
    }

    /// CHK-4 (naive_trunc): an old ACCEPT whose entries I already hold never
    /// shortens my log.
    #[test]
    fn chk4_no_truncation_when_the_prefix_matches() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b) = (node("a", "ia"), node("b", "ib"));
        see(&mut b, &g, 0.0);
        assert!(take(&mut a, &mut g, 0.0));
        a.c.linked.insert("b".into());
        a.c.take_out();
        let x = append(&mut a, &mut g, "x", 0.1);
        let old = a.c.take_out(); // the ACCEPT [x], held back (reordered)
        append(&mut a, &mut g, "y", 0.2);
        deliver(&mut a, &mut b, 0.2); // b may get [x, y] or just [y] after a NACK
        b.c.take_out();
        a.c.tick(5.0);
        deliver(&mut a, &mut b, 5.0);
        assert_eq!(b.c.log.len(), 3);
        for o in old {
            if let Out::Send(_, m) = o {
                b.c.on_msg("a", m, 5.1);
            }
        }
        assert_eq!(b.c.log.len(), 3, "still holds x and y");
        assert_eq!(b.c.log[1].sha, x.sha);
        let acks = b.c.take_out();
        assert!(
            acks.iter()
                .any(|o| matches!(o, Out::Send(_, Msg::Ack { n: 1, .. }))),
            "{acks:?}"
        );
    }

    /// F3 (rollback) and CHK-3/5: a timed-out take is unknown, not failed:
    /// the fence stays up, older-term ACCEPTs stay refused, and a late
    /// landing is honoured.
    #[test]
    fn f3_timeout_is_unknown_the_fence_stays() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b) = (node("a", "ia"), node("b", "ib"));
        let stale = g.view_for(&b.c); // G before a took the lease
        assert!(take(&mut a, &mut g, 0.0));
        a.c.linked.insert("b".into());
        a.c.take_out();
        see(&mut b, &g, 0.0);
        // b tries to take term 2 (its clock says a's lease ran out); the reply is lost
        expire(&mut b);
        b.c.maybe_acquire(0.0);
        b.c.take_out();
        see(&mut b, &g, 0.0);
        let Some(Out::Cas { exp, state, .. }) =
            b.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }))
        else {
            panic!()
        };
        b.c.on_take(CasResult::Unknown("timeout".into()), 0.0);
        assert_eq!(b.c.d.hterm, 2);
        // a stale read shows an older value with a lower term: it does not
        // descend from the value b's swap expected, so the swap may still land
        b.c.on_view(stale, 0.05);
        b.c.take_out();
        assert_eq!(
            b.c.d.hterm, 2,
            "an unknown attempt keeps its fence on a stale read"
        );
        // a appends; b must not ack term 1
        append(&mut a, &mut g, "a", 0.1);
        deliver(&mut a, &mut b, 0.1);
        assert!(b
            .c
            .take_out()
            .iter()
            .all(|o| !matches!(o, Out::Send(_, Msg::Ack { .. }))));
        deliver(&mut b, &mut a, 0.1);
        assert_eq!(committed(&a), 0, "no fast commit behind b's back");
        // the swap lands late; b reads it and leads, with its own base
        let r = g.cas(&exp, &state);
        assert!(matches!(r, CasResult::Ok { .. }));
        see(&mut b, &g, 1.0);
        assert!(b.c.is_leader());
        assert_eq!(b.c.term(), 2);
    }

    /// F5: a fence raised by an attempt that failed is lowered after a
    /// restart, once G shows a later, lower-term lease; so the current
    /// leader's ACCEPTs are not refused forever.
    #[test]
    fn f5_fence_of_a_lost_attempt_comes_down_after_restart() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b) = (node("a", "ia"), node("b", "ib"));
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        see(&mut b, &g, 0.0);
        expire(&mut b);
        b.c.maybe_acquire(0.0);
        b.c.take_out();
        see(&mut b, &g, 0.0);
        b.c.take_out(); // the take CAS (term 2) is sent ... and b crashes
        assert_eq!(b.rec.borrow().d.hterm, 2);
        // a renews (G moves on at term 1); b's CAS then fails at G
        a.c.tick(3.5);
        let Some(Out::Cas { exp, state, .. }) =
            a.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }))
        else {
            panic!()
        };
        let r = g.cas(&exp, &state);
        a.c.on_push(r, &state, 3.5, 3.6);
        let mut b2 = restart(&b, &g, "ib2");
        see(&mut b2, &g, 4.0);
        assert_eq!(b2.c.d.hterm, 1, "lowered to G's term");
        assert!(b2.c.d.attempt.is_none());
        a.c.linked.insert("b".into());
        append(&mut a, &mut g, "a", 4.1);
        deliver(&mut a, &mut b2, 4.1);
        deliver(&mut b2, &mut a, 4.1);
        assert_eq!(committed(&a), 1);
    }

    /// F6 / CHK-6: an ACK whose hash is not the leader's prefix is not counted.
    #[test]
    fn f6_ack_counts_only_with_the_leaders_hash() {
        let mut g = G::new(&["a", "b"]);
        let mut a = node("a", "ia");
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        append(&mut a, &mut g, "b", 0.1);
        a.c.take_out();
        let t = a.c.term();
        // b holds a different entry at 1 (from an older leader) and acks it
        a.c.on_msg(
            "b",
            Msg::Ack {
                term: t,
                n: 1,
                h: "a1".into(),
                inc: "ib".into(),
                ctr: 0,
            },
            0.2,
        );
        assert_eq!(committed(&a), 0);
        let h = a.c.log[1].sha.clone();
        a.c.on_msg(
            "b",
            Msg::Ack {
                term: t,
                n: 1,
                h,
                inc: "ib".into(),
                ctr: 0,
            },
            0.3,
        );
        assert_eq!(committed(&a), 1);
    }

    /// RW-S5: an ACK from a new incarnation of a member resets what the
    /// leader counts for it.
    #[test]
    fn a_restarted_member_proves_again_what_it_holds() {
        let mut g = G::new(&["a", "b"]);
        let mut a = node("a", "ia");
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        append(&mut a, &mut g, "x", 0.1);
        append(&mut a, &mut g, "y", 0.1);
        a.c.take_out();
        let t = a.c.term();
        let h2 = a.c.log[2].sha.clone();
        let h1 = a.c.log[1].sha.clone();
        a.c.on_msg(
            "b",
            Msg::Ack {
                term: t,
                n: 2,
                h: h2.clone(),
                inc: "ib".into(),
                ctr: 0,
            },
            0.2,
        );
        assert_eq!(committed(&a), 2);
        append(&mut a, &mut g, "z", 0.25);
        a.c.take_out();
        // b restarts (new incarnation) holding only x (a restore): what its
        // earlier process acked no longer counts
        a.c.on_msg(
            "b",
            Msg::Ack {
                term: t,
                n: 1,
                h: h1,
                inc: "ib2".into(),
                ctr: 0,
            },
            0.3,
        );
        assert_eq!(a.c.lead.as_ref().unwrap().match_["b"], 1);
        let h3 = a.c.log[3].sha.clone();
        a.c.on_msg(
            "b",
            Msg::Ack {
                term: t,
                n: 3,
                h: h3,
                inc: "ib2".into(),
                ctr: 0,
            },
            0.4,
        );
        assert_eq!(committed(&a), 3);
    }

    /// F7 / CHK-7 / RW-S4: a restarted member that finds its own lease on G
    /// never resumes it; it takes a new term, with a new nonce, once that
    /// old lease is quiet.
    #[test]
    fn f7_a_restart_never_resumes_the_lease() {
        let mut g = G::new(&["a", "b"]);
        let mut a = node("a", "ia");
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        append(&mut a, &mut g, "x", 0.1);
        let mut a2 = restart(&a, &g, "ia2");
        see(&mut a2, &g, 1.0);
        assert!(!a2.c.is_leader());
        a2.c.maybe_acquire(1.0);
        assert!(
            a2.c.take_out().is_empty(),
            "waits: maybe its old run still renews"
        );
        assert!(take(&mut a2, &mut g, 1.0 + 3.0 + 2.0));
        assert_eq!(a2.c.term(), 2);
        assert_eq!(a2.c.lead.as_ref().unwrap().lease.nonce, "ia2");
        // the base: its own log extends G's (empty) one, so x is kept and published
        let s = g.cur.clone().unwrap();
        assert_eq!(s.st.log_len, 1);
    }

    /// Rule 8: a duplicate (copied folder) is exposed by the lease nonce.
    #[test]
    fn a_copy_running_with_the_same_key_is_stopped() {
        let mut g = G::new(&["a", "b"]);
        let mut a = node("a", "ia");
        assert!(take(&mut a, &mut g, 0.0));
        // a copy of a's disk starts as a second process, with a's nonce list
        let mut copy = restart(&a, &g, "icopy");
        see(&mut copy, &g, 1.0);
        // the original renews twice while the copy watches
        for t in [4.0, 8.0] {
            a.c.take_out();
            a.c.tick(t);
            let Some(Out::Cas { exp, state, .. }) =
                a.c.take_out()
                    .into_iter()
                    .find(|o| matches!(o, Out::Cas { .. }))
            else {
                panic!()
            };
            let r = g.cas(&exp, &state);
            a.c.on_push(r, &state, t, t);
            see(&mut copy, &g, t + 0.1);
        }
        assert!(
            copy.c.stopped.is_some(),
            "the copy saw its lease renewed by another process"
        );
        assert!(copy
            .c
            .take_out()
            .iter()
            .any(|o| matches!(o, Out::Duplicate(_))));
        // the other way round: a nonce this clone never had
        let mut other = node("a", "iz");
        see(&mut other, &g, 9.0);
        assert!(other.c.stopped.is_some());
    }

    /// Two incarnations of one member alternating at the leader: DUP.
    #[test]
    fn alternating_incarnations_are_reported() {
        let mut g = G::new(&["a", "b"]);
        let mut a = node("a", "ia");
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        let t = a.c.term();
        for (i, inc) in ["b1", "b2", "b1", "b2", "b1"].iter().enumerate() {
            a.c.on_msg(
                "b",
                Msg::Ack {
                    term: t,
                    n: 0,
                    h: "g0".into(),
                    inc: inc.to_string(),
                    ctr: 0,
                },
                i as f64,
            );
        }
        let outs = a.c.take_out();
        assert!(
            outs.iter()
                .any(|o| matches!(o, Out::Send(to, Msg::Dup { .. }) if to == "b")),
            "{outs:?}"
        );
        let mut b = node("b", "b1");
        see(&mut b, &g, 0.0);
        b.c.on_msg(
            "a",
            Msg::Dup {
                incs: vec!["b1".into(), "b2".into()],
            },
            1.0,
        );
        assert!(b.c.stopped.is_some());
    }

    /// RW-L1: the swap always expects the actual value, even a forged one,
    /// and a forged term is not used.
    #[test]
    fn rw_l1_a_forged_state_does_not_wedge() {
        let mut g = G::new(&["a", "b"]);
        let mut b = node("b", "ib");
        let mut a = node("a", "ia");
        assert!(take(&mut a, &mut g, 0.0));
        g.forge("forged");
        see(&mut b, &g, 1.0);
        let mut v = g.view_for(&b.c);
        v.lease = Lease {
            term: 1,
            leader: Some("a".into()),
            nonce: "ia".into(),
            released: false,
        }; // last valid
        b.c.on_view(v.clone(), 1.0);
        b.c.maybe_acquire(5.0);
        b.c.take_out();
        b.c.on_view(v, 5.0);
        let Some(Out::Cas { exp, state, .. }) =
            b.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }))
        else {
            panic!()
        };
        assert_eq!(exp.as_deref(), Some("forged"));
        assert_eq!(state.lease.term, 2);
        let r = g.cas(&exp, &state);
        b.c.on_take(r, 5.0);
        assert!(b.c.is_leader());
        // the old leader's next push fails and it steps down
        a.c.take_out();
        a.c.tick(5.5);
        let Some(Out::Cas { exp, state, .. }) =
            a.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }))
        else {
            panic!()
        };
        let r = g.cas(&exp, &state);
        a.c.on_push(r, &state, 5.5, 5.6);
        see(&mut a, &g, 5.7);
        assert!(!a.c.is_leader());
    }

    /// RW-S5 / SIM no_g_fence: after a start, nothing is acked before a read
    /// of G raised the fence.
    #[test]
    fn no_ack_before_the_fence_is_raised_from_g() {
        let mut b = node("b", "ib");
        b.c.on_msg(
            "a",
            Msg::Accept {
                term: 1,
                prev: 0,
                ph: "g0".into(),
                ents: vec![],
                commit: 0,
            },
            0.0,
        );
        assert!(b.c.take_out().is_empty());
    }

    /// Rule 8: a restored member (counter below G's record) neither leads
    /// nor acks until it has synced from another member.
    #[test]
    fn rule8_a_restored_member_syncs_before_leading() {
        let mut g = G::new(&["a", "b"]);
        let mut b = node("b", "ib");
        let mut a = node("a", "ia");
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        let backup = Rec {
            ops: vec![],
            d: b.rec.borrow().d.clone(),
            log: vec!["g0".into()],
        };
        see(&mut b, &g, 0.0); // ctr 0 == G's 0 -> 1
        assert_eq!(b.c.d.ctr, 1);
        // the leader records b's counter (from b's acks) in its next push
        let t = a.c.term();
        a.c.on_msg(
            "b",
            Msg::Ack {
                term: t,
                n: 0,
                h: "g0".into(),
                inc: "ib".into(),
                ctr: 1,
            },
            0.5,
        );
        a.c.tick(3.5);
        let Some(Out::Cas { exp, state, .. }) =
            a.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }))
        else {
            panic!()
        };
        assert_eq!(state.ctrs.get("b"), Some(&1));
        let r = g.cas(&exp, &state);
        a.c.on_push(r, &state, 3.5, 3.5);
        // b's disk is restored from the backup (counter 0)
        let old = Node {
            c: b.c,
            rec: Rc::new(RefCell::new(backup)),
        };
        let mut b2 = restart(&old, &g, "ib2");
        see(&mut b2, &g, 10.0);
        assert!(b2.c.restored && !b2.c.synced);
        expire(&mut b2);
        b2.c.maybe_acquire(100.0);
        assert!(!b2.c.take_out().contains(&Out::Read), "may not lead");
        b2.c.tick(100.0);
        assert!(b2
            .c
            .take_out()
            .iter()
            .any(|o| matches!(o, Out::Send(_, Msg::Sync { .. }))));
        b2.c.on_msg(
            "a",
            Msg::SyncReply {
                prev: 0,
                ph: String::new(),
                ents: vec![],
            },
            100.1,
        );
        assert!(b2.c.synced && !b2.c.restored);
        assert!(b2.c.d.ctr > 1, "moved past G's record");
    }

    /// Rule 8: a folder copied while its daemon runs. The copy sees G
    /// record ever higher counters from the original's process: it stops.
    /// A restore from a backup sees one such record only, and syncs.
    #[test]
    fn rule8_a_copied_folder_sees_the_original_report_and_stops() {
        let mut g = G::new(&["a", "b"]);
        let mut a = node("a", "ia");
        let mut b = node("b", "ib");
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        see(&mut b, &g, 0.0);
        // the copy: b's disk, as it is now, started as a second process
        let mut copy = restart(&b, &g, "ib-copy");
        let push = |a: &mut Node, g: &mut G, b: &mut Node, now: f64| {
            let t = a.c.term();
            let ctr = b.c.d.ctr;
            a.c.on_msg(
                "b",
                Msg::Ack {
                    term: t,
                    n: 0,
                    h: "g0".into(),
                    inc: "ib".into(),
                    ctr,
                },
                now,
            );
            let renew = a.c.cfg.renew;
            a.c.lead.as_mut().unwrap().last_push = -1e9;
            a.c.lead.as_mut().unwrap().lease_from = now - renew - 0.01; // renewal due
            a.c.tick(now);
            let outs = a.c.take_out();
            let Some(Out::Cas { exp, state, .. }) =
                outs.into_iter().find(|o| matches!(o, Out::Cas { .. }))
            else {
                panic!("no push")
            };
            let r = g.cas(&exp, &state);
            a.c.on_push(r, &state, now, now);
            see(b, g, now);
        };
        let mut stopped = false;
        for k in 1..6 {
            push(&mut a, &mut g, &mut b, k as f64);
            see(&mut copy, &g, k as f64);
            if copy
                .c
                .take_out()
                .iter()
                .any(|o| matches!(o, Out::Duplicate(_)))
            {
                stopped = true;
                break;
            }
        }
        assert!(stopped, "the copy must find out");
        assert!(copy.c.stopped.is_some());
        assert!(b.c.stopped.is_none(), "the original goes on");
    }

    /// Rule 10: once GitHub refuses the clan's push, fast commits stop at
    /// once, even with GitHub otherwise caught up.
    #[test]
    fn rule10_a_refused_push_stops_fast_commits_at_once() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b) = (node("a", "ia"), node("b", "ib"));
        see(&mut b, &g, 0.0);
        assert!(take(&mut a, &mut g, 0.0));
        a.c.linked.insert("b".into());
        a.c.take_out();
        append(&mut a, &mut g, "e0", 0.1);
        deliver(&mut a, &mut b, 0.1);
        deliver(&mut b, &mut a, 0.1);
        assert_eq!(committed(&a), 1);
        a.c.out.retain(|o| !matches!(o, Out::Cas { .. }));
        let st = NewState {
            lease: a.c.lead.as_ref().unwrap().lease.clone(),
            log_len: 1,
            ..Default::default()
        };
        a.c.lead.as_mut().unwrap().inflight = true;
        a.c.on_push(
            CasResult::Refused("pre-receive hook declined".into()),
            &st,
            0.2,
            0.2,
        );
        append(&mut a, &mut g, "e1", 0.3);
        deliver(&mut a, &mut b, 0.3);
        deliver(&mut b, &mut a, 0.3);
        assert_eq!(committed(&a), 1, "no fast commit while GitHub refuses");
    }

    /// Rule 10: when GitHub falls too far behind, fast commits stop.
    #[test]
    fn rule10_lag_cap_and_refusal_stop_fast_commits() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b) = (node("a", "ia"), node("b", "ib"));
        see(&mut b, &g, 0.0);
        assert!(take(&mut a, &mut g, 0.0));
        a.c.linked.insert("b".into());
        a.c.take_out();
        for i in 0..6 {
            append(&mut a, &mut g, &format!("e{i}"), 0.1);
            deliver(&mut a, &mut b, 0.1);
            deliver(&mut b, &mut a, 0.1);
            a.c.out.retain(|o| !matches!(o, Out::Cas { .. }));
        }
        assert_eq!(
            committed(&a),
            4,
            "lag_max 3: no fast commit past G + 3 ... plus the one that tripped it"
        );
        assert!(a.c.take_out().iter().any(|o| matches!(o, Out::Alarm(_))));
        // GitHub refuses the next push (a pre-receive hook): no fast commits
        let st = NewState {
            lease: a.c.lead.as_ref().unwrap().lease.clone(),
            members: vec![],
            ctrs: BTreeMap::new(),
            incs: BTreeMap::new(),
            log_len: 6,
            log_tip: String::new(),
        };
        a.c.on_push(
            CasResult::Refused("pre-receive hook declined".into()),
            &st,
            1.0,
            1.0,
        );
        assert!(!a.c.fast_ok(1.0));
    }

    /// Followers adopt GitHub's log when theirs does not extend it.
    #[test]
    fn a_follower_adopts_the_committed_log_from_github() {
        let mut g = G::new(&["a", "b"]);
        let (mut a, mut b) = (node("a", "ia"), node("b", "ib"));
        see(&mut b, &g, 0.0);
        assert!(take(&mut a, &mut g, 0.0));
        a.c.take_out();
        append(&mut a, &mut g, "x", 0.1);
        a.c.take_out();
        a.c.tick(0.2);
        let Some(Out::Cas { exp, state, .. }) =
            a.c.take_out()
                .into_iter()
                .find(|o| matches!(o, Out::Cas { .. }))
        else {
            panic!()
        };
        let r = g.cas(&exp, &state);
        a.c.on_push(r, &state, 0.2, 0.3);
        see(&mut b, &g, 1.0);
        assert_eq!(b.c.log.len(), 2);
        assert_eq!(committed(&b), 1);
    }
}
