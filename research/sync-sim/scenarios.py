"""Targeted, narrated failure scenarios. Each runs a busy 5-machine session, injects faults,
heals, then checks every invariant."""
import json, os
from sim import World
from chaos import Chaos, invariants
import random

END, QUIET = 150.0, 150.0

def run(name, script, seed=7):
    w = World(seed)
    c = Chaos(w, random.Random(seed))
    for t, fn in sorted(script(c), key=lambda x: x[0]):
        w.run(t)
        fn()
    w.run(END)
    c.heal_all()
    w.run(END + QUIET)
    bad = invariants(w)
    os.makedirs('logs', exist_ok=True)
    with open(f'logs/{name}.log', 'w') as f:
        f.write('\n'.join(w.logs))
    lat = sorted(w.land_latency)
    return {'name': name, 'pass': not bad, 'problems': bad, 'landed': len(w.main) - 1,
            'elections': w.stats['elections'], 'rejects': w.stats['rejects'], 'cas_fail': w.stats['cas_fail'],
            'ambiguous': w.stats['ambiguous'], 'split_brain_s': round(w.stats['split_brain_time'], 1),
            'p95_land_s': round(lat[int(len(lat) * .95)], 1) if lat else None}

S = {}
def scenario(f):
    S[f.__name__] = f
    return f

@scenario
def kill_M2_midwork(c):
    return [(30, lambda: c.kill('M2')), (70, lambda: c.restart('M2'))]

@scenario
def M1_M2_same_function_x10(c):
    return [(20 + 8 * i, (lambda: c.same_unit(['M1', 'M2']))) for i in range(10)]

for step in ['after_fetch', 'after_apply', 'before_push', 'after_push_sent', 'after_push_ok']:
    def mk(step):
        def f(c):
            return [(25 + 20 * i, (lambda: c.kill_seq_at(step))) for i in range(4)]
        f.__name__ = f'sequencer_dies_{step}'
        return f
    scenario(mk(step))

@scenario
def push_succeeds_reply_lost(c):
    return [(20, lambda: c.ambiguous(1.0)), (80, lambda: c.ambiguous(0.0))]

@scenario
def M3_cut_off_misses_40_plus_changes(c):
    return [(20, lambda: c.isolate('M3')), (90, c.heal_net)]

@scenario
def split_brain_sequencer_in_minority(c):
    return [(20, lambda: c.partition({'M1', 'M2'}, {'M3', 'M4', 'M5'})), (80, c.heal_net)]

@scenario
def stale_sequencer_wakes_and_pushes(c):
    return [(30, lambda: c.freeze_seq_at('before_push', 15)), (80, lambda: c.freeze_seq_at('after_push_sent', 15))]

@scenario
def rejections_lost_heavy_loss(c):
    acts = [(20, lambda: c.lossy(0.6, 0.3)), (90, lambda: c.lossy(0.01, 0.01))]
    acts += [(22 + 6 * i, (lambda: c.same_unit(['M1', 'M2', 'M4']))) for i in range(10)]
    return acts

@scenario
def rename_vs_new_call_x5(c):
    return [(20 + 15 * i, (lambda: c.rename_vs_call('M1', 'M3'))) for i in range(5)]

@scenario
def author_disk_wiped_and_sequencer_killed(c):
    return [(40, lambda: c.kill('M4', wipe=True)), (40.5, lambda: c.kill(c.seq().id)), (60, lambda: c.restart('M4'))]

@scenario
def all_five_crash_at_once(c):
    return [(50, lambda: [c.kill(m) for m in c.w.ids]), (65, lambda: [c.restart(m) for m in c.w.ids])]

@scenario
def git_remote_down_60s(c):
    return [(30, lambda: c.remote_down(60))]

@scenario
def malicious_sequencer_forgery_replay(c):
    return [(30, c.malicious), (40, c.forge), (50, c.replay), (60, c.replay)]

@scenario
def first_three_in_line_die(c):
    return [(30, lambda: [c.kill(m) for m in ('M1', 'M2', 'M3')]), (110, lambda: [c.restart(m) for m in ('M1', 'M2', 'M3')])]

@scenario
def clock_skew_fast_timer(c):
    return [(10, lambda: c.skew('M2', 0.2)), (10, lambda: c.skew('M4', 4.0))]

@scenario
def everything_at_once(c):
    return [(20, lambda: c.lossy(0.3, 0.3)), (25, lambda: c.ambiguous(0.5)), (30, lambda: c.partition({'M1', 'M5'}, {'M2', 'M3', 'M4'})),
            (35, lambda: c.same_unit(['M1', 'M2', 'M3'])), (40, lambda: c.kill_seq_at('after_push_sent')),
            (45, lambda: c.freeze('M3', 10)), (50, lambda: c.remote_down(15)), (60, c.heal_net),
            (65, lambda: c.rename_vs_call('M2', 'M5')), (70, c.malicious), (75, lambda: c.kill('M4', wipe=True)),
            (90, lambda: c.restart('M4'))]

if __name__ == '__main__':
    out = [run(n, f) for n, f in S.items()]
    for r in out:
        print(('PASS ' if r['pass'] else 'FAIL ') + r['name'], {k: v for k, v in r.items() if k not in ('name', 'pass')})
    json.dump(out, open('scenario_results.json', 'w'), indent=1)
    print(sum(r['pass'] for r in out), '/', len(out), 'scenarios passed')
