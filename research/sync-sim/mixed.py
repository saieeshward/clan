"""Heterogeneous agents: five behaviour profiles on five machines, with and without chaos, with and without claims."""
import sys, json, random, statistics
from sim import World
from chaos import Chaos, invariants, CHAOS_END, QUIET

PROFILES = {
    'M1': dict(name='fast, small edits', rate=1.0, units=(1, 1), work=0.5, react=0.5),
    'M2': dict(name='slow, big multi-function edits', rate=0.08, units=(3, 6), work=25, react=15),
    'M3': dict(name='careless (25% break the build)', rate=0.4, units=(1, 2), work=3, react=5, careless=0.25),
    'M4': dict(name='lint bot, touches 6-10 functions', rate=0.15, units=(6, 10), work=2, react=1, lint=True),
    'M5': dict(name='slow to react (local model on a laptop)', rate=0.3, units=(1, 2), work=10, react=30),
}

def setup(seed, claims):
    w = World(seed)
    for mid, p in PROFILES.items():
        q = dict(p)
        q['claims'] = claims and q['units'][1] >= 3          # big-edit agents announce what they will touch
        q['honor_claims'] = claims and not q.get('lint')      # the lint bot ignores claims (worst case)
        w.machines[mid].profile = q
    return w

def per_profile(w):
    landed_at = {}
    for i, c in enumerate(w.main):
        ch = c['tr'].get('change')
        if ch:
            landed_at[ch] = c
    out = {}
    for mid, p in PROFILES.items():
        made = w.created[mid]
        lat = sorted(w.land_latency_by.get(c, 0) for c in made if c in landed_at)
        vers = [landed_at[c]['tr']['v'] for c in made if c in landed_at]
        out[mid] = {'profile': p['name'], 'made': len(made), 'landed': sum(c in landed_at for c in made),
                    'parked': sum(c in w.parked for c in made),
                    'abandoned': sum(c in w.abandoned_truth and c not in w.parked for c in made),
                    'p50_s': round(lat[len(lat) // 2], 1) if lat else None,
                    'p95_s': round(lat[int(len(lat) * .95)], 1) if lat else None,
                    'avg_versions': round(statistics.mean(vers), 2) if vers else None}
    return out

def run(seed, chaos=False, claims=True):
    w = setup(seed, claims)
    w.land_latency_by = {}
    orig = w.remote_handle
    def rh(src, msg, orig=orig):
        n = len(w.main)
        orig(src, msg)
        for c in w.main[n:]:
            ch = c['tr'].get('change')
            if ch in w.submit_time:
                w.land_latency_by[ch] = w.t - w.submit_time[ch]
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
    return w, invariants(w), per_profile(w)

def agg(results):
    keys = PROFILES
    out = {}
    for mid in keys:
        rows = [r[mid] for r in results]
        made = sum(r['made'] for r in rows); landed = sum(r['landed'] for r in rows)
        p50 = [r['p50_s'] for r in rows if r['p50_s'] is not None]
        p95 = [r['p95_s'] for r in rows if r['p95_s'] is not None]
        av = [r['avg_versions'] for r in rows if r['avg_versions'] is not None]
        out[mid] = {'profile': PROFILES[mid]['name'], 'made': made, 'landed_pct': round(100 * landed / made, 1) if made else None,
                    'parked': sum(r['parked'] for r in rows), 'abandoned': sum(r['abandoned'] for r in rows),
                    'median_p50_s': round(statistics.median(p50), 1) if p50 else None,
                    'median_p95_s': round(statistics.median(p95), 1) if p95 else None,
                    'avg_versions': round(statistics.mean(av), 2) if av else None}
    return out

if __name__ == '__main__':
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 20
    report = {}
    for label, chaos, claims in [('calm_no_claims', False, False), ('calm_claims', False, True),
                                 ('chaos_no_claims', True, False), ('chaos_claims', True, True)]:
        res, fails = [], []
        for seed in range(n):
            w, bad, pp = run(seed, chaos, claims)
            res.append(pp)
            if bad:
                fails.append((seed, bad[:3]))
        report[label] = {'runs': n, 'invariant_failures': fails[:5], 'n_fail': len(fails), 'per_agent': agg(res)}
        print(label, 'fails', len(fails), fails[:3])
        for mid, r in report[label]['per_agent'].items():
            print('  ', mid, r)
    json.dump(report, open('mixed_results.json', 'w'), indent=1)
