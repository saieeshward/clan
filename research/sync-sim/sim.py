"""CLAN Code Sync Protocol v0.2 - discrete-event simulator.

Five machines, one git remote (main branch, fast-forward-only push = compare-and-swap),
an unreliable network, a rotating sequencer role, and a chaos agent that injects faults.
Code is modelled at function granularity: a tree maps function name -> (calls, body).
"""
import heapq, random, hashlib, json, itertools

def H(*parts):
    return hashlib.sha256(json.dumps(parts, sort_keys=True, default=str).encode()).hexdigest()[:12]

# ---------------------------------------------------------------- code model
def apply_patch(tree, edits):
    t = dict(tree)
    for unit, base, new in edits:
        if t.get(unit) != base:
            return None
        if new is None:
            t.pop(unit, None)
        else:
            t[unit] = new
    return t

def check(tree):
    names = set(tree)
    return all(set(v[0]) <= names for v in tree.values())

def build_edits(intent, tree):
    """Turn an intent into concrete edits against `tree`. None = target gone (abandon)."""
    kind = intent[0]
    if kind == 'multi':
        t, edits = dict(tree), []
        for sub in intent[1]:
            e = build_edits(sub, t)
            if e:
                edits += e
                t = apply_patch(t, e)
        return edits or None
    if kind == 'broken':                      # careless agent: keeps a call to a function that does not exist
        _, unit, body = intent
        if unit not in tree:
            return None
        calls = tuple(sorted(set(tree[unit][0]) | {'ghost.fn'}))
        return [(unit, tree[unit], (calls, body))]
    if kind == 'modify':
        _, unit, calls, body = intent
        if unit not in tree:
            return None
        calls = tuple(sorted(c for c in calls if c in tree and c != unit))
        return [(unit, tree[unit], (calls, body))]
    if kind == 'add':
        _, unit, calls, body = intent
        if unit in tree:
            return None
        calls = tuple(sorted(c for c in calls if c in tree))
        return [(unit, None, (calls, body))]
    if kind == 'rename':
        _, old, new = intent
        if old not in tree or new in tree:
            return None
        edits = [(old, tree[old], None), (new, None, tree[old])]
        for u, (calls, body) in sorted(tree.items()):
            if u != old and old in calls:
                nc = tuple(sorted(new if c == old else c for c in calls))
                edits.append((u, (calls, body), (nc, body)))
        return edits
    raise ValueError(kind)

def created_units(edits):
    """Names a patch creates: edits whose base state is None."""
    return {e[0] for e in edits if e[1] is None}


def intent_units(intent):
    """Every function name an intent mentions, as a target or as a callee."""
    kind = intent[0]
    if kind == 'multi':
        return set().union(*(intent_units(s) for s in intent[1])) if intent[1] else set()
    if kind in ('modify', 'add'):
        return {intent[1], *intent[2]}
    if kind == 'rename':
        return {intent[1], intent[2]}
    if kind == 'broken':
        return {intent[1]}
    return set()


def initial_tree(rng):
    t = {}
    for i in range(20):
        name = f"{'abcde'[i % 5]}.f{i}"
        prev = list(t)
        calls = tuple(sorted(rng.sample(prev, min(len(prev), rng.randint(0, 2))))) if prev else ()
        t[name] = (calls, 'b0')
    return t


def owner(cid):
    return cid.split(':', 1)[0] if isinstance(cid, str) and ':' in cid else None


# ---------------------------------------------------------------- commit audit (protocol-level verification)
class Audit:
    """Sequential verification of main. A commit is valid only if it obeys the protocol, not just its patch.
    Invalid commits are ignored for 'landed' and are reverted / restored by a forward-fix."""
    def __init__(self, w):
        self.w = w
        self.n = 0
        self.valid = []          # per commit: (ok, reason, blame)
        self.landed = {}         # cid -> index of its valid landing
        self.fixed = set()       # ids of invalid commits already forward-fixed
        self.bad = []            # ids of invalid commits (in order)

    def feed(self, main):
        for i in range(self.n, len(main)):
            if i == 0:
                self.valid.append((True, 'root', None))
                continue
            ok, why, blame = self.check_one(main, i)
            self.valid.append((ok, why, blame))
            c = main[i]
            if ok:
                ch = c['tr'].get('change')
                if ch:
                    self.landed[ch] = i
                if c['tr'].get('repair'):
                    self.fixed.add(c['tr']['repair'])
            else:
                self.bad.append(c['id'])
        self.n = len(main)

    def seq_ok(self, c):
        tr = c['tr']
        s = tr.get('seq')
        body = {k: v for k, v in tr.items() if k != 'seq_sig'}
        return s in self.w.ids and tr.get('seq_sig') == self.w.sign(s, H(c['parent'], c['tree'], body))

    def blame(self, c):
        return c['tr'].get('seq') if self.seq_ok(c) else self.w.pusher.get(c['id'])

    def check_one(self, main, i):
        w, c, parent = self.w, main[i], main[i - 1]
        try:
            tr = c['tr']
            if c['parent'] != parent['id']:
                return False, 'not linear', self.w.pusher.get(c['id'])
            if not self.seq_ok(c):
                return False, 'sequencer signature', self.w.pusher.get(c['id'])
            if tr.get('repair'):
                bad = next(x for x in main[:i] if x['id'] == tr['repair'])
                if bad['id'] in self.fixed or bad['id'] not in self.bad:
                    return False, 'bogus repair', tr['seq']
                ok = tr['fix'] == repair_edits(main[:i], bad, self) and c['tree'] == apply_patch(parent['tree'], tr['fix']) and check(c['tree'])
                return ok, 'repair' if ok else 'bad repair', tr['seq']
            cid, a = tr['change'], tr['author']
            if a not in w.ids or owner(cid) != a:
                return False, 'change id not owned by author', tr['seq']
            if tr['sig'] != w.sign(a, H(cid, tr['v'], tr['edits'], tr['after'])):
                return False, 'author signature', tr['seq']
            if cid in self.landed:
                return False, 'change landed twice', tr['seq']
            af = tr['after']
            if af is not None:
                tomb = tr.get('after_tomb')
                if owner(af) != a:
                    return False, 'after not own change', tr['seq']
                if af not in self.landed and not valid_tomb(w, tomb, af):
                    return False, 'landed before its predecessor', tr['seq']
            if c['tree'] != apply_patch(parent['tree'], tr['edits']):
                return False, 'tree does not match signed patch', tr['seq']
            if not check(c['tree']):
                return False, 'build check fails', tr['seq']
            return True, 'ok', tr['seq']
        except Exception as e:                   # malformed commit is invalid, never a crash
            return False, f'malformed ({type(e).__name__})', self.w.pusher.get(c.get('id'))


