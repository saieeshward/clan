"""Work-graph study, stage 1 (see GRAPH-STUDY.md): can a graph rule predict which concurrent edits interfere?

    export PYTHONHASHSEED=0
    python3 graph_study.py pairs [trials]

No protocol, no network, no timing. Just: a codebase, five agents that each pick an edit from the same snapshot, an exact
oracle for which pairs of edits interfere, and the policies an agent could apply at the moment it starts.

Oracle (exact for this simulator): two edits interfere if applying them in either order makes the second patch fail to
apply ("conflict": same function changed) or makes the result fail the build check ("ripple": a call to a function that
no longer exists). That is what the sequencer would reject.
"""
import sys, json, random, statistics
from graph_exp import big_tree          # also installs the larger codebase in the simulator
from sim import build_edits, apply_patch, check, H

N_AGENTS = 5


def callers(view, u):
    return {x for x, (c, _) in view.items() if u in c}


def n1(view, u):
    return (set(view[u][0]) | callers(view, u)) if u in view else set()


def reach(view, units, hops):
    seen, frontier = set(units) & set(view), set(units) & set(view)
    for _ in range(hops):
        frontier = set().union(*(n1(view, u) for u in frontier)) - seen if frontier else set()
        seen |= frontier
    return seen


class Workload:
    """Edits drawn the way agents work: in focused areas, sometimes several related functions at once."""
    def __init__(self, hot_frac=None, p_focus=0.0, rename=0.2, add=0.15, feature=0.0, area_hops=2, area_cap=14):
        self.hot_frac, self.p_focus, self.rename, self.add, self.feature = hot_frac, p_focus, rename, add, feature
        self.area_hops, self.area_cap = area_hops, area_cap

    def hot_pool(self, view):
        units = sorted(view, key=lambda u: (-len(callers(view, u)), u))
        return units[:max(3, int(self.hot_frac * len(units)))] if self.hot_frac else units

    def area(self, view, rng):
        if not self.p_focus:
            return set()
        seed = rng.choice(self.hot_pool(view))
        a = sorted(reach(view, {seed}, self.area_hops))
        rng.shuffle(a)
        return set(a[:self.area_cap]) | {seed}

    def pick(self, view, rng, pool):
        pool = sorted(pool & set(view)) or sorted(view)
        return rng.choices(pool, [len(callers(view, u)) + 1 for u in pool])[0]

    def propose(self, view, rng, area):
        local = bool(area) and rng.random() < self.p_focus
        pool = area if local else set(view)
        u = self.pick(view, rng, pool)
        r = rng.random()
        v = self.pick(view, rng, pool if local and rng.random() < 0.8 else set(view))
        if r < self.rename and callers(view, u):
            return ('rename', u, f"{u}r{rng.randrange(10 ** 6)}")
        r -= self.rename
        if r < self.add:
            return ('add', f"n{rng.randrange(10 ** 9)}", (u, v), 'b')
        r -= self.add
        if r < self.feature and len(pool) >= 3:
            k = min(len(pool), rng.randint(2, 4))
            us = rng.sample(sorted(pool & set(view)) or sorted(view), k)
            return ('multi', [('modify', x, tuple(sorted(set(view[x][0]) | {self.pick(view, rng, pool)} - {x})), H(rng.random()))
                              for x in us])
        return ('modify', u, tuple(sorted(set(view[u][0]) | {v} - {u})), H(rng.random()))


def info(intent, view):
    """What the agent knows it will write (E) and read (D), from its snapshot."""
    kind = intent[0]
    if kind == 'multi':
        es, ds = zip(*(info(s, view) for s in intent[1]))
        return set().union(*es), set().union(*ds)
    if kind == 'modify':
        _, u, calls, _b = intent
        return {u}, set(calls) - set(view[u][0]) - {u}
    if kind == 'add':
        return {intent[1]}, set(intent[2])
    _, old, new = intent
    return {old, new} | callers(view, old), set()


