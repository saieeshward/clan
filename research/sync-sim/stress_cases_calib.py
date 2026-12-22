"""Calibration and self-test cases, plus helpers shared by the edge and pressure suites."""
import random
import stress_lib as L
import chaos as chaos_mod
from stress_eval import landings, window, pct


def chaos_phase(r, c, t0, t1):
    """A random fault every 2 to 6 s between t0 and t1 (same cadence as chaos.run_fuzz, without its end-of-run quirk)."""
    r.go(t0)
    t = t0
    while True:
        t += c.rng.uniform(2, 6)
        if t >= t1:
            break
        r.go(t)
        c.random_action()
    r.go(t1)


def keep_lat(r):
    w = r.w
    land = landings(r)
    r.extra['lat'] = sorted(round(t - w.submit_time[cid], 4) for cid, (t, v, a, _, _) in land.items()
                            if t is not None and cid in w.submit_time)


def calm(r, workload='w1', T=240.0, quiet=150.0, n=5, w1=None):
    r.build(n=n, workload=workload, w1=w1)
    r.go(T)
    r.heal()
    r.quiet(quiet)
    keep_lat(r)


def fuzz_instr(r, edge=False):
    """chaos.run_fuzz, line for line, on an instrumented world: the differential gate for 'instrumentation changes nothing'."""
    w = r.build(workload='stock', edge=edge, sample_every=None)
    c = chaos_mod.Chaos(w, random.Random(r.seed * 7 + 1))
    t = 5.0
    while t < chaos_mod.CHAOS_END:
        t += c.rng.uniform(2, 6)
        w.run(t)
        c.random_action()
    w.run(chaos_mod.CHAOS_END)
    c.heal_all()
    w.run(chaos_mod.CHAOS_END + chaos_mod.QUIET)
    r.extra['stats'] = dict(w.stats)


def w1_chaos(r, n=5, slow=None, T=120.0):
    r.build(n=n, workload='w1', w1={'rate': 2.5 / n}, slow=slow)
    c = r.chaos(wide=True)
    chaos_phase(r, c, 5.0, T)
    r.heal()
    r.quiet(150.0)


def register_all(reg):
    reg('calib', 'W1_calm', calm, range(40), workload='w1')
    reg('calib', 'stock_calm', calm, range(40), workload='stock')
    reg('selftest', 'fuzz_instr', fuzz_instr, range(20))
    reg('selftest', 'fuzz_instr_edge', fuzz_instr, range(4), edge=True)
    reg('selftest', 'w1_chaos', w1_chaos, range(4))
    reg('selftest', 'w1_chaos_n10_slow', w1_chaos, range(2), n=10, slow={'c': 0.5, 'reading': 'B'})
