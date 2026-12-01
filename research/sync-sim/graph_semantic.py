"""Work-graph study, part 2 (see GRAPH-STUDY.md): hidden semantic coupling, knowledge graphs, history graphs, hybrids,
and allocation by graph partitioning.

    export PYTHONHASHSEED=0
    python3 graph_semantic.py pairs [trials]                    # which signal predicts semantic conflicts
    python3 graph_semantic.py gate N [key=value ...]            # end to end, gating policies, paired seeds
    python3 graph_semantic.py alloc N [key=value ...]           # task allocation by graph partitioning

Nothing here changes sim.py or the protocol. Semantic conflicts are ground truth the agents cannot see directly: two changes
whose [start, land] windows overlap and that clash on a hidden shared resource. They are counted after the run.
"""
import sys, json, random, statistics
import graph_exp                                   # installs the 150-function codebase
import sim
from sim import World, H
from chaos import invariants, CHAOS_END, QUIET
from graph_study import Workload, info, removed, near, reach, boot, typed_clash

N_RES = 25
DEFAULTS = dict(res_corr=0.5, kg_recall=0.7, kg_false=0.1, p_state=0.8, hist_n=100, tangle=0.2, res_feature=0.5, hidden=0.0, work=(4, 12), backlog=12)


# ------------------------------------------------------------------ ground truth: hidden resources
def make_resources(view, rng, res_corr, write_frac=0.25):
    units = sorted(view)
    res = {u: {} for u in units}
    for i in range(N_RES):
        r = f"r{i:02d}"
        seed = rng.choice(units)
        nb = sorted(reach(view, {seed}, 2))
        users = {seed}
        for _ in range(rng.randint(3, 8) * 3):
            if len(users) >= rng.randint(3, 8):
                break
            users.add(rng.choice(nb if (rng.random() < res_corr and len(nb) > 1) else units))
        writers = set(rng.sample(sorted(users), max(1, int(len(users) * write_frac))))
        for u in users:
            res[u][r] = 'w' if u in writers else 'r'
    return res


def fprint(intent, src):
    """Behavioural footprint of an intent: resource -> 'chg' (changes a contract it writes) or 'use'."""
    k = intent[0]
    if k == 'multi':
        out = {}
        for s in intent[1]:
            for r, m in fprint(s, src).items():
                out[r] = 'chg' if 'chg' in (m, out.get(r)) else 'use'
        return out
    if k == 'modify':
        return {r: ('chg' if m == 'w' else 'use') for r, m in src.get(intent[1], {}).items()}
    if k == 'add':
        return {r: 'use' for r in src.get(intent[2][0] if intent[2] else None, {})}
    return {}


def fp_clash(a, b):
    return any(r in b and (a[r] == 'chg' or b[r] == 'chg') for r in a)


def register(intent, src):
    """New names carry their resources with them: an added function uses its callee's, a rename keeps the old ones."""
    k = intent[0]
    if k == 'multi':
        for s in intent[1]:
            register(s, src)
    elif k == 'add':
        src[intent[1]] = {r: 'r' for r in src.get(intent[2][0] if intent[2] else None, {})}
    elif k == 'rename':
        src[intent[2]] = dict(src.get(intent[1], {}))


def units_of(intent):
    k = intent[0]
    if k == 'multi':
        return set().union(*(units_of(s) for s in intent[1])) if intent[1] else set()
    if k == 'modify':
        return {intent[1]}
    if k == 'add':
        return {intent[1]}
    return {intent[1], intent[2]}


class SemWorkload(Workload):
    """The stage-1 workload plus feature tasks that edit several functions sharing a resource."""
    def propose_sem(self, view, rng, area, users, res_feature):
        if rng.random() < res_feature and users:
            rs = sorted({r for u in (area or []) for r in users_of(users, u)}) or sorted(users)
            r = rng.choice(rs)
            cands = [u for u in sorted(users[r]) if u in view]
            if len(cands) >= 2:
                us = rng.sample(cands, min(len(cands), rng.randint(2, 3)))
                return ('multi', [('modify', x, tuple(sorted(set(view[x][0]) | {self.pick(view, rng, set(view))} - {x})), H(rng.random())) for x in us])
        return self.propose(view, rng, area)


