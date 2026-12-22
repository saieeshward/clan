"""Harness for the stress campaign described in STRESS-PLAN.md.

sim.py is not modified. Everything here is added from the outside:
  * StressMachine  - subclass of sim.Machine: event-log hooks, workload W1, slow checks (SlowMachine), an
                     optional second reading of the suspicion rule (Q5). Installed by setting sim.Machine.
  * Run            - one instrumented World: event log (events.jsonl), samplers (samples.jsonl), harness actions,
                     healing, convergence tracking, manifest, metrics, verdict.
  * WideChaos      - chaos agent that works for any n and can cut up to n // 2 machines.
Always run with PYTHONHASHSEED=0.
"""
import os, sys, json, hashlib, heapq, random, time, platform, resource, subprocess, traceback, types

if os.environ.get('PYTHONHASHSEED') != '0':
    raise SystemExit('stress harness: run with PYTHONHASHSEED=0')

import sim
from sim import World, Machine, H, apply_patch, check, build_edits, Audit, owner
import chaos
from chaos import Chaos

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, 'stress_runs')
_TH = None


def TH():
    global _TH
    if _TH is None:
        _TH = json.load(open(os.path.join(HERE, 'stress_thresholds.json')))
    return _TH


def sha256_file(p):
    h = hashlib.sha256()
    with open(p, 'rb') as f:
        for b in iter(lambda: f.read(1 << 16), b''):
            h.update(b)
    return h.hexdigest()


_SHAS = None
def file_shas():
    global _SHAS
    if _SHAS is None:
        names = ['sim.py', 'chaos.py', 'scenarios.py', 'redteam.py', 'redteam_models.py', 'stress_thresholds.json']
        names += sorted(f for f in os.listdir(HERE) if f.startswith('stress_') and f.endswith('.py'))
        _SHAS = {n: sha256_file(os.path.join(HERE, n)) for n in names if os.path.exists(os.path.join(HERE, n))}
    return _SHAS


_GIT = None
def git_commit():
    global _GIT
    if _GIT is None:
        try:
            _GIT = subprocess.run(['git', '-C', HERE, 'rev-parse', 'HEAD'], capture_output=True, text=True).stdout.strip()
        except Exception:
            _GIT = 'unknown'
    return _GIT


# ---------------------------------------------------------------- machine subclass
_REPLIES = ('FETCHED', 'PUSHED', 'LEASED')


def hot_set(view, k):
    """The k most-called functions of a view (ties by name). Re-derived on every use: hot by identity, not by name."""
    cnt = dict.fromkeys(view, 0)
    for st in view.values():
        try:
            for c in st[0]:
                if c in cnt:
                    cnt[c] += 1
        except Exception:
            pass
    return sorted(view, key=lambda u: (-cnt[u], u))[:k]


