"""Chaos agent + invariant checker for the CLAN sync simulator."""
import sys, random, json
from sim import World, check, commit_valid, H

CHAOS_END, QUIET = 240.0, 150.0

# ---------------------------------------------------------------- invariants
def invariants(w):
    main = w.main
    cids = [c['tr'].get('change') for c in main if c['tr'].get('change')]
    pos = {c: i for i, c in enumerate(cids)}
    after = {c['tr']['change']: c['tr']['after'] for c in main if c['tr'].get('change')}
    bad = []
    if not all(main[i]['parent'] == main[i - 1]['id'] for i in range(1, len(main))):
        bad.append('S1 main not linear')
    if len(cids) != len(set(cids)):
        dup = [c for c in set(cids) if cids.count(c) > 1]
        bad.append(f'S2 change landed twice: {dup[:3]}')
    broken = [c['id'] for c in main if not check(c['tree'])]
    if broken:
        bad.append(f'S3 broken build on main: {broken[:3]}')
    invalid = [c['id'] for c in main[1:] if not commit_valid(w, main, c) and c['id'] not in w.tampered]
    if invalid:
        bad.append(f'S4 commit does not match signed patch: {invalid[:3]}')
    for c, a in after.items():
        if a and a not in w.abandoned_truth and (a not in pos or pos[a] > pos[c]):
            bad.append(f'S5 order: {c} landed before its predecessor {a}')
            break
    alive = [m for m in w.machines.values() if m.alive]
    for t in [x['id'] for x in main if x['id'] in w.tampered]:
        missed = [m.id for m in alive if t not in w.alarms.get(m.id, set())]
        if missed:
            bad.append(f'S6 tampered commit {t} not detected by {missed}')
        fixed = any(c['tr'].get('repair') == t for c in main) or t in w.alarms.get('HUMAN', set())
        if not fixed:
            bad.append(f'S6b tampered commit {t} neither repaired nor escalated')
    landed = set(cids)
    for m, created in w.created.items():
        lost = [c for c in created if c not in landed and c not in w.abandoned_truth]
        if lost:
            bad.append(f'L1 {m} changes never landed: {len(lost)} e.g. {lost[:2]}')
    heads = {m.id: m.main[-1]['id'] for m in alive}
    if len(set(heads.values())) != 1 or main[-1]['id'] not in heads.values():
        bad.append('L2 machines not converged on main head')
    if any(m.order for m in alive):
        bad.append(f"L2 pending left: { {m.id: len(m.order) for m in alive if m.order} }")
    seqs = [m.id for m in alive if m.role == 'S']
    leaders = {m.leader for m in alive}
    if len(seqs) != 1 or len(leaders) != 1:
        bad.append(f'L3 sequencers={seqs} believed leaders={leaders}')
    return bad

