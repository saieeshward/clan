"""fable_lib: independent checker and fault primitives for the adversarial review (FABLE-REVIEW.md).

Does not modify sim.py / chaos.py. Everything is done by wrapping World / Machine INSTANCES (or by subclassing Chaos),
so importing this file changes nothing for the other suites.

What it adds
  track(w)            record every change an author creates (with time and wipe epoch), every abandon reason, every
                      distrust event, independent of w.created (which chaos.kill(wipe=True) resets).
  strict_check(w)     end-of-run checks the stock chaos.invariants() does not make (see the function's docstring).
  FChaos              Chaos plus compound / threshold / replay faults, driven by a pre-generated schedule so that a
                      failing run can be minimised by deleting schedule entries (fable_minimize.py).
"""
import random, types, collections
import sim
from sim import World, Machine, H, apply_patch, check, build_edits, Audit, valid_tomb, owner
from chaos import Chaos, invariants


# ---------------------------------------------------------------- tracking (instance-level, no behaviour change)
def track(w):
    w.f_created = collections.OrderedDict()   # cid -> dict(author, t, epoch, intent)
    w.f_epoch = {m: 0 for m in w.ids}         # bumped on every disk wipe of that author
    w.f_abandon = {}                          # cid -> reason
    w.f_distrust = []                         # (t, by, whom, why)
    w.f_byz = set()                           # machines the harness made Byzantine (excluded from "honest distrusted")
    w.f_notes = []
    w.f_lease_msgs = []                       # captured LEASE messages (for replay attacks)
    for m in w.machines.values():
        _wrap_machine(w, m)
    orig_log = w.log

    def log(msg):
        if ' ALARM: ' in msg and ('blame' in msg or 'took the lease' in msg):
            w.f_distrust.append((round(w.t, 2), msg))
        return orig_log(msg)
    w.log = log
    orig_rh = w.remote_handle

    def remote_handle(src, msg):
        if msg.get('k') == 'LEASE':
            w.f_lease_msgs.append((w.t, src, dict(msg)))
            hook = getattr(w, 'f_lease_hook', None)
            if hook and msg.get('term') == w.lease_ref['term'] + 1:      # a takeover attempt reaches git
                w.f_lease_hook = None
                if hook(src, msg, 'before') == 'drop':
                    return
                r = orig_rh(src, msg)
                hook(src, msg, 'after')
                return r
        return orig_rh(src, msg)
    w.remote_handle = remote_handle
    return w


def _wrap_machine(w, m):
    orig_new = m.new_version
    orig_abandon = m.abandon
    orig_wipe = m.wipe_disk

    def new_version(cid, v, edits, after, intent):
        if cid not in w.f_created:
            w.f_created[cid] = dict(author=m.id, t=w.t, epoch=w.f_epoch[m.id], intent=intent, n=len(w.f_created))
        return orig_new(cid, v, edits, after, intent)

    def abandon(cid, why, bundle=None):
        w.f_abandon[cid] = why
        return orig_abandon(cid, why, bundle)

    def wipe_disk():
        w.f_epoch[m.id] += 1
        return orig_wipe()
    m.new_version, m.abandon, m.wipe_disk = new_version, abandon, wipe_disk


