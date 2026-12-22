"""fable_minimize: shrink a failing fuzz seed to the fewest chaos actions that still show the same problem.

    PYTHONHASHSEED=0 python3 fable_minimize.py MODE SEED PREFIX      # e.g. honest 6 F-S5
    PYTHONHASHSEED=0 python3 fable_minimize.py calm 0 50             # no chaos at all: how many of 50 seeds fail, by kind

What it tests: whether a fuzz failure needs the faults at all. Metric: number of schedule actions left, and the problem
kinds of the reduced run, because a failure that survives with zero actions is a property of the protocol under the plain
workload, not of a fault combination. How: the schedule drawn for the seed is flattened to one action per entry and
reduced by delta debugging (ddmin): a subset is kept if the run still reports a problem starting with PREFIX. Removing
actions changes the random stream of the workload, so the reduced run is a different execution of the same seed; it is a
valid reproducer in its own right and is printed in full.
"""
import sys, random, collections
import fable_lib as fl
import fable_fuzz as ff


def fails(mode, seed, sched, prefix):
    w, bad, sbad, info, _ = fl.run_sched(seed, sched=sched, **{k: v for k, v in ff.config(mode).items() if k != 'gen_kw'})
    return any(x.startswith(prefix) for x in bad + sbad), bad + sbad


def ddmin(items, test):
    n = 2
    while len(items) >= 1:
        chunk = max(1, len(items) // n)
        subsets = [items[i:i + chunk] for i in range(0, len(items), chunk)]
        reduced = False
        for i in range(len(subsets)):
            comp = [x for j, s in enumerate(subsets) if j != i for x in s]
            if test(comp):
                items, n, reduced = comp, max(n - 1, 2), True
                break
        if not reduced:
            if chunk == 1:
                break
            n = min(len(items), n * 2)
    return items


def calm(first, count):
    kinds = collections.Counter()
    seeds = collections.defaultdict(list)
    for seed in range(first, first + count):
        w, bad, sbad, info, _ = fl.run_sched(seed, sched=[])
        for x in bad + sbad:
            kinds[x.split()[0]] += 1
            seeds[x.split()[0]].append(seed)
    print(f'calm (no chaos actions, default workload, 240 s + 150 s quiet), seeds {first}..{first + count - 1}:',
          {k: (v, seeds[k][:10]) for k, v in kinds.items()} or 'no problem of any kind')


def main():
    if sys.argv[1] == 'calm':
        return calm(int(sys.argv[2]), int(sys.argv[3]))
    mode, seed, prefix = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    w = fl.new_world(seed, **{k: v for k, v in ff.config(mode).items() if k in ('n', 'lease')})
    c = fl.FChaos(w, random.Random(seed * 7919 + 13), allow=ff.config(mode).get('allow'))
    sched = c.gen_schedule(end=ff.config(mode).get('end', 240.0), **ff.config(mode).get('gen_kw', {}))
    flat = [(t, [a]) for t, acts in sched for a in acts]
    ok, probs = fails(mode, seed, flat, prefix)
    print(f'{mode} seed {seed}: {len(flat)} actions, fails={ok}: {[p[:80] for p in probs]}')
    if not ok:
        return
    runs = [0]

    def test(sub):
        runs[0] += 1
        return fails(mode, seed, sub, prefix)[0]
    small = ddmin(flat, test) if not test([]) else []
    ok, probs = fails(mode, seed, small, prefix)
    print(f'reduced to {len(small)} actions in {runs[0]} runs; still fails={ok}: {[p[:100] for p in probs]}')
    for t, acts in small:
        print(f'   t={t:8.2f}  {acts[0][0]}{acts[0][1]}')


if __name__ == '__main__':
    main()
