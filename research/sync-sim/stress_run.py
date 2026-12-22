"""Driver for the stress campaign (STRESS-PLAN.md). Always: PYTHONHASHSEED=0.

  python3 stress_run.py list [suite]
  python3 stress_run.py prereg                         # write stress_runs/PREREG.json (once, before any case)
  python3 stress_run.py selftest                       # determinism + "instrumentation changes nothing" gates
  python3 stress_run.py suite <suite> [-j 4] [--only P1,P2] [--force]
  python3 stress_run.py one <suite> <case> <seed> [--out DIR]
  python3 stress_run.py rerun <suite> <case> <seed>    # rerun twice from the manifest, compare head and event hash
  python3 stress_run.py rerun-failures [suite] [-j 4]
  python3 stress_run.py index                          # rebuild stress_runs/INDEX.jsonl from the verdict files
Suites: calib, edge, pressure.
"""
import os, sys, json, time, hashlib, multiprocessing as mp

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import stress_lib as L

REG = {}          # (suite, case) -> (fn, params, seeds)


def register(suite, case, fn, seeds, **params):
    assert (suite, case) not in REG, (suite, case)
    REG[(suite, case)] = (fn, params, list(seeds))


def load_cases():
    if REG:
        return
    import stress_cases_calib, stress_edge, stress_pressure
    for mod in (stress_cases_calib, stress_edge, stress_pressure):
        mod.register_all(register)


def run_one(suite, case, seed, outdir=None):
    load_cases()
    fn, params, _ = REG[(suite, case)]
    r = L.Run(suite, case, seed, params, outdir)
    return r.execute(fn)


def _task(a):
    suite, case, seed, outdir = a
    try:
        return run_one(suite, case, seed, outdir)
    except BaseException as e:           # harness failure, not a case verdict
        import traceback
        return {'suite': suite, 'case': case, 'seed': seed, 'verdict': 'harness_error',
                'error': ''.join(traceback.format_exception(type(e), e, e.__traceback__))[-2000:]}


def pool_run(tasks, j):
    out = []
    if not tasks:
        return out
    t0 = time.time()
    ctx = mp.get_context('spawn')
    with ctx.Pool(min(j, 4), maxtasksperchild=1) as p:
        for i, res in enumerate(p.imap_unordered(_task, tasks, chunksize=1)):
            out.append(res)
            if res.get('verdict') != 'pass' or (i + 1) % 50 == 0 or i + 1 == len(tasks):
                print(f"[{i + 1}/{len(tasks)} {time.time() - t0:6.0f}s] {res['suite']}/{res['case']}/{res['seed']}: {res.get('verdict')} "
                      f"{res.get('hard_fail') or ''} {res.get('soft_fail') or ''} {res.get('error', '')[-300:]}", flush=True)
    return out


def rebuild_index():
    import stress_eval
    rows = []
    for v in stress_eval.load_runs(L.OUT):
        rows.append({'suite': v['suite'], 'case': v['case'], 'seed': v['seed'], 'verdict': v['verdict'],
                     'hard_fail': v['hard_fail'], 'soft_fail': v['soft_fail'], 'head': v['head'],
                     'events_sha256': v['events_sha256'], 'path': v['path']})
    with open(os.path.join(L.OUT, 'INDEX.jsonl'), 'w') as f:
        for r in rows:
            f.write(json.dumps(r) + '\n')
    return rows


def rerun(suite, case, seed, times=2):
    d = os.path.join(L.OUT, suite, case, str(seed))
    orig = json.load(open(os.path.join(d, 'verdict.json')))
    man = json.load(open(os.path.join(d, 'manifest.json')))
    cur = L.file_shas()
    changed = sorted(k for k in man['sha256'] if cur.get(k) != man['sha256'][k])
    res = []
    import subprocess
    for i in range(times):                 # each rerun in its own process
        od = os.path.join(L.OUT, '_rerun', str(i + 1), suite, case, str(seed))
        subprocess.run([sys.executable, os.path.join(HERE, 'stress_run.py'), 'one', suite, case, str(seed), '--out', od],
                       capture_output=True, env=dict(os.environ, PYTHONHASHSEED='0'))
        try:
            r = json.load(open(os.path.join(od, 'verdict.json')))
        except Exception:
            r = {}
        res.append({'head': r.get('head'), 'events_sha256': r.get('events_sha256'), 'verdict': r.get('verdict'),
                    'match': r.get('head') == orig['head'] and r.get('events_sha256') == orig['events_sha256']
                             and r.get('verdict') == orig['verdict']})
    out = {'original': {'head': orig['head'], 'events_sha256': orig['events_sha256'], 'verdict': orig['verdict']},
           'reruns': res, 'all_match': all(x['match'] for x in res), 'files_changed_since_manifest': changed}
    json.dump(out, open(os.path.join(d, 'rerun.json'), 'w'), indent=1)
    return out