def interferes(view, ix, iy):
    """Exact oracle. Returns None (no interference), 'conflict' or 'ripple'."""
    px, py = build_edits(ix, view), build_edits(iy, view)
    if not px or not py:
        return 'skip'
    found = None
    for a, b in ((px, py), (py, px)):
        t1 = apply_patch(view, a)
        if t1 is None:
            return 'skip'
        t2 = apply_patch(t1, b)
        if t2 is None:
            return 'conflict'
        if not check(t2):
            found = 'ripple'
    return found


# ---------------------------------------------------------------- policies: do they flag a pair?
def p_plain(x, y, view, hist):
    return bool(x[0] & y[0])


def p_reads(x, y, view, hist):
    return bool(x[0] & (y[0] | y[1]) or y[0] & (x[0] | x[1]))


def near(view, units, hops):
    return reach(view, units, hops)


def p_graph(hops):
    def f(x, y, view, hist):
        return bool((x[0] | near(view, x[0], hops) | x[1]) & y[0] or (y[0] | near(view, y[0], hops) | y[1]) & x[0])
    return f


def p_cochange(x, y, view, hist):
    co = hist['co']
    return bool(any(b in co.get(a, ()) for a in x[0] for b in y[0] | y[1]) or any(b in co.get(a, ()) for a in y[0] for b in x[0] | x[1]))


def either(*fs):
    return lambda x, y, view, hist: any(f(x, y, view, hist) for f in fs)


POLICIES = {
    'plain (edit sets overlap)': p_plain,
    'reads (+ announced dependencies)': p_reads,
    'graph 1-hop (as first experiment)': p_graph(1),
    'graph 2-hop': p_graph(2),
    'reads + co-edit history': either(p_reads, p_cochange),
    'reads + 1-hop + history': either(p_reads, p_graph(1), p_cochange),
}


def history(tree, wl, rng, n=60):
    """Warm up: apply n workload edits in sequence; remember which functions were edited together."""
    t, co = dict(tree), {}
    for _ in range(n):
        it = wl.propose(t, rng, wl.area(t, rng))
        p = build_edits(it, t)
        nt = apply_patch(t, p) if p else None
        if nt is None or not check(nt):
            continue
        us = {e[0] for e in p}
        for a in us:
            co.setdefault(a, set()).update(us - {a})
        t = nt
    return t, {'co': co}


def study(name, wl, trials, seed0=0):
    stat = {k: dict(tp=0, fp=0, fn=0, tn=0) for k in POLICIES}
    kinds = {'conflict': 0, 'ripple': 0, None: 0}
    missed_by_plain = 0
    caught = {k: 0 for k in POLICIES}
    pairs = 0
    for tr in range(trials):
        rng = random.Random(seed0 * 100003 + tr)
        view, hist = history(big_tree(rng), wl, rng)
        its = [wl.propose(view, rng, wl.area(view, rng)) for _ in range(N_AGENTS)]
        infos = [info(i, view) for i in its]
        for i in range(N_AGENTS):
            for j in range(i + 1, N_AGENTS):
                truth = interferes(view, its[i], its[j])
                if truth == 'skip':
                    continue
                pairs += 1
                kinds[truth] += 1
                flags = {k: f(infos[i], infos[j], view, hist) for k, f in POLICIES.items()}
                for k, fl in flags.items():
                    s = stat[k]
                    s['tp' if truth and fl else 'fn' if truth else 'fp' if fl else 'tn'] += 1
                if truth and not flags['plain (edit sets overlap)']:
                    missed_by_plain += 1
                    for k, fl in flags.items():
                        caught[k] += bool(fl)
    out = {'name': name, 'pairs': pairs, 'interfere_rate': round(1 - kinds[None] / pairs, 4),
           'conflict': kinds['conflict'], 'ripple': kinds['ripple'], 'missed_by_plain': missed_by_plain, 'policies': {}}
    for k, s in stat.items():
        flagged = s['tp'] + s['fp']
        out['policies'][k] = {'flag_rate': round(flagged / pairs, 4),
                              'recall': round(s['tp'] / max(s['tp'] + s['fn'], 1), 3),
                              'precision': round(s['tp'] / max(flagged, 1), 3),
                              'caught_of_missed_by_plain': f"{caught[k]}/{missed_by_plain}"}
    return out



