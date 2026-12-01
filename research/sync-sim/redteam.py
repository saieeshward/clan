"""Red-team attack scenarios for CLAN Code Sync v0.1.

Does NOT modify sim.py / chaos.py / scenarios.py. New fault primitives are added here:
  * directed (one-way) link cuts and per-link extra latency (patched World instance methods)
  * Byzantine member actions (direct pushes to git, forged/unauthenticated control messages)
  * extra invariants the stock checker cannot see (change-id binding, framing, starvation)

Run:  PYTHONHASHSEED=0 python3 redteam.py            # all attacks, seeds 1..6
      PYTHONHASHSEED=0 python3 redteam.py NAME SEED  # one attack, verbose problems + log in logs/rt_NAME_SEED.log
"""
import sys, os, json, types, random, traceback, importlib
if os.environ.get('RT_SIM'):                  # e.g. RT_SIM=sim_before_profiles to test the older snapshot
    sys.modules['sim'] = importlib.import_module(os.environ['RT_SIM'])
import sim
from sim import World, Machine, H, apply_patch, check, build_edits
from chaos import Chaos, invariants

END, QUIET = 150.0, 150.0
SEEDS = [1, 2, 3, 4, 5, 6, 7, 8]

# ---------------------------------------------------------------- instrumentation (no behaviour change)
_orig_new_version = Machine.new_version
def _tracked_new_version(self, cid, v, edits, after, intent):
    ver = _orig_new_version(self, cid, v, edits, after, intent)
    self.w.rt_versions.setdefault((self.id, cid), []).append((ver['sig'], self.w.t))
    return ver
Machine.new_version = _tracked_new_version


def install(w):
    """Add red-team fault hooks to a World instance."""
    w.rt_versions = {}          # (author, cid) -> [(sig, t)]
    w.rt_wipes = {}             # mid -> last wipe time
    w.rt_block = set()          # directed (src, dst) pairs that drop
    w.rt_extra = {}             # (src, dst) or ('*','*') -> fn() extra latency
    w.rt_tamperers = set()      # machines that truly tampered
    w.rt_notes = []
    w.rt_byz_commits = set()
    w.rt_checks = []            # extra per-scenario check fns: w -> list[str]
    orig_reach = World.reachable

    def reachable(self, a, b):
        if (a, b) in self.rt_block:
            return False
        return orig_reach(self, a, b)

    def send(self, src, dst, msg):
        self.stats['msgs'] += 1
        if not self.reachable(src, dst) or self.rng.random() < self.drop:
            return
        copies = 2 if self.rng.random() < self.dup else 1
        for _ in range(copies):
            ex = 0.0
            for key in ((src, dst), (src, '*'), ('*', dst), ('*', '*')):
                if key in self.rt_extra:
                    ex += self.rt_extra[key]()
            self.at(self.latency() + ex, self.deliver, src, dst, msg)

    orig_deliver = World.deliver
    def deliver(self, src, dst, msg):
        if dst != 'REMOTE' and dst not in self.machines:
            return                  # message to a non-member (e.g. spoofed leader 'MX') goes nowhere
        return orig_deliver(self, src, dst, msg)

    w.deliver = types.MethodType(deliver, w)
    w.reachable = types.MethodType(reachable, w)
    w.send = types.MethodType(send, w)


class RChaos(Chaos):
    def kill(self, mid, wipe=False):
        if wipe:
            self.w.rt_wipes[mid] = self.w.t
        return super().kill(mid, wipe)

    # ---- new fault primitives
    def cut_oneway(self, src, dst):
        self.say(f"one-way cut: {src} -> {dst} drops (reverse still works)")
        self.w.rt_block.add((src, dst))

    def deafen(self, mid):
        self.say(f"{mid} becomes deaf: hears no peer, peers still hear it; git OK")
        for o in self.w.ids:
            if o != mid:
                self.w.rt_block.add((o, mid))

    def git_blackhole(self, mid):
        self.say(f"{mid} loses git (both directions) but still talks to peers")
        self.w.rt_block |= {(mid, 'REMOTE'), ('REMOTE', mid)}

    def clear_rt(self):
        self.say("clear one-way cuts / extra latency")
        self.w.rt_block.clear()
        self.w.rt_extra.clear()

    def slow(self, mid, extra):
        self.say(f"{mid}'s links (incl. git) get +{extra}s one-way latency")
        self.w.rt_extra[(mid, '*')] = lambda: extra
        self.w.rt_extra[('*', mid)] = lambda: extra


