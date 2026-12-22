"""fable_validate: independent re-derivation of earlier claims.

    PYTHONHASHSEED=0 python3 fable_validate.py chaos            # spec 6 table: 600 chaos seeds, stock + strict checks
    PYTHONHASHSEED=0 python3 fable_validate.py persona R6a      # trace one persona scenario from persona_cache.jsonl

chaos: reruns chaos.run_fuzz's exact loop (same seeds, same rng) on a tracked World, first proving on 10 seeds that
tracking does not change the run (same head id as the untracked run). Reports the stock pass count, how many seeds had
their L1/L2 checks switched off by an open human escalation, the strict checks of fable_lib, and the pooled numbers
the spec quotes (two-sequencer time, suspicion notes, landing time).
"""
import sys, json, random, statistics, collections, multiprocessing as mp
import chaos
from chaos import Chaos, invariants, CHAOS_END, QUIET
import fable_lib as fl


def fuzz_tracked(seed, tracked=True):
    w = fl.new_world(seed) if tracked else fl.World(seed)
    c = Chaos(w, random.Random(seed * 7 + 1))
    t = 5.0
    while t < CHAOS_END:
        t += c.rng.uniform(2, 6)
        w.run(t)
        c.random_action()
    w.run(CHAOS_END)
    c.heal_all()
    w.run(CHAOS_END + QUIET)
    return w


def one(seed):
    try:
        w = fuzz_tracked(seed)
    except Exception as e:
        return dict(seed=seed, crash=repr(e))
    bad = invariants(w)
    sbad, info = fl.strict_check(w)
    skew_fast = any('clock skew' in l and 'x3.0' in l for l in w.logs)
    return dict(seed=seed, bad=bad, sbad=sbad, info=info, lat=w.land_latency, head=w.main[-1]['id'], skew_fast=skew_fast,
                distrust=[m.id for m in w.machines.values() if m.distrusted])


def pct(xs, p):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(p * len(xs)))] if xs else None


def chaos_main():
    same = sum(fuzz_tracked(s, True).main[-1]['id'] == fuzz_tracked(s, False).main[-1]['id'] for s in range(100, 110))
    print(f'tracking gate: {same}/10 seeds give the same head id tracked and untracked')
    out = {}
    with mp.Pool(6) as p:
        for name, seeds in (('100-399', range(100, 400)), ('1000-1299', range(1000, 1300))):
            rs = p.map(one, seeds, chunksize=5)
            out[name] = rs
            crashes = [r for r in rs if 'crash' in r]
            rs = [r for r in rs if 'crash' not in r]
            lat = [x for r in rs for x in r['lat']]
            kinds = collections.Counter(x.split()[0] for r in rs for x in r['sbad'])
            print(f'--- seeds {name}: stock pass {sum(not r["bad"] for r in rs)}/{len(rs) + len(crashes)}, crashes {len(crashes)}')
            print('  stock failures:', [(r['seed'], r['bad'][:2]) for r in rs if r['bad']][:5])
            print('  seeds with an open human escalation at the end (stock L1/L2-pending checks skipped):',
                  sum(r['info']['human'] > 0 for r in rs), [r['seed'] for r in rs if r['info']['human'] > 0][:20])
            print('  strict problems by kind (seeds):', dict(kinds))
            for k in kinds:
                ex = [(r['seed'], [x for x in r['sbad'] if x.startswith(k)][0][:150]) for r in rs if any(x.startswith(k) for x in r['sbad'])]
                print(f'    {k}: {len(ex)} seeds, e.g. {ex[:3]}')
            fd = [r for r in rs if any(x.startswith('F-DIS') for x in r['sbad'])]
            print('  F-DIS seeds with a x3.0 fast-clock action in the run:', sum(r['skew_fast'] for r in fd), 'of', len(fd))
            print(f'  two-sequencer time total {sum(r["info"]["split"] for r in rs):.0f}s; suspicion notes {sum(r["info"]["suspicions"] for r in rs)};'
                  f' landing median {statistics.median(lat):.2f}s p95 {pct(lat, 0.95):.1f}s over {len(lat)} landings')
            print('  totals:', {k: sum(r['info'][k] for r in rs) for k in ('created', 'landed', 'abandoned', 'parked', 'zombies', 'lost_by_wipe', 'pool_stuck', 'invalid', 'elections')})
            ar = collections.Counter()
            for r in rs:
                ar.update(r['info']['abandon_reasons'])
            print('  abandon reasons:', dict(ar))
    json.dump({k: [{kk: vv for kk, vv in r.items() if kk != 'lat'} for r in v] for k, v in out.items()}, open('fable_validate_chaos.json', 'w'))


def persona_main(scen):
    import persona_run as pr
    w, brain, c = pr.build(scen, 0, False)
    fl.track(w)
    fl.track_landtime(w)
    end = pr.SCEN[scen]['end']
    w.run(end)
    c.heal_all()
    w.run(end + 90)
    print(scen, 'invariants', invariants(w) or 'ok', 'strict', fl.strict_check(w))
    print('trace (machine, t, intent):')
    for x in brain.trace:
        print('  ', x)
    print('abandons:', w.f_abandon)
    print('created:')
    for cid, rec in w.f_created.items():
        if rec['author'] in pr.SCEN[scen]['m']:
            print('  ', cid, rec['author'], round(rec['t'], 1), 'epoch', rec['epoch'], rec['intent'],
                  'landed@', round(w.f_landtime[cid], 1) if cid in w.f_landtime else None, w.f_abandon.get(cid))
    for l in w.logs:
        if 'CHAOS' in l or 'abandon' in l or 'ALARM' in l or 'becomes' in l or 'parked' in l:
            if scen != 'R4' or 'M1' in l or 'CHAOS' in l:
                print('  log', l)


if __name__ == '__main__':
    if sys.argv[1] == 'chaos':
        chaos_main()
    else:
        persona_main(sys.argv[2])