def users_of(users, u):
    return [r for r, us in users.items() if u in us]


# ------------------------------------------------------------------ the signals an agent or system could have
class Signals:
    def __init__(self, view0, res, params, seed, wl):
        rng = random.Random(seed * 31337 + 7)
        self.res, self.p = res, params
        # `hidden`: a share of the true couplings is undocumented, invisible to both what an agent states and the
        # knowledge graph. Only behaviour (history) and ground truth see them.
        hrng2 = random.Random(seed * 2718 + 1)
        hid = {(u, r) for u, rs in res.items() for r in rs if params['hidden'] > 0 and hrng2.random() < params['hidden']}
        self.visible = {u: {r: m for r, m in rs.items() if (u, r) not in hid} for u, rs in res.items()}
        self.kg = {}
        for u, rs in self.visible.items():
            kept = {r: m for r, m in rs.items() if rng.random() < params['kg_recall']}
            if rng.random() < params['kg_false']:
                kept[f"r{rng.randrange(N_RES):02d}"] = 'r'
            self.kg[u] = kept
        units = sorted(view0)
        perm = units[:]
        rng.shuffle(perm)
        self.perm = dict(zip(units, perm))                         # relabelling for the shuffled controls
        users = {}
        for u, rs in res.items():
            for r in rs:
                users.setdefault(r, set()).add(u)
        self.users = users
        self.co = {}
        hrng = random.Random(seed * 99991 + 3)
        for _ in range(params['hist_n']):                          # prior history, with tangled commits
            it = wl.propose_sem(view0, hrng, wl.area(view0, hrng), users, params['res_feature'])
            us = set(units_of(it)) & set(view0)
            if hrng.random() < params['tangle']:
                us |= set(hrng.sample(units, 2))
            self.add_commit(us)
        self.seen = 1

    def add_commit(self, us):
        for a in us:
            row = self.co.setdefault(a, {})
            for b in us:
                if a != b:
                    row[b] = row.get(b, 0) + 1

    def refresh(self, w):
        for c in w.main[self.seen:]:
            ed = c['tr'].get('edits')
            if ed:
                self.add_commit({e[0] for e in ed})
        self.seen = len(w.main)

    def lineage(self, ea, eb, shuffled=False):
        m = (lambda x: self.perm.get(x, x)) if shuffled else (lambda x: x)
        return any(self.co.get(m(a), {}).get(m(b), 0) >= 1 for a in ea for b in eb)


def candidate(intent, view, sg, rng, res, stated_rng):
    E, D = info(intent, view)
    truth = fprint(intent, res)
    seen = fprint(intent, sg.visible)
    return {'intent': intent, 'E': E, 'D': D, 'R': removed(intent, view), 'F': truth,
            'S': {r: m for r, m in seen.items() if stated_rng.random() < sg.p['p_state']},
            'K': fprint(intent, sg.kg), 'Ks': fprint(intent, {u: sg.kg.get(sg.perm.get(u, u), {}) for u in set(sg.kg) | set(res)})}


def clash(name, a, b, view, sg):
    """Would policy `name` stop candidate a from starting while claim b is in flight (or the reverse)?"""
    parts = name.split('+')
    if typed_clash((a['E'], a['D'], a['R']), (b['E'], b['D'], b['R'])):
        return True
    for p in parts[1:]:
        if p == 'stated' and fp_clash(a['S'], b['S']):
            return True
        if p == 'kg' and fp_clash(a['K'], b['K']):
            return True
        if p == 'kg-shuffled' and fp_clash(a['Ks'], b['Ks']):
            return True
        if p == 'oracle' and fp_clash(a['F'], b['F']):
            return True
        if p == 'lineage' and sg.lineage(a['E'], b['E']):
            return True
        if p == 'lineage-shuffled' and sg.lineage(a['E'], b['E'], True):
            return True
        if p == 'call1' and ((a['E'] | near(view, a['E'], 1) | a['D']) & b['E']):
            return True
    return False


