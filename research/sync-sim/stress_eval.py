"""Metrics of STRESS-PLAN.md section 3.1, computed from a finished stress_lib.Run (its event list, samples and world).
Also the aggregation helpers used by stress_report.py. No verdict is ever computed by reading logs by hand."""
import json, os, re, statistics


def pct(xs, q):
    xs = sorted(xs)
    return round(xs[min(len(xs) - 1, int(len(xs) * q))], 3) if xs else None


def landings(r):
    """cid -> (t, v, author, commit id, index) for the first VALID landing of each change."""
    w, st = r.w, r.w.st
    out = {}
    for i, c in enumerate(w.main):
        if i and st.oracle.valid[i][0]:
            ch = c['tr'].get('change')
            if ch and ch not in out:
                out[ch] = (st.land_t.get(c['id']), c['tr'].get('v'), c['tr'].get('author'), c['id'], i)
    return out


def window(r, t0, t1, authors=None, land=None):
    """Landings accepted in [t0, t1) and landing times of changes submitted in [t0, t1)."""
    w = r.w
    land = land or landings(r)
    n = sum(1 for cid, (t, v, a, _, _) in land.items() if t is not None and t0 <= t < t1 and (authors is None or a in authors))
    lat = [t - w.submit_time[cid] for cid, (t, v, a, _, _) in land.items()
           if t is not None and cid in w.submit_time and t0 <= w.submit_time[cid] < t1 and (authors is None or a in authors)]
    return {'landed': n, 'p50': pct(lat, .5), 'p95': pct(lat, .95), 'n_lat': len(lat)}