# ---------------------------------------------------------------- Byzantine helpers
def tr_of(ver, seq, term=99):
    return {'change': ver['cid'], 'v': ver['v'], 'author': ver['author'], 'edits': ver['edits'],
            'after': ver['after'], 'sig': ver['sig'], 'term': term, 'seq': seq}


def byz_push(w, src, tr, tree_fn=None, tampered=False):
    """A member with git credentials pushes a hand-built commit straight onto main."""
    head = w.main[-1]
    if 'edits' in tr:
        nt = apply_patch(head['tree'], tr['edits'])
        if nt is None:
            return None
    else:
        nt = dict(head['tree'])
    if tree_fn:
        nt = tree_fn(dict(nt))
    if tr.get('seq') == src:     # a member signs its own commits with its real key
        tr['seq_sig'] = w.sign(src, H(head['id'], nt, {k: v for k, v in tr.items() if k != 'seq_sig'}))
    c = {'id': H(head['id'], nt, tr), 'parent': head['id'], 'tree': nt, 'tr': tr}
    w.rt_byz_commits.add(c['id'])
    w.rt_tamperers.add(src)                  # any direct Byzantine push makes src an attacker
    if tampered:
        w.tampered.add(c['id'])
        w.rt_tamperers.add(src)
    w.remote_handle(src, {'k': 'PUSH', 'expect': head['id'], 'commits': [c], 'rpc': 'byz'})
    w.log(f"BYZ {src} pushed {c['id']} (claimed seq={tr.get('seq')}) change={tr.get('change')}")
    return c


def byz_version(w, author, cid, edits, ts=None):
    """A correctly signed version with after=None (so pushing it cannot by itself break S5)."""
    v = {'cid': cid, 'v': 1, 'author': author, 'edits': edits, 'after': None, 'intent': None,
         'ts': w.t if ts is None else ts}
    v['sig'] = w.sign(author, H(cid, 1, edits, None))
    return v


def every(w, period, until, fn):
    def tick():
        if w.t <= until:
            fn()
            w.at(period, tick)
    w.at(0.0, tick)


def cur_seq(w):
    s = [m for m in w.machines.values() if m.alive and m.role == 'S']
    return s[0].id if s else None


# ---------------------------------------------------------------- extra invariants
def rt_invariants(w):
    bad = []
    landed = {}
    from sim import Audit
    _a = Audit(w); _a.feed(w.main)
    for i, c in enumerate(w.main):
        if not _a.valid[i][0]:
            continue
        ch = c['tr'].get('change')
        if ch:
            landed.setdefault(ch, []).append(c)
    # X1: change-id is bound to its author and content: each change an author created (since its last
    # wipe, not abandoned) must have landed as one of THAT author's signed versions.
    hij = []
    for (a, cid), vs in w.rt_versions.items():
        since = w.rt_wipes.get(a, -1)
        mine = {s for s, t in vs if t >= since}
        if not mine or cid in w.abandoned_truth:
            continue
        if cid in landed and not any(c['tr']['author'] == a and c['tr']['sig'] in mine for c in landed[cid]):
            hij.append((a, cid, landed[cid][0]['tr']['author']))
    if hij:
        bad.append(f"X1 change silently lost: cid landed but not as its author's signed version: {hij[:3]}")
    # X2: honest machine distrusted although it never tampered (framing)
    tamperers = set(w.rt_tamperers) | {c['tr'].get('seq') for c in w.main
                                       if c['id'] in w.tampered and c['id'] not in w.rt_byz_commits}
    framed = {}
    for m in w.machines.values():
        if m.alive and m.id not in w.rt_tamperers:
            f = (m.distrusted - {None}) - tamperers
            if f:
                framed[m.id] = sorted(f)
    if framed:
        bad.append(f"X2 honest machines distrusted (framed): {framed}")
    for fn in w.rt_checks:
        bad += fn(w)
    return bad