# ------------------------------------------------------------------ one end-to-end run
def communities(edges_nodes):
    import networkx as nx
    g = nx.Graph()
    g.add_nodes_from(edges_nodes[0])
    g.add_edges_from(edges_nodes[1])
    return [set(c) for c in nx.algorithms.community.greedy_modularity_communities(g)]


def allocate(method, tasks, view0, res, sg, n_agents):
    """tasks: list of intents. Returns a list of n_agents task lists."""
    if method == 'random':
        out = [[] for _ in range(n_agents)]
        order = sorted(range(len(tasks)), key=lambda i: H(i, 'alloc'))
        for k, i in enumerate(order):
            out[k % n_agents].append(tasks[i])
        return out
    nodes, edges = set(view0), set()
    for u, (calls, _b) in view0.items():
        edges |= {(u, c) for c in calls}
    if method in ('kg', 'oracle'):
        src = sg.kg if method == 'kg' else res
        for u, rs in src.items():
            for r in rs:
                nodes.add('@' + r)
                edges.add((u, '@' + r))
    comm = communities((nodes, edges))
    where = {}
    for i, c in enumerate(comm):
        for u in c:
            where[u] = i
    groups = {}
    for t in tasks:
        u = sorted(units_of(t))[0]
        groups.setdefault(where.get(u, -1), []).append(t)
    out = [[] for _ in range(n_agents)]
    for _, ts in sorted(groups.items(), key=lambda kv: -len(kv[1])):
        min(out, key=len).extend(ts)                                # whole community to the least loaded agent
    return out


class SemAgents:
    def __init__(self, w, policy, wl, seed, params, alloc=None):
        self.w, self.policy, self.p = w, policy, params
        view0 = w.main[0]['tree']
        res_rng = random.Random(seed * 424243 + 1)
        self.res = make_resources(view0, res_rng, params['res_corr'])
        self.sg = Signals(view0, self.res, params, seed, wl)
        self.rng = {m: random.Random(seed * 1009 + i) for i, m in enumerate(w.ids)}
        self.stated = random.Random(seed * 555 + 9)
        n = params['backlog']
        tasks = []
        for m in w.ids:
            area = wl.area(view0, self.rng[m])
            for _ in range(n):
                tasks.append((m, wl.propose_sem(view0, self.rng[m], area, self.sg.users, params['res_feature'])))
        if alloc:
            lists = allocate(alloc, [t for _, t in tasks], view0, self.res, self.sg, len(w.ids))
            self.backlog = dict(zip(w.ids, lists))
        else:
            self.backlog = {m: [t for mm, t in tasks if mm == m] for m in w.ids}
        for ts in self.backlog.values():
            for t in ts:
                register(t, self.res)
                register(t, self.sg.kg)
                register(t, self.sg.visible)
        self.claims, self.reg = [], {}
        self.stats = {'waits': 0, 'issued': 0, 'dropped': 0}
        self.last_issue = 0.0

    def decide(self, mid, view, step):
        w, sg = self.w, self.sg
        sg.refresh(w)
        live = []
        for it in self.backlog[mid]:
            try:
                live.append(candidate(it, view, sg, self.rng[mid], self.res, self.stated))
            except KeyError:
                self.stats['dropped'] += 1
        self.backlog[mid] = [c['intent'] for c in live]
        if not live:
            return None, 5.0
        self.claims = [c for c in self.claims if c['until'] > w.t]
        others = [c for c in self.claims if c['by'] != mid and c['vis'] <= w.t]
        base, _, soft = self.policy.partition('|')           # '|soft...': history orders the work, it never blocks
        allowed = [c for c in live if base == 'none' or not any(clash(base if base != 'plain' else 'typed', c, o, view, sg) if base != 'plain' else bool(c['E'] & o['E']) for o in others)]
        if not allowed:
            self.stats['waits'] += 1
            return None, 1.0
        pick = allowed[0]
        if soft:
            planned = []
            for m in w.ids:
                if m != mid:
                    for it in self.backlog[m]:
                        try:
                            planned.append(info(it, view)[0])
                        except KeyError:
                            pass
            shuffled = 'shuffled' in soft
            sign = -1 if '-hi' in soft else 1                # '-hi': the most history-linked task first
            pick = min(allowed, key=lambda c: (sign * sum(sg.lineage(c['E'], e, shuffled) for e in planned), allowed.index(c)))
        self.backlog[mid] = [c['intent'] for c in live if c is not pick]
        rng = self.rng[mid]
        delay = rng.uniform(*self.p['work'])
        if base != 'none':
            self.claims.append(dict(pick, by=mid, until=w.t + delay + 10.0, vis=w.t + rng.uniform(0.03, 0.15)))
        self.reg[id(pick['intent'])] = {'mid': mid, 'start': w.t, 'F': pick['F'], 'cid': None}
        self.stats['issued'] += 1
        self.last_issue = max(self.last_issue, w.t + delay)
        return pick['intent'], delay


