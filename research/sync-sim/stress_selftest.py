"""Step 1 gates: (1) instrumentation changes nothing: chaos.run_fuzz on a plain world and on an instrumented one give the
same head and the same stats; (2) determinism: the same seed twice, in separate processes, gives the same event hash."""
import os, sys, json, subprocess
from concurrent.futures import ThreadPoolExecutor
import stress_lib as L
import stress_run

PLAIN = ("import json,chaos\nw,bad=chaos.run_fuzz(%d)\n"
         "print(json.dumps({'head':w.main[-1]['id'],'stats':w.stats,'bad':bad}))")


def plain(seed):
    out = subprocess.run([sys.executable, '-c', PLAIN % seed], capture_output=True, text=True, cwd=L.HERE,
                         env=dict(os.environ, PYTHONHASHSEED='0'))
    return seed, json.loads(out.stdout.strip().split('\n')[-1])


def main():
    stress_run.load_cases()
    tasks = [(s, c, seed, os.path.join(L.OUT, '_selftest', c, str(seed)))
             for (s, c), (fn, p, seeds) in stress_run.REG.items() if s == 'selftest' for seed in seeds]
    res = {(r['case'], r['seed']): r for r in stress_run.pool_run(tasks, 4)}
    report = {'differential': [], 'determinism': []}
    with ThreadPoolExecutor(4) as ex:
        plains = dict(ex.map(plain, range(20)))
    ok = True
    for seed in range(20):
        for case in ('fuzz_instr', 'fuzz_instr_edge'):
            if (case, seed) not in res:
                continue
            d = os.path.join(L.OUT, '_selftest', case, str(seed))
            v = json.load(open(os.path.join(d, 'verdict.json')))
            same = v['head'] == plains[seed]['head'] and v['extra'].get('stats') == plains[seed]['stats']
            ok &= same
            report['differential'].append({'case': case, 'seed': seed, 'same_head_and_stats': same, 'head': v['head'],
                                           'plain_head': plains[seed]['head'], 'verdict': v['verdict'], 'plain_bad': plains[seed]['bad']})
    def again(key):
        case, seed = key
        od = os.path.join(L.OUT, '_selftest', '_again', case, str(seed))
        subprocess.run([sys.executable, os.path.join(L.HERE, 'stress_run.py'), 'one', 'selftest', case, str(seed), '--out', od],
                       capture_output=True, env=dict(os.environ, PYTHONHASHSEED='0'))
        v = json.load(open(os.path.join(od, 'verdict.json')))
        return key, v
    with ThreadPoolExecutor(4) as ex:
        for (case, seed), v in ex.map(again, sorted(res)):
            a = res[(case, seed)]
            same = a['head'] == v['head'] and a['events_sha256'] == v['events_sha256']
            ok &= same
            report['determinism'].append({'case': case, 'seed': seed, 'same_head_and_event_hash': same,
                                          'events_sha256': a['events_sha256'], 'verdict': a['verdict']})
    report['pass'] = bool(ok)
    report['sim_py_sha256'] = L.file_shas()['sim.py']
    json.dump(report, open(os.path.join(L.OUT, 'SELFTEST.json'), 'w'), indent=1)
    nd = sum(x['same_head_and_stats'] for x in report['differential'])
    ne = sum(x['same_head_and_event_hash'] for x in report['determinism'])
    print(f"differential {nd}/{len(report['differential'])}  determinism {ne}/{len(report['determinism'])}  pass={ok}")
    print('verdicts:', sorted({(x['case'], x['verdict']) for x in report['determinism']}))