# ---------------------------------------------------------------- strict end-of-run checks
def strict_check(w, park_after=None):
    """Checks beyond chaos.invariants(). Returns (problems, info).

    F-L1   a change created by an author whose disk survived (same wipe epoch) that is neither validly landed, nor
           tombstoned in git, nor parked. Unlike chaos.invariants this is NOT skipped while a human escalation is open
           and does not use w.created (which a wipe resets).
    F-L1w  same, but the author's disk was wiped after creating it (spec L1 excludes these; reported as info only).
    F-FATE a change the author abandoned locally whose tombstone never reached refs/clan/tombs (author not wiped since).
    F-OVR  a change that landed, or is still pending, more than PARK_AFTER seconds after creation without being parked
           (spec 4.5 says it is parked and the owner asked).
    F-S5   strict author order: among one author's validly landed changes (same wipe epoch), main order must equal
           creation order. chaos.invariants only compares a commit with its own `after` trailer.
    F-S2   the same change id in more than one commit of any validity (chaos.invariants only looks at valid ones).
    F-S3   some VALID commit's tree fails the build check (chaos.invariants only looks at the final head).
    F-DIS  an honest machine (never made Byzantine by the harness, never tampered) is in another machine's distrust set.
    F-POOL signed versions left in refs/clan/pool that can never land (info: side-ref garbage).
    """
    park_after = park_after or Machine.PARK_AFTER
    main = w.main
    a = Audit(w)
    a.feed(main)
    bad, info = [], {}
    landed_at = {}
    for i, c in enumerate(main):
        ch = c['tr'].get('change')
        if ch and a.valid[i][0]:
            landed_at.setdefault(ch, i)
    all_cids = [c['tr'].get('change') for c in main if c['tr'].get('change')]
    byz_commits = set(w.tampered) | set(getattr(w, 'rt_byz_commits', set()))
    dup = [c for c, n in collections.Counter(all_cids).items() if n > 1
           and not any(x['id'] in byz_commits for x in main if x['tr'].get('change') == c)]
    if dup:
        # a duplicate where one copy is a tampered / Byzantine commit is the designed detect-and-repair outcome
        bad.append(f'F-S2 change id in more than one commit, none of them Byzantine: {dup[:3]}')
    for i, c in enumerate(main):
        if a.valid[i][0] and not check(c['tree']):
            bad.append(f'F-S3 valid commit #{i} fails the build check')
            break
    tamper_seq = {c['tr'].get('seq') for c in main if c['id'] in w.tampered}
    byz = set(getattr(w, 'f_byz', set())) | tamper_seq | set(getattr(w, 'rt_tamperers', set()))
    framed = {}
    for m in w.machines.values():
        if m.id in byz:
            continue
        f = (m.distrusted - {None}) - byz
        if f:
            framed[m.id] = sorted(f)
    if framed:
        bad.append(f'F-DIS honest machines distrusted: {framed}')
    lost, lost_w, nofate, overdue = [], [], [], []
    per_author = collections.defaultdict(list)
    for cid, rec in getattr(w, 'f_created', {}).items():
        au = rec['author']
        cur = rec['epoch'] == w.f_epoch[au]
        if cid in landed_at:
            if cur:
                per_author[au].append((rec['n'], landed_at[cid], cid))      # n = creation sequence number
            continue
        if cid in w.tombs or cid in w.parked:
            continue
        if cid in w.f_abandon and cur:
            nofate.append(cid)
        elif cur:
            lost.append(cid)
        else:
            lost_w.append(cid)
    if lost:
        bad.append(f'F-L1 {len(lost)} changes with no fate (not landed, tombstoned or parked), e.g. {lost[:2]}')
    if nofate:
        bad.append(f'F-FATE {len(nofate)} abandoned changes whose tombstone is not in git, e.g. {nofate[:2]}')
    # overdue: landing latency above PARK_AFTER, or still pending and older than PARK_AFTER
    for cid, rec in getattr(w, 'f_created', {}).items():
        if cid in w.parked:
            continue
        age_end = w.t - rec['t']
        if cid in landed_at:
            lt = getattr(w, 'f_landtime', {}).get(cid)
            if lt is not None and lt - rec['t'] > park_after:
                overdue.append((cid, round(lt - rec['t'])))
        elif cid not in w.tombs and age_end > park_after and rec['epoch'] == w.f_epoch[rec['author']]:
            overdue.append((cid, round(age_end)))
    if overdue:
        bad.append(f'F-OVR {len(overdue)} changes older than {park_after:.0f}s landed or pending without parking, e.g. {overdue[:2]}')
    inv = 0
    for au, rows in per_author.items():
        rows.sort()
        idx = [r[1] for r in rows]
        inv += sum(1 for i in range(1, len(idx)) if idx[i] < idx[i - 1])
    if inv:
        bad.append(f'F-S5 {inv} adjacent author-order inversions among valid landings')
    stuck = [k for k in w.gpool if k[0] not in landed_at and k[0] not in w.tombs]
    info.update(lost_by_wipe=len(lost_w), pool_stuck=len({k[0] for k in stuck}), zombies=len(w.zombies),
                human=len(w.alarms.get('HUMAN', set()) - a.fixed), invalid=sum(1 for v in a.valid if not v[0]),
                abandoned=len(w.abandoned_truth), parked=len(w.parked), landed=len(landed_at),
                created=len(getattr(w, 'f_created', {})), elections=w.stats['elections'],
                suspicions=w.stats['suspicions'], split=round(w.stats['split_brain_time'], 2),
                abandon_reasons=dict(collections.Counter(w.f_abandon.values())) if hasattr(w, 'f_abandon') else {})
    return bad, info


