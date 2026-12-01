"""HANDOFF task 13: graph-aware claims versus plain claims on a larger, more connected codebase.

    export PYTHONHASHSEED=0
    python3 graph_exp.py 20 calm        # 20 seeds, no faults
    python3 graph_exp.py 20 chaos       # 20 seeds, with the chaos agent
    python3 graph_exp.py 20 calm heavy  # long edits: many more overlap

Same simulator, same protocol, same scripted agents and workload; only the rule an agent uses to decide whether to
start an edit changes:
  none    no claims at all
  plain   an agent announces the functions it will edit and does not start an edit that overlaps another agent's claim
  graph   as plain, but it also refuses an edit whose change set touches, is called by, or calls a function another
          agent has claimed, and one that would call a function another agent is editing

Workload (identical in every mode, same seeds): 150 functions with hub-heavy calls, 5 agents, 65% modify (and add a
call), 15% add, 20% rename of a function that has callers. A rename rewrites every caller, so it overlaps many edits.
"""
import sys, json, random, statistics
import sim
from sim import World, H
from chaos import Chaos, invariants, CHAOS_END, QUIET

N_FUNCS = 150
WORK = (4, 12)            # seconds an agent spends on one edit; `heavy` makes edits long, so more of them overlap
MODES = ['none', 'plain', 'graph']


def big_tree(rng):
    t, degree = {}, {}
    for i in range(N_FUNCS):
        name = f"u{i:03d}"
        prev = list(t)
        calls = ()
        if prev:
            k = min(len(prev), rng.randint(1, 4))
            pool, weights = prev, [degree[p] + 1 for p in prev]       # preferential attachment: some hubs
            calls = tuple(sorted(set(rng.choices(pool, weights, k=k))))
        for c in calls:
            degree[c] += 1
        degree[name] = 0
        t[name] = (calls, 'b0')
    return t


sim.initial_tree = big_tree


def callers(view, u):
    return {x for x, (c, _) in view.items() if u in c}


def neighbours(view, u):
    return set(view[u][0]) | callers(view, u)


class ScriptedBrain:
    """Stands in for a model: decides the next edit for a machine, honouring claims according to `mode`."""
    def __init__(self, w, mode, seed):
        self.w, self.mode = w, mode
        self.rng = {m: random.Random(seed * 1009 + i) for i, m in enumerate(w.ids)}
        self.stats = {'waits': 0, 'issued': 0}

    def propose(self, rng, view):
        """One candidate edit: (intent, edited units, depended-on units)."""
        units = sorted(view)
        weights = [len(callers(view, u)) + 1 for u in units]          # busy functions are edited more often
        u = rng.choices(units, weights)[0]
        r = rng.random()
        if r < 0.20 and callers(view, u):
            new = f"{u}r{rng.randrange(10 ** 6)}"
            edited = {u, new} | callers(view, u)
            return ('rename', u, new), edited, set()
        v = rng.choice(units)
        if r < 0.35:
            new = f"n{rng.randrange(10 ** 9)}"
            return ('add', new, (u, v), 'b'), {new}, {u, v}
        calls = tuple(sorted(set(view[u][0]) | {v}))
        return ('modify', u, calls, H(rng.random())), {u}, {v} - {u}

    def decide(self, mid, view, step):
        w, rng, m = self.w, self.rng[mid], self.w.machines[mid]
        claimed = {u for u, (by, until) in m.claims.items() if by != mid and until > w.t}
        for _ in range(12):
            intent, edited, deps = self.propose(rng, view)
            if self.mode == 'plain':
                ok = not (edited & claimed)
            elif self.mode == 'graph':
                near = set().union(*(neighbours(view, u) for u in edited if u in view)) if edited else set()
                ok = not ((edited | near | deps) & claimed)
            else:
                ok = True
            if ok:
                break
        else:
            self.stats['waits'] += 1
            return None, 1.0
        delay = rng.uniform(*WORK)
        if self.mode != 'none':
            until = w.t + delay + 10
            for u in edited:
                m.claims[u] = (mid, until)
            w.broadcast(mid, {'k': 'CLAIM', 'units': sorted(edited), 'until': until})
        self.stats['issued'] += 1
        return intent, delay


