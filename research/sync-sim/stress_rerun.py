"""Reruns failing runs twice from their manifests (plan 5.3 rule 2) and writes rerun.json next to each verdict.
  PYTHONHASHSEED=0 python3 stress_rerun.py [suite]
Bulk families E-X4 and E-H3: only seeds 1 and 2 of every failing point (AMENDMENTS.md item 5)."""
import os, sys, json
os.environ['PYTHONHASHSEED'] = '0'
from concurrent.futures import ThreadPoolExecutor
import stress_run, stress_lib as L

def main():
    suite = sys.argv[1] if len(sys.argv) > 1 else None
    rows = [r for r in stress_run.rebuild_index() if r['verdict'] != 'pass' and (suite is None or r['suite'] == suite)]
    todo = []
    for r in rows:
        if r['case'].startswith(('E-X4', 'E-H3')) and r['seed'] not in (1, 2):
            continue
        if not os.path.exists(os.path.join(L.HERE, r['path'], 'rerun.json')):
            todo.append((r['suite'], r['case'], r['seed']))
    print(len(rows), 'failing runs;', len(todo), 'to rerun twice', flush=True)
    bad = 0
    with ThreadPoolExecutor(max_workers=4) as p:
        for a, out in p.map(stress_run._rerun_task, todo):
            if not out.get('all_match'):
                bad += 1
                print('MISMATCH', a, json.dumps(out)[:400], flush=True)
    print('reruns done;', bad, 'mismatches')

if __name__ == '__main__':
    main()
