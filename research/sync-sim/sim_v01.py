"""CLAN Code Sync Protocol v0.1 - discrete-event simulator.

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

def repair_edits(main, bad):
    """Edits that restore units a tampered commit changed beyond its signed patch, on today's head."""
    parent = next(p for p in main if p['id'] == bad['parent'])
    good = apply_patch(parent['tree'], bad['tr']['edits'])
    head = main[-1]['tree']
    fix = []
    for u in sorted(set(good) | set(bad['tree'])):
        if good.get(u) != bad['tree'].get(u):
            fix.append((u, bad['tree'].get(u), good.get(u)))
    return fix

def commit_valid(w, main, c):
    tr = c['tr']
    parent = next(p for p in main if p['id'] == c['parent'])
    if tr.get('repair'):
        bad = next(p for p in main if p['id'] == tr['repair'])
        return tr['fix'] == repair_edits(main[:main.index(c)], bad) and c['tree'] == apply_patch(parent['tree'], tr['fix'])
    a = tr['author']
    sig_ok = a in w.ids and tr['sig'] == w.sign(a, H(tr['change'], tr['v'], tr['edits'], tr['after']))
    return sig_ok and c['tree'] == apply_patch(parent['tree'], tr['edits'])

def initial_tree(rng):
    t = {}
    for i in range(20):
        name = f"{'abcde'[i % 5]}.f{i}"
        prev = list(t)
        calls = tuple(sorted(rng.sample(prev, min(len(prev), rng.randint(0, 2))))) if prev else ()
        t[name] = (calls, 'b0')
    return t

# ---------------------------------------------------------------- world
class World:
    def __init__(self, seed, n=5, lease=3.0, log=False):
        self.rng = random.Random(seed)
        self.t = 0.0
        self.q = []
        self.seq = itertools.count()
        self.n = n
        self.lease = lease
        self.log_on = log
        self.logs = []
        self.ids = [f"M{i+1}" for i in range(n)]
        self.secrets = {m: H('secret', m, seed) for m in self.ids}
        # network
        self.drop = 0.01
        self.dup = 0.01
        self.partition = None          # list of sets; None = fully connected
        self.isolated = set()          # machines cut off from everything
        self.remote_up = True
        self.ambiguous = 0.0           # prob a push reply is lost after being applied
        # remote git
        tree0 = initial_tree(self.rng)
        root = {'id': 'root', 'parent': None, 'tree': tree0, 'tr': {}}
        self.main = [root]
        # ground truth for invariants
        self.created = {m: [] for m in self.ids}   # change ids created per author (after last wipe)
        self.tampered = set()
        self.abandoned_truth = set()
        self.parked = set()
        self.alarms = {}                            # machine -> set(commit ids)
        self.stats = dict(rejects=0, conflicts=0, check_fail=0, cas_fail=0, ambiguous=0,
                          elections=0, pushes=0, landed=0, split_brain_time=0.0, msgs=0)
        self.land_latency = []
        self.submit_time = {}
        self.hooks = {}                              # sequencer step hooks (chaos)
        self.machines = {m: Machine(self, m, i) for i, m in enumerate(self.ids)}
        self.machines['M1'].become_leader(1, initial=True)
        self.generating = True

    # ---- scheduling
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

    # ---- network
    def reachable(self, a, b):
        if a in self.isolated or b in self.isolated:
            return False
        if 'REMOTE' in (a, b):
            return True
        if self.partition is None:
            return True
        for g in self.partition:
            if a in g and b in g:
                return True
        return False

    def latency(self):
        return self.rng.uniform(0.03, 0.15)   # one way, Dublin-Mumbai-ish

    def send(self, src, dst, msg):
        self.stats['msgs'] += 1
        if not self.reachable(src, dst) or self.rng.random() < self.drop:
            return
        copies = 2 if self.rng.random() < self.dup else 1
        for _ in range(copies):
            self.at(self.latency(), self.deliver, src, dst, msg)

    def deliver(self, src, dst, msg):
        if not self.reachable(src, dst):
            return
        if dst == 'REMOTE':
            self.remote_handle(src, msg)
        else:
            self.machines[dst].receive(src, msg)

    def broadcast(self, src, msg):
        for m in self.ids:
            if m != src:
                self.send(src, m, msg)

    # ---- remote git (fast-forward only)
    def remote_handle(self, src, msg):
        if not self.remote_up:
            return
        kind = msg['k']
        if kind == 'FETCH':
            self.send('REMOTE', src, {'k': 'FETCHED', 'rpc': msg['rpc'], 'main': list(self.main)})
        elif kind == 'PUSH':
            commits = msg['commits'] if 'commits' in msg else [msg['commit']]
            ok = self.main[-1]['id'] == msg['expect']
            if ok:
                for c in commits:
                    assert c['parent'] == self.main[-1]['id']
                    self.main.append(c)
                    self.stats['landed'] += 1
                    ch = c['tr'].get('change')
                    if ch in self.submit_time:
                        self.land_latency.append(self.t - self.submit_time[ch])
            else:
                self.stats['cas_fail'] += 1
            if ok and self.rng.random() < self.ambiguous:
                self.stats['ambiguous'] += 1
                return            # applied, reply lost
            self.send('REMOTE', src, {'k': 'PUSHED', 'rpc': msg['rpc'], 'ok': ok})

    def sign(self, author, payload):
        return H('sig', self.secrets.get(author, 'nokey'), payload)