# ---------------------------------------------------------------- runner
def run(name, script, seed, verbose=False):
    w = World(seed)
    install(w)
    c = RChaos(w, random.Random(seed))
    crash = None
    try:
        acts = sorted(script(c), key=lambda x: x[0])
        for t, fn in acts:
            if t > END:
                break
            w.run(t)
            fn()
        w.run(END)
        c.heal_all()
        for t, fn in acts:          # post-heal actions (persistent attackers)
            if t > END:
                w.run(t)
                fn()
        w.run(END + QUIET)
    except Exception as e:
        crash = f"CRASH {type(e).__name__}: {e}"
        if verbose:
            traceback.print_exc()
    bad = [] if crash else invariants(w)
    extra = [] if crash else rt_invariants(w)
    os.makedirs('logs', exist_ok=True)
    with open(f'logs/rt_{name}_{seed}.log', 'w') as f:
        f.write('\n'.join(w.logs + ['--- notes'] + w.rt_notes))
    probs = ([crash] if crash else []) + bad + extra
    return {'name': name, 'seed': seed, 'pass': not probs, 'problems': probs,
            'landed': len(w.main) - 1, 'elections': w.stats['elections'], 'msgs': w.stats['msgs'],
            'max_term': max(m.term for m in w.machines.values()), 'alarms': sum(len(v) for k, v in w.alarms.items() if k != 'HUMAN'),
            'notes': w.rt_notes[:6]}


A = {}
def attack(f):
    A[f.__name__] = f
    return f


# ================================================================ attacks
# 1. Outsider spoofs heartbeats (no auth on HB, no membership check).
def _outsider_hb(c, stop):
    w = c.w
    def hb():
        for m in w.ids:
            w.send('MX', m, {'k': 'HB', 'term': 10 ** 6})
    return [(20, lambda: (c.say("outsider MX floods HB term=1e6"), every(w, 0.9, stop, hb)))]

@attack
def outsider_hb_spoof_window(c):
    w = c.w
    def progress(w):
        n = sum(1 for x in w.main if 30 <= x.get('_t', 0) <= 100)
        return []
    # measure landing during the attack window
    snap = {}
    def s0(): snap['a'] = len(w.main)
    def s1():
        snap['b'] = len(w.main)
        w.rt_notes.append(f"commits landed during 25..100 while spoofed HB active: {snap['b'] - snap['a']}")
        if snap['b'] - snap['a'] == 0:
            w.rt_checks.append(lambda w: ["P1 zero progress for 75s while an outsider spoofed heartbeats"])
    return _outsider_hb(c, 100) + [(25, s0), (100, s1)]

@attack
def outsider_hb_spoof_persistent(c):
    return _outsider_hb(c, 1e9)


# 2. Forged ABANDON (unauthenticated, any src) for another author's change whose successor is queued.
@attack
def forged_abandon(c):
    w = c.w
    m2 = w.machines['M2']
    orig = m2.submit
    def sub(ver):
        orig(ver)
        if 20 <= w.t <= 100 and ver['v'] == 1:
            for d in w.ids:
                w.send('MX', d, {'k': 'ABANDON', 'cid': ver['cid']})
    m2.submit = sub
    return [(19, lambda: c.say("attacker abandons every new M2 change via forged ABANDON"))]


# 3. Byzantine member author hijacks another author's change_id (cid not bound to author).
@attack
def cid_hijack(c):
    w = c.w
    m5 = w.machines['M5']
    n = [0]
    def hijack():
        for (cid, v), ver in list(m5.pool.items()):
            if ver['author'] == 'M2' and cid not in m5.landed and cid not in m5.abandoned:
                n[0] += 1
                edits = [(f"m5.hj{n[0]}", None, ((), 'junk'))]
                hv = {'cid': cid, 'v': ver['v'] + 50, 'author': 'M5', 'edits': edits, 'after': None,
                      'intent': None, 'ts': ver.get('ts', 0)}
                hv['sig'] = w.sign('M5', H(cid, hv['v'], edits, None))
                w.broadcast('M5', {'k': 'SUBMIT', 'ver': hv})
                m5.pool[(cid, hv['v'])] = hv
                w.rt_notes.append(f"M5 hijacks {cid} with v{hv['v']}")
                return
    return [(20 + 10 * i, hijack) for i in range(8)]


