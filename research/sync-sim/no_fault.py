"""No-fault baseline: the stock workload with no chaos; landing-time median and p95 pooled over all seeds.

    PYTHONHASHSEED=0 python3 no_fault.py 40        # seeds 0-39, 240 s of work + 150 s quiet each
"""
import sys, os
from concurrent.futures import ProcessPoolExecutor
from sim import World
from chaos import Chaos, invariants, CHAOS_END, QUIET


def one(seed):
    w = World(seed, log=False)
    w.run(CHAOS_END)
    Chaos(w, None).heal_all()           # nothing to heal: just stops new work, as chaos.run_fuzz does
    w.run(CHAOS_END + QUIET)
    return seed, invariants(w), w.land_latency


if __name__ == '__main__':
    n = int(sys.argv[1]) if len(sys.argv) > 1 else 40
    with ProcessPoolExecutor(min(8, os.cpu_count() or 1)) as ex:
        rows = list(ex.map(one, range(n)))
    fails = [(s, bad[:3]) for s, bad, _ in rows if bad]
    lat = sorted(x for r in rows for x in r[2])
    print(f"{n - len(fails)}/{n} seeds passed; landed {len(lat)}; "
          f"median {lat[len(lat) // 2]:.2f} s, p95 {lat[int(len(lat) * .95)]:.2f} s")
    for f in fails:
        print('FAIL', *f)