def _rerun_task(a):
    try:
        return a, rerun(*a)
    except BaseException as e:
        return a, {'all_match': False, 'error': repr(e)}


def main(argv):
    cmd = argv[0] if argv else 'list'
    j = int(argv[argv.index('-j') + 1]) if '-j' in argv else 4
    if cmd == 'prereg':
        os.makedirs(L.OUT, exist_ok=True)
        p = os.path.join(L.OUT, 'PREREG.json')
        if os.path.exists(p):
            raise SystemExit('PREREG.json already exists; thresholds change only through AMENDMENTS.md')
        d = {'written': time.strftime('%Y-%m-%dT%H:%M:%S%z'),
             'sha256': {'STRESS-PLAN.md': L.sha256_file(os.path.join(HERE, 'STRESS-PLAN.md')),
                        'stress_thresholds.json': L.sha256_file(os.path.join(HERE, 'stress_thresholds.json')),
                        'sim.py': L.sha256_file(os.path.join(HERE, 'sim.py'))},
             'git_commit': L.git_commit(), 'note': 'written before the first case run; sim.py has uncommitted changes and is kept fixed'}
        json.dump(d, open(p, 'w'), indent=1)
        print(json.dumps(d, indent=1))
        return
    load_cases()
    if cmd == 'list':
        for (s, c), (fn, params, seeds) in REG.items():
            if len(argv) < 2 or argv[1] == s:
                print(s, c, len(seeds), params)
        print(sum(len(v[2]) for k, v in REG.items() if len(argv) < 2 or argv[1] == k[0]), 'runs')
    elif cmd == 'selftest':
        import stress_selftest
        stress_selftest.main()
    elif cmd == 'one':
        out = argv[argv.index('--out') + 1] if '--out' in argv else None
        res = run_one(argv[1], argv[2], int(argv[3]), out)
        print(json.dumps(res, indent=1, default=str))
    elif cmd == 'suite':
        suite = argv[1]
        only = argv[argv.index('--only') + 1].split(',') if '--only' in argv else None
        force = '--force' in argv
        if not os.path.exists(os.path.join(L.OUT, 'PREREG.json')):
            raise SystemExit('write PREREG.json first: python3 stress_run.py prereg')
        tasks = []
        for (s, c), (fn, params, seeds) in REG.items():
            if s != suite or (only and not any(c.startswith(o) for o in only)):
                continue
            for seed in seeds:
                d = os.path.join(L.OUT, s, c, str(seed))
                if force or not os.path.exists(os.path.join(d, 'verdict.json')):
                    tasks.append((s, c, seed, None))
        print(f'{len(tasks)} runs to do', flush=True)
        res = pool_run(tasks, j)
        rows = rebuild_index()
        bad = [r for r in res if r.get('verdict') != 'pass']
        print(f"done: {len(res)} runs, {len(bad)} not pass; INDEX has {len(rows)} rows")
    elif cmd == 'rerun':
        print(json.dumps(rerun(argv[1], argv[2], int(argv[3])), indent=1))
    elif cmd == 'rerun-failures':
        suite = argv[1] if len(argv) > 1 and not argv[1].startswith('-') else None
        rows = [r for r in rebuild_index() if r['verdict'] != 'pass' and (suite is None or r['suite'] == suite)]
        todo = [(r['suite'], r['case'], r['seed']) for r in rows
                if not os.path.exists(os.path.join(HERE, r['path'], 'rerun.json'))]
        print(f'{len(todo)} failing runs to rerun twice', flush=True)
        from concurrent.futures import ThreadPoolExecutor
        nm = 0
        with ThreadPoolExecutor(max_workers=min(j, 4)) as p:
            for a, out in p.map(_rerun_task, todo):
                if not out.get('all_match'):
                    nm += 1
                    print('MISMATCH', a, out, flush=True)
        print(f'reruns done, {nm} mismatches')
    elif cmd == 'index':
        print(len(rebuild_index()), 'rows')
    else:
        print(__doc__)


if __name__ == '__main__':
    main(sys.argv[1:])