# ---------------------------------------------------------------- stage 3: end to end in the simulator
import graph_exp
from sim import World
from chaos import Chaos, invariants, CHAOS_END, QUIET

def removed(intent, view):
    """Names this edit takes away: what a rename removes."""
    if intent[0] == 'rename':
        return {intent[1]}
    if intent[0] == 'multi':
        return set().union(*(removed(i, view) for i in intent[1])) if intent[1] else set()
    return set()


class Policy:
    """Decides whether an agent may start `cand` = (E, D, R) given the claims of the others."""
    def __init__(self, name, seed):
        self.name, self.seed = name, seed
        self.slack = 2.0 if name.endswith('-slack2') else 10.0
        self.base = name.split('-slack')[0]

    def perm(self, view, x):
        units = sorted(view)
        return units[int(H(x, self.seed)[:8], 16) % len(units)] if units else x

    def allows(self, cand, claims, view):
        E, D, R = cand
        base = self.base
        if base == 'none':
            return True
        for c in claims:
            if base == 'plain' and E & c['E']:
                return False
            if base == 'typed' and (E & c['E'] or R & c['D'] or c['R'] & D):
                return False
            if base in ('graph1', 'graph1-shuffled'):
                nb = near(view, E, 1) if base == 'graph1' else {self.perm(view, x) for x in near(view, E, 1)}
                if (E | nb | D) & c['E']:
                    return False
        return True


class Agents:
    """Scripted agents with a focus area, using the Workload of stage 1 and a claim policy."""
    def __init__(self, w, policy, wl, seed, work):
        self.w, self.policy, self.wl, self.work = w, policy, wl, work
        self.rng = {m: random.Random(seed * 1009 + i) for i, m in enumerate(w.ids)}
        self.area, self.left = {}, {}
        self.claims = []
        self.stats = {'waits': 0, 'issued': 0}

    def decide(self, mid, view, step):
        rng, w = self.rng[mid], self.w
        self.claims = [c for c in self.claims if c['until'] > w.t]
        others = [c for c in self.claims if c['by'] != mid and c['vis'] <= w.t]
        if self.left.get(mid, 0) <= 0:
            self.area[mid], self.left[mid] = self.wl.area(view, rng), 6
        self.left[mid] -= 1
        for _ in range(12):
            intent = self.wl.propose(view, rng, self.area[mid])
            E, D = info(intent, view)
            cand = (E, D, removed(intent, view))
            if self.policy.allows(cand, others, view):
                break
        else:
            self.stats['waits'] += 1
            return None, 1.0
        delay = rng.uniform(*self.work)
        if self.policy.base != 'none':
            self.claims.append({'by': mid, 'E': E, 'D': D, 'R': cand[2], 'until': w.t + delay + self.policy.slack,
                                'vis': w.t + rng.uniform(0.03, 0.15)})
        self.stats['issued'] += 1
        return intent, delay


def run_e2e(seed, policy_name, wl, chaos, work):
    w = World(seed)
    pol = Policy(policy_name, seed)
    w.brain = Agents(w, pol, wl, seed, work)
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
    ls = sorted(lat.values())
    return {'bad': invariants(w)[:2], 'landed': len(w.main) - 1, 'issued': w.brain.stats['issued'],
            'waits': w.brain.stats['waits'], 'rejects': w.stats['rejects'], 'conflicts': w.stats['conflicts'],
            'ripple': w.stats['check_fail'], 'abandoned': len(w.abandoned_truth),
            'p95': ls[int(len(ls) * .95)] if ls else None}


def boot(diffs, reps=4000, seed=1):
    r = random.Random(seed)
    n = len(diffs)
    ms = sorted(sum(diffs[r.randrange(n)] for _ in range(n)) / n for _ in range(reps))
    return ms[int(reps * .025)], ms[int(reps * .975)]


E2E_POLICIES = ['none', 'plain', 'graph1', 'graph1-shuffled', 'typed', 'typed-slack2']