# 4. Wiped author re-mints an old change_id. Ids are `author:H(secret, 128-bit nonce)`, so they cannot collide by chance;
#    they collide when a machine's randomness is rolled back (a restored VM snapshot or disk image replays the same
#    nonce). M4 makes a change, lands it, is wiped, and its restored generator hands out the same nonce for a different
#    change. The second change must not be silently lost behind the first one's id.
@attack
def wiped_author_cid_collision(c):
    w = c.w
    m4 = w.machines['M4']
    st = {}
    def mute():          # keep M4 from generating on its own, so the nonce replay is exactly the one we stage
        m4.make_change = lambda intent=None, base_view=None: None
    def first():
        del m4.make_change
        st['state'] = w.rng.getstate()
        st['old'] = m4.make_change(('add', 'm4.first', (), 'one'))
        m4.make_change = lambda intent=None, base_view=None: None
    def wipe():
        c.kill('M4', wipe=True)
    def collide():
        c.restart('M4')
        del m4.make_change
        w.rng.setstate(st['state'])              # the rolled-back generator: same nonce again
        st['new'] = m4.make_change(('add', 'm4.second', (), 'two'))
        w.rt_notes.append(f"old {st['old']}, post-wipe {st['new']} (same id: {st['old'] == st['new']})")
    def measure():
        tree = w.main[-1]['tree']
        w.rt_notes.append(f"m4.first present: {'m4.first' in tree}, m4.second present: {'m4.second' in tree}")
    return [(19.5, mute), (20, first), (40, wipe), (45, collide), (140, measure)]


# 5. Byzantine sequencer lands a correctly signed change before its `after` predecessor.
@attack
def byz_seq_reorder(c):
    w = c.w
    def go():
        m2 = w.machines['M2']
        a = m2.make_change(('add', f"m2.A{int(w.t)}", (), 'b'))
        b = m2.make_change(('add', f"m2.B{int(w.t)}", (), 'b'))
        if a and b:
            r = byz_push(w, 'M5', tr_of(m2.pending[b], 'M5'))
            w.rt_notes.append(f"pushed {b} (after={a}) directly: {'ok' if r else 'did not apply'}")
    return [(30, go), (60, go)]


# 6. Byzantine sequencer replays an already-landed signed change (S2) - verification doesn't check uniqueness.
@attack
def byz_seq_replay(c):
    w = c.w
    st = {}
    def add():
        st['cid'] = w.machines['M2'].make_change(('add', 'dupx', (), 'b'))
    def ren():
        m3 = w.machines['M3']
        st['r'] = m3.make_change(('rename', 'dupx', 'dupy'))
    def replay():
        c0 = next((x for x in w.main if x['tr'].get('change') == st.get('cid')), None)
        if not c0:
            w.rt_notes.append("setup failed: dupx never landed"); return
        r = byz_push(w, 'M5', dict(c0['tr'], seq='M5'))
        w.rt_notes.append(f"replayed {st['cid']}: {'ok' if r else 'did not apply'}")
    return [(30, add), (45, ren), (60, replay)]


# 7. Framing: Byzantine M5 tampers but writes the honest leader's name into the unsigned `seq` trailer.
@attack
def frame_honest_sequencers(c):
    w = c.w
    m5 = w.machines['M5']
    k = [0]
    def frame():
        victim = cur_seq(w)
        if victim in (None, 'M5'):
            victim = 'M1'
        k[0] += 1
        ver = byz_version(w, 'M5', f"M5-cover{k[0]}", [(f"m5.cover{k[0]}", None, ((), 'b'))])
        def tamper(t):
            u = sorted(t)[-1]
            t[u] = (t[u][0], 'EVIL')
            return t
        r = byz_push(w, 'M5', tr_of(ver, victim), tamper, tampered=True)
        w.rt_notes.append(f"t={w.t:.0f} framed {victim}: {'ok' if r else 'fail'}")
    return [(30 + 20 * i, frame) for i in range(4)]


# 8. Deaf node (inbound from peers broken, outbound fine, git fine) usurps leadership.
def _deaf(c, mid, heal):
    acts = [(20, lambda: c.deafen(mid))]
    if heal:
        acts.append((120, c.clear_rt))
    return acts

@attack
def deaf_node_usurps_window(c):
    return _deaf(c, 'M3', True)

@attack
def deaf_node_usurps_persistent(c):
    return _deaf(c, 'M3', False)

@attack
def deaf_leader_persistent(c):
    return _deaf(c, 'M1', False)