def compute(r):
    w, st = r.w, r.w.st
    ev = r.rec.mem
    land = landings(r)
    lat = [t - w.submit_time[cid] for cid, (t, v, a, _, _) in land.items() if t is not None and cid in w.submit_time]
    m = {'sim_end': round(w.t, 2), 'n': w.n, 'main_len': len(w.main)}
    m['landing'] = {'n': len(lat), 'p50': pct(lat, .5), 'p95': pct(lat, .95), 'p99': pct(lat, .99),
                    'max': round(max(lat), 3) if lat else None}
    # fate split
    fate = {'created': 0, 'landed': 0, 'parked': 0, 'pending': 0, 'lost_wiped': 0, 'abandoned': {}}
    overdue_pending, landed_late, max_wait = 0, 0, 0.0
    per_author = {}
    pend = {cid for mm in w.machines.values() for cid in mm.order}
    for mid, cid, t0 in st.created:
        fate['created'] += 1
        pa = per_author.setdefault(mid, {'created': 0, 'landed': 0})
        pa['created'] += 1
        if cid in land:
            fate['landed'] += 1
            pa['landed'] += 1
            lt = land[cid][0]
            if lt is not None:
                max_wait = max(max_wait, lt - t0)
                if lt - t0 > 900:
                    landed_late += 1
        elif cid in w.parked:
            fate['parked'] += 1
        elif cid in st.aband:
            why = st.aband[cid][0]
            fate['abandoned'][why] = fate['abandoned'].get(why, 0) + 1
        elif cid in pend:
            fate['pending'] += 1
            max_wait = max(max_wait, w.t - t0)
            if w.t - t0 > 900:
                overdue_pending += 1
        else:
            fate['lost_wiped'] += 1
    fate['overdue_pending'] = overdue_pending
    fate['landed_after_900s_not_parked'] = landed_late
    fate['abandoned_total'] = sum(fate['abandoned'].values())
    m['fate'] = fate
    m['max_wait_s'] = round(max_wait, 2)
    nl = max(1, len(land))
    vs = [v for (_, v, _, _, _) in land.values() if isinstance(v, int)]
    m['rejects_per_landed'] = round(w.stats['rejects'] / nl, 4)
    m['versions_per_landed'] = round(statistics.mean(vs), 4) if vs else None
    fa = getattr(r, 'fair_authors', None) or [x for x in w.ids if x not in st.attackers]
    tot = sum(per_author.get(a, {}).get('landed', 0) for a in fa)
    if tot and fa:
        m['fairness'] = round(min(per_author.get(a, {}).get('landed', 0) for a in fa) / (tot / len(fa)), 4)
    else:
        m['fairness'] = None
    m['per_author'] = per_author
    m['stats'] = {k: (round(v, 3) if isinstance(v, float) else v) for k, v in w.stats.items()}
    # depositions
    pushes = [(e['t'], e['m']) for e in ev if e['k'] == 'push' and e.get('ok')]
    dep, dep_working = [], 0
    for e in ev:
        if e['k'] == 'lease':
            if e.get('proof', 0) > 0:
                working = any(p[1] == e['prev'] and e['t'] - 10 <= p[0] <= e['t'] for p in pushes)
                dep.append({'t': e['t'], 'n': e['n'], 'deposed': e['prev'], 'by': e['leader'], 'proof': e['proof'], 'working': working})
                dep_working += working
    m['takeovers'] = [{'t': e['t'], 'n': e['n'], 'term': e['term'], 'leader': e['leader'], 'prev': e['prev'], 'age': e['age'],
                       'proof': e['proof']} for e in ev if e['k'] == 'lease'][:200]
    m['depositions'] = dep[:100]
    m['depositions_working'] = dep_working
    m['illegit_alarms'] = sum(1 for e in ev if e['k'] == 'log' and 'took the lease' in e['msg'])
    m['foreign_sig_alarms'] = sum(1 for e in ev if e['k'] == 'log' and 'foreign signature' in e['msg'])
    m['suspect_notes'] = [{'t': e['t'], 'n': e['n'], 'm': e['m'], 'term': e['term'], 'why': e['why']} for e in ev if e['k'] == 'suspect'][:200]
    m['convergence_s'] = r.conv
    # invalid commits: detection and repair
    inv = []
    alarm = {}
    esc = {}
    for e in ev:
        if e['k'] == 'log':
            mm = re.match(r'(\S+) ALARM: commit (\S+) invalid', e['msg'])
            if mm:
                alarm.setdefault(mm.group(2), {}).setdefault(mm.group(1), e['t'])
            mm = re.match(r'\S+ cannot auto-repair (\S+):', e['msg'])
            if mm:
                esc.setdefault(mm.group(1), e['t'])
    repaired = {}
    for i, c in enumerate(w.main):
        rp = c['tr'].get('repair') if isinstance(c.get('tr'), dict) else None
        if i and rp and st.oracle.valid[i][0]:
            repaired.setdefault(rp, st.land_t.get(c['id']))
    alive = [x.id for x in w.machines.values() if x.alive]
    for bid in st.oracle.bad:
        t0 = st.land_t.get(bid)
        al = alarm.get(bid, {})
        det = max(al[a] for a in alive) - t0 if t0 is not None and alive and all(a in al for a in alive) else None
        rt = repaired.get(bid)
        et = esc.get(bid)
        inv.append({'id': bid, 't': t0, 'detect_s': round(det, 3) if det is not None else None,
                    'repair_s': round(rt - t0, 3) if rt is not None and t0 is not None else None,
                    'escalate_s': round(et - t0, 3) if et is not None and t0 is not None else None})
    dets = [x['detect_s'] for x in inv if x['detect_s'] is not None]
    m['invalid'] = {'n': len(inv), 'detected_by_all': len(dets), 'detect_p50': pct(dets, .5), 'detect_p95': pct(dets, .95),
                    'repaired': sum(1 for x in inv if x['repair_s'] is not None),
                    'escalated': sum(1 for x in inv if x['escalate_s'] is not None and x['repair_s'] is None),
                    'open': sum(1 for x in inv if x['repair_s'] is None and x['escalate_s'] is None),
                    'last_fix_t': max([x['t'] + (x['repair_s'] if x['repair_s'] is not None else x['escalate_s'])
                                       for x in inv if x['t'] is not None and (x['repair_s'] is not None or x['escalate_s'] is not None)] or [0]) or None,
                    'first': inv[:20]}
    # side refs and volume
    S = r.samples
    if S:
        m['refs'] = {k: {'max': max(s[k] for s in S), 'last': S[-1][k]} for k in
                     ('gpool', 'served_pool', 'tombs', 'sus_terms', 'lease_log', 'pool_max', 'late_max', 'rpcs_max', 'audit_gap')}
        if any('audit_lag_model' in s for s in S):
            m['refs']['audit_lag_model_max'] = max(s.get('audit_lag_model', 0) for s in S)
        b = [s for s in S if 'bytes' in s]
        if b:
            m['refs']['bytes_last'] = b[-1]['bytes']
    T = max(w.t, 1e-9)
    m['volume'] = {'msgs': w.stats['msgs'], 'msgs_per_s': round(w.stats['msgs'] / T, 2),
                   'msgs_per_landed': round(w.stats['msgs'] / nl, 1), 'by_kind': dict(st.msgs),
                   'git': dict(st.git), 'git_per_s': {str(k): round(v / T, 3) for k, v in st.git.items()}}
    m['crashes_contained'] = len(st.crashes)
    m['parked'] = len(w.parked)
    m['elections'] = w.stats['elections']
    m['split_s'] = round(w.stats['split_brain_time'], 3)
    m['suspicions'] = w.stats['suspicions']
    m['max_renewal_gap_s'] = round(st.max_gap, 3)
    m['extra'] = r.extra
    return m


# ---------------------------------------------------------------- aggregation over runs
def load_runs(root, suite=None):
    out = []
    for dp, dn, fn in os.walk(root):
        if 'verdict.json' in fn and not any(x.startswith('_') for x in os.path.relpath(dp, root).split(os.sep)):
            try:
                v = json.load(open(os.path.join(dp, 'verdict.json')))
            except Exception:
                continue
            if suite and v.get('suite') != suite:
                continue
            try:
                v['metrics'] = json.load(open(os.path.join(dp, 'metrics.json')))
            except Exception:
                v['metrics'] = {}
            v['path'] = os.path.relpath(dp, os.path.dirname(root))
            out.append(v)
    out.sort(key=lambda v: (v['suite'], v['case'], v['seed']))
    return out
