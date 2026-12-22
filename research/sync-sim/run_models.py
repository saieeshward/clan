"""Run the v0.2 simulator with real models as the agents (HANDOFF task 2), calm or under chaos, normal or attacking.

    export PYTHONHASHSEED=0
    python3 run_models.py mixed 3 chaos        # 3 seeds, five machines on qwen / haiku / codex, with chaos
    python3 run_models.py attack 3 chaos       # same, two machines told to cause conflicts
    python3 run_models.py mixed 2 calm replay  # replay cached replies only, no model calls

Prints invariant results and per-model landing / rejection / park stats; writes model_results_<lineup>_<mode>.json.
"""
import sys, json, random, statistics
from sim import World
from chaos import Chaos, invariants, CHAOS_END, QUIET
from model_agents import Brain

LINEUPS = {
    'mixed': {'M1': 'qwen', 'M2': 'haiku', 'M3': 'codex', 'M4': 'qwen', 'M5': 'haiku'},
    'all': {'M1': 'qwen', 'M2': 'haiku', 'M3': 'sonnet', 'M4': 'codex', 'M5': 'opus'},
    'all_attack': {'M1': 'qwen:attack', 'M2': 'haiku', 'M3': 'sonnet:attack', 'M4': 'codex', 'M5': 'opus'},
    'attack': {'M1': 'qwen', 'M2': 'haiku', 'M3': 'codex', 'M4': 'haiku:attack', 'M5': 'qwen:attack'},
}
LINEUPS['every_a'] = {'M1': 'gemini', 'M2': 'haiku', 'M3': 'sonnet', 'M4': 'codex', 'M5': 'opus'}
LINEUPS['every_b'] = {'M1': 'gemini', 'M2': 'qwen', 'M3': 'codex', 'M4': 'haiku', 'M5': 'sonnet'}
LINEUPS['every_attack'] = {'M1': 'gemini:attack', 'M2': 'haiku', 'M3': 'codex:attack', 'M4': 'qwen', 'M5': 'opus'}
RATE = {'gemini': 0.05, 'qwen': 0.08, 'haiku': 0.06, 'sonnet': 0.05, 'codex': 0.03, 'opus': 0.03}       # decisions per second when idle; slower models decide less


def setup(seed, lineup, live):
    w = World(seed)
    w.brain = Brain(LINEUPS[lineup], seed, live)
    for mid, m in LINEUPS[lineup].items():
        prov = m.partition(':')[0]
        w.machines[mid].profile = dict(name=m, rate=RATE[prov], units=(1, 1), work=0, react=3, model=True)
    return w


def stats(w, lineup):
    landed_at = {c['tr'].get('change'): c for c in w.main if c['tr'].get('change')}
    out = {}
    for mid, m in LINEUPS[lineup].items():
        made = w.created[mid]
        lat = sorted(w.land_latency_by.get(c, 0) for c in made if c in landed_at)
        out[mid] = {'model': m, 'made': len(made), 'landed': sum(c in landed_at for c in made),
                    'parked': sum(c in w.parked for c in made),
                    'abandoned': sum(c in w.abandoned_truth and c not in w.parked for c in made),
                    'p50_s': round(lat[len(lat) // 2], 1) if lat else None,
                    'p95_s': round(lat[int(len(lat) * .95)], 1) if lat else None}
    return out


def run(seed, lineup, chaos, live):
    w = setup(seed, lineup, live)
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
    return w, invariants(w), stats(w, lineup)


if __name__ == '__main__':
    lineup = sys.argv[1] if len(sys.argv) > 1 else 'mixed'
    n = int(sys.argv[2]) if len(sys.argv) > 2 else 2
    chaos = (sys.argv[3] if len(sys.argv) > 3 else 'chaos') == 'chaos'
    live = 'replay' not in sys.argv
    report = {'lineup': lineup, 'chaos': chaos, 'runs': []}
    brains = {}
    for seed in range(n):
        w, bad, st = run(seed, lineup, chaos, live)
        report['runs'].append({'seed': seed, 'invariant_failures': bad[:5], 'machines': st})
        print(f"seed {seed}: invariants {'FAIL ' + str(bad[:3]) if bad else 'ok'}; landed {len(w.main) - 1}")
        for mid, r in st.items():
            print('  ', mid, r)
        for k, s in w.brain.stats.items():
            tot = brains.setdefault(k, {'calls': 0, 'cached': 0, 'valid': 0, 'invalid': {}, 'latency': [], 'ops': {}})
            for f in ('calls', 'cached', 'valid'):
                tot[f] += s[f]
            tot['latency'] += s['latency']
            for f in ('invalid', 'ops'):
                for kk, v in s[f].items():
                    tot[f][kk] = tot[f].get(kk, 0) + v
    print('per model:')
    for k, s in brains.items():
        lat = s['latency']
        print('  ', k, {'calls': s['calls'], 'cached': s['cached'], 'valid': s['valid'], 'invalid': s['invalid'],
                        'ops': s['ops'], 'median_latency_s': round(statistics.median(lat), 2) if lat else None})
    report['models'] = {k: {**s, 'latency': None} for k, s in brains.items()}
    json.dump(report, open(f"model_results_{lineup}_{'chaos' if chaos else 'calm'}.json", 'w'), indent=1)