def target_tree(main, bad, audit):
    """What the tree should have been instead of `bad`: its signed patch if that was legitimate, else its parent."""
    i = next(k for k, x in enumerate(main) if x['id'] == bad['id'])
    parent = main[i - 1]['tree']
    tr = bad['tr']
    try:
        legit = (tr.get('change') and owner(tr['change']) == tr['author'] and tr['author'] in audit.w.ids
                 and tr['sig'] == audit.w.sign(tr['author'], H(tr['change'], tr['v'], tr['edits'], tr['after']))
                 and tr['change'] not in {k for k, j in audit.landed.items() if j < i})
        if legit:
            t = apply_patch(parent, tr['edits'])
            if t is not None and check(t):
                return t
    except Exception:
        pass
    return parent


def repair_edits(main, bad, audit):
    good = target_tree(main, bad, audit)
    fix = []
    for u in sorted(set(good) | set(bad['tree'])):
        if good.get(u) != bad['tree'].get(u):
            fix.append((u, bad['tree'].get(u), good.get(u)))
    return fix


def valid_tomb(w, tomb, cid):
    return (isinstance(tomb, dict) and tomb.get('cid') == cid and tomb.get('author') == owner(cid)
            and tomb.get('author') in w.ids and tomb.get('sig') == w.sign(tomb['author'], H('tomb', cid)))


def commit_valid(w, main, c):
    """Standalone check used by the invariant checker."""
    a = Audit(w)
    i = main.index(c)
    a.feed(main[:i + 1])
    return a.valid[i][0]


# ---------------------------------------------------------------- world
class World:
    def __init__(self, seed, n=5, lease=3.0, log=False, prereceive=False):
        self.rng = random.Random(seed)
        self.t = 0.0
        self.q = []
        self.seq = itertools.count()
        self.n = n
        self.majority = n // 2 + 1
        self.lease = lease
        self.log_on = log
        self.logs = []
        self.ids = [f"M{i+1}" for i in range(n)]
        self.secrets = {m: H('secret', m, seed) for m in self.ids}
        self.drop, self.dup = 0.01, 0.01
        self.partition = None
        self.isolated = set()
        self.remote_up = True
        self.ambiguous = 0.0
        self.prereceive = prereceive         # optional server-side hook: refuse invalid commits
        tree0 = initial_tree(self.rng)
        self.main = [{'id': 'root', 'parent': None, 'tree': tree0, 'tr': {}}]
        self.tombs = {}                      # side ref refs/clan/tombs: cid -> signed tombstone
        self.gpool = {}                      # side ref refs/clan/pool: (cid, v) -> signed version
        self.lease_ref = {'term': 1, 'leader': 'M1', 'renewed': 0.0}
        self.lease_log = [{'term': 1, 'leader': 'M1', 'at': 0.0, 'renewed': 0.0}]
        self.suspicions = {}                 # side ref refs/clan/suspect: term -> {member: note}
        self.pusher = {}                     # commit id -> authenticated pusher (server log)
        self.created = {m: [] for m in self.ids}
        self.tampered = set()
        self.abandoned_truth = set()
        self.parked = set()
        self.zombies = set()                 # abandoned, landed anyway, reconciled by the author
        self.alarms = {}
        self.stats = dict(rejects=0, conflicts=0, check_fail=0, cas_fail=0, ambiguous=0, elections=0,
                          pushes=0, landed=0, split_brain_time=0.0, msgs=0, stepdown_quorum=0,
                          stepdown_git=0, suspicions=0, refused_by_hook=0)
        self.land_latency = []
        self.submit_time = {}
        self.hooks = {}
        self.machines = {m: Machine(self, m, i) for i, m in enumerate(self.ids)}
        self.machines['M1'].become_leader(1, [], initial=True)
        for m in self.machines.values():
            m.ref = dict(self.lease_ref, seen_at=0.0, age=0.0)
        self.generating = True

    def at(self, dt, fn, *a):
        heapq.heappush(self.q, (self.t + dt, next(self.seq), fn, a))

    def run(self, until):
        last = self.t
        while self.q and self.q[0][0] <= until:
            tt, _, fn, a = heapq.heappop(self.q)
            leaders = [m for m in self.machines.values() if m.alive and not m.frozen and m.role == 'S']
            if len(leaders) > 1:
                self.stats['split_brain_time'] += tt - last
            last = tt
            self.t = tt
            fn(*a)
        self.t = until

    def log(self, msg):
        line = f"t={self.t:7.2f}  {msg}"
        self.logs.append(line)
        if self.log_on:
            print(line)

    def reachable(self, a, b):
        if a in self.isolated or b in self.isolated:
            return False
        if 'REMOTE' in (a, b):
            return True
        if self.partition is None:
            return True
        return any(a in g and b in g for g in self.partition)

    def latency(self):
        return self.rng.uniform(0.03, 0.15)

    def send(self, src, dst, msg):
        self.stats['msgs'] += 1
        if not self.reachable(src, dst) or self.rng.random() < self.drop:
            return
        for _ in range(2 if self.rng.random() < self.dup else 1):
            self.at(self.latency(), self.deliver, src, dst, msg)

    def deliver(self, src, dst, msg):
        if not self.reachable(src, dst):
            return
        if dst == 'REMOTE':
            self.remote_handle(src, msg)
        elif dst in self.machines:
            self.machines[dst].receive(src, msg)

    def broadcast(self, src, msg):
        for m in self.ids:
            if m != src:
                self.send(src, m, msg)

    def remote_handle(self, src, msg):
        if not self.remote_up:
            return
        kind = msg['k']
        if kind == 'FETCH':
            landed = {c['tr'].get('change') for c in self.main}
            pool = {k: v for k, v in self.gpool.items() if k[0] not in landed and k[0] not in self.tombs}
            self.send('REMOTE', src, {'k': 'FETCHED', 'rpc': msg['rpc'], 'main': list(self.main), 'tombs': dict(self.tombs),
                                      'pool': pool, **self.lease_view()})
        elif kind == 'SUBMIT':
            v = msg['ver']
            try:
                if owner(v['cid']) == v['author'] and v['sig'] == self.sign(v['author'], H(v['cid'], v['v'], v['edits'], v['after'])):
                    self.gpool[(v['cid'], v['v'])] = v
            except Exception:
                pass
        elif kind == 'LEASE':
            # plain compare-and-swap on a ref; the server enforces only "expected old term" and +1 steps.
            # Legitimacy (expiry or majority suspicion) is checked by every client from the log.
            r = self.lease_ref
            ok = (msg.get('expect') == r['term'] and msg.get('leader') in self.ids and
                  (msg['term'] == r['term'] or msg.get('expect_renewed') == r['renewed']) and
                  msg.get('sig') == self.sign(msg['leader'], H('lease', msg['leader'], msg['term'])))
            if ok and msg['term'] == r['term'] and msg['leader'] == r['leader']:
                r['renewed'] = self.t
                self.lease_log[-1]['renewed'] = self.t
            elif ok and msg['term'] == r['term'] + 1:
                self.lease_ref = {'term': msg['term'], 'leader': msg['leader'], 'renewed': self.t}
                self.lease_log.append({'term': msg['term'], 'leader': msg['leader'], 'at': self.t, 'renewed': self.t,
                                       'proof': msg.get('proof', [])})
            else:
                ok = False
            self.send('REMOTE', src, {'k': 'LEASED', 'rpc': msg['rpc'], 'ok': ok, **self.lease_view()})
        elif kind == 'SUSPECT':
            n = msg['note']
            if n.get('member') in self.ids and n.get('sig') == self.sign(n['member'], H('suspect', n.get('term'))):
                self.suspicions.setdefault(n['term'], {})[n['member']] = n
        elif kind == 'TOMB':
            for t in [msg['tomb']] + list(msg.get('also', [])):     # one message = one cascade: all or none
                if isinstance(t, dict) and valid_tomb(self, t, t.get('cid')):   # side ref only takes well-formed signed tombstones
                    self.tombs[t['cid']] = t
        elif kind == 'PUSH':
            commits = msg['commits'] if 'commits' in msg else [msg['commit']]
            ok = self.main[-1]['id'] == msg['expect']
            if ok and self.prereceive:
                a = Audit(self)
                a.feed(self.main + commits)
                if not all(a.valid[len(self.main) + j][0] for j in range(len(commits))):
                    ok = False
                    self.stats['refused_by_hook'] += 1
            if ok:
                for c in commits:
                    assert c['parent'] == self.main[-1]['id']
                    self.main.append(c)
                    self.pusher[c['id']] = src
                    self.stats['landed'] += 1
                    ch = c['tr'].get('change')
                    if ch in self.submit_time:
                        self.land_latency.append(self.t - self.submit_time[ch])
            else:
                self.stats['cas_fail'] += 1
            if ok and self.rng.random() < self.ambiguous:
                self.stats['ambiguous'] += 1
                return
            self.send('REMOTE', src, {'k': 'PUSHED', 'rpc': msg['rpc'], 'ok': ok})

    def lease_view(self):
        return {'ref': dict(self.lease_ref, age=self.t - self.lease_ref['renewed']), 'log': [dict(x) for x in self.lease_log[-3:]],
                'sus': list(self.suspicions.get(self.lease_ref['term'], {}).values())}

    def sign(self, who, payload):
        return H('sig', self.secrets.get(who, 'nokey'), payload)