def run(seed, mode, chaos):
    w = World(seed)
    w.brain = ScriptedBrain(w, mode, seed)
    for mid in w.ids:
        w.machines[mid].profile = dict(name='g', rate=0.3, units=(1, 1), work=0, react=2, model=True)
    lat = {}
    orig = w.remote_handle

    def rh(src, msg, orig=orig):
        n = len(w.main)
        orig(src, msg)
        for c in w.main[n:]:
            ch = c['tr'].get('change')
            if ch in w.submit_time:
                lat[ch] = w.t - w.submit_time[ch]
    w.remote_handle = rh
    c = Chaos(w, random.Random(seed * 7 + 1))
    if chaos:
        t = 5.0
        while t < CHAOS_END:
            t += c.rng.uniform(2, 6)
            w.run(t)
            c.random_action()
    w.run(CHAOS_END)
    c.heal_all()
    w.run(CHAOS_END + QUIET + 60)
    bad = invariants(w)
    landed = len(w.main) - 1
    ls = sorted(lat.values())
    return {'bad': bad[:3], 'landed': landed, 'issued': w.brain.stats['issued'], 'waits': w.brain.stats['waits'],
            'rejects': w.stats['rejects'], 'conflicts': w.stats['conflicts'], 'ripple': w.stats['check_fail'],
            'abandoned': len(w.abandoned_truth), 'parked': len(w.parked),
            'p50': ls[len(ls) // 2] if ls else None, 'p95': ls[int(len(ls) * .95)] if ls else None}


def summarise(rows):
    med = lambda k: round(statistics.median(r[k] for r in rows if r[k] is not None), 2)
    tot = lambda k: sum(r[k] for r in rows)
    landed = max(tot('landed'), 1)
    return {'runs': len(rows), 'invariant_failures': sum(bool(r['bad']) for r in rows),
            'landed_per_run': round(tot('landed') / len(rows), 1), 'issued_per_run': round(tot('issued') / len(rows), 1),
            'waits_per_run': round(tot('waits') / len(rows), 1),
            'rejects_per_landed': round(tot('rejects') / landed, 3),
            'conflicts_per_landed': round(tot('conflicts') / landed, 3),
            'ripple_per_landed': round(tot('ripple') / landed, 3),
            'abandoned_per_run': round(tot('abandoned') / len(rows), 2),
            'median_p50_s': med('p50'), 'median_p95_s': med('p95')}


if __name__ == '__main__':
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 20
    chaos = (sys.argv[2] if len(sys.argv) > 2 else 'calm') == 'chaos'
    load = sys.argv[3] if len(sys.argv) > 3 else 'light'
    if load == 'heavy':
        WORK = (15, 45)
    res = {m: [run(s, m, chaos) for s in range(n)] for m in MODES}
    out = {m: summarise(rows) for m, rows in res.items()}
    for m, s in out.items():
        print(m, s)
    # paired by seed: how often is graph better than plain, on the same world?
    def better(k, a, b, lower=True):
        wins = sum((res[a][i][k] < res[b][i][k]) if lower else (res[a][i][k] > res[b][i][k]) for i in range(n))
        ties = sum(res[a][i][k] == res[b][i][k] for i in range(n))
        return f"{a} better on {wins}/{n} seeds ({ties} ties)"
    rate = lambda m, i, k: res[m][i][k] / max(res[m][i]['landed'], 1)
    paired = {}
    for k in ('rejects', 'ripple', 'conflicts'):
        wins = sum(rate('graph', i, k) < rate('plain', i, k) for i in range(n))
        ties = sum(rate('graph', i, k) == rate('plain', i, k) for i in range(n))
        paired[k + '_per_landed'] = f"graph lower than plain on {wins}/{n} seeds ({ties} ties)"
    paired['landed'] = better('landed', 'graph', 'plain', lower=False)
    print('paired graph vs plain:', paired)
    json.dump({'chaos': chaos, 'summary': out, 'paired': paired, 'runs': res}, open(f"graph_results_{'chaos' if chaos else 'calm'}_{load}.json", 'w'), indent=1)
