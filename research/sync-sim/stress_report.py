"""Aggregates stress_runs/ into per-case tables and the verdicts that need two runs (attack against control of the same
seed). Writes stress_runs/SUMMARY.json and stress_runs/TABLES.md. Every number in STRESS-RESULTS.md comes from here.

  PYTHONHASHSEED=0 python3 stress_report.py
"""
import os, sys, json, statistics, collections
os.environ.setdefault('PYTHONHASHSEED', '0')
import stress_eval

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, 'stress_runs')
TH = json.load(open(os.path.join(HERE, 'stress_thresholds.json')))


def med(xs):
    xs = [x for x in xs if isinstance(x, (int, float)) and not isinstance(x, bool)]
    return round(statistics.median(xs), 3) if xs else None


def rng(xs):
    xs = [x for x in xs if isinstance(x, (int, float)) and not isinstance(x, bool)]
    return (round(min(xs), 3), round(statistics.median(xs), 3), round(max(xs), 3)) if xs else None


def fmt(v):
    if v is None:
        return '-'
    if isinstance(v, float):
        return f'{v:.3g}' if abs(v) < 1000 else f'{v:.0f}'
    if isinstance(v, (list, tuple)) and len(v) == 3 and all(isinstance(x, (int, float)) for x in v):
        return f'{fmt(v[0])} / {fmt(v[1])} / {fmt(v[2])}'
    return str(v)


def by_case(runs):
    g = collections.OrderedDict()
    for v in runs:
        g.setdefault((v['suite'], v['case']), []).append(v)
    return g


def case_row(vs):
    n = len(vs)
    verd = collections.Counter(v['verdict'] for v in vs)
    fails = collections.Counter()
    for v in vs:
        for c in v['checks']:
            if c['ok'] is False:
                fails[(c['kind'], c['id'])] += 1
    reruns = [v.get('rerun') for v in vs if v.get('rerun') is not None]
    return {'seeds': n, 'pass': verd.get('pass', 0), 'fail_soft': verd.get('fail_soft', 0), 'fail_hard': verd.get('fail_hard', 0),
            'failing_checks': {f'{k[1]} ({k[0]})': c for k, c in sorted(fails.items())},
            'fail_seeds': sorted(v['seed'] for v in vs if v['verdict'] != 'pass'),
            'reruns_match': f"{sum(1 for x in reruns if x)}/{len(reruns)}" if reruns else None}


def check_values(vs, cid):
    out = []
    for v in vs:
        for c in v['checks']:
            if c['id'] == cid:
                out.append(c['value'])
    return out


def ex(vs, key):
    return [v['extra'].get(key) for v in vs]