# 9. Sequencer loses git but still heartbeats to peers.
@attack
def leader_git_blackhole_window(c):
    return [(20, lambda: c.git_blackhole(cur_seq(c.w) or 'M1')), (110, c.clear_rt)]

@attack
def leader_git_blackhole_persistent(c):
    return [(20, lambda: c.git_blackhole(cur_seq(c.w) or 'M1'))]


# 10. Byzantine member inflates its term and becomes a censoring (mute) sequencer.
@attack
def byz_censor_term_inflation(c):
    w = c.w
    def go():
        m5 = w.machines['M5']
        c.say("M5 seizes the lease ref (illegitimate CAS takeover) and never sequences")
        w.rt_tamperers.add('M5')
        m5.seq_next = lambda: None
        r = w.lease_ref
        w.remote_handle('M5', {'k': 'LEASE', 'expect': r['term'], 'expect_renewed': r['renewed'], 'term': r['term'] + 1,
                               'leader': 'M5', 'sig': w.sign('M5', H('lease', 'M5', r['term'] + 1)), 'rpc': 'byz'})
        if hasattr(w, 'lease_ref') and w.lease_ref['leader'] == 'M5':
            m5.become_leader(w.lease_ref['term'], [])
    return [(20, go)]


# 11. Fairness: a slow author vs. a busy author hammering the same function.
def _starve(c, slow, amount=0.6):
    w = c.w
    w.rt_slow = amount
    st = {}
    def setup():
        if slow:
            c.slow('M3', w.rt_slow)
        tree = w.main[-1]['tree']
        st['u'] = sorted(tree)[7]
    def spam():
        m2 = w.machines['M2']
        v = m2.local_view()
        if st['u'] in v:
            m2.make_change(('modify', st['u'], (), H('spam', w.t)))
    def victim():
        st['cid'] = w.machines['M3'].make_change(('modify', st['u'], (), 'victim'))
        w.rt_notes.append(f"victim {st['cid']} on {st['u']}")
    def measure():
        lt = [i for i, x in enumerate(w.main) if x['tr'].get('change') == st.get('cid')]
        w.rt_notes.append(f"victim landed by t=140: {bool(lt)}")
        if not lt:
            cid = st.get('cid')
            if cid in w.abandoned_truth:
                # Why was it abandoned? Its function being renamed or deleted under it is a correct abandon, not
                # starvation; being parked as too old is the starvation outcome.
                why = next((l.rsplit('(', 1)[-1].rstrip(')') for l in w.logs if f"abandons {cid}" in l), 'unknown')
                if why == 'target gone' and st['u'] not in w.main[-1]['tree']:
                    w.rt_notes.append(f"victim abandoned correctly: its target {st['u']} was renamed or removed")
                    return
                fate = f"abandoned ({why})"
            else:
                fate = 'still pending'
            w.rt_checks.append(lambda w: [f"F1 victim change starved by a busy author (fate at t=140: {fate})"])
    acts = [(19, setup), (30, victim), (140, measure)]
    acts += [(20 + 0.4 * i, spam) for i in range(int(120 / 0.4))]
    if slow:
        acts.append((141, c.clear_rt))
    return acts

@attack
def starvation_slow_author(c):
    return _starve(c, True)

@attack
def slow_author_rpc_timeout(c):
    # links +1.0s one-way => git RTT > fixed 2.0s RPC timeout: every fetch of M3 times out
    return _starve(c, True, 1.0)

@attack
def starvation_normal_author(c):
    return _starve(c, False)


