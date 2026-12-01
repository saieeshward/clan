import sys, statistics, collections, json
import chaos
from chaos import run_fuzz
n0, n1 = int(sys.argv[1]), int(sys.argv[2])
fails, agg, lat, faults = [], collections.Counter(), [], collections.Counter()
for seed in range(n0, n1):
    w, bad = run_fuzz(seed)
    if bad: fails.append((seed, bad[:3]))
    for k, v in w.stats.items(): agg[k] += v
    lat += w.land_latency
    for l in w.logs:
        if 'CHAOS:' in l and '->' not in l and '===' not in l:
            faults[l.split('CHAOS: ')[1].split(' ')[0]] += 1
lat.sort()
print(json.dumps({'seeds': n1-n0, 'passed': n1-n0-len(fails), 'fails': fails[:10], 'stats': dict(agg),
  'land_p50': round(lat[len(lat)//2],2), 'land_p95': round(lat[int(len(lat)*.95)],2), 'land_max': round(lat[-1],1),
  'fault_actions': dict(faults)}, indent=1))