def e2e(n, cfgname, chaos, work):
    wl = Workload(**CONFIGS[cfgname])
    rows = {p: [run_e2e(s, p, wl, chaos, work) for s in range(n)] for p in E2E_POLICIES}
    print(f"\n== end to end: {cfgname}; {'chaos' if chaos else 'calm'}; edit time {work[0]}-{work[1]} s; {n} paired seeds; "
          f"invariant failures: {sum(bool(r['bad']) for p in rows.values() for r in p)}")
    rate = lambda r, k: r[k] / max(r['landed'], 1)
    print(f"   {'policy':16s} {'landed/run':>10s} {'issued/run':>10s} {'waits/run':>9s} {'rejects/landed':>14s} {'conflict/landed':>15s} {'ripple/landed':>13s}")
    for p, rs in rows.items():
        t = lambda k: sum(r[k] for r in rs)
        L = max(t('landed'), 1)
        print(f"   {p:16s} {t('landed') / n:10.1f} {t('issued') / n:10.1f} {t('waits') / n:9.1f} {t('rejects') / L:14.4f} {t('conflicts') / L:15.4f} {t('ripple') / L:13.4f}")
    print("   paired difference versus plain (mean over seeds, 95% bootstrap interval); negative rejects = better")
    for p in E2E_POLICIES:
        if p == 'plain':
            continue
        d_rej = [rate(a, 'rejects') - rate(b, 'rejects') for a, b in zip(rows[p], rows['plain'])]
        d_land = [(a['landed'] - b['landed']) / max(b['landed'], 1) for a, b in zip(rows[p], rows['plain'])]
        lo, hi = boot(d_rej)
        lo2, hi2 = boot(d_land)
        print(f"   {p:16s} rejects/landed {sum(d_rej) / n:+.4f} [{lo:+.4f}, {hi:+.4f}]   landed {100 * sum(d_land) / n:+.1f}% [{100 * lo2:+.1f}, {100 * hi2:+.1f}]")
    return rows


# ---------------------------------------------------------------- steering: choose which pending task to do next
def typed_clash(a, b):
    """a, b = (E, D, R): same function written, or one removes what the other depends on."""
    return bool(a[0] & b[0] or a[2] & b[1] or b[2] & a[1])


class BacklogAgents:
    """Each agent has a fixed backlog of tasks in its focus area. Blocked tasks wait; they are never thrown away."""
    def __init__(self, w, gate, steer, wl, seed, work, backlog=12):
        self.w, self.gate, self.steer, self.work, self.seed = w, gate, steer, work, seed
        self.rng = {m: random.Random(seed * 1009 + i) for i, m in enumerate(w.ids)}
        view0 = w.main[0]['tree']
        self.backlog = {}
        for m in w.ids:
            area = wl.area(view0, self.rng[m])
            self.backlog[m] = [wl.propose(view0, self.rng[m], area) for _ in range(backlog)]
        self.claims = []
        self.stats = {'waits': 0, 'issued': 0, 'dropped': 0}
        self.last_issue = 0.0

    def live(self, mid, view, count_drops=False):
        out = []
        for it in self.backlog[mid]:
            try:
                E, D = info(it, view)
            except KeyError:                      # its target was renamed or removed since the plan was made
                if count_drops:
                    self.stats['dropped'] += 1
                continue
            out.append((it, E, D, removed(it, view)))
        return out

    def risk(self, x, planned, view):
        E, D, R = x[1], x[2], x[3]
        kind = self.steer.replace('-hi', '')
        if kind == 'planned':
            return sum(typed_clash((E, D, R), p) for p in planned)
        nb = near(view, E, 1)
        if kind == 'graph1-shuffled':
            units = sorted(view)
            nb = {units[int(H(u, self.seed)[:8], 16) % len(units)] for u in nb}
        return sum(bool((E | nb | D) & p[0]) for p in planned)

    def decide(self, mid, view, step):
        w = self.w
        live = self.live(mid, view, count_drops=True)
        self.backlog[mid] = [x[0] for x in live]
        if not live:
            return None, 5.0
        self.claims = [c for c in self.claims if c['until'] > w.t]
        others = [c for c in self.claims if c['by'] != mid and c['vis'] <= w.t]
        allowed = [x for x in live if self.gate.allows((x[1], x[2], x[3]), others, view)]
        if not allowed:
            self.stats['waits'] += 1
            return None, 1.0
        if self.steer == 'fifo':
            pick = allowed[0]
        else:
            planned = [(x[1], x[2], x[3]) for m in w.ids if m != mid for x in self.live(m, view)]
            sign = -1 if self.steer.endswith('-hi') else 1          # '-hi': most contended task first (exploratory)
            pick = min(allowed, key=lambda x: (sign * self.risk(x, planned, view), live.index(x)))
        self.backlog[mid] = [x[0] for x in live if x is not pick]
        rng = self.rng[mid]
        delay = rng.uniform(*self.work)
        if self.gate.base != 'none':
            self.claims.append({'by': mid, 'E': pick[1], 'D': pick[2], 'R': pick[3], 'until': w.t + delay + self.gate.slack,
                                'vis': w.t + rng.uniform(0.03, 0.15)})
        self.stats['issued'] += 1
        self.last_issue = max(self.last_issue, w.t + delay)
        return pick[0], delay