class StressMachine(Machine):
    st_replies = 0
    st_vf = 0.0            # audit-lag model: virtual time at which this machine has audited everything it fetched

    def _st(self):
        return getattr(self.w, 'st', None)

    # ---- event-log hooks (no behaviour change)
    def make_change(self, intent=None, base_view=None):
        cid = Machine.make_change(self, intent, base_view)
        st = self._st()
        if cid and st:
            st.created.append((self.id, cid, self.w.t))
        return cid

    def submit(self, ver):
        st = self._st()
        if st:
            e = ver.get('edits')
            st.rec.ev('submit', self.id, cid=ver.get('cid'), v=ver.get('v'), after=ver.get('after'),
                      nu=len(e) if isinstance(e, (list, tuple)) else None)
        return Machine.submit(self, ver)

    def abandon(self, cid, why, bundle=None):
        st = self._st()
        if st:
            st.rec.ev('abandon', self.id, cid=cid, why=why)
            st.aband[cid] = (why, self.w.t)
        return Machine.abandon(self, cid, why, bundle)

    def become_leader(self, term, cert, initial=False):
        st = self._st()
        if st:
            st.rec.ev('leader', self.id, term=term)
        return Machine.become_leader(self, term, cert, initial)

    def step_down(self, why, stat):
        st = self._st()
        if st:
            st.rec.ev('stepdown', self.id, why=why)
        return Machine.step_down(self, why, stat)

    def post_suspicion(self, term, why):
        st = self._st()
        try:
            new = (term, 'posted') not in self.suspect
        except TypeError:
            new = True
        if st and new:
            st.rec.ev('suspect', self.id, term=term, why=why)
        return Machine.post_suspicion(self, term, why)

    def seq_apply(self, token, msg):
        st = self._st()
        if st:
            st.seq_applies += 1
        return Machine.seq_apply(self, token, msg)

    def receive(self, src, msg):
        if type(msg) is dict and msg.get('k') in _REPLIES and self.alive and not self.frozen:
            self.st_replies += 1
        return Machine.receive(self, src, msg)

    def on_fetched(self, msg):
        st = self._st()
        slow = getattr(self.w, 'st_slow', None)
        n0 = self.audit.n
        Machine.on_fetched(self, msg)
        if slow and slow.get('c', 0) > 0:
            new = self.audit.n - n0
            if new > 0:           # side model only: what the audit backlog would be if each commit cost c to verify
                self.st_vf = max(self.st_vf, self.w.t) + slow['c'] * new

    # ---- reading B of the suspicion rule (question Q5): any ready change in the pool counts, not only my own
    def check_progress(self):
        Machine.check_progress(self)
        if not getattr(self.w, 'st_sus_any', False):
            return
        if not self.ref or self.ref['leader'] == self.id or self.open_alarm():
            return
        try:
            if (self.ref['term'], 'posted') in self.suspect:
                return
        except TypeError:
            return
        head = self.head_tree()
        latest = {}
        for (cid, v), ver in self.pool.items():
            if cid in self.audit.landed or cid in self.tombs:
                continue
            if cid not in latest or v > latest[cid]['v']:
                latest[cid] = ver
        for cid, ver in latest.items():
            a = ver['after']
            if a is not None and a not in self.audit.landed and a not in self.tombs:
                continue
            t = apply_patch(head, ver['edits'])
            if t is None or not check(t):
                continue
            waited = self.w.t - max(self.first_seen.get(cid, self.w.t), self.leader_since)
            if waited > self.SUSPECT_AFTER:
                return self.post_suspicion(self.ref['term'], f'ready change of {ver["author"]} waited {waited:.0f}s (reading B)')

    # ---- workload W1
    def tick_generate(self):
        cfg = getattr(self.w, 'st_w1', None)
        if cfg is None:
            return Machine.tick_generate(self)                 # stock workload
        if cfg == 'none':
            return
        rate = cfg['rate'].get(self.id, 0.0) if isinstance(cfg['rate'], dict) else cfg['rate']
        if rate <= 0:
            return
        w = self.w
        if self.alive and not self.frozen and w.generating and cfg.get('start', 0.0) <= w.t < cfg.get('until', 1e18) \
                and not self.working:
            self.w1_change()
        if w.generating:
            w.at(w.rng.expovariate(rate), self.tick_generate)

    def w1_intent(self, view=None):
        cfg, rng = self.w.st_w1, self.w.rng
        view = self.local_view() if view is None else view
        names = sorted(view)
        if cfg.get('honor_claims'):
            claimed = {u for u, (by, until) in self.claims.items() if by != self.id and until > self.w.t}
            names = [u for u in names if u not in claimed] or names
        hot = [u for u in hot_set(view, cfg.get('hot_k', 4)) if u in set(names)]
        share = cfg.get('hot_share', 0.5)
        pick = lambda: rng.choice(hot) if hot and rng.random() < share else rng.choice(names)
        pm, pa, pr = cfg.get('ops', (0.7, 0.2, 0.1))
        r = rng.random()
        allv = sorted(view)
        if r < pm or (r < pm + pa and len(view) >= cfg.get('cap', 40)):
            intent = ('modify', pick(), tuple(rng.sample(allv, min(2, len(allv)))), H(self.id, rng.random()))
        elif r < pm + pa:
            intent = ('add', f"{self.id.lower()}.g{self.counter}", tuple(rng.sample(allv, 1)), 'b')
        else:
            u = pick()
            intent = ('rename', u, f"{u.split('~')[0]}~{self.id.lower()}.{self.counter}")
        return intent, view

    def w1_change(self):
        intent, view = self.w1_intent()
        slow = getattr(self.w, 'st_slow', None)
        c = slow.get('c', 0) if slow and slow.get('author', True) else 0
        if c > 0:                                             # the author's own check takes c before it can submit
            self.working = True
            self.w.at(c, self.w1_finish, intent, view)
        else:
            self.make_change(intent, base_view=view)

    def w1_finish(self, intent, view):
        if not self.guard(self.w1_finish, intent, view):
            self.working = False
            return
        self.working = False
        if self.w.generating:
            self.make_change(intent, base_view=view)

    # ---- SlowMachine: the sequencer's check costs c per version it commits
    def seq_push(self, commits, expect, token):
        slow = getattr(self.w, 'st_slow', None)
        if not slow or slow.get('c', 0) <= 0:
            return Machine.seq_push(self, commits, expect, token)
        d = slow['c'] * len(commits)
        if slow.get('reading', 'B') == 'B':                  # check time does not count against the step deadline
            token = (token[0], token[1], token[2], self.w.t + d)
            self.busy = token
        st = self._st()
        if st:
            st.rec.ev('check', self.id, n=len(commits), d=round(d, 3))
        self.w.at(d, self._push_after_check, commits, expect, token)

    def _push_after_check(self, commits, expect, token):
        if not self.alive or self.role != 'S' or self.busy != token:
            return                                            # step was abandoned (deadline, deposed, crash)
        if self.frozen:
            return self.w.at(self.frozen_until - self.w.t + 0.001, self._push_after_check, commits, expect, token)
        Machine.seq_push(self, commits, expect, token)


sim.Machine = StressMachine