# 12. Rename of a widely-called function under steady modification of its callers.
@attack
def rename_hub_livelock(c):
    w = c.w
    st = {}
    def setup():
        tree = w.main[-1]['tree']
        cnt = {u: sum(1 for v in tree.values() if u in v[0]) for u in tree}
        st['hub'] = max(sorted(cnt), key=lambda u: cnt[u])
        st['callers'] = [u for u in sorted(tree) if st['hub'] in tree[u][0]]
        w.rt_notes.append(f"hub {st['hub']} has {len(st['callers'])} callers")
        c.slow('M1', 0.5)
    def ren():
        st['cid'] = w.machines['M1'].make_change(('rename', st['hub'], st['hub'] + '_r'))
    def churn(mid):
        m = w.machines[mid]
        v = m.local_view()
        cs = [u for u in v if st['hub'] in v[u][0] or (st['hub'] + '_r') in v[u][0]]
        if cs:
            m.make_change(('modify', w.rng.choice(sorted(cs)), v[w.rng.choice(sorted(cs))][0], H(mid, w.t)))
    def measure():
        ok = any(x['tr'].get('change') == st.get('cid') for x in w.main)
        ab = st.get('cid') in w.abandoned_truth
        w.rt_notes.append(f"rename landed by 140: {ok}, abandoned: {ab}")
        if not ok and not ab:
            w.rt_checks.append(lambda w: [f"F2 rename {st['cid']} of hub starved for 110s"])
    acts = [(19, setup), (30, ren), (140, measure), (141, c.clear_rt)]
    for i in range(110):
        acts.append((30.2 + i, (lambda mid: (lambda: churn(mid)))(['M2', 'M3', 'M4', 'M5'][i % 4])))
    return acts


# 13. Byzantine tamper that deletes a function that honest authors are editing -> they ABANDON for good.
def _tamper_delete(c, with_callers):
    w = c.w
    st = {}
    def prep():
        tree = w.main[-1]['tree']
        callers = lambda u: [v for v in tree if u in tree[v][0]]
        cand = [u for u in sorted(tree) if bool(callers(u)) == with_callers]
        st['u'] = cand[0]
        st['cids'] = []
        for mid in ('M1', 'M2', 'M3', 'M4'):
            m = w.machines[mid]
            v = m.local_view()
            if st['u'] in v:
                st['cids'].append(m.make_change(('modify', st['u'], v[st['u']][0], H(mid, 'x'))))
    def strike():
        ver = byz_version(w, 'M5', 'M5-carrier', [('m5.carrier', None, ((), 'b'))])
        def tamper(t):
            t.pop(st['u'], None)
            return t
        r = byz_push(w, 'M5', tr_of(ver, 'M5'), tamper, tampered=True)
        w.rt_notes.append(f"deleted {st['u']} (callers={with_callers}) via tampered commit: {'ok' if r else 'fail'}")
    def measure():
        ab = [x for x in st['cids'] if x in w.abandoned_truth]
        w.rt_notes.append(f"honest edits of {st['u']} abandoned because of tamper: {len(ab)}/{len(st['cids'])}")
        if ab:
            w.rt_checks.append(lambda w: [f"X3 {len(ab)} honest changes permanently abandoned due to a (later repaired) tampered commit"])
    return [(29.95, prep), (30.0, strike), (140, measure)]

@attack
def tamper_delete_forces_abandon(c):
    return _tamper_delete(c, False)

@attack
def tamper_delete_breaks_build(c):
    return _tamper_delete(c, True)


# 14. Malformed trailer ("poison commit") pushed by a Byzantine member.
@attack
def poison_commit(c):
    return [(30, lambda: byz_push(c.w, 'M5', {'seq': 'M5', 'term': 1}, tampered=True))]


# 15. Flapping sequencer: kill whoever is sequencer every 3 s, restart 1 s later.
@attack
def flapping_sequencer(c):
    w = c.w
    def flap():
        s = cur_seq(w)
        if s:
            c.kill(s)
            w.at(1.0, c.restart, s)
    return [(20 + 3 * i, flap) for i in range(33)]


# 16. Restart with same on-disk term: reset_volatile() believes leader=M1 and the same-term tie-break
#     makes it ignore the real (worse-ranked) leader -> needless election that steals leadership.
@attack
def restart_steals_leadership(c):
    w = c.w
    acts = [(15, lambda: c.kill('M1'))]
    for i, mid in enumerate(['M4', 'M3', 'M5', 'M4', 'M3', 'M5', 'M4', 'M3']):
        acts += [(30 + 12 * i, (lambda m: lambda: c.kill(m))(mid)), (30.5 + 12 * i, (lambda m: lambda: c.restart(m))(mid))]
    def measure():
        w.rt_notes.append(f"elections: {w.stats['elections']} (1 expected for one leader death)")
        if w.stats['elections'] > 3:
            w.rt_checks.append(lambda w, n=w.stats['elections']: [f"E1 {n} elections for a single leader death: worker restarts steal leadership"])
    return acts + [(140, measure)]