STEER_VARIANTS = {
    'none': ('none', 'fifo'), 'plain-fifo': ('plain', 'fifo'), 'typed-fifo': ('typed', 'fifo'),
    'typed+steer-planned': ('typed', 'planned'), 'typed+steer-graph1': ('typed', 'graph1'),
    'typed+steer-graph1-shuffled': ('typed', 'graph1-shuffled'),
    # exploratory, added after a 3-seed smoke test: most contended task first. Confirm on fresh seeds before believing it.
    'typed+steer-planned-hi': ('typed', 'planned-hi'), 'typed+steer-graph1-hi': ('typed', 'graph1-hi'),
}


def run_steer(seed, variant, wl, work):
    gate_name, steer = STEER_VARIANTS[variant]
    w = World(seed)
    w.brain = BacklogAgents(w, Policy(gate_name, seed), steer, wl, seed, work)
    for mid in w.ids:
        w.machines[mid].profile = dict(name='g', rate=0.3, units=(1, 1), work=0, react=2, model=True)
    w.run(CHAOS_END + QUIET + 60)
    st = w.brain.stats
    return {'bad': invariants(w)[:2], 'landed': len(w.main) - 1, 'issued': st['issued'], 'waits': st['waits'],
            'dropped': st['dropped'], 'rejects': w.stats['rejects'], 'ripple': w.stats['check_fail'],
            'conflicts': w.stats['conflicts'], 'abandoned': len(w.abandoned_truth), 'makespan': w.brain.last_issue}


def steer_study(n, cfgname, work, seed0=0):
    wl = Workload(**CONFIGS[cfgname])
    rows = {v: [run_steer(s, v, wl, work) for s in range(seed0, seed0 + n)] for v in STEER_VARIANTS}
    print(f"\n== steering: {cfgname}; calm; edit time {work[0]}-{work[1]} s; backlog 12 per agent; {n} paired seeds; "
          f"invariant failures: {sum(bool(r['bad']) for p in rows.values() for r in p)}")
    print(f"   {'variant':30s} {'issued':>6s} {'landed':>6s} {'makespan':>9s} {'waits':>6s} {'rej/landed':>10s} {'ripple':>7s} {'aband':>6s} {'dropped':>7s}")
    for v, rs in rows.items():
        t = lambda k: sum(r[k] for r in rs) / n
        L = max(sum(r['landed'] for r in rs), 1)
        print(f"   {v:30s} {t('issued'):6.1f} {t('landed'):6.1f} {t('makespan'):9.1f} {t('waits'):6.1f} {sum(r['rejects'] for r in rs) / L:10.4f} "
              f"{sum(r['ripple'] for r in rs) / L:7.4f} {t('abandoned'):6.2f} {t('dropped'):7.2f}")
    rate = lambda r: r['rejects'] / max(r['landed'], 1)
    print("   makespan if each rebuild after a reject costs the agent c seconds (approximation: makespan + c * rejects / 5 agents):")
    for v, rs in rows.items():
        adj = [sum(r['makespan'] + c * r['rejects'] / 5 for r in rs) / n for c in (0, 5, 20, 60)]
        print(f"   {v:30s} c=0: {adj[0]:6.1f}   c=5: {adj[1]:6.1f}   c=20: {adj[2]:6.1f}   c=60: {adj[3]:6.1f}")
    print("   work that did not happen: tasks dropped (target vanished) plus abandoned, and landed changes per 100 s of makespan:")
    for v, rs in rows.items():
        print(f"   {v:30s} lost {sum(r['dropped'] + r['abandoned'] for r in rs) / n:5.2f} per run   landed per 100 s {sum(100 * r['landed'] / r['makespan'] for r in rs) / n:6.2f}")
    print("   paired difference versus typed-fifo (mean over seeds, 95% bootstrap interval); negative = better, except landed/100 s where positive = better")
    for v in STEER_VARIANTS:
        if v == 'typed-fifo':
            continue
        d_rej = [rate(a) - rate(b) for a, b in zip(rows[v], rows['typed-fifo'])]
        d_mk = [a['makespan'] - b['makespan'] for a, b in zip(rows[v], rows['typed-fifo'])]
        lo, hi = boot(d_rej)
        lo2, hi2 = boot(d_mk)
        d_tp = [100 * a['landed'] / a['makespan'] - 100 * b['landed'] / b['makespan'] for a, b in zip(rows[v], rows['typed-fifo'])]
        lo3, hi3 = boot(d_tp)
        print(f"   {v:30s} rejects/landed {sum(d_rej) / n:+.4f} [{lo:+.4f}, {hi:+.4f}]   makespan {sum(d_mk) / n:+.1f}s [{lo2:+.1f}, {hi2:+.1f}]   landed/100s {sum(d_tp) / n:+.2f} [{lo3:+.2f}, {hi3:+.2f}]")
    return rows