# ---------------------------------------------------------------- chaos for any n
class WideChaos(Chaos):
    """Stock chaos policy, made safe for n != 5; split() can cut up to n // 2 machines."""
    def split(self):
        ids = list(self.w.ids)
        self.rng.shuffle(ids)
        k = self.rng.randint(1, max(1, len(ids) // 2))
        return set(ids[:k]), set(ids[k:])

    def random_action(self):
        r, ids = self.rng, self.w.ids
        s = self.seq()
        n = len(ids)
        choices = [
            (12, lambda: self.kill(s.id if s and r.random() < 0.6 else r.choice(ids), wipe=r.random() < 0.1)),
            (8, lambda: [self.restart(m) for m in ids if not self.w.machines[m].alive]),
            (6, lambda: self.freeze(s.id if s and r.random() < 0.6 else r.choice(ids), r.uniform(2, 15))),
            (6, lambda: self.partition(*self.split()) if n > 1 else None),
            (3, lambda: self.isolate(r.choice(ids))),
            (6, self.heal_net),
            (4, lambda: self.lossy(r.choice([0.1, 0.3, 0.6]), r.choice([0.05, 0.3]))),
            (3, lambda: self.lossy(0.01, 0.01)),
            (3, lambda: self.remote_down(r.uniform(3, 30))),
            (3, lambda: self.ambiguous(r.choice([0.0, 0.3, 0.8]))),
            (3, lambda: self.skew(r.choice(ids), r.choice([0.3, 1.0, 3.0]))),
            (10, lambda: self.same_unit(r.sample(ids, min(n, r.randint(2, 3))))),
            (5, lambda: self.rename_vs_call(*r.sample(ids, 2)) if n > 1 else None),
            (6, lambda: self.kill_seq_at(r.choice(['after_fetch', 'after_apply', 'before_push', 'after_push_sent', 'after_push_ok']))),
            (3, lambda: self.freeze_seq_at(r.choice(['before_push', 'after_push_sent']), r.uniform(4, 15))),
            (1, self.malicious),
            (2, self.forge),
            (2, self.replay),
        ]
        tot = sum(wt for wt, _ in choices)
        x = r.uniform(0, tot)
        for wt, fn in choices:
            x -= wt
            if x <= 0:
                return fn()

    def forge(self):
        if 'M3' in self.w.ids:
            return Chaos.forge(self)


# ---------------------------------------------------------------- recorder
class Rec:
    def __init__(self, w, path):
        self.w, self.n = w, 0
        self.f = open(path, 'w')
        self.h = hashlib.sha256()
        self.mem = []
        self.true_t = None

    def now(self):
        return self.true_t if self.true_t is not None else self.w.t

    def ev(self, kind, m=None, **f):
        self.n += 1
        d = {'n': self.n, 't': round(self.now(), 4), 'm': m, 'k': kind}
        d.update(f)
        line = json.dumps(d, default=str, separators=(',', ':')) + '\n'
        self.f.write(line)
        self.h.update(line.encode())
        self.mem.append(d)
        return self.n

    def close(self):
        self.f.close()
        return self.h.hexdigest()


class State:
    """Per-run harness state hung on the world as w.st."""
    def __init__(self, w, rec):
        self.rec = rec
        self.git = {}
        self.msgs = {}
        self.created = []           # (machine, cid, t) - survives disk wipes, unlike w.created
        self.aband = {}             # cid -> (why, t)
        self.land_t = {}            # commit id -> time the push was accepted
        self.land_ev = {}           # commit id -> event number of the push
        self.seq_applies = 0
        self.attackers = set()
        self.link_drop = None       # fn(src, dst, base) -> drop probability
        self.remote_filter = None   # fn(src, msg) -> True to drop the request at the server (harness fault)
        self.fetch_mangle = None    # fn(w) -> context for a stale read
        self.srv_off = 0.0          # git server clock offset (E-C2)
        self.srv_enabled = False
        self.on_remote = None       # fn(src, msg) called before the server handles a request
        self.oracle = Audit(w)
        self.oracle.feed(w.main)
        self.permanent_off = set()
        self.skewed = set()
        self.max_gap = 0.0          # longest time between two successful renewals of one lease term
        self.crashes = []


def _mk_send(w):
    st = w.st
    def send(self, src, dst, msg):
        self.stats['msgs'] += 1
        k = msg.get('k') if type(msg) is dict else None
        st.msgs[k] = st.msgs.get(k, 0) + 1
        if not self.reachable(src, dst):
            return
        p = self.drop if st.link_drop is None else st.link_drop(src, dst, self.drop)
        if self.rng.random() < p:
            return
        for _ in range(2 if self.rng.random() < self.dup else 1):
            ex = 0.0
            if self.rt_extra:
                for key in ((src, dst), (src, '*'), ('*', dst), ('*', '*')):
                    if key in self.rt_extra:
                        ex += self.rt_extra[key]()
            self.at(self.latency() + ex, self.deliver, src, dst, msg)
    return types.MethodType(send, w)


def _reachable(self, a, b):
    if (a, b) in self.rt_block:
        return False
    return World.reachable(self, a, b)


def _deliver(self, src, dst, msg):
    if dst != 'REMOTE' and dst not in self.machines:
        return
    return World.deliver(self, src, dst, msg)


def _log(self, msg):
    self.st.rec.ev('log', None, msg=msg)
    return World.log(self, msg)


def _broadcast(self, src, msg):
    if type(msg) is dict and msg.get('k') == 'REJECT':
        self.st.rec.ev('reject', src, cid=msg.get('cid'), v=msg.get('v'), reason=msg.get('reason'))
    return World.broadcast(self, src, msg)


def _remote(self, src, msg):
    st = self.st
    k = msg.get('k') if type(msg) is dict else None
    st.git[k] = st.git.get(k, 0) + 1
    if not self.remote_up:
        return
    if st.on_remote is not None:
        st.on_remote(src, msg)
    if st.remote_filter is not None and st.remote_filter(src, msg):
        return
    n0 = len(self.main)
    term0 = self.lease_ref['term']
    ren0 = self.lease_ref['renewed']
    hook0 = self.stats['refused_by_hook']
    pre = None
    if k == 'SUSPECT':
        try:
            pre = len(self.suspicions.get(msg['note'].get('term'), ()))
        except Exception:
            pre = None
    elif k == 'TOMB':
        pre = len(self.tombs)
    true = self.t
    swap = None
    if st.srv_enabled:
        st.rec.true_t = true
        self.t = true + st.srv_off
    if k == 'FETCH' and st.fetch_mangle is not None:
        swap = st.fetch_mangle(self)
    try:
        World.remote_handle(self, src, msg)
    finally:
        if swap is not None:
            self.main = swap
        if st.srv_enabled:
            self.t = true
            st.rec.true_t = None
    if k == 'PUSH':
        commits = msg['commits'] if 'commits' in msg else [msg.get('commit')]
        ok = len(self.main) > n0
        desc = []
        for c in commits:
            tr = c.get('tr', {}) if isinstance(c, dict) else {}
            desc.append([tr.get('change') or ('repair:' + str(tr.get('repair')) if tr.get('repair') else None),
                         tr.get('v'), tr.get('author'), c.get('id') if isinstance(c, dict) else None])
        n = st.rec.ev('push', src, ok=ok, hook=self.stats['refused_by_hook'] > hook0, c=desc)
        if ok:
            st.oracle.feed(self.main)
            for c in commits:
                st.land_t[c['id']] = true
                st.land_ev[c['id']] = n
    elif k == 'LEASE':
        if self.lease_ref['term'] != term0:
            lg = self.lease_log
            st.rec.ev('lease', src, term=self.lease_ref['term'], leader=self.lease_ref['leader'],
                      proof=len(lg[-1].get('proof', []) or []), prev=lg[-2]['leader'],
                      age=round(lg[-1]['at'] - lg[-2]['renewed'], 4))
        elif isinstance(msg.get('expect'), int) and msg.get('term') == msg['expect'] + 1:
            st.rec.ev('lease_fail', src, term=msg.get('term'))
        elif self.lease_ref['renewed'] != ren0:
            st.max_gap = max(st.max_gap, self.lease_ref['renewed'] - ren0)
    elif k == 'SUSPECT' and pre is not None:
        try:
            if len(self.suspicions.get(msg['note'].get('term'), ())) > pre:
                st.rec.ev('sus_ref', src, term=msg['note'].get('term'))
        except Exception:
            pass
    elif k == 'TOMB' and len(self.tombs) > pre:
        try:
            cids = [t.get('cid') for t in [msg['tomb']] + list(msg.get('also', [])) if isinstance(t, dict)]
        except Exception:
            cids = []
        st.rec.ev('tomb', src, new=len(self.tombs) - pre, bundle=len(cids), cids=cids[:6])


def byz_push(w, src, tr, tree_fn=None, tampered=False, valid_claim=False):
    """A member with git credentials pushes a hand-built commit straight onto main (same logic as redteam.byz_push)."""
    head = w.main[-1]
    if 'edits' in tr:
        nt = apply_patch(head['tree'], tr['edits'])
        if nt is None:
            return None
    else:
        nt = dict(head['tree'])
    if tree_fn:
        nt = tree_fn(dict(nt))
    if tr.get('seq') == src:
        tr['seq_sig'] = w.sign(src, H(head['id'], nt, {k: v for k, v in tr.items() if k != 'seq_sig'}))
    c = {'id': H(head['id'], nt, tr), 'parent': head['id'], 'tree': nt, 'tr': tr}
    w.st.attackers.add(src)
    w.rt_tamperers.add(src)
    if not valid_claim:
        w.rt_byz_commits.add(c['id'])
        if tampered:
            w.tampered.add(c['id'])
    w.remote_handle(src, {'k': 'PUSH', 'expect': head['id'], 'commits': [c], 'rpc': 'byz'})
    w.log(f"BYZ {src} pushed {c['id']} (claimed seq={tr.get('seq')}) change={tr.get('change')}")
    return c


def signed_version(w, author, cid, edits, after=None, v=1):
    ver = {'cid': cid, 'v': v, 'author': author, 'edits': edits, 'after': after, 'intent': None}
    ver['sig'] = w.sign(author, H(cid, v, edits, after))
    return ver


def inject(w, src, ver, peers=True, pool=True):
    """A member sends a version it built by hand: to every peer and to the pool ref."""
    w.st.rec.ev('inject', src, cid=str(ver.get('cid')), v=str(ver.get('v')), after=str(ver.get('after')))
    if peers:
        w.broadcast(src, {'k': 'SUBMIT', 'ver': ver})
    if pool:
        w.send(src, 'REMOTE', {'k': 'SUBMIT', 'ver': ver})


class HarnessAbort(Exception):
    """Raised by a harness hook to model a process dying in the middle of a step."""


# ---------------------------------------------------------------- one run
class Run:
    def __init__(self, suite, case, seed, params, outdir=None):
        self.suite, self.case, self.seed, self.params = suite, case, seed, dict(params or {})
        self.dir = outdir or os.path.join(OUT, suite, case, str(seed))
        os.makedirs(self.dir, exist_ok=True)
        self.checks, self.notes, self.extra = [], [], {}
        self.kinds = {}             # override of the kind of a common check, e.g. {'honest_distrusted': 'char'}
        self.crash = None
        self.w = None
        self.actions = []           # heap of (t, k, fn, label)
        self._k = 0
        self.samples = []
        self.heal_t = None
        self.conv = None
        self.edge = False
        self.contained = False
        self.keep_net = False
        self.t_wall = time.time()

    # ---- construction
    def build(self, n=5, lease=3.0, prereceive=False, workload='stock', w1=None, slow=None, edge=False,
              sample_every=10.0, bytes_every=None, contained=False, drop=None, const_latency=None):
        if edge:
            import redteam             # patches Machine.new_version to track signatures (needed by its X1 check)
            self.redteam = redteam
        self.edge, self.contained = edge, contained
        sim.Machine = StressMachine
        w = World(self.seed, n=n, lease=lease, prereceive=prereceive)
        self.w = w
        self.rec = Rec(w, os.path.join(self.dir, 'events.jsonl'))
        w.st = State(w, self.rec)
        for a, v in (('rt_versions', {}), ('rt_wipes', {}), ('rt_block', set()), ('rt_extra', {}), ('rt_tamperers', set()),
                     ('rt_notes', []), ('rt_byz_commits', set()), ('rt_checks', [])):
            setattr(w, a, v)
        w.send = _mk_send(w)
        w.reachable = types.MethodType(_reachable, w)
        w.deliver = types.MethodType(_deliver, w)
        w.log = types.MethodType(_log, w)
        w.broadcast = types.MethodType(_broadcast, w)
        w.remote_handle = types.MethodType(_remote, w)
        if workload == 'none':
            w.st_w1 = 'none'
        elif workload == 'w1':
            cfg = dict(rate=0.5, hot_share=0.5, hot_k=4, cap=40, ops=(0.7, 0.2, 0.1))
            cfg.update(w1 or {})
            w.st_w1 = cfg
            if cfg.get('react', 0) > 0:
                for m in w.machines.values():
                    m.profile = {'react': cfg['react'], 'rate': 1.0}
        else:
            w.st_w1 = None
        if slow:
            w.st_slow = dict(slow)
            if slow.get('c', 0) > 0 and slow.get('author', True):
                for m in w.machines.values():
                    base = (m.profile or {}).get('react', 0)
                    m.profile = {'react': base + slow['c'], 'rate': 1.0}
        if drop is not None:
            w.drop, w.dup = drop, 0.0
        if const_latency is not None:
            w.latency = lambda: const_latency
        self.sample_every, self.bytes_every = sample_every, bytes_every
        self.next_sample = sample_every
        self.params_built = dict(n=n, lease=lease, prereceive=prereceive, workload=workload, w1=w1, slow=slow, edge=edge,
                                 contained=contained, drop=drop, const_latency=const_latency)
        return w

    def chaos(self, wide=None):
        cls = WideChaos if (wide or self.w.n != 5) else Chaos
        if self.edge:
            RC = self.redteam.RChaos
            cls = type('StressChaos', (RC, cls), {}) if cls is WideChaos else RC
        return cls(self.w, random.Random(self.seed * 7 + 1))

    def enable_server_clock(self):
        """Lets the harness step the git server's clock (st.srv_off) without touching the event queue's clock."""
        w, st = self.w, self.w.st
        st.srv_enabled = True
        def at(dt, fn, *a):
            heapq.heappush(w.q, ((st.rec.true_t if st.rec.true_t is not None else w.t) + dt, next(w.seq), fn, a))
        w.at = at

    # ---- time
    def at(self, t, fn, label=None):
        self._k += 1
        heapq.heappush(self.actions, (t, self._k, fn, label))

    def every(self, period, t0, t1, fn):
        t = t0
        while t <= t1 + 1e-9:
            self.at(t, fn)
            t += period

    def _advance(self, t):
        if self.contained:
            self._run_contained(t)
        else:
            self.w.run(t)

    def go(self, until):
        w = self.w
        while True:
            ta = self.actions[0][0] if self.actions else 1e18
            ts = self.next_sample if self.sample_every else 1e18
            t = min(ta, ts, until)
            if t > w.t:
                self._advance(t)
            if ta <= t and self.actions and self.actions[0][0] <= t:
                _, _, fn, label = heapq.heappop(self.actions)
                if label:
                    self.rec.ev('harness', None, msg=label)
                fn()
                continue
            if ts <= t:
                self.sample()
                self.next_sample += self.sample_every
                continue
            if t >= until:
                break

    def _run_contained(self, until):
        """World.run with one difference: an exception kills the machine that raised it (a supervisor restarts it 5 s
        later) instead of ending the run. Models one crashing process per machine."""
        w = self.w
        last = w.t
        while w.q and w.q[0][0] <= until:
            tt, _, fn, a = heapq.heappop(w.q)
            leaders = [m for m in w.machines.values() if m.alive and not m.frozen and m.role == 'S']
            if len(leaders) > 1:
                w.stats['split_brain_time'] += tt - last
            last = tt
            w.t = tt
            try:
                fn(*a)
            except Exception as e:
                self._on_crash(e)
        w.t = until

    def _on_crash(self, e):
        w = self.w
        culprit, where = None, None
        tb = e.__traceback__
        while tb is not None:
            f = tb.tb_frame
            s = f.f_locals.get('self')
            if isinstance(s, Machine):
                culprit = s.id
            elif f.f_code.co_name in ('remote_handle', '_remote') and culprit is None:
                culprit = 'REMOTE'
            where = f"{os.path.basename(f.f_code.co_filename)}:{tb.tb_lineno}:{f.f_code.co_name}"
            tb = tb.tb_next
        w.st.crashes.append((w.t, culprit, type(e).__name__))
        self.rec.ev('crash', culprit, err=f"{type(e).__name__}: {e}"[:200], where=where)
        if len(w.st.crashes) > 3000:
            raise RuntimeError('more than 3000 contained crashes')
        if culprit in w.machines:
            m = w.machines[culprit]
            m.alive, m.rpcs = False, {}
            w.at(5.0, self.restart, culprit)

    def restart(self, mid):
        m = self.w.machines[mid]
        if m.alive or mid in self.w.st.permanent_off:
            return
        m.alive, m.frozen = True, False
        m.reset_volatile()
        m.fetch()
        self.rec.ev('harness', mid, msg='restart')

    def kill(self, mid, wipe=False):
        m = self.w.machines[mid]
        if not m.alive:
            return
        self.rec.ev('harness', mid, msg='kill' + (' wipe' if wipe else ''))
        m.alive, m.rpcs = False, {}
        if wipe:
            m.wipe_disk()
            self.w.created[mid] = []
            self.w.rt_wipes[mid] = self.w.t

    def freeze(self, mid, d):
        m = self.w.machines[mid]
        if not m.alive:
            return
        self.rec.ev('harness', mid, msg=f'freeze {d}')
        m.frozen, m.frozen_until = True, self.w.t + d
        self.w.at(d, lambda: setattr(m, 'frozen', False))

    def seq(self):
        s = [m for m in self.w.machines.values() if m.alive and m.role == 'S']
        return s[0] if s else None

    # ---- samplers
    def sample(self):
        w, st = self.w, self.w.st
        ms = list(w.machines.values())
        alive = [m for m in ms if m.alive]
        landed = st.oracle.landed
        served = sum(1 for k in w.gpool if k[0] not in landed and k[0] not in w.tombs)
        slow = getattr(w, 'st_slow', None)
        d = {'t': round(w.t, 3), 'main': len(w.main), 'gpool': len(w.gpool), 'served_pool': served, 'tombs': len(w.tombs),
             'sus_terms': len(w.suspicions), 'lease_log': len(w.lease_log), 'term': w.lease_ref['term'],
             'leader': w.lease_ref['leader'], 'msgs': w.stats['msgs'], 'git': dict(st.git), 'landed': len(landed),
             'rejects': w.stats['rejects'], 'elections': w.stats['elections'], 'split': round(w.stats['split_brain_time'], 3),
             'suspicions': w.stats['suspicions'], 'pool_max': max(len(m.pool) for m in ms),
             'pool_sum': sum(len(m.pool) for m in ms), 'late_max': max(len(m.late) for m in ms),
             'rpcs_max': max(len(m.rpcs) for m in ms), 'pending': sum(len(m.order) for m in alive),
             'audit_gap': max([len(w.main) - m.audit.n for m in alive] or [0]),
             'seqs': [m.id for m in alive if m.role == 'S'], 'alive': len(alive), 'parked': len(w.parked),
             'rtt': {m.id: round(m.rtt, 3) for m in ms} if w.n <= 10 else
                    {'min': round(min(m.rtt for m in ms), 3), 'max': round(max(m.rtt for m in ms), 3)}}
        if slow and slow.get('c', 0) > 0:
            d['audit_lag_model'] = round(max(max(0.0, m.st_vf - w.t) / slow['c'] for m in ms), 1)
        if self.bytes_every and w.t - getattr(self, '_last_bytes', -1e9) >= self.bytes_every - 1e-6:
            self._last_bytes = w.t
            d['bytes'] = {'gpool': sum(len(json.dumps(v, default=str)) for v in w.gpool.values()),
                          'tombs': sum(len(json.dumps(v, default=str)) for v in w.tombs.values()),
                          'suspicions': sum(len(json.dumps(x, default=str)) for v in w.suspicions.values() for x in v.values()),
                          'lease_log': len(json.dumps(w.lease_log, default=str))}
        self.samples.append(d)

    # ---- healing and convergence
    def heal(self, stop_work=True, restart=True):
        w, st = self.w, self.w.st
        self.rec.ev('harness', None, msg='heal')
        if stop_work:
            w.generating = False
        w.partition, w.isolated = None, set()
        w.drop, w.dup, w.ambiguous, w.remote_up = 0.01, 0.01, 0.0, True
        w.hooks.clear()
        if not self.keep_net:
            w.rt_block.clear()
            w.rt_extra.clear()
            st.link_drop = None
        st.remote_filter, st.fetch_mangle, st.on_remote = None, None, None
        for m in w.machines.values():
            m.skew = 1.0
            m.frozen = False
            if not m.alive and restart and m.id not in st.permanent_off:
                self.restart(m.id)
        self.heal_t = w.t

    def converged(self):
        w = self.w
        alive = [m for m in w.machines.values() if m.alive]
        if not alive:
            return False
        head = w.main[-1]['id']
        return (all(m.main[-1]['id'] == head for m in alive) and not any(m.order for m in alive)
                and len([m for m in alive if m.role == 'S']) == 1 and len({m.leader for m in alive}) == 1)

    def quiet(self, seconds, step=1.0):
        """Run the quiet period after heal(), recording the first moment the system has converged."""
        end = self.w.t + seconds
        t = self.w.t
        while t < end - 1e-9:
            t = min(end, t + step)
            self.go(t)
            if self.conv is None and self.converged():
                self.conv = round(self.w.t - self.heal_t, 2)
                self.rec.ev('harness', None, msg=f'converged {self.conv}s after heal')

    # ---- verdicts
    def check(self, cid, kind, value, op, limit, note=''):
        ok = None
        if kind != 'char':
            if op == '<=':
                ok = value is not None and value <= limit
            elif op == '>=':
                ok = value is not None and value >= limit
            elif op == '==':
                ok = value == limit
            elif op == 'in':
                ok = value is not None and limit[0] <= value <= limit[1]
            elif op == 'empty':
                ok = not value
            elif op == 'true':
                ok = bool(value)
        if isinstance(value, float):
            value = round(value, 4)
        self.checks.append({'id': cid, 'kind': kind, 'value': value, 'op': op, 'limit': limit, 'ok': ok, 'note': note})
        return ok

    def note(self, s):
        self.notes.append(s)
        if self.w is not None:
            self.rec.ev('note', None, msg=s)

    def skewed(self):
        """Machines whose clock the chaos agent or the harness made run fast at some point (AMENDMENTS.md, item 1)."""
        import re
        out = set(getattr(self.w.st, 'skewed', set()))
        for e in self.rec.mem:
            if e['k'] == 'log':
                mm = re.match(r'CHAOS: clock skew on (\S+): timers run x([0-9.]+)', e['msg'])
                if mm and float(mm.group(2)) > 1.0:
                    out.add(mm.group(1))
        return out

    def honest_distrusted(self, skewed_only=False):
        w = self.w
        att = set(w.st.attackers) | set(w.rt_tamperers) | {c['tr'].get('seq') for c in w.main
                                                            if c['id'] in w.tampered and c['id'] not in w.rt_byz_commits}
        sk = self.skewed()
        out = {}
        for m in w.machines.values():
            if m.alive and m.id not in att:
                f = (m.distrusted - {None}) - att
                f = (f & sk) if skewed_only else (f - sk)
                if f:
                    out[m.id] = sorted(f)
        return out

    def execute(self, fn):
        try:
            fn(self, **self.params)
        except Exception as e:
            self.crash = ''.join(traceback.format_exception(type(e), e, e.__traceback__))[-3000:]
            if self.w is not None:
                where = traceback.extract_tb(e.__traceback__)[-1]
                self.rec.ev('exception', None, err=f"{type(e).__name__}: {e}"[:300],
                            where=f"{os.path.basename(where.filename)}:{where.lineno}:{where.name}")
        return self.finish()

    def finish(self):
        import stress_eval
        w = self.w
        kinds = dict(TH().get(self.case.split('@')[0], {}).get('kinds', {}))
        kinds.update(self.kinds)
        K = lambda name: kinds.get(name, 'hard')
        metrics = {}
        self.checks.insert(0, {'id': 'no_exception', 'kind': K('no_exception'), 'value': (self.crash or '').strip().split('\n')[-1][:200] or None,
                               'op': 'empty', 'limit': None, 'ok': not self.crash, 'note': ''})
        if w is not None:
            w.st.oracle.feed(w.main)
            if not self.crash:
                try:
                    bad = chaos.invariants(w)
                except Exception as e:
                    bad = [f'S? invariant checker raised {type(e).__name__}: {e}']
                s_bad = [b for b in bad if b.startswith('S')]
                l_bad = [b for b in bad if not b.startswith('S')]
                self.check('safety_invariants', K('safety_invariants'), [b[:200] for b in s_bad], 'empty', None)
                self.check('liveness_invariants', K('liveness_invariants'), [b[:200] for b in l_bad], 'empty', None)
                if self.edge:
                    try:
                        x = self.redteam.rt_invariants(w)
                    except Exception as e:
                        x = [f'X? rt_invariants raised {type(e).__name__}: {e}']
                    sk = self.skewed()
                    if sk and not self.honest_distrusted():
                        x2 = [b for b in x if b.startswith('X2')]
                        x = [b for b in x if not b.startswith('X2')]
                        if x2:
                            self.check('rt_X2_skewed_only', 'char', [b[:200] for b in x2], 'empty', None,
                                       'X2 names only machines whose clock was made fast (AMENDMENTS.md item 1)')
                    self.check('rt_invariants', K('rt_invariants'), [b[:200] for b in x], 'empty', None)
                self.check('honest_distrusted', K('honest_distrusted'), self.honest_distrusted(), 'empty', None)
                self.check('skewed_clock_distrusted', 'char', self.honest_distrusted(skewed_only=True), 'empty', None,
                           'machines given a fast clock and then distrusted for an early takeover (E-C1 mechanism)')
            try:
                metrics = stress_eval.compute(self)
            except Exception as e:
                metrics = {'metrics_error': f'{type(e).__name__}: {e}', 'trace': traceback.format_exc()[-1500:]}
            ev_sha = self.rec.close()
            with open(os.path.join(self.dir, 'samples.jsonl'), 'w') as f:
                for s in self.samples:
                    f.write(json.dumps(s, default=str, separators=(',', ':')) + '\n')
            head = w.main[-1]['id']
        else:
            ev_sha, head = None, None
        head = getattr(self, 'head_override', head)
        ev_sha = getattr(self, 'ev_sha_override', ev_sha)
        hard = [c['id'] for c in self.checks if c['kind'] == 'hard' and c['ok'] is False]
        soft = [c['id'] for c in self.checks if c['kind'] == 'soft' and c['ok'] is False]
        verdict = 'fail_hard' if hard else ('fail_soft' if soft else 'pass')
        ru = resource.getrusage(resource.RUSAGE_SELF)
        wall = time.time() - self.t_wall
        metrics['cost'] = {'wall_s': round(wall, 2), 'sim_s': round(w.t, 1) if w else None,
                           'wall_per_sim_min': round(wall / max(w.t, 1e-9) * 60, 3) if w else None,
                           'maxrss_mb': round(ru.ru_maxrss / (1 << 20), 1)}
        rerun = f"PYTHONHASHSEED=0 python3 stress_run.py one {self.suite} {self.case} {self.seed}"
        manifest = {'suite': self.suite, 'case': self.case, 'seed': self.seed, 'params': self.params,
                    'built': getattr(self, 'params_built', None), 'sha256': file_shas(), 'git_commit': git_commit(),
                    'sim_py_uncommitted_changes': True, 'python': sys.version.split()[0], 'platform': platform.platform(),
                    'PYTHONHASHSEED': os.environ.get('PYTHONHASHSEED'), 'rerun': rerun}
        res = {'suite': self.suite, 'case': self.case, 'seed': self.seed, 'verdict': verdict, 'hard_fail': hard,
               'soft_fail': soft, 'head': head, 'events_sha256': ev_sha, 'events': self.rec.n if w else 0,
               'checks': self.checks, 'notes': self.notes, 'crash': self.crash, 'extra': self.extra}
        json.dump(manifest, open(os.path.join(self.dir, 'manifest.json'), 'w'), indent=1, default=str)
        json.dump(metrics, open(os.path.join(self.dir, 'metrics.json'), 'w'), indent=1, default=str)
        json.dump(res, open(os.path.join(self.dir, 'verdict.json'), 'w'), indent=1, default=str)
        return {'suite': self.suite, 'case': self.case, 'seed': self.seed, 'params': self.params, 'verdict': verdict,
                'hard_fail': hard, 'soft_fail': soft, 'head': head, 'events_sha256': ev_sha,
                'path': os.path.relpath(self.dir, HERE), 'wall_s': round(wall, 2)}