def run_sem(seed, policy, params, wl, alloc=None):
    w = World(seed)
    ag = SemAgents(w, policy, wl, seed, params, alloc)
    w.brain = ag
    for mid in w.ids:
        w.machines[mid].profile = dict(name='g', rate=0.3, units=(1, 1), work=0, react=2, model=True)
    orig_mc = sim.Machine.make_change

    def mc(self, intent=None, base_view=None):
        cid = orig_mc(self, intent, base_view)
        if cid is not None and intent is not None and id(intent) in ag.reg:
            ag.reg[id(intent)]['cid'] = cid
        return cid
    sim.Machine.make_change = mc
    landed_at = {}
    orig_rh = w.remote_handle

    def rh(src, msg, orig=orig_rh):
        n = len(w.main)
        orig(src, msg)
        for c in w.main[n:]:
            ch = c['tr'].get('change')
            if ch:
                landed_at.setdefault(ch, w.t)
    w.remote_handle = rh
    try:
        w.run(CHAOS_END + QUIET + 60)
    finally:
        sim.Machine.make_change = orig_mc
    recs = [r for r in ag.reg.values() if r['cid'] in landed_at]
    sem = 0
    for i in range(len(recs)):
        for j in range(i + 1, len(recs)):
            a, b = recs[i], recs[j]
            if a['mid'] == b['mid']:
                continue
            if landed_at[a['cid']] < b['start'] or landed_at[b['cid']] < a['start']:
                continue
            sem += fp_clash(a['F'], b['F'])
    landed = len(w.main) - 1
    return {'bad': invariants(w)[:2], 'landed': landed, 'issued': ag.stats['issued'], 'waits': ag.stats['waits'],
            'dropped': ag.stats['dropped'], 'rejects': w.stats['rejects'], 'sem': sem, 'makespan': ag.last_issue}