CONFIGS = {
    'uniform (as in graph_exp.py)': dict(hot_frac=None, p_focus=0.0, rename=0.2, add=0.15, feature=0.0),
    'clustered': dict(hot_frac=0.15, p_focus=0.7, rename=0.2, add=0.15, feature=0.3),
    'clustered, rename-heavy': dict(hot_frac=0.15, p_focus=0.7, rename=0.4, add=0.15, feature=0.2),
    'tightly clustered': dict(hot_frac=0.05, p_focus=0.8, rename=0.2, add=0.15, feature=0.3),
}


def show(res):
    print(f"\n== {res['name']}: {res['pairs']} concurrent pairs, {res['interfere_rate']:.1%} interfere "
          f"({res['conflict']} same-function conflicts, {res['ripple']} ripple); plain misses {res['missed_by_plain']}")
    for k, s in res['policies'].items():
        print(f"   {k:38s} flags {s['flag_rate']:6.1%} of pairs | recall {s['recall']:.3f} | precision {s['precision']:.3f} "
              f"| of the pairs plain misses, catches {s['caught_of_missed_by_plain']}")


if __name__ == '__main__':
    cmd = sys.argv[1] if len(sys.argv) > 1 else 'pairs'
    if cmd == 'pairs':
        trials = int(sys.argv[2]) if len(sys.argv) > 2 else 400
        allres = []
        for name, kw in CONFIGS.items():
            r = study(name, Workload(**kw), trials)
            allres.append(r)
            show(r)
        json.dump(allres, open('graph_study_pairs.json', 'w'), indent=1)
    elif cmd == 'steer':
        n = int(sys.argv[2]); cfg = sys.argv[3]; seed0 = int(sys.argv[4]) if len(sys.argv) > 4 else 0
        res = steer_study(n, cfg, (4, 12), seed0)
        json.dump(res, open(f"graph_study_steer_{cfg.split(',')[0].replace(' ', '_')}_{seed0}.json", 'w'), indent=1)
    elif cmd == 'e2e':
        n = int(sys.argv[2]); cfg = sys.argv[3]; chaos = sys.argv[4] == 'chaos'
        work = (15, 45) if (len(sys.argv) > 5 and sys.argv[5] == 'heavy') else (4, 12)
        res = e2e(n, cfg, chaos, work)
        json.dump(res, open(f"graph_study_e2e_{cfg.split(',')[0].replace(' ', '_')}_{sys.argv[4]}.json", 'w'), indent=1)