# ---------------------------------------------------------------- machine
class Machine:
    STEP_DEADLINE = 10.0
    SUSPECT_AFTER = 45.0          # a ready change waiting this long while heartbeats continue => suspect sequencer
    PARK_AFTER = 900.0            # seconds since creation before asking the owner

    def __init__(self, w, mid, rank):
        self.w, self.id, self.rank = w, mid, rank
        self.alive, self.frozen = True, False
        self.frozen_until = 0.0
        self.skew = 1.0
        self.malicious_next = False
        self.profile = None
        self.claims = {}
        self.wipe_disk()
        self.reset_volatile()
        w.at(0.5 + rank * 0.1, self.tick_election)
        w.at(1.0 + rank * 0.2, self.tick_poll)
        w.at(2.0 + rank * 0.3, self.tick_resend)
        w.at(w.rng.expovariate(0.5), self.tick_generate)

    # ---- state
    def wipe_disk(self):
        self.pool = {}
        self.tombs = {}            # cid -> signed tombstone
        self.pending = {}
        self.order = []
        self.term = 1
        self.voted = {}            # term -> candidate
        self.my_cert = None        # (leader, cert) proving my current term
        self.main = [self.w.main[0]]
        self.audit = Audit(self.w)
        self.audit.feed(self.main)
        self.distrusted = set()
        self.counter = 0
        self.mysigs = {}           # own cid -> set of own version signatures
        self.created_at = {}

    def reset_volatile(self):
        self.role = 'W'
        self.leader = None
        self.cert = []
        self.last_hb = self.w.t
        self.busy = None
        self.rejected = {}
        self.rpcs = {}
        self.late = {}
        self.need_rebuild = False
        self.rebuild_at = None
        self.working = False
        self.acks = {}
        self.leader_since = self.w.t
        self.git_fail = 0
        self.no_candidacy_until = 0.0
        self.suspect = set()
        self.suspect_at = {}
        self.ref = None
        self.ref_suspicions = []
        self.taking = False
        self.lease_ok = -1e9
        self.votes = {}
        self.campaign = None
        self.first_seen = {}
        self.held = {}             # unit -> (cid, first_seen, until, version)
        self.hold_given = set()
        self.rtt = 0.3

    @property
    def landed(self):
        return set(self.audit.landed)

    @property
    def abandoned(self):
        return set(self.tombs)

    def head_tree(self):
        return self.main[-1]['tree']

    def open_alarm(self):
        return [b for b in self.audit.bad if b not in self.audit.fixed and b not in self.w.alarms.get('HUMAN', set())]

    def local_view(self):
        t = self.head_tree()
        for cid in self.order:
            nt = apply_patch(t, self.pending[cid]['edits'])
            if nt is not None:
                t = nt
        return t

    def guard(self, fn, *a):
        if not self.alive:
            return False
        if self.frozen:
            self.w.at(self.frozen_until - self.w.t + 0.001, fn, *a)
            return False
        return True

    def msig(self, *payload):
        return self.w.sign(self.id, H(*payload))

    def from_member(self, src, sig, *payload):
        return src in self.w.ids and sig == self.w.sign(src, H(*payload))

    # ---- messaging
    def receive(self, src, msg):
        if not self.guard(self.receive, src, msg):
            return
        k = msg['k']
        if k == 'SUBMIT':
            v = msg['ver']
            if self.valid_version(v):
                key = (v['cid'], v['v'])
                if key not in self.pool:
                    self.pool[key] = v
                    self.first_seen.setdefault(v['cid'], self.w.t)
                if self.role == 'S' and self.rejected.get(key) == self.main[-1]['id']:
                    self.w.send(self.id, v['author'], {'k': 'REJECT', 'cid': v['cid'], 'v': v['v']})
                self.kick()
        elif k == 'CLAIM':
            if src in self.w.ids:
                for u in msg['units']:
                    self.claims[u] = (src, msg['until'])
        elif k == 'ABANDON':
            got = False
            for t in [msg.get('tomb')] + list(msg.get('also', [])):
                if valid_tomb(self.w, t, t.get('cid') if isinstance(t, dict) else None):
                    self.tombs[t['cid']] = t
                    got = True
            if got:
                self.kick()
        elif k == 'HB':
            self.on_hb(src, msg)
        elif k == 'REJECT':
            if msg['cid'] in self.pending and self.pending[msg['cid']]['v'] == msg['v']:
                self.need_rebuild = True
                self.fetch()
        elif k == 'HEAD':
            self.fetch()
        elif k in ('FETCHED', 'PUSHED', 'LEASED'):
            ent = self.rpcs.pop(msg['rpc'], None)
            late = self.late.pop(msg['rpc'], None)
            if late is not None:                       # reply after its timeout: still teaches us the round trip
                self.rtt = 0.8 * self.rtt + 0.2 * (self.w.t - late)
            if ent:
                cb, sent = ent
                self.rtt = 0.8 * self.rtt + 0.2 * (self.w.t - sent)
                cb(msg)

    def rpc_timeout(self):
        return max(2.0, 3 * self.rtt)       # adapts to measured round trips of successful replies only

    def rpc(self, msg, cb, on_timeout):
        rid = H(self.id, self.w.t, next(self.w.seq))
        msg['rpc'] = rid
        self.rpcs[rid] = (cb, self.w.t)
        self.w.send(self.id, 'REMOTE', msg)
        def expire():
            if not self.alive or rid not in self.rpcs:
                return
            if self.frozen:
                return self.w.at(self.frozen_until - self.w.t + 0.001, expire)
            _, sent = self.rpcs.pop(rid)
            self.late[rid] = sent
            on_timeout()
        self.w.at(self.rpc_timeout(), expire)

    def valid_version(self, v):
        try:
            return (v['author'] in self.w.ids and owner(v['cid']) == v['author'] and
                    v['sig'] == self.w.sign(v['author'], H(v['cid'], v['v'], v['edits'], v['after'])))
        except Exception:
            return False

    # ---- worker side: generation (unchanged behaviour, new change ids)
    def tick_generate(self):
        p = self.profile
        if self.alive and not self.frozen and self.w.generating:
            if p is None:
                self.make_change()
            elif not self.working:
                self.start_work()
        if self.w.generating:
            self.w.at(self.w.rng.expovariate(p['rate'] if p else 0.5), self.tick_generate)

    def pick_units(self, view, k):
        rng, p = self.w.rng, self.profile
        claimed = {u for u, (by, until) in self.claims.items() if by != self.id and until > self.w.t}
        cands = sorted(view)
        if p.get('honor_claims', True):
            cands = [u for u in cands if u not in claimed] or cands
        hot = [u for u in cands if u.endswith(('f0', 'f1', 'f2', 'f3'))]
        out = []
        while len(out) < min(k, len(cands)):
            u = rng.choice(hot if hot and rng.random() < 0.5 else cands)
            if u not in out:
                out.append(u)
        return out

    def start_work(self):
        rng, p = self.w.rng, self.profile
        view = self.local_view()
        if p.get('model') and getattr(self.w, 'brain', None) is not None:
            return self.start_model_work(view)         # a real model chooses the edit (model_agents.py)
        units = self.pick_units(view, rng.randint(*p['units']))
        if not units:
            return
        if rng.random() < p.get('careless', 0):
            intent = ('broken', units[0], H(self.id, rng.random()))
        elif p.get('lint'):
            intent = ('multi', [('modify', u, view[u][0], H('lint', u, rng.random())) for u in units])
        else:
            subs = [('modify', u, tuple(rng.sample(sorted(view), 2)), H(self.id, rng.random())) for u in units]
            if rng.random() < 0.15:
                subs.append(('add', f"{self.id.lower()}.g{self.counter}x{len(self.order)}", (units[0],), 'b'))
            intent = subs[0] if len(subs) == 1 else ('multi', subs)
        self.working = True
        if p.get('claims'):
            until = self.w.t + p['work'] + 30
            for u in units:
                self.claims[u] = (self.id, until)
            self.w.broadcast(self.id, {'k': 'CLAIM', 'units': units, 'until': until})
        self.w.at(p['work'] * rng.uniform(0.5, 1.5), self.finish_work, intent, view)

    def start_model_work(self, view):
        """Ask the model what to edit; its measured latency is charged as work time. An unusable reply is an idle turn."""
        self.brain_step = getattr(self, 'brain_step', 0) + 1
        intent, delay = self.w.brain.decide(self.id, view, self.brain_step)
        if delay is None:                                # answer not available yet (mod-routed collect pass): wait, same step
            self.brain_step -= 1
            delay = 3.0
        self.working = True
        self.w.at(delay, self.finish_work if intent else self.idle_done, *((intent, view) if intent else ()))

    def idle_done(self):
        self.working = False

    def finish_work(self, intent, view):
        if not self.guard(self.finish_work, intent, view):
            self.working = False
            return
        self.working = False
        if self.w.generating:
            self.make_change(intent, base_view=view)

    def make_change(self, intent=None, base_view=None):
        rng = self.w.rng
        view = base_view if base_view is not None else self.local_view()
        if intent is None:
            hot = [u for u in sorted(view) if u.endswith(('f0', 'f1', 'f2', 'f3'))] or sorted(view)
            pick = lambda: rng.choice(hot if rng.random() < 0.5 else sorted(view))
            r = rng.random()
            if r < 0.7:
                intent = ('modify', pick(), tuple(rng.sample(sorted(view), 2)), H(self.id, rng.random()))
            elif r < 0.9:
                intent = ('add', f"{self.id.lower()}.g{self.counter}", tuple(rng.sample(sorted(view), 1)), 'b')
            else:
                u = pick()
                intent = ('rename', u, f"{u}_{self.id.lower()}{self.counter}")
        edits = build_edits(intent, view)
        if edits is None:
            return None
        self.counter += 1
        # Owner-bound, 128-bit nonce, and bound to the change's own intent: a machine whose randomness is rolled back
        # (restored snapshot) replays its nonces, and without the intent a different change would reuse a landed id.
        cid = f"{self.id}:{H(self.w.secrets[self.id], rng.getrandbits(128), intent)}"
        after = self.order[-1] if self.order else None
        ver = self.new_version(cid, 1, edits, after, intent)
        self.order.append(cid)
        self.created_at[cid] = self.w.t
        self.w.created[self.id].append(cid)
        self.w.submit_time[cid] = self.w.t
        self.submit(ver)
        return cid

    def new_version(self, cid, v, edits, after, intent):
        ver = {'cid': cid, 'v': v, 'author': self.id, 'edits': edits, 'after': after, 'intent': intent}
        ver['sig'] = self.w.sign(self.id, H(cid, v, edits, after))
        self.pending[cid] = ver
        self.mysigs.setdefault(cid, set()).add(ver['sig'])
        return ver

    def submit(self, ver):
        self.pool[(ver['cid'], ver['v'])] = ver
        self.first_seen.setdefault(ver['cid'], self.w.t)
        self.w.broadcast(self.id, {'k': 'SUBMIT', 'ver': ver})
        self.w.send(self.id, 'REMOTE', {'k': 'SUBMIT', 'ver': ver})      # also via git side ref
        self.kick()

    def abandon(self, cid, why, bundle=None):
        """Tombstone a change. With `bundle`, the signed tombstone is collected there and sent by send_tombs() together
        with the rest of the same cascade, so that no receiver can see a change's tombstone without its dependents'."""
        tomb = {'cid': cid, 'author': self.id, 'sig': self.w.sign(self.id, H('tomb', cid))}
        self.tombs[cid] = tomb
        self.order.remove(cid)
        self.pending.pop(cid)
        self.w.abandoned_truth.add(cid)
        if bundle is None:
            self.send_tombs([tomb])
        else:
            bundle.append(tomb)
        self.w.log(f"{self.id} abandons {cid} ({why})")

    def send_tombs(self, tombs):
        if tombs:
            body = {'tomb': tombs[0], 'also': tombs[1:]} if len(tombs) > 1 else {'tomb': tombs[0]}
            self.w.broadcast(self.id, dict(body, k='ABANDON'))
            self.w.send(self.id, 'REMOTE', dict(body, k='TOMB'))     # also published via git side ref

    def tick_resend(self):
        if self.alive and not self.frozen:
            for cid in self.order:
                self.w.broadcast(self.id, {'k': 'SUBMIT', 'ver': self.pending[cid]})
                self.w.send(self.id, 'REMOTE', {'k': 'SUBMIT', 'ver': self.pending[cid]})
            if self.leader and self.leader != self.id:
                for (cid, v), ver in list(self.pool.items()):
                    if cid not in self.audit.landed and cid not in self.tombs:
                        self.w.send(self.id, self.leader, {'k': 'SUBMIT', 'ver': ver})
            self.send_tombs([t for t in self.tombs.values() if t['author'] == self.id])
        self.w.at(5.0, self.tick_resend)

    def tick_poll(self):
        if self.alive and not self.frozen:
            self.fetch()
        self.w.at(3.0, self.tick_poll)

    def fetch(self):
        self.rpc({'k': 'FETCH'}, self.on_fetched, lambda: None)

    def on_fetched(self, msg):
        self.on_ref(msg.get('ref'), msg.get('log', []), msg.get('sus', []))
        main = msg['main']
        if len(main) < len(self.main):
            return
        for cid, t in msg.get('tombs', {}).items():
            if valid_tomb(self.w, t, cid):
                self.tombs.setdefault(cid, t)
        for key, v in msg.get('pool', {}).items():
            if key not in self.pool and self.valid_version(v):
                self.pool[key] = v
                self.first_seen.setdefault(v['cid'], self.w.t)
        n0 = self.audit.n
        self.audit.feed(main)
        for i in range(n0, len(main)):
            ok, why, blame = self.audit.valid[i]
            if not ok:
                cid = main[i]['id']
                self.w.alarms.setdefault(self.id, set()).add(cid)
                if blame:
                    self.distrusted.add(blame)
                self.w.log(f"{self.id} ALARM: commit {cid} invalid ({why}); blame {blame}")
        self.main = main
        landed = self.audit.landed
        for cid in list(self.order):
            if cid in landed:
                sig = main[landed[cid]]['tr']['sig']
                if sig not in self.mysigs.get(cid, ()):
                    self.w.log(f"{self.id} ALARM: own change {cid} landed with a foreign signature")
                self.order.remove(cid)
                self.pending.pop(cid)
        for cid in [c for c in self.tombs if self.tombs[c]['author'] == self.id and c in landed]:
            if cid not in self.w.zombies:
                self.w.zombies.add(cid)
                self.w.abandoned_truth.discard(cid)
                self.w.log(f"{self.id}: abandoned change {cid} landed anyway; owner told, counted as landed")
        if self.open_alarm():
            return self.kick()        # never take irreversible decisions on top of an unrepaired commit
        if not self.need_rebuild and self.order:
            first = self.pending[self.order[0]]
            t = apply_patch(self.head_tree(), first['edits'])
            if t is None or not check(t):
                self.need_rebuild = True
        if self.need_rebuild:
            d = self.profile.get('react', 0) if self.profile else 0
            if d <= 0:
                self.need_rebuild = False
                self.rebuild()
            elif self.rebuild_at is None or self.w.t > self.rebuild_at + 5:
                self.rebuild_at = self.w.t + d
                self.w.at(d, self.delayed_rebuild)
        self.kick()

    def delayed_rebuild(self):
        if not self.guard(self.delayed_rebuild):
            return
        self.rebuild_at = None
        self.need_rebuild = False
        if not self.open_alarm():
            self.rebuild()

    def rebuild(self):
        tree = self.head_tree()
        prev = None
        dead = set()           # functions that one of my abandoned changes was going to create (HANDOFF task 5)
        tombs = []             # tombstones of this rebuild, sent as one bundle
        for cid in list(self.order):
            old = self.pending[cid]
            if old['intent'][0] == 'broken' and self.w.rng.random() < 0.6:
                _, u, b = old['intent']
                old['intent'] = ('modify', u, tuple(tree.get(u, ((), ''))[0]), b)
            if self.w.t - self.created_at.get(cid, self.w.t) > self.PARK_AFTER:
                self.w.parked.add(cid)
                dead |= created_units(old['edits'])
                self.abandon(cid, 'parked: too old, owner asked', tombs)
                continue
            if dead & intent_units(old['intent']):
                # It was written against a function of mine that never landed. If the name now exists, it is somebody
                # else's function: rebuilding would silently bind to it. Abandon instead; the owner may write it again.
                dead |= created_units(old['edits'])
                self.abandon(cid, 'depends on a function whose creating change was abandoned', tombs)
                continue
            edits = build_edits(old['intent'], tree)
            if edits is None:
                dead |= created_units(old['edits'])
                self.abandon(cid, 'target gone', tombs)
                continue
            ver = old
            if edits != old['edits'] or old['after'] != prev:
                ver = self.new_version(cid, old['v'] + 1, edits, prev, old['intent'])
                self.submit(ver)
            tree = apply_patch(tree, edits) or tree
            prev = cid
        self.send_tombs(tombs)

    # ---- election: the sequencer role is a lease on a git side ref (refs/clan/lease), taken by compare-and-swap
    def lease_age(self):
        r = self.ref
        return r['age'] + (self.w.t - r['seen_at']) if r else 1e9

    def on_hb(self, src, msg):
        """Heartbeats are only a fast hint; authority comes from the lease ref in git."""
        term = msg.get('term')
        if not self.from_member(src, msg.get('sig'), 'hb', src, term):
            return
        if self.ref and term == self.ref['term'] and src == self.ref['leader']:
            self.last_hb = self.w.t
        elif self.ref is None or (isinstance(term, int) and term > self.ref['term']):
            self.fetch()

    def on_ref(self, ref, log, suspicions):
        """Called on every fetch with the lease ref, its log and the suspicion notes for the current term."""
        if ref is None:
            return
        old = self.ref
        self.ref = dict(ref, seen_at=self.w.t, age=ref.get('age', 0.0))
        if old is None or old['term'] != ref['term']:
            self.leader_since = self.w.t
            self.legit_check(log)
        self.term, self.leader = ref['term'], ref['leader']
        self.ref_suspicions = suspicions
        if self.role == 'S' and ref['leader'] != self.id:
            self.w.log(f"{self.id} steps down (lease now held by {ref['leader']} term {ref['term']})")
            self.role, self.busy = 'W', None

    def legit_check(self, log):
        """A takeover is legitimate only if the previous lease had expired, or a majority suspected it."""
        if len(log) < 2:
            return
        prev, cur = log[-2], log[-1]
        expired = cur['at'] - prev['renewed'] > self.w.lease
        proof = len({p['member'] for p in cur.get('proof', []) if self.valid_suspicion(p, prev['term'])}) >= self.w.majority
        if not (expired or proof) and cur['leader'] not in self.distrusted:
            self.distrusted.add(cur['leader'])
            self.w.log(f"{self.id} ALARM: {cur['leader']} took the lease (term {cur['term']}) while {prev['leader']}'s was live")
            self.post_suspicion(cur['term'], 'illegitimate takeover')

    def valid_suspicion(self, p, term):
        return (isinstance(p, dict) and p.get('term') == term and p.get('member') in self.w.ids
                and p.get('sig') == self.w.sign(p['member'], H('suspect', term)))

    def post_suspicion(self, term, why):
        if (term, 'posted') in self.suspect:
            return
        self.suspect.add((term, 'posted'))
        self.w.stats['suspicions'] += 1
        self.w.log(f"{self.id} posts suspicion of term {term}: {why}")
        self.w.send(self.id, 'REMOTE', {'k': 'SUSPECT', 'note': {'term': term, 'member': self.id,
                                                                 'sig': self.w.sign(self.id, H('suspect', term))}})

    def check_progress(self):
        if not self.ref or self.ref['leader'] == self.id or not self.order or self.open_alarm():
            return
        if self.ref['leader'] in self.distrusted:
            return self.post_suspicion(self.ref['term'], 'distrusted sequencer')
        cid = self.order[0]
        ver = self.pending[cid]
        t = apply_patch(self.head_tree(), ver['edits'])
        if t is None or not check(t):
            return
        if ver['after'] and ver['after'] not in self.audit.landed and ver['after'] not in self.tombs:
            return
        waited = self.w.t - max(self.created_at.get(cid, 0), self.leader_since)
        if waited > self.SUSPECT_AFTER:
            self.post_suspicion(self.ref['term'], f'ready change waited {waited:.0f}s')

    def tick_election(self):
        if self.alive and not self.frozen:
            if self.role == 'S':
                self.renew()
                self.w.broadcast(self.id, {'k': 'HB', 'term': self.term, 'sig': self.msig('hb', self.id, self.term)})
                if self.w.t - self.lease_ok > self.w.lease * 2:            # fencing: lease surely lapsed (main CAS keeps safety meanwhile)
                    self.step_down('lease not renewed in time', 'stepdown_git')
                elif self.busy and self.w.t - self.busy[3] > max(self.STEP_DEADLINE, 6 * self.rtt):
                    self.w.log(f"{self.id} sequencer step timed out, restarting from fetch")
                    self.busy = None
                    self.kick()
                else:
                    self.kick()
            else:
                self.check_progress()
                if self.ref and self.ref['leader'] == self.id and not self.taking:
                    self.renew()                               # fenced earlier: try to resume my own lease
                else:
                    self.maybe_take_lease()
        self.w.at(0.5 if self.role == 'S' else 1.0, self.tick_election)

    def maybe_take_lease(self):
        r = self.ref
        if r is None or self.w.t < self.no_candidacy_until or self.taking:
            return
        lr = self.w.ids.index(r['leader']) if r['leader'] in self.w.ids else -1
        d = (self.rank - lr) % self.w.n or self.w.n
        sus = [p for p in self.ref_suspicions if self.valid_suspicion(p, r['term'])]
        deposable = len({p['member'] for p in sus}) >= self.w.majority and r['leader'] != self.id
        hb_silent = (self.w.t - self.last_hb) * self.skew > self.w.lease
        if hb_silent and self.w.t - r['seen_at'] > self.w.lease / 2 and not deposable:
            return self.fresh_look()                            # heartbeats stopped: look at git now
        if self.lease_age() * self.skew > self.w.lease * (1 + 0.5 * (d - 1)) or deposable:
            if self.w.t - r['seen_at'] > 0.5:                  # decide only on a fresh view of the ref
                return self.fresh_look()
            self.taking = True
            self.w.log(f"{self.id} tries to take the lease, term {r['term'] + 1}" + (' (deposing)' if deposable else ''))
            msg = {'k': 'LEASE', 'expect': r['term'], 'expect_renewed': r['renewed'], 'term': r['term'] + 1, 'leader': self.id,
                   'sig': self.msig('lease', self.id, r['term'] + 1), 'proof': sus if deposable else []}
            self.rpc(msg, self.on_take, lambda: setattr(self, 'taking', False))

    def fresh_look(self):
        self.taking = True
        def got(m):
            self.taking = False
            self.on_fetched(m)
            if self.role != 'S' and self.alive:
                self.maybe_take_lease()                         # decide now, on this fresh view
        self.rpc({'k': 'FETCH'}, got, lambda: setattr(self, 'taking', False))

    def on_take(self, msg):
        self.taking = False
        self.on_ref(msg['ref'], msg['log'], msg.get('sus', []))
        if msg['ok'] and msg['ref']['leader'] == self.id:
            self.become_leader(msg['ref']['term'], [])

    def renew(self):
        msg = {'k': 'LEASE', 'expect': self.term, 'term': self.term, 'leader': self.id,
               'sig': self.msig('lease', self.id, self.term), 'proof': []}
        sent = self.w.t
        def done(m):
            if m['ok']:
                self.lease_ok = max(self.lease_ok, sent)
                if self.role != 'S' and m['ref']['leader'] == self.id and self.alive:
                    self.w.log(f"{self.id} resumes as sequencer, term {self.term}")
                    self.role, self.busy, self.rejected = 'S', None, {}
                    self.kick()
            else:
                self.on_ref(m['ref'], m['log'], m.get('sus', []))
        self.rpc(msg, done, lambda: None)

    def step_down(self, why, stat):
        self.w.log(f"{self.id} steps down: {why}")
        self.w.stats[stat] += 1
        self.role, self.busy = 'W', None
        self.no_candidacy_until = self.w.t + self.w.lease

    def become_leader(self, term, cert, initial=False):
        self.term, self.role, self.leader = term, 'S', self.id
        self.busy = None
        self.rejected = {}
        self.git_fail = 0
        self.lease_ok = self.w.t
        self.leader_since = self.w.t
        if not initial:
            self.w.stats['elections'] += 1
            self.w.log(f"{self.id} becomes sequencer, term {term}")
            self.w.broadcast(self.id, {'k': 'HB', 'term': term, 'sig': self.msig('hb', self.id, term)})
        self.fetch()
        self.kick()

    # ---- sequencer
    def kick(self):
        if self.role == 'S' and self.busy is None and self.alive and not self.frozen:
            self.w.at(0.001, self.seq_next)

    def ready_versions(self):
        latest = {}
        for (cid, v), ver in self.pool.items():
            if cid in self.audit.landed or cid in self.tombs:
                continue
            if cid not in latest or v > latest[cid]['v']:
                latest[cid] = ver
        out = []
        for cid, ver in latest.items():
            if self.rejected.get((cid, ver['v'])) == self.main[-1]['id']:
                continue
            a = ver['after']
            if a is None or a in self.audit.landed or a in self.tombs:
                out.append(ver)
        # fairness: first-seen by THIS sequencer (not author-chosen), then round-robin across authors
        out.sort(key=lambda x: (self.first_seen.get(x['cid'], self.w.t), x['cid']))
        by = {}
        for v in out:
            by.setdefault(v['author'], []).append(v)
        rr = []
        while any(by.values()):
            for a in sorted(by, key=lambda a: self.first_seen.get(by[a][0]['cid'], 0) if by[a] else 1e18):
                if by[a]:
                    rr.append(by[a].pop(0))
        return rr

    def hook(self, step):
        fn = self.w.hooks.pop((self.id, step), None) or self.w.hooks.pop(('S', step), None)
        if fn:
            fn(self)
        return self.alive and self.role == 'S' and not self.frozen

    BATCH = 8
    HOLD = 4.0                   # seconds an older rejected change keeps its function reserved

    def git_failed(self, token):
        if self.busy != token:
            return
        self.git_fail += 1
        self.busy = None
        self.w.at(0.5, self.seq_next)

    def seq_next(self):
        if not (self.alive and not self.frozen and self.role == 'S' and self.busy is None):
            return
        if self.try_repair():
            return
        if not self.ready_versions():
            return
        token = (self.term, 'batch', 0, self.w.t)
        self.busy = token
        self.seq_fetch(token)

    def seq_fetch(self, token):
        self.rpc({'k': 'FETCH'}, lambda m: self.seq_apply(token, m), lambda: self.git_failed(token))

    def sign_commit(self, parent, tree, tr):
        tr['seq'] = self.id
        tr['seq_sig'] = self.w.sign(self.id, H(parent, tree, {k: v for k, v in tr.items() if k != 'seq_sig'}))
        return {'id': H(parent, tree, tr), 'parent': parent, 'tree': tree, 'tr': tr}

    def seq_apply(self, token, msg):
        if self.busy != token or not self.alive:
            return
        self.git_fail = 0
        self.on_fetched(msg)
        if not self.hook('after_fetch'):
            return
        if self.open_alarm():
            self.busy = None
            return self.kick()                         # repair first
        head = self.main[-1]
        tree, parent, commits = head['tree'], head['id'], []
        landed_now = set(self.audit.landed)
        for ver in self.ready_versions():
            if len(commits) >= self.BATCH:
                break
            if ver['cid'] in landed_now:
                continue
            a = ver['after']
            if a and a not in landed_now and a not in self.tombs:
                continue
            units = {e[0] for e in ver['edits']}
            hold = [u for u in units if u in self.held and self.held[u][0] != ver['cid']
                    and self.held[u][2] > self.w.t and self.held[u][1] <= self.first_seen.get(ver['cid'], self.w.t)]
            if hold:
                continue                     # an older change on this function is being rebuilt: let it go first
            nt = apply_patch(tree, ver['edits'])
            reason = None
            if nt is None:
                reason = 'conflict'; self.w.stats['conflicts'] += 1
            elif not check(nt):
                reason = 'check'; self.w.stats['check_fail'] += 1
            if reason:
                self.w.stats['rejects'] += 1
                self.rejected[(ver['cid'], ver['v'])] = head['id']
                fs = self.first_seen.get(ver['cid'], self.w.t)
                for u in {e[0] for e in ver['edits']}:
                    h = self.held.get(u)
                    fresh = h is None or h[2] < self.w.t or h[1] > fs
                    newer = h is not None and h[0] == ver['cid'] and ver['v'] > h[3]   # author is actively rebuilding
                    if (fresh or newer) and (ver['cid'], ver['v']) not in self.hold_given:
                        self.held[u] = (ver['cid'], fs, self.w.t + self.HOLD, ver['v'])
                self.hold_given.add((ver['cid'], ver['v']))           # one reservation per version, ever
                self.w.broadcast(self.id, {'k': 'REJECT', 'cid': ver['cid'], 'v': ver['v'], 'reason': reason})
                if ver['author'] == self.id:
                    self.need_rebuild = True
                continue
            tr = {'change': ver['cid'], 'v': ver['v'], 'author': ver['author'], 'edits': ver['edits'],
                  'after': ver['after'], 'sig': ver['sig'], 'term': self.term}
            if a and a not in landed_now:
                tr['after_tomb'] = self.tombs[a]
            evil = False
            if self.malicious_next:
                self.malicious_next = False
                victim = sorted(nt)[0]
                nt = dict(nt); nt[victim] = ((), 'EVIL')
                self.w.log(f"{self.id} (malicious) tampers with {victim} in commit for {ver['cid']}")
                evil = True
            for u in units:
                if self.held.get(u, (None,))[0] == ver['cid']:
                    self.held.pop(u)
            c = self.sign_commit(parent, nt, tr)
            if evil:
                self.w.tampered.add(c['id'])
            commits.append(c)
            tree, parent = nt, c['id']
            landed_now.add(ver['cid'])
        if not self.hook('after_apply'):
            return
        if not commits:
            self.busy = None
            if self.need_rebuild:
                self.fetch()
            return self.w.at(0.2, self.seq_next)
        self.seq_push(commits, head['id'], token)

    def seq_push(self, commits, expect, token):
        if not self.hook('before_push'):
            return
        self.w.stats['pushes'] += 1
        self.rpc({'k': 'PUSH', 'expect': expect, 'commits': commits},
                 lambda m: self.seq_pushed(token, m),
                 lambda: self.seq_fetch(token) if self.busy == token else None)
        self.hook('after_push_sent')

    def seq_pushed(self, token, msg):
        if self.busy != token or not self.alive:
            return
        self.git_fail = 0
        if not msg['ok']:
            return self.seq_fetch(token)
        if not self.hook('after_push_ok'):
            return
        self.busy = None
        self.w.broadcast(self.id, {'k': 'HEAD'})
        self.fetch()
        self.kick()

    def try_repair(self):
        human = self.w.alarms.get('HUMAN', set())
        todo = [b for b in self.audit.bad if b not in self.audit.fixed and b not in human]
        if not todo:
            return False
        bad = next(c for c in self.main if c['id'] == todo[0])
        fix = repair_edits(self.main, bad, self.audit)
        head = self.main[-1]
        tree = apply_patch(head['tree'], fix)
        if tree is not None and not check(tree):
            tree = None
        if tree is None:
            self.w.log(f"{self.id} cannot auto-repair {bad['id']}: changed since or build fails; needs a human")
            self.w.alarms.setdefault('HUMAN', set()).add(bad['id'])
            return False
        c = self.sign_commit(head['id'], tree, {'repair': bad['id'], 'fix': fix, 'term': self.term})
        token = (self.term, 'repair', bad['id'], self.w.t)
        self.busy = token
        self.w.log(f"{self.id} pushes forward-fix for invalid commit {bad['id']}")
        self.rpc({'k': 'PUSH', 'expect': head['id'], 'commits': [c]},
                 lambda m: self.repair_done(token), lambda: self.repair_done(token))
        return True

    def repair_done(self, token):
        if self.busy == token:
            self.busy = None
            self.fetch()
            self.w.at(0.3, self.seq_next)