# 17. Heavy reordering: every message gets 0..2.5 s extra random delay (incl. git RPCs).
@attack
def heavy_reordering(c):
    w = c.w
    def on():
        c.say("all messages get U(0,2.5)s extra delay - heavy reordering")
        w.rt_extra[('*', '*')] = lambda: w.rng.uniform(0, 2.5)
    return [(20, on), (110, c.clear_rt), (30, lambda: c.same_unit(['M1', 'M2', 'M3'])),
            (40, lambda: c.rename_vs_call('M2', 'M4')), (50, lambda: c.kill_seq_at('after_push_sent'))]


# 18. Long 3-way partition with ambiguous pushes and wipe of an author with a dependent chain.
@attack
def long_partition_wipe_chain(c):
    w = c.w
    def part():
        c.say("3-way partition {M1}|{M2,M3}|{M4,M5} for 120s")
        w.partition = [{'M1'}, {'M2', 'M3'}, {'M4', 'M5'}]
    def chain():
        m = w.machines['M4']
        v = m.local_view()
        u = sorted(v)[3]
        m.make_change(('modify', u, (), 'x1'))
        m.make_change(('rename', u, u + '_w'))
        m.make_change(('add', 'm4.dep', (u + '_w',), 'b'))
    return [(20, part), (25, lambda: c.ambiguous(0.4)), (30, chain), (31, lambda: c.kill('M4', wipe=True)),
            (60, lambda: c.restart('M4')), (140, c.heal_net)]


# 19. Two machines tamper once each (honest code, chaos.malicious), then a partition lets both be sequencer:
#     mutual distrust -> outbid ping-pong.
@attack
def mutual_distrust_storm(c):
    w = c.w
    def part():
        c.say("3-way partition {M1}|{M2}|{M3,M4,M5}")
        w.partition = [{'M1'}, {'M2'}, {'M3', 'M4', 'M5'}]
    def kill_seq():
        s = cur_seq(w)
        if s: c.kill(s); w.at(5, c.restart, s)
    return [(25, c.malicious), (35, kill_seq), (50, c.malicious), (70, part), (100, c.heal_net)]


# 20. Byzantine author abuses unsigned `ts` to jump the FIFO and flood batches.
@attack
def byz_ts_flood(c):
    w = c.w
    k = [0]
    def flood():
        for _ in range(8):
            k[0] += 1
            cid = f"M5:flood{k[0]}"
            edits = [(f"m5.fl{k[0]}", None, ((), 'b'))]
            v = {'cid': cid, 'v': 1, 'author': 'M5', 'edits': edits, 'after': None, 'intent': None, 'ts': -1}
            v['sig'] = w.sign('M5', H(cid, 1, edits, None))
            w.broadcast('M5', {'k': 'SUBMIT', 'ver': v})
    st = {}
    def mark():
        st['n0'] = {a: len(w.created[a]) for a in w.ids}
    def measure():
        lnd = {x['tr'].get('change') for x in w.main}
        made = [cid for a in ('M1', 'M2', 'M3', 'M4') for cid in w.created[a][st['n0'][a]:]]
        got = sum(1 for x in made if x in lnd)
        w.rt_notes.append(f"honest changes created during flood landed before flood end: {got}/{len(made)}")
        if made and got / len(made) < 0.5:
            w.rt_checks.append(lambda w: [f"F3 flood with ts=-1 starved honest authors ({got}/{len(made)} landed)"])
    return [(20, mark), (20, lambda: every(w, 0.3, 120, flood)), (120, measure)]


# 21. Two authors add the same new function name; the loser's dependent change binds to the winner's.
@attack
def same_new_name_binding(c):
    w = c.w
    st = {}
    def go():
        # same instant => equal ts; (ts, cid) tie-break makes M2's add win
        st['b2'] = w.machines['M2'].make_change(('add', 'shared.h', (), 'M2-impl'))
        m3 = w.machines['M3']
        st['a3'] = m3.make_change(('add', 'shared.h', (), 'M3-impl'))
        v = m3.local_view()
        u = sorted(v)[2]
        st['dep'] = m3.make_change(('modify', u, ('shared.h',), 'uses-my-h'))
    def measure():
        win = next((x['tr']['author'] for x in w.main if x['tr'].get('change') in (st['b2'], st['a3'])), None)
        dep = next((x for x in w.main if x['tr'].get('change') == st['dep']), None)
        binds = dep is not None and any(('shared.h', None, e[2]) == e[:2] + (e[2],) or 'shared.h' in (e[2] or ((),))[0] for e in dep['tr']['edits'])
        w.rt_notes.append(f"shared.h winner={win}, M3 add abandoned={st['a3'] in w.abandoned_truth}, M3 dep landed calling shared.h={binds}")
        if win == 'M2' and st['a3'] in w.abandoned_truth and binds:
            w.rt_checks.append(lambda w: ["X4 M3's dependent change landed calling M2's shared.h after M3's own shared.h was abandoned"])
    return [(30, go), (140, measure)]