# ------------------------------------------------------------------ stage 1: prediction on concurrent pairs
def pairs(trials, params):
    wl = SemWorkload(hot_frac=0.15, p_focus=0.7, rename=0.2, add=0.15, feature=0.0)
    names = ['typed', 'typed+stated', 'typed+call1', 'typed+kg', 'typed+lineage', 'typed+stated+kg', 'typed+stated+kg+lineage',
             'typed+kg-shuffled', 'typed+lineage-shuffled', 'typed+oracle']
    stat = {n: dict(tp=0, fp=0, fn=0, tn=0) for n in names}
    npairs = nconf = 0
    for tr in range(trials):
        w = World(tr)
        view = w.main[0]['tree']
        res = make_resources(view, random.Random(tr * 424243 + 1), params['res_corr'])
        sg = Signals(view, res, params, tr, wl)
        rng = random.Random(tr * 77 + 5)
        st = random.Random(tr * 11 + 2)
        cands = []
        for _ in range(5):
            area = wl.area(view, rng)
            it = wl.propose_sem(view, rng, area, sg.users, params['res_feature'])
            cands.append(candidate(it, view, sg, rng, res, st))
        for i in range(5):
            for j in range(i + 1, 5):
                truth = fp_clash(cands[i]['F'], cands[j]['F'])
                npairs += 1
                nconf += truth
                for n in names:
                    f = clash(n, cands[i], cands[j], view, sg)
                    stat[n]['tp' if truth and f else 'fn' if truth else 'fp' if f else 'tn'] += 1
    print(f"\n== prediction of hidden semantic conflicts: {npairs} concurrent pairs, {nconf} ({nconf / npairs:.1%}) clash on a hidden resource; params {params}")
    out = {}
    for n, s in stat.items():
        fl = s['tp'] + s['fp']
        rec, prec = s['tp'] / max(s['tp'] + s['fn'], 1), s['tp'] / max(fl, 1)
        out[n] = dict(flag=fl / npairs, recall=rec, precision=prec)
        print(f"   {n:28s} flags {fl / npairs:6.1%} of pairs | recall {rec:.3f} | precision {prec:.3f}")
    return out


# ------------------------------------------------------------------ stage 3: end to end, paired seeds
def report(rows, n, title, base):
    print(f"\n== {title}; {n} paired seeds; invariant failures: {sum(bool(r['bad']) for p in rows.values() for r in p)}")
    print(f"   {'policy':30s} {'landed':>6s} {'makespan':>8s} {'waits':>6s} {'rej/landed':>10s} {'sem/landed':>10s} {'landed/100s':>11s}")
    for p, rs in rows.items():
        t = lambda k: sum(r[k] for r in rs) / n
        L = max(sum(r['landed'] for r in rs), 1)
        print(f"   {p:30s} {t('landed'):6.1f} {t('makespan'):8.1f} {t('waits'):6.1f} {sum(r['rejects'] for r in rs) / L:10.4f} "
              f"{sum(r['sem'] for r in rs) / L:10.4f} {sum(100 * r['landed'] / r['makespan'] for r in rs) / n:11.2f}")
    print(f"   paired difference versus {base} (mean, 95% bootstrap interval); sem and cost: negative = better")
    for p in rows:
        if p == base:
            continue
        pairs_ = list(zip(rows[p], rows[base]))
        d_sem = [a['sem'] / max(a['landed'], 1) - b['sem'] / max(b['landed'], 1) for a, b in pairs_]
        d_c60 = [(a['makespan'] + 60 * a['sem'] / 5) - (b['makespan'] + 60 * b['sem'] / 5) for a, b in pairs_]
        d_tp = [100 * a['landed'] / a['makespan'] - 100 * b['landed'] / b['makespan'] for a, b in pairs_]
        f = lambda d, k=1: f"{sum(d) / len(d):+.{k}f} [{boot(d)[0]:+.{k}f}, {boot(d)[1]:+.{k}f}]"
        print(f"   {p:30s} sem/landed {f(d_sem, 4)}   cost(c=60) {f(d_c60)} s   landed/100s {f(d_tp, 2)}")
    print(f"   break-even cost of one semantic conflict, in agent-seconds, versus {base} (below it the policy loses on time; above it the policy wins):")
    for p in rows:
        if p == base:
            continue
        dm = sum(a['makespan'] - b['makespan'] for a, b in zip(rows[p], rows[base])) / n
        ds = sum(a['sem'] - b['sem'] for a, b in zip(rows[p], rows[base])) / n
        note = f"{-dm * 5 / ds:7.0f} s" if ds < -0.05 and dm > 0 else ("always wins" if ds < 0 and dm <= 0 else "never wins" if ds >= -0.05 else "-")
        print(f"   {p:30s} makespan {dm:+7.1f} s   semantic conflicts {ds:+6.2f} per run   break-even {note}")
    parts = [('typed+stated+kg', 'typed+stated'), ('typed+stated+kg', 'typed+kg'), ('typed+stated+kg+lineage', 'typed+stated+kg')]
    if all(a in rows and b in rows for a, b in parts):
        print("   hybrid versus its parts (cost at c=60, paired; negative = the hybrid is better):")
        for a, b in parts:
            d = [(x['makespan'] + 60 * x['sem'] / 5) - (y['makespan'] + 60 * y['sem'] / 5) for x, y in zip(rows[a], rows[b])]
            lo, hi = boot(d)
            print(f"   {a:28s} vs {b:20s} {sum(d) / len(d):+7.1f} [{lo:+.1f}, {hi:+.1f}] s")