# ---------------------------------------------------------------- chaos agent
class Chaos:
    """Picks a failure, says what it is doing, applies it."""
    def __init__(self, w, rng):
        self.w, self.rng = w, rng

    def say(self, msg):
        self.w.log(f"CHAOS: {msg}")

    def seq(self):
        s = [m for m in self.w.machines.values() if m.alive and m.role == 'S']
        return s[0] if s else None

    def m(self, mid):
        return self.w.machines[mid]

    # ---- actions
    def kill(self, mid, wipe=False):
        m = self.m(mid)
        if not m.alive:
            return
        role = 'sequencer ' if m.role == 'S' else ''
        self.say(f"kill {role}{mid}" + (" and wipe its disk" if wipe else ""))
        m.alive, m.rpcs = False, {}
        if wipe:
            m.wipe_disk()
            self.w.created[mid] = []

    def restart(self, mid):
        m = self.m(mid)
        if m.alive:
            return
        self.say(f"restart {mid}")
        m.alive, m.frozen = True, False
        m.reset_volatile()
        m.fetch()

    def freeze(self, mid, d):
        m = self.m(mid)
        if not m.alive:
            return
        self.say(f"freeze {mid}{' (sequencer)' if m.role == 'S' else ''} for {d:.1f}s - laptop sleep / GC pause")
        m.frozen, m.frozen_until = True, self.w.t + d
        self.w.at(d, self.unfreeze, mid)

    def unfreeze(self, mid):
        self.m(mid).frozen = False

    def partition(self, a, b):
        self.say(f"network partition {sorted(a)} | {sorted(b)} (both still reach git)")
        self.w.partition = [set(a), set(b)]

    def isolate(self, mid):
        self.say(f"cut {mid} off from everything, including git")
        self.w.isolated.add(mid)

    def heal_net(self):
        self.say("heal network")
        self.w.partition, self.w.isolated = None, set()

    def lossy(self, drop, dup):
        self.say(f"network loss {drop:.0%} drop, {dup:.0%} duplicate")
        self.w.drop, self.w.dup = drop, dup

    def remote_down(self, d):
        self.say(f"git remote unavailable for {d:.0f}s")
        self.w.remote_up = False
        self.w.at(d, setattr, self.w, 'remote_up', True)

    def ambiguous(self, p):
        self.say(f"push replies lost after success with p={p}")
        self.w.ambiguous = p

    def skew(self, mid, f):
        self.say(f"clock skew on {mid}: timers run x{f}")
        self.m(mid).skew = f

    def same_unit(self, mids):
        view = self.m(mids[0]).local_view()
        u = self.rng.choice(sorted(view))
        self.say(f"{' and '.join(mids)} edit the same function {u} at the same moment")
        for mid in mids:
            m = self.m(mid)
            if m.alive and not m.frozen:
                v = m.local_view()
                if u in v:
                    m.make_change(('modify', u, tuple(self.rng.sample(sorted(v), 2)), H(mid, self.w.t)))

    def rename_vs_call(self, a, b):
        view = self.m(a).local_view()
        u = self.rng.choice(sorted(view))
        self.say(f"{a} renames {u} while {b} adds a new call to {u}")
        if self.m(a).alive:
            self.m(a).make_change(('rename', u, f"{u}_ren{int(self.w.t)}"))
        if self.m(b).alive:
            self.m(b).make_change(('add', f"{b.lower()}.caller{int(self.w.t)}", (u,), 'b'))

    def kill_seq_at(self, step):
        self.say(f"arm: kill whichever machine is sequencer at step '{step}'")
        def fire(m):
            self.say(f"   -> firing: kill sequencer {m.id} at '{step}'")
            m.alive, m.rpcs = False, {}
            self.w.at(self.rng.uniform(5, 20), self.restart, m.id)
        self.w.hooks[('S', step)] = fire

    def freeze_seq_at(self, step, d):
        self.say(f"arm: freeze sequencer at step '{step}' for {d:.0f}s (stale leader)")
        def fire(m):
            self.say(f"   -> firing: sequencer {m.id} frozen at '{step}'")
            m.frozen, m.frozen_until = True, self.w.t + d
            self.w.at(d, self.unfreeze, m.id)
        self.w.hooks[('S', step)] = fire

    def malicious(self):
        s = self.seq()
        if s:
            self.say(f"sequencer {s.id} turns malicious for one commit")
            s.malicious_next = True

    def forge(self):
        s = self.seq()
        if not s:
            return
        self.say("outsider injects forged patches (bad signature, non-member author)")
        edits = [(sorted(s.head_tree())[0], s.head_tree()[sorted(s.head_tree())[0]], ((), 'pwned'))]
        for author, sig in (('M3', 'forged'), ('MX', 'whatever')):
            v = {'cid': f'evil-{author}-{self.w.t:.0f}', 'v': 1, 'author': author, 'edits': edits, 'after': None, 'intent': None, 'sig': sig}
            self.w.send('M3', s.id, {'k': 'SUBMIT', 'ver': v})

    def replay(self):
        s = self.seq()
        landed = [c for c in self.w.main if c['tr'].get('change')]
        if not s or not landed:
            return
        c = self.rng.choice(landed)
        tr = c['tr']
        v = {'cid': tr['change'], 'v': tr['v'], 'author': tr['author'], 'edits': tr['edits'], 'after': tr['after'], 'sig': tr['sig'], 'intent': None}
        self.say(f"replay already-landed change {tr['change']} to sequencer")
        self.w.send(tr['author'], s.id, {'k': 'SUBMIT', 'ver': v})

    # ---- random policy
    def random_action(self):
        r, ids = self.rng, self.w.ids
        s = self.seq()
        choices = [
            (12, lambda: self.kill(s.id if s and r.random() < 0.6 else r.choice(ids), wipe=r.random() < 0.1)),
            (8, lambda: [self.restart(m) for m in ids if not self.w.machines[m].alive]),
            (6, lambda: self.freeze(s.id if s and r.random() < 0.6 else r.choice(ids), r.uniform(2, 15))),
            (6, lambda: self.partition(*self.split())),
            (3, lambda: self.isolate(r.choice(ids))),
            (6, self.heal_net),
            (4, lambda: self.lossy(r.choice([0.1, 0.3, 0.6]), r.choice([0.05, 0.3]))),
            (3, lambda: self.lossy(0.01, 0.01)),
            (3, lambda: self.remote_down(r.uniform(3, 30))),
            (3, lambda: self.ambiguous(r.choice([0.0, 0.3, 0.8]))),
            (3, lambda: self.skew(r.choice(ids), r.choice([0.3, 1.0, 3.0]))),
            (10, lambda: self.same_unit(r.sample(ids, r.randint(2, 3)))),
            (5, lambda: self.rename_vs_call(*r.sample(ids, 2))),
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

    def split(self):
        ids = list(self.w.ids)
        self.rng.shuffle(ids)
        k = self.rng.randint(1, 2)
        return set(ids[:k]), set(ids[k:])

    def heal_all(self):
        self.say("=== chaos over: heal everything, restart everyone, stop new work ===")
        self.w.generating = False
        self.w.partition, self.w.isolated = None, set()
        self.w.drop, self.w.dup, self.w.ambiguous, self.w.remote_up = 0.01, 0.01, 0.0, True
        self.w.hooks.clear()
        for m in self.w.machines.values():
            m.skew = 1.0
            m.frozen = False
            if not m.alive:
                self.restart(m.id)


def run_fuzz(seed, verbose=False):
    w = World(seed, log=verbose)
    c = Chaos(w, random.Random(seed * 7 + 1))
    t = 5.0
    while t < CHAOS_END:
        w.at(t - w.t, c.random_action) if False else None
        t += c.rng.uniform(2, 6)
        w.run(t)
        c.random_action()
    w.run(CHAOS_END)
    c.heal_all()
    w.run(CHAOS_END + QUIET)
    return w, invariants(w)


if __name__ == '__main__':
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 50
    fails = 0
    for seed in range(n):
        w, bad = run_fuzz(seed)
        if bad:
            fails += 1
            print(seed, bad[:4])
    print(f"{n - fails}/{n} seeds passed")
