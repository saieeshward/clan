"""fable_fuzz: compound-fault fuzz campaigns for the adversarial review.

    PYTHONHASHSEED=0 python3 fable_fuzz.py MODE FIRST COUNT [PROCS]

What it tests: the stock chaos fuzz fires one fault every 2-6 s. This one fires 1-3 faults at the same instant, arms
faults on the exact moment a lease takeover CAS reaches git or a sequencer step runs, uses durations on either side
of the protocol's thresholds (lease 3 s, fencing 6 s, suspicion 45 s), replays old signed versions and tombstoned
changes, duplicates every message, submits bursts of 9-40 changes and collides new names and rename-away-and-back.
Metrics: stock invariants S1-S6/L1-L3 (chaos.invariants) and the strict checks of fable_lib.strict_check (fate of every
change, strict author order, honest machines distrusted, overdue changes), because the stock checker skips L1 while a
human escalation is open and forgets a wiped author's changes. How: a schedule is drawn from the seed before the run,
so a failing seed can be minimised by deleting schedule entries (fable_minimize.py).

Modes
  std      5 machines, default workload (1 change / 2 s / machine), 240 s chaos + 150 s quiet
  honest   as std but without the three Byzantine actions (malicious, forge, replay*): any invalid commit or distrust
           is then a protocol or implementation fault, never a designed detection
  honest_fix  honest, with the proposed fix F1 (fable_scenarios.fix_gap) on every machine: before/after for F-S5
  n3       3 machines (majority 2)
  n7       7 machines, partitions up to 3
  long     5 machines, 2 simulated hours, light workload (1 change / 40 s / machine), a fault every 20-90 s,
           isolation long enough to cross the 15 min parking threshold
  long8    as long, 8 simulated hours, 1 change / 60 s / machine, a fault every 30-180 s
"""
import sys, json, random, collections, multiprocessing as mp
import fable_lib as fl

BYZ = {'malicious', 'forge', 'replay', 'replay_old_version', 'replay_tomb_and_version'}


def light(rate):
    def setup(w, c):
        for m in w.machines.values():
            m.profile = dict(name='light', rate=rate, units=(1, 2), work=1.0, react=0)
    return setup


def all_actions():
    w = fl.World(0)
    c = fl.FChaos(w, random.Random(0))
    names = set()
    for _ in range(4000):
        for wt, fn in c.catalogue():
            names.add(fn()[0])
    return names


def config(mode):
    if mode == 'std':
        return dict()
    if mode == 'honest':
        return dict(allow=all_actions() - BYZ)
    if mode == 'honest_fix':                       # honest mode with proposed fix F1 applied to every machine
        import fable_scenarios as fs
        return dict(allow=all_actions() - BYZ, setup=lambda w, c: fs.fix_gap(w))
    if mode == 'n3':
        return dict(n=3)
    if mode == 'n7':
        return dict(n=7)
    if mode == 'long':
        return dict(end=7200.0, quiet=300.0, setup=light(1 / 40.0), gen_kw=dict(gap=(20, 90)), allow=all_actions() - BYZ - {'burst'})
    if mode == 'long8':
        return dict(end=28800.0, quiet=300.0, setup=light(1 / 60.0), gen_kw=dict(gap=(30, 180)), allow=all_actions() - BYZ - {'burst'})
    raise SystemExit(mode)


def one(arg):
    mode, seed = arg
    w, bad, sbad, info, sched = fl.run_sched(seed, **config(mode))
    return dict(mode=mode, seed=seed, bad=bad, sbad=sbad, info=info, n_sched=len(sched),
                lat95=(sorted(w.land_latency)[int(0.95 * len(w.land_latency))] if w.land_latency else None))


def main():
    mode, first, count = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
    procs = int(sys.argv[4]) if len(sys.argv) > 4 else 6
    with mp.Pool(procs) as p:
        rs = p.map(one, [(mode, s) for s in range(first, first + count)], chunksize=1)
    stock_fail = [r for r in rs if r['bad']]
    strict_fail = [r for r in rs if r['sbad']]
    print(f'mode {mode} seeds {first}..{first + count - 1}: stock pass {count - len(stock_fail)}/{count}; strict clean {count - len(strict_fail)}/{count}')
    kinds = collections.Counter()
    ex = collections.defaultdict(list)
    for r in rs:
        for x in r['bad'] + r['sbad']:
            k = ' '.join(x.split()[:1]) if not x.startswith('CRASH') else x.split(':')[0] + ' ' + x.split('@')[-1]
            kinds[k] += 1
            ex[k].append((r['seed'], x[:200]))
    for k, n in kinds.most_common():
        seeds = sorted({s for s, _ in ex[k]})
        print(f'  {k}: {len(seeds)} seeds {seeds[:25]}\n      e.g. {ex[k][0]}')
    tot = collections.Counter()
    for r in rs:
        for k, v in r['info'].items():
            if isinstance(v, (int, float)):
                tot[k] += v
    print('  totals:', dict(tot))
    json.dump(rs, open(f'fable_fuzz_{mode}_{first}_{count}.json', 'w'))


if __name__ == '__main__':
    main()