def parse(argv):
    params = dict(DEFAULTS)
    for a in argv:
        k, v = a.split('=')
        params[k] = (type(DEFAULTS[k])(float(v)) if not isinstance(DEFAULTS[k], tuple) else DEFAULTS[k])
    return params


GATES = ['none', 'plain', 'typed', 'typed+stated', 'typed+call1', 'typed+kg', 'typed+lineage', 'typed+stated+kg',
         'typed+stated+kg+lineage', 'typed+kg-shuffled', 'typed+lineage-shuffled', 'typed+oracle',
         'typed+stated+kg|soft', 'typed+stated+kg|soft-hi', 'typed+stated+kg|soft-shuffled', 'typed+stated+kg|soft-hi-shuffled']
ALLOCS = [('random', 'typed'), ('call', 'typed'), ('kg', 'typed'), ('oracle', 'typed'), ('random', 'none'), ('call', 'none'), ('kg', 'none'), ('oracle', 'none')]

if __name__ == '__main__':
    cmd = sys.argv[1]
    extra = {a.split('=')[0]: a.split('=')[1] for a in sys.argv if a.startswith(('seed0=', 'only=', 'tag='))}
    sys.argv = [a for a in sys.argv if not a.startswith(('seed0=', 'only=', 'tag='))]
    seed0 = int(extra.get('seed0', 0))
    only = extra['only'].split(',') if 'only' in extra else None
    tag = extra.get('tag', 'run')
    if cmd == 'pairs':
        trials = int(sys.argv[2]) if len(sys.argv) > 2 else 300
        r = pairs(trials, parse(sys.argv[3:]))
        json.dump(r, open('graph_semantic_pairs.json', 'w'), indent=1)
    elif cmd == 'gate':
        n = int(sys.argv[2])
        params = parse(sys.argv[3:])
        wl = SemWorkload(hot_frac=0.15, p_focus=0.7, rename=0.2, add=0.15, feature=0.0)
        rows = {g: [run_sem(s, g, params, wl) for s in range(seed0, seed0 + n)] for g in GATES if not only or g in only}
        report(rows, n, f"semantic gating, params {sys.argv[3:] or 'default'}, seeds {seed0}..{seed0 + n - 1}", 'typed')
        json.dump(rows, open(f"graph_semantic_gate_{tag}.json", 'w'))
    elif cmd == 'alloc':
        n = int(sys.argv[2])
        params = parse(sys.argv[3:])
        wl = SemWorkload(hot_frac=0.15, p_focus=0.7, rename=0.2, add=0.15, feature=0.0)
        rows = {f"{a}/{g}": [run_sem(s, g, params, wl, alloc=a) for s in range(seed0, seed0 + n)] for a, g in ALLOCS if not only or f"{a}/{g}" in only}
        report(rows, n, f"allocation by graph partitioning (alloc/gate), params {sys.argv[3:] or 'default'}, seeds {seed0}..{seed0 + n - 1}", 'random/typed')
        json.dump(rows, open(f"graph_semantic_alloc_{tag}.json", 'w'))