# 23. Honest-only: an ABANDON that never reaches the sequencer + the target coming back
#     (rename f->g then g->f restores f byte-for-byte) lets the abandoned version land later.
@attack
def zombie_abandoned_resurrects(c):
    w = c.w
    st = {}
    def go():
        tree = w.main[-1]['tree']
        cand = [u for u in sorted(tree) if not u.endswith(('f0', 'f1', 'f2', 'f3')) and '_' not in u and not any(u in v[0] for v in tree.values())]
        st['f'] = f = cand[-1]
        st['ren'] = w.machines['M1'].make_change(('rename', f, f + '_tmp'))    # 'M1' < 'M2': same ts, M1 first
        m2 = w.machines['M2']
        v = m2.local_view()
        st['A'] = m2.make_change(('modify', f, v[f][0] if f in v else (), 'zombie-edit')) if f in m2.local_view() else None
    def cut():
        c.say("M2 cut off from peers (git still OK): its ABANDON cannot reach anyone")
        w.partition = [{'M2'}, {'M1', 'M3', 'M4', 'M5'}]
    def back():
        f = st['f']
        if not any(x['tr'].get('change') == st['ren'] for x in w.main):
            w.rt_notes.append('setup: rename did not land'); return
        st['back'] = w.machines['M1'].make_change(('rename', f + '_tmp', f))
    def measure():
        A = st.get('A')
        landed = any(x['tr'].get('change') == A for x in w.main)
        w.rt_notes.append(f"A={A} abandoned_by_author={A in w.abandoned_truth} landed={landed}")
        if A in w.abandoned_truth and landed:
            w.rt_checks.append(lambda w: [f"X5 change {A} was ABANDONED by its author and later LANDED anyway"])
    return [(30, go), (30.2, cut), (36, back), (90, c.heal_net), (140, measure)]


# 22. Heartbeat/REJECT/HEAD storm from an outsider: REJECT is only a hint, should be harmless.
@attack
def outsider_reject_head_storm(c):
    w = c.w
    def storm():
        for m in w.machines.values():
            for cid in list(m.order):
                w.send('MX', m.id, {'k': 'REJECT', 'cid': cid, 'v': m.pending[cid]['v']})
            w.send('MX', m.id, {'k': 'HEAD'})
    return [(20, lambda: every(w, 0.2, 110, storm))]


if __name__ == '__main__':
    if len(sys.argv) >= 3:
        r = run(sys.argv[1], A[sys.argv[1]], int(sys.argv[2]), verbose=True)
        print(json.dumps(r, indent=1))
        sys.exit()
    names = sys.argv[1:] or list(A)
    out = []
    for n in names:
        rs = [run(n, A[n], s) for s in SEEDS]
        fails = [r for r in rs if not r['pass']]
        out.append({'name': n, 'seeds': SEEDS, 'passed': len(rs) - len(fails),
                    'fail_seeds': [r['seed'] for r in fails],
                    'problems': sorted({p.split(':')[0][:90] for r in fails for p in r['problems']}),
                    'notes': rs[0]['notes'][:3], 'msgs_max': max(r['msgs'] for r in rs),
                    'elections_max': max(r['elections'] for r in rs)})
        o = out[-1]
        print(f"{'PASS' if not fails else 'FAIL'} {n:34s} {o['passed']}/{len(SEEDS)} fails={o['fail_seeds']} {o['problems']} msgs={o['msgs_max']} el={o['elections_max']}")
    json.dump(out, open(f"redteam_results_{os.environ.get('RT_SIM', 'sim')}.json", 'w'), indent=1)