# ---------------------------------------------------------------- machine
class Machine:
    def __init__(self, w, mid, rank):
        self.w, self.id, self.rank = w, mid, rank
        self.alive, self.frozen = True, False
        self.frozen_until = 0.0
        self.skew = 1.0
        self.wipe_disk()
        self.reset_volatile()
        self.malicious_next = False
        self.profile = None
        self.working = False
        self.claims = {}
        self.rebuild_at = None
        w.at(0.5 + rank * 0.1, self.tick_election)
        w.at(1.0 + rank * 0.2, self.tick_poll)
        w.at(2.0 + rank * 0.3, self.tick_resend)
        w.at(w.rng.expovariate(0.5), self.tick_generate)

    # ---- state
    def wipe_disk(self):
        self.pool = {}            # (cid, v) -> version
        self.abandoned = set()
        self.pending = {}         # own cid -> latest version
        self.order = []           # own cids in creation order (pending only)
        self.term = 1
        self.main = [self.w.main[0]] if hasattr(self.w, 'main') else []
        self.landed = set()
        self.distrusted = set()
        self.counter = 0

    def reset_volatile(self):
        self.role = 'W'
        self.leader = 'M1'
        self.last_hb = self.w.t
        self.busy = None
        self.rejected = {}
        self.rpcs = {}
        self.need_rebuild = False
        self.rebuild_at = None          # timers never survive a restart
        self.working = False

    def head_tree(self):
        return self.main[-1]['tree']

    def local_view(self):
        t = self.head_tree()
        for cid in self.order:
            nt = apply_patch(t, self.pending[cid]['edits'])
            if nt is not None:
                t = nt
        return t

    # ---- event guard: dead/frozen machines
    def guard(self, fn, *a):
        if not self.alive:
            return False
        if self.frozen:
            self.w.at(self.frozen_until - self.w.t + 0.001, fn, *a)
            return False
        return True

    # ---- messaging
    def receive(self, src, msg):
        if not self.guard(self.receive, src, msg):
            return
        k = msg['k']
        if k == 'SUBMIT':
            v = msg['ver']
            if self.valid_sig(v):
                self.pool[(v['cid'], v['v'])] = v
                if self.role == 'S' and self.rejected.get((v['cid'], v['v'])) == self.main[-1]['id']:
                    self.w.send(self.id, v['author'], {'k': 'REJECT', 'cid': v['cid'], 'v': v['v']})
                self.kick()
        elif k == 'CLAIM':
            for u in msg['units']:
                self.claims[u] = (src, msg['until'])
        elif k == 'ABANDON':
            self.abandoned.add(msg['cid'])
            self.kick()
        elif k == 'HB':
            self.on_hb(src, msg['term'])
        elif k == 'REJECT':
            if msg['cid'] in self.pending and self.pending[msg['cid']]['v'] == msg['v']:
                self.need_rebuild = True
                self.fetch()
        elif k == 'HEAD':
            self.fetch()
        elif k in ('FETCHED', 'PUSHED'):
            cb = self.rpcs.pop(msg['rpc'], None)
            if cb:
                cb(msg)

    def rpc(self, msg, cb, timeout, on_timeout):
        rid = H(self.id, self.w.t, next(self.w.seq))
        msg['rpc'] = rid
        self.rpcs[rid] = cb
        self.w.send(self.id, 'REMOTE', msg)
        def expire():
            if not self.alive or rid not in self.rpcs:
                return
            if self.frozen:
                return self.w.at(self.frozen_until - self.w.t + 0.001, expire)
            self.rpcs.pop(rid)
            on_timeout()
        self.w.at(timeout, expire)

    def valid_sig(self, v):
        return v['author'] in self.w.ids and v['sig'] == self.w.sign(v['author'], H(v['cid'], v['v'], v['edits'], v['after']))

    # ---- worker side
    def tick_generate(self):
        p = self.profile
        if self.alive and not self.frozen and self.w.generating:
            if p is None:
                self.make_change()
            elif not self.working:
                self.start_work()
        if self.w.generating:
            self.w.at(self.w.rng.expovariate(p['rate'] if p else 0.5), self.tick_generate)

    # ---- heterogeneous agents
    def pick_units(self, view, k):
        rng, p = self.w.rng, self.profile
        claimed = {u for u, (by, until) in self.claims.items() if by != self.id and until > self.w.t}
        cands = sorted(view)
        if p.get('honor_claims', True):
            free = [u for u in cands if u not in claimed]
            cands = free or cands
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

    def finish_work(self, intent, view):
        if not self.guard(self.finish_work, intent, view):
            self.working = False
            return
        self.working = False
        if self.w.generating:
            self.make_change(intent, base_view=view)     # built on the view it STARTED from (may be stale)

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
        cid = f"{self.id}-c{self.counter}-{H(self.w.t, self.id)[:4]}"
        after = self.order[-1] if self.order else None
        ver = self.new_version(cid, 1, edits, after, intent)
        self.order.append(cid)
        self.w.created[self.id].append(cid)
        self.w.submit_time[cid] = self.w.t
        self.submit(ver)
        return cid

    def new_version(self, cid, v, edits, after, intent):
        ts = self.pending[cid]['ts'] if cid in self.pending else self.w.t
        ver = {'cid': cid, 'v': v, 'author': self.id, 'edits': edits, 'after': after, 'intent': intent, 'ts': ts}
        ver['sig'] = self.w.sign(self.id, H(cid, v, edits, after))
        self.pending[cid] = ver
        return ver

    def submit(self, ver):
        self.pool[(ver['cid'], ver['v'])] = ver
        self.w.broadcast(self.id, {'k': 'SUBMIT', 'ver': ver})
        self.kick()

    def tick_resend(self):
        if self.alive and not self.frozen:
            for cid in self.order:
                self.w.broadcast(self.id, {'k': 'SUBMIT', 'ver': self.pending[cid]})
            # anti-entropy: push unlanded pool to believed leader
            if self.leader and self.leader != self.id:
                for (cid, v), ver in list(self.pool.items()):
                    if cid not in self.landed and cid not in self.abandoned:
                        self.w.send(self.id, self.leader, {'k': 'SUBMIT', 'ver': ver})
                for cid in self.abandoned:
                    self.w.send(self.id, self.leader, {'k': 'ABANDON', 'cid': cid})
        self.w.at(5.0, self.tick_resend)

    def tick_poll(self):
        if self.alive and not self.frozen:
            self.fetch()
        self.w.at(3.0, self.tick_poll)

    def fetch(self):
        self.rpc({'k': 'FETCH'}, self.on_fetched, 2.0, lambda: None)

    def on_fetched(self, msg):
        main = msg['main']
        if len(main) < len(self.main):
            return                          # stale reply
        known = {c['id'] for c in self.main}
        for c in main:
            if c['id'] not in known:
                self.verify(c, main)
        self.main = main
        self.landed = {c['tr'].get('change') for c in main if c['tr'].get('change')}
        changed = False
        for cid in list(self.order):
            if cid in self.landed:
                self.order.remove(cid)
                self.pending.pop(cid)
                changed = True
        if not self.need_rebuild and self.order:
            first = self.pending[self.order[0]]       # authors self-check; REJECT is only a hint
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
        self.rebuild()

    def verify(self, c, main):
        if not commit_valid(self.w, main, c):
            self.w.alarms.setdefault(self.id, set()).add(c['id'])
            self.distrusted.add(c['tr'].get('seq'))
            self.w.log(f"{self.id} ALARM: commit {c['id']} by sequencer {c['tr'].get('seq')} does not match its signed patch")

    def rebuild(self):
        tree = self.head_tree()
        prev = None
        for cid in list(self.order):
            old = self.pending[cid]
            if old['intent'][0] == 'broken' and self.w.rng.random() < 0.6:
                _, u, b = old['intent']                                 # the agent notices and fixes its mistake
                old['intent'] = ('modify', u, tuple(c for c in tree.get(u, ((), ''))[0]), b)
            if old['v'] >= 6:
                self.order.remove(cid); self.pending.pop(cid)
                self.abandoned.add(cid); self.w.abandoned_truth.add(cid); self.w.parked.add(cid)
                self.w.broadcast(self.id, {'k': 'ABANDON', 'cid': cid})
                self.w.log(f"{self.id} parks {cid} after 6 versions and asks its owner")
                continue
            edits = build_edits(old['intent'], tree)
            if edits is None:
                self.order.remove(cid)
                self.pending.pop(cid)
                self.abandoned.add(cid)
                self.w.broadcast(self.id, {'k': 'ABANDON', 'cid': cid})
                self.w.log(f"{self.id} abandons {cid} (target gone)")
                self.w.abandoned_truth.add(cid)
                continue
            ver = old
            if edits != old['edits'] or old['after'] != prev:
                ver = self.new_version(cid, old['v'] + 1, edits, prev, old['intent'])
                self.submit(ver)
            tree = apply_patch(tree, edits) or tree
            prev = cid

    # ---- election
    def on_hb(self, src, term):
        if src in self.distrusted:
            if term >= self.term:          # outbid it: honest machines move past its term
                self.term = term + 1
                if self.role == 'S':
                    self.w.broadcast(self.id, {'k': 'HB', 'term': self.term})
            return
        if term < self.term:
            return
        idx = self.w.ids.index
        if term == self.term and self.leader and self.leader != src and idx(src) > idx(self.leader):
            return                                   # keep the better-ranked leader of this term
        if self.role == 'S' and src != self.id:
            self.w.log(f"{self.id} steps down (saw {src} term {term})")
            self.role, self.busy = 'W', None
        self.term, self.leader, self.last_hb = term, src, self.w.t

    def tick_election(self):
        if self.alive and not self.frozen:
            if self.role == 'S':
                self.w.broadcast(self.id, {'k': 'HB', 'term': self.term})
                if self.busy and self.w.t - self.busy[3] > 10.0:   # every step has a deadline
                    self.w.log(f"{self.id} sequencer step timed out, restarting from fetch")
                    self.busy = None
                self.kick()
            else:
                lr = self.w.ids.index(self.leader) if self.leader in self.w.ids else -1
                d = (self.rank - lr) % self.w.n or self.w.n
                if (self.w.t - self.last_hb) * self.skew > self.w.lease * d:
                    self.become_leader(self.term + 1)
        self.w.at(1.0 if self.role == 'S' else 0.5, self.tick_election)

    def become_leader(self, term, initial=False):
        self.term, self.role, self.leader, self.last_hb = term, 'S', self.id, self.w.t
        self.busy = None
        self.rejected = {}
        if not initial:
            self.w.stats['elections'] += 1
            self.w.log(f"{self.id} becomes sequencer, term {term}")
            self.w.broadcast(self.id, {'k': 'HB', 'term': term})
        self.kick()

    # ---- sequencer side
    def kick(self):
        if self.role == 'S' and self.busy is None and self.alive and not self.frozen:
            self.w.at(0.001, self.seq_next)

    def ready_versions(self):
        latest = {}
        for (cid, v), ver in self.pool.items():
            if cid in self.landed or cid in self.abandoned:
                continue
            if cid not in latest or v > latest[cid]['v']:
                latest[cid] = ver
        out = []
        for cid, ver in latest.items():
            if self.rejected.get((cid, ver['v'])) == self.main[-1]['id']:
                continue
            a = ver['after']
            if a is None or a in self.landed or a in self.abandoned:
                out.append(ver)
        return sorted(out, key=lambda x: (x.get('ts', 0), x['cid']))

    def hook(self, step):
        fn = self.w.hooks.pop((self.id, step), None) or self.w.hooks.pop(('S', step), None)
        if fn:
            fn(self)
        return self.alive and self.role == 'S' and not self.frozen

    BATCH = 8

    def seq_next(self):
        if not (self.alive and not self.frozen and self.role == 'S' and self.busy is None):
            return
        if self.try_repair():
            return
        vers = self.ready_versions()
        if not vers:
            return
        token = (self.term, 'batch', len(vers), self.w.t)
        self.busy = token
        self.seq_fetch(token)

    def seq_fetch(self, token):
        self.rpc({'k': 'FETCH'}, lambda m: self.seq_apply(token, m), 2.0, lambda: self.seq_retry(token))

    def seq_retry(self, token):
        if self.busy == token:
            self.busy = None
            self.w.at(0.5, self.seq_next)

    def seq_apply(self, token, msg):
        if self.busy != token or not self.alive:
            return
        self.on_fetched(msg)
        if not self.hook('after_fetch'):
            return
        head = self.main[-1]
        tree, parent, commits, taken = head['tree'], head['id'], [], set()
        landed_now = set(self.landed)
        for ver in self.ready_versions():
            if len(commits) >= self.BATCH:
                break
            if ver['cid'] in landed_now:
                continue
            a = ver['after']
            if a and a not in landed_now and a not in self.abandoned:
                continue                       # predecessor not in this batch yet
            nt = apply_patch(tree, ver['edits'])
            reason = None
            if nt is None:
                reason = 'conflict'; self.w.stats['conflicts'] += 1
            elif not check(nt):
                reason = 'check'; self.w.stats['check_fail'] += 1
            if reason:
                self.w.stats['rejects'] += 1
                self.rejected[(ver['cid'], ver['v'])] = head['id']
                self.w.broadcast(self.id, {'k': 'REJECT', 'cid': ver['cid'], 'v': ver['v'], 'reason': reason})
                if ver['author'] == self.id:
                    self.need_rebuild = True
                continue
            tr = {'change': ver['cid'], 'v': ver['v'], 'author': ver['author'], 'edits': ver['edits'],
                  'after': ver['after'], 'sig': ver['sig'], 'term': self.term, 'seq': self.id}
            if self.malicious_next:
                self.malicious_next = False
                victim = sorted(nt)[0]
                nt = dict(nt); nt[victim] = ((), 'EVIL')
                self.w.log(f"{self.id} (malicious) tampers with {victim} in commit for {ver['cid']}")
                evil = True
            else:
                evil = False
            c = {'id': H(parent, nt, tr), 'parent': parent, 'tree': nt, 'tr': tr}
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
                 lambda m: self.seq_pushed(token, m), 2.0,
                 lambda: self.seq_fetch(token) if self.busy == token else None)
        self.hook('after_push_sent')

    def seq_pushed(self, token, msg):
        if self.busy != token or not self.alive:
            return
        if not msg['ok']:
            return self.seq_fetch(token)          # main moved: refetch, rebuild batch
        if not self.hook('after_push_ok'):
            return
        self.busy = None
        self.w.broadcast(self.id, {'k': 'HEAD'})
        self.fetch()
        self.kick()

    def try_repair(self):
        """Honest sequencer: forward-fix any commit this machine flagged, never rewriting history."""
        mine = self.w.alarms.get(self.id, set())
        repaired = {c['tr'].get('repair') for c in self.main}
        human = self.w.alarms.get('HUMAN', set())
        todo = [c for c in self.main if c['id'] in mine and c['id'] not in repaired and c['id'] not in human]
        if not todo:
            return False
        bad = todo[0]
        fix = repair_edits(self.main, bad)
        head = self.main[-1]
        tree = apply_patch(head['tree'], fix)
        if tree is not None and not check(tree):
            tree = None                       # a forward-fix must pass the build check too
        if tree is None:
            self.w.log(f"{self.id} cannot auto-repair {bad['id']}: unit changed since; needs a human")
            self.w.alarms.setdefault('HUMAN', set()).add(bad['id'])
            return False
        tr = {'repair': bad['id'], 'fix': fix, 'term': self.term, 'seq': self.id}
        commit = {'id': H(head['id'], tree, tr), 'parent': head['id'], 'tree': tree, 'tr': tr}
        token = (self.term, 'repair', bad['id'], self.w.t)
        self.busy = token
        self.w.log(f"{self.id} pushes forward-fix for tampered commit {bad['id']}")
        ver = {'cid': None, 'v': 0}
        self.rpc({'k': 'PUSH', 'expect': head['id'], 'commit': commit},
                 lambda m: self.repair_done(token, m), 2.0, lambda: self.repair_done(token, {'ok': False}))
        return True

    def repair_done(self, token, msg):
        if self.busy == token:
            self.busy = None
            self.fetch()
            self.w.at(0.3, self.seq_next)