def track_landtime(w):
    """Record the server time at which each change id first reaches main (for the overdue check)."""
    w.f_landtime = {}
    prev = w.remote_handle

    def remote_handle(src, msg):
        n0 = len(w.main)
        r = prev(src, msg)
        for c in w.main[n0:]:
            ch = c['tr'].get('change')
            if ch:
                w.f_landtime.setdefault(ch, w.t)
        return r
    w.remote_handle = remote_handle


def new_world(seed, **kw):
    w = World(seed, **kw)
    track(w)
    track_landtime(w)
    return w


def signed_version(w, author, cid, v, edits, after, intent=None):
    ver = {'cid': cid, 'v': v, 'author': author, 'edits': edits, 'after': after, 'intent': intent}
    ver['sig'] = w.sign(author, H(cid, v, edits, after))
    return ver


# ---------------------------------------------------------------- chaos with compound / threshold / replay faults
class FChaos(Chaos):
    """Schedule-driven chaos. gen_schedule() draws (t, [action, ...]) entries up front from the seed; run_schedule()
    fires them. An entry with several actions fires them at the same instant, in order."""

    SKEWS = [0.3, 0.9, 1.0]                 # slow clocks only by default: fast clocks are the documented E-C1 artefact

    def __init__(self, w, rng, allow=None):
        super().__init__(w, rng)
        self.allow = allow

    # ---- extra primitives
    def heal_partition_only(self):
        self.say("heal partition (isolated machines stay cut)")
        self.w.partition = None

    def unisolate(self, mid):
        self.say(f"reconnect {mid}")
        self.w.isolated.discard(mid)

    def burst(self, mid, k):
        m = self.m(mid)
        if m.alive and not m.frozen:
            self.say(f"{mid} submits a burst of {k} changes at once")
            for _ in range(k):
                m.make_change()

    def same_name(self, mids, dep):
        name = f"helper{int(self.w.t)}"
        self.say(f"{' and '.join(mids)} all add {name}" + (" and a dependent" if dep else ""))
        for mid in mids:
            m = self.m(mid)
            if m.alive and not m.frozen:
                v = m.local_view()
                m.make_change(('add', name, tuple(self.rng.sample(sorted(v), 1)), f'b-{mid}'))
                if dep:
                    m.make_change(('add', f"{mid.lower()}.use{int(self.w.t)}", (name,), 'b'))

    def rename_back(self, a, b):
        ma, mb = self.m(a), self.m(b)
        if not (ma.alive and mb.alive):
            return
        view = ma.local_view()
        u = self.rng.choice(sorted(view))
        tmp = f"{u}_tmp{int(self.w.t)}"
        self.say(f"{a} renames {u} away and back while {b} modifies {u}")
        v = mb.local_view()
        if u in v:
            mb.make_change(('modify', u, tuple(self.rng.sample(sorted(v), 2)), H(b, self.w.t)))
        ma.make_change(('rename', u, tmp))
        ma.make_change(('rename', tmp, u))

    def replay_old_version(self, to_all):
        """An outsider replays the OLDEST known signed version of a change that has a newer version, to peers."""
        by = collections.defaultdict(list)
        for m in self.w.machines.values():
            for (cid, v), ver in m.pool.items():
                by[cid].append((v, ver))
        cands = [sorted(vs, key=lambda x: x[0])[0][1] for cid, vs in sorted(by.items()) if len({v for v, _ in vs}) > 1]
        if not cands:
            return
        ver = self.rng.choice(cands)
        self.say(f"replay old version v{ver['v']} of {ver['cid']} to {'everyone' if to_all else 'the sequencer'}")
        s = self.seq()
        for mid in (self.w.ids if to_all else ([s.id] if s else [])):
            self.w.send(ver['author'], mid, {'k': 'SUBMIT', 'ver': dict(ver)})

    def replay_tomb_and_version(self):
        """Replay a tombstoned change's signed version to the sequencer (zombie attempt) and its tombstone to all."""
        s = self.seq()
        cands = [(cid, v) for (cid, v) in sorted(self.w.gpool) if cid in self.w.tombs]
        if not s or not cands:
            return
        key = self.rng.choice(cands)
        ver = self.w.gpool[key]
        self.say(f"replay tombstoned change {key[0]} v{key[1]} to the sequencer")
        self.w.send(ver['author'], s.id, {'k': 'SUBMIT', 'ver': dict(ver)})

    def dup_storm(self, d):
        self.say(f"every message duplicated for {d:.0f}s")
        old = (self.w.drop, self.w.dup)
        self.w.drop, self.w.dup = 0.0, 1.0
        # restore only while chaos is still running: heal_all() must have the last word (an earlier version of this
        # line re-applied a 60% loss after the heal and produced 8 false L1/L2 failures in 300 seeds)
        self.w.at(d, lambda: self.w.generating and (setattr(self.w, 'drop', old[0]), setattr(self.w, 'dup', old[1])))

    def lease_race(self, mode):
        """Arm: when the next takeover CAS reaches git, do `mode` at that exact instant."""
        self.say(f"arm: at the next lease takeover CAS -> {mode}")

        def hook(src, msg, phase):
            if phase == 'before' and mode in ('kill_taker_before', 'heal_before', 'kill_old_and_heal'):
                self.say(f"   -> firing {mode}: taker {src}")
                if mode == 'kill_taker_before':
                    self.kill(src)
                    self.w.at(self.rng.uniform(4, 15), self.restart, src)
                elif mode == 'heal_before':
                    self.heal_net()
                else:
                    s = self.seq()
                    if s and s.id != src:
                        self.kill(s.id)
                        self.w.at(self.rng.uniform(4, 15), self.restart, s.id)
                    self.heal_net()
            if phase == 'after' and mode in ('kill_taker_after', 'heal_after', 'git_down_after', 'freeze_taker_after'):
                self.say(f"   -> firing {mode}: taker {src}")
                if mode == 'kill_taker_after':
                    self.kill(src)
                    self.w.at(self.rng.uniform(4, 15), self.restart, src)
                elif mode == 'heal_after':
                    self.heal_net()
                elif mode == 'git_down_after':
                    self.remote_down(self.rng.uniform(2, 8))
                else:
                    self.freeze(src, self.rng.uniform(5.5, 6.5))
        self.w.f_lease_hook = hook

    def seq_step_combo(self, step, what):
        """Arm: at sequencer step `step`, fire two faults at once."""
        self.say(f"arm: at sequencer step '{step}' -> {what}")

        def fire(m):
            self.say(f"   -> firing combo {what} on {m.id} at '{step}'")
            if 'kill' in what:
                m.alive, m.rpcs = False, {}
                self.w.at(self.rng.uniform(5, 20), self.restart, m.id)
            if 'freeze' in what:
                d = self.rng.choice([2.9, 3.1, 5.9, 6.1])
                m.frozen, m.frozen_until = True, self.w.t + d
                self.w.at(d, self.unfreeze, m.id)
            if 'heal' in what:
                self.heal_net()
            if 'part' in what:
                self.partition(*self.split())
            if 'gitdown' in what:
                self.remote_down(self.rng.choice([1.9, 2.1, 5.9, 6.1, 10.0]))
        self.w.hooks[('S', step)] = fire

    # ---- schedule
    def catalogue(self):
        r, ids = self.rng, self.w.ids
        STEPS = ['after_fetch', 'after_apply', 'before_push', 'after_push_sent', 'after_push_ok']
        pick = lambda: r.choice(ids)
        cat = [
            (10, lambda: ('kill', (('SEQ' if r.random() < 0.6 else pick()), r.random() < 0.1))),
            (8, lambda: ('restart_all', ())),
            (6, lambda: ('freeze', (('SEQ' if r.random() < 0.6 else pick()), r.choice([2.9, 3.1, 5.9, 6.1, 44.0, 46.0]) if r.random() < 0.5 else r.uniform(2, 15)))),
            (6, lambda: ('partition', self._split_args())),
            (3, lambda: ('isolate', (pick(),))),
            (6, lambda: ('heal_net', ())),
            (4, lambda: ('lossy', (r.choice([0.1, 0.3, 0.6]), r.choice([0.05, 0.3])))),
            (3, lambda: ('lossy', (0.01, 0.01))),
            (3, lambda: ('remote_down', (r.choice([1.9, 2.1, 5.9, 6.1, 44.0, 46.0]) if r.random() < 0.5 else r.uniform(3, 30),))),
            (3, lambda: ('ambiguous', (r.choice([0.0, 0.3, 0.8]),))),
            (3, lambda: ('skew', (pick(), r.choice(self.SKEWS)))),
            (8, lambda: ('same_unit', (r.sample(ids, r.randint(2, min(3, len(ids)))),))),
            (5, lambda: ('rename_vs_call', tuple(r.sample(ids, 2)))),
            (5, lambda: ('kill_seq_at', (r.choice(STEPS),))),
            (3, lambda: ('freeze_seq_at', (r.choice(['before_push', 'after_push_sent']), r.choice([2.9, 3.1, 5.9, 6.1, 12.0])))),
            (1, lambda: ('malicious', ())),
            (2, lambda: ('forge', ())),
            (2, lambda: ('replay', ())),
            # new
            (4, lambda: ('burst', (pick(), r.choice([9, 17, 40])))),
            (4, lambda: ('same_name', (r.sample(ids, r.randint(2, min(5, len(ids)))), r.random() < 0.7))),
            (4, lambda: ('rename_back', tuple(r.sample(ids, 2)))),
            (4, lambda: ('replay_old_version', (r.random() < 0.5,))),
            (3, lambda: ('replay_tomb_and_version', ())),
            (2, lambda: ('dup_storm', (r.uniform(5, 30),))),
            (6, lambda: ('lease_race', (r.choice(['kill_taker_before', 'heal_before', 'kill_old_and_heal', 'kill_taker_after',
                                                  'heal_after', 'git_down_after', 'freeze_taker_after']),))),
            (6, lambda: ('seq_step_combo', (r.choice(STEPS), r.choice(['kill+heal', 'freeze+heal', 'kill+part', 'freeze+gitdown',
                                                                        'kill+gitdown', 'heal+gitdown', 'freeze+part'])))),
            (2, lambda: ('heal_partition_only', ())),
        ]
        if self.allow is not None:
            cat = [(wt, fn) for wt, fn in cat]
        return cat

    def _split_args(self):
        ids = list(self.w.ids)
        self.rng.shuffle(ids)
        k = self.rng.randint(1, max(1, len(ids) // 2))
        return (ids[:k], ids[k:])

    def gen_schedule(self, t0=5.0, end=240.0, gap=(2, 6), compound=0.3):
        cat = self.catalogue()
        tot = sum(wt for wt, _ in cat)

        def draw():
            for _ in range(50):
                x = self.rng.uniform(0, tot)
                for wt, fn in cat:
                    x -= wt
                    if x <= 0:
                        a = fn()
                        if self.allow is None or a[0] in self.allow:
                            return a
                        break
            return ('heal_net', ())
        sched, t = [], t0
        while t < end:
            t += self.rng.uniform(*gap)
            n = 1 + (self.rng.random() < compound) + (self.rng.random() < compound / 3)
            sched.append((round(t, 3), [draw() for _ in range(n)]))
        return sched

    def fire(self, name, args):
        if name in ('kill', 'freeze'):
            who = args[0]
            if who == 'SEQ':
                s = self.seq()
                who = s.id if s else self.w.ids[0]
            return getattr(self, name)(who, *args[1:])
        if name == 'restart_all':
            return [self.restart(m) for m in self.w.ids if not self.w.machines[m].alive]
        if name == 'partition':
            return self.partition(set(args[0]), set(args[1]))
        return getattr(self, name)(*args)

    def run_schedule(self, sched, end):
        for t, acts in sched:
            if t > end:
                break
            self.w.run(t)
            for name, args in acts:
                self.fire(name, args)
        self.w.run(end)


def run_sched(seed, sched=None, end=240.0, quiet=150.0, n=5, lease=3.0, setup=None, allow=None, gen_kw=None):
    """One fuzz run. Returns (w, stock_problems, strict_problems, info, sched). Exceptions are returned as a problem."""
    w = new_world(seed, n=n, lease=lease)
    c = FChaos(w, random.Random(seed * 7919 + 13), allow=allow)
    if setup:
        setup(w, c)
    if sched is None:
        sched = c.gen_schedule(end=end, **(gen_kw or {}))
    c.rng = random.Random(seed * 31 + 7)         # fire-time draws do not depend on how the schedule was obtained
    crash = None
    try:
        c.run_schedule(sched, end)
        c.heal_all()
        w.f_lease_hook = None
        w.run(end + quiet)
    except Exception as e:                       # a crash is a finding, not a harness stop
        import traceback
        crash = f"CRASH {type(e).__name__}: {e} @ {traceback.extract_tb(e.__traceback__)[-1][2]}"
    if crash:
        return w, [crash], [], {}, sched
    bad = invariants(w)
    sbad, info = strict_check(w)
    return w, bad, sbad, info, sched