def main():
    runs = stress_eval.load_runs(OUT)
    for v in runs:
        p = os.path.join(HERE, v['path'], 'rerun.json')
        v['rerun'] = json.load(open(p)).get('all_match') if os.path.exists(p) else None
    G = by_case(runs)
    S = {'runs': len(runs), 'by_suite': {}, 'cases': {}, 'cross': {}}
    for (suite, case), vs in G.items():
        S['by_suite'].setdefault(suite, collections.Counter())[vs[0]['verdict'] if False else 'runs'] += len(vs)
        for v in vs:
            S['by_suite'][suite][v['verdict']] += 1
        row = case_row(vs)
        num = {}
        keys = collections.Counter(k for v in vs for k in v['extra'])
        for k in keys:
            vals = ex(vs, k)
            r_ = rng(vals)
            if r_ is not None:
                num[k] = r_
            elif all(isinstance(x, (bool, str, type(None))) for x in vals):
                num[k] = dict(collections.Counter(str(x) for x in vals))
        row['extra'] = num
        row['char'] = {}
        for c in vs[0]['checks']:
            if c['kind'] == 'char':
                vals = check_values(vs, c['id'])
                r_ = rng(vals)
                row['char'][c['id']] = r_ if r_ is not None else dict(collections.Counter(json.dumps(x, default=str)[:80] for x in vals))
        S['cases'][f'{suite}/{case}'] = row
    S['by_suite'] = {k: dict(v) for k, v in S['by_suite'].items()}
    X = S['cross']

    def get(case, suite='edge'):
        return {v['seed']: v for v in G.get((suite, case), [])}

    # ---- E-H3: honest landings in the attack window against the control of the same seed
    ctl = get('E-H3@control')
    ctl0 = get('E-H3@control_hold0')
    h3 = {}
    for (suite, case), vs in G.items():
        if case.startswith('E-H3@p'):
            base = ctl0 if case.endswith('hold0') else ctl
            shares = [v['extra']['honest_landed_window'] / base[v['seed']]['extra']['honest_landed_window']
                      for v in vs if v['seed'] in base and 'honest_landed_window' in v['extra'] and base[v['seed']]['extra'].get('honest_landed_window')]
            lim = TH['E-H3']['honest_share_min']
            h3[case] = {'seeds': len(shares), 'share_min_med_max': rng(shares), 'seeds_below_limit': sum(1 for s in shares if s < lim),
                        'limit': lim, 'honest_deposed_runs': sum(1 for v in vs if v['extra'].get('honest_deposed', 0) > 0),
                        'elections_med': med(ex(vs, 'elections_window')), 'suspicions_med': med(ex(vs, 'suspicions_window')),
                        'verdict': 'fail' if sum(1 for s in shares if s < lim) >= 2 else 'pass'}
    X['E-H3'] = h3
    # ---- E-L1 sweep
    l1 = []
    for (suite, case), vs in G.items():
        if case.startswith('E-L1@'):
            took = [v for v in vs if v['extra'].get('takeovers')]
            ages = [a for v in vs for a in v['extra'].get('ages', [])]
            l1.append({'d': vs[0]['extra'].get('d'), 'seeds': len(vs), 'runs_with_takeover': len(took), 'min_age_at_takeover': round(min(ages), 3) if ages else None,
                       'max_age_at_takeover': round(max(ages), 3) if ages else None, 'split_max': max(ex(vs, 'split') or [0]),
                       'max_gap_no_takeover': max([v['extra'].get('max_renewal_gap', 0) for v in vs if not v['extra'].get('takeovers')] or [0]),
                       'not_pass': sum(1 for v in vs if v['verdict'] != 'pass'),
                       'failing': dict(collections.Counter(c['id'] for v in vs for c in v['checks'] if c['ok'] is False))})
    X['E-L1'] = sorted(l1, key=lambda x: x['d'] or 0)
    # ---- pressure cross-run verdicts
    def share_vs(base_case, case, key='honest_landed_window', suite='pressure'):
        b, a = get(base_case, suite), get(case, suite)
        return [a[s]['extra'][key] / b[s]['extra'][key] for s in a if s in b and b[s]['extra'].get(key) and key in a[s]['extra']]
    p8 = {}
    for rate in ('0.1', '1', '5'):
        sh = share_vs('P8@push_0', f'P8@push_{rate}')
        p8[f'push_{rate}'] = {'share_min_med_max': rng(sh), 'seeds': len(sh)}
    if p8.get('push_0.1', {}).get('seeds'):
        lim = TH['P8']['honest_share_min_at_0.1_per_s']
        sh = share_vs('P8@push_0', 'P8@push_0.1')
        p8['push_0.1']['seeds_below_limit'] = sum(1 for s in sh if s < lim)
        p8['push_0.1']['limit'] = lim
    sh = share_vs('P8@hold_control', 'P8@hold_attack')
    p8['hold_attack'] = {'share_min_med_max': rng(sh), 'seeds': len(sh)}
    for kind in ('pool', 'tombs', 'suspect'):
        sh = share_vs('P8@flood_none', f'P8@flood_{kind}')
        p8[f'flood_{kind}'] = {'share_min_med_max': rng(sh), 'seeds': len(sh)}
    X['P8'] = p8
    p1a = {}
    for n in (5, 10, 20, 35, 50):
        vs = G.get(('pressure', f'P1a@n{n}_chaos'), [])
        sp = [v['extra'].get('split') for v in vs if v['extra'].get('split') is not None]
        if sp:
            p1a[n] = {'split_mean': round(statistics.mean(sp), 3), 'split_max': round(max(sp), 3), 'limit_mean': TH['P1a']['chaos']['split_mean_s'],
                      'ok': statistics.mean(sp) <= TH['P1a']['chaos']['split_mean_s']}
    X['P1a_chaos_split'] = p1a
    knee = {}
    for n in (5, 10, 20, 35, 50):
        vs = G.get(('pressure', f'P1b@n{n}_calm'), [])
        p95 = [v['extra'].get('p95') for v in vs if v['extra'].get('p95') is not None]
        if p95:
            knee[n] = {'p95_runs': p95, 'all_le_10': all(x <= 10 for x in p95), 'landed_per_s': med(ex(vs, 'landed_per_s_60_180')),
                       'offered_per_s': 0.5 * n}
    ok_n = [n for n, d in knee.items() if d['all_le_10']]
    X['P1b_knee'] = {'by_n': knee, 'largest_n_with_p95_le_10': max(ok_n) if ok_n else None,
                     'limit_at_least': TH['P1b']['largest_n_with_p95_le_10s_at_least']}
    json.dump(S, open(os.path.join(OUT, 'SUMMARY.json'), 'w'), indent=1, default=str)
    # ---- markdown tables
    L = ['# Per-case tables (generated by stress_report.py from the verdict files)', '']
    for suite in sorted({k[0] for k in G}):
        L += [f'## Suite: {suite}', '', '| Case | Seeds | Pass | Soft fail | Hard fail | Failing checks (runs) | Reruns identical |', '|---|---|---|---|---|---|---|']
        for (s_, case), vs in G.items():
            if s_ != suite:
                continue
            row = S['cases'][f'{suite}/{case}']
            fc = '; '.join(f'{k}: {v}' for k, v in row['failing_checks'].items()) or '-'
            L.append(f"| {case} | {row['seeds']} | {row['pass']} | {row['fail_soft']} | {row['fail_hard']} | {fc} | {row['reruns_match'] or '-'} |")
        L.append('')
    open(os.path.join(OUT, 'TABLES.md'), 'w').write('\n'.join(L) + '\n')
    print(json.dumps(S['by_suite'], indent=1))
    print('cases:', len(S['cases']))


if __name__ == '__main__':
    main()
