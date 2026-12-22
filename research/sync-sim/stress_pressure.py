"""Pressure suite of STRESS-PLAN.md section 3. Workload W1 everywhere (calibrated in stress_runs/calib/GATE.json).
Thresholds come from stress_thresholds.json; comparisons with a baseline run are made by stress_report.py."""
import json, random
import stress_lib as L
from stress_lib import TH, byz_push, signed_version, inject
from stress_cases_calib import chaos_phase, keep_lat
import stress_eval
from stress_eval import landings, window, pct
from sim import H, apply_patch, check

S5 = range(1, 6)
S3 = range(1, 4)
S2 = range(1, 3)


def tr_of(ver, seq, term=99):
    return {'change': ver['cid'], 'v': ver['v'], 'author': ver['author'], 'edits': ver['edits'],
            'after': ver['after'], 'sig': ver['sig'], 'term': term, 'seq': seq}


def snap(r):
    """Numbers at the end of the loaded phase (before healing), so that the quiet period does not dilute them."""
    w = r.w
    land = landings(r)
    return {'t': w.t, 'landed': len(land), 'msgs': w.stats['msgs'], 'pending': sum(len(m.order) for m in w.machines.values()),
            'elections': w.stats['elections'], 'split': w.stats['split_brain_time'], 'suspicions': w.stats['suspicions'],
            'rejects': w.stats['rejects'], 'git': dict(w.st.git)}


def lease_events(r, t0=0.0, t1=1e18):
    return [e for e in r.rec.mem if e['k'] == 'lease' and t0 <= e['t'] < t1]


# ================================================================ P1 scale
def p1a(r, n, chaos=False):
    w = r.build(n=n, workload='w1', w1={'rate': 2.5 / n})
    th = TH()['P1a']
    if chaos:
        chaos_phase(r, r.chaos(wide=True), 5.0, 180.0)
    else:
        r.go(180.0)
    s = snap(r)
    r.heal()
    r.quiet(120.0 if n < 50 else 180.0)
    m = stress_eval.compute(r)
    lz = m['landing']
    r.extra.update(n=n, chaos=chaos, at_180=s, msgs_per_landed_180=round(s['msgs'] / max(1, s['landed']), 1),
                   git_per_s_180={k: round(v / 180.0, 2) for k, v in s['git'].items()}, p50=lz['p50'], p95=lz['p95'], p99=lz['p99'],
                   rejects_per_landed=m['rejects_per_landed'], split=m['split_s'], elections=m['elections'], conv=r.conv,
                   landed=m['fate']['landed'], created=m['fate']['created'])
    if not chaos:
        c = th['calm']
        r.check('p50_s', 'soft', lz['p50'], '<=', c['p50_s'])
        r.check('p95_s', 'soft', lz['p95'], '<=', c['p95_s'])
        r.check('p99_s', 'soft', lz['p99'], '<=', c['p99_s'])
        r.check('rejects_per_landed', 'soft', m['rejects_per_landed'], '<=', c['rejects_per_landed'])
        r.check('elections', 'soft', m['elections'], '==', c['elections'])
        r.check('split_s', 'soft', m['split_s'], '<=', c['split_s'])
        r.check('parked', 'soft', m['parked'], '==', c['parked'])
        r.check('msgs_per_landed', 'soft', r.extra['msgs_per_landed_180'], '<=', 8 * n + 40)
    else:
        c = th['chaos']
        r.check('convergence_s', 'soft', r.conv, '<=', c['converge_s_n50'] if n >= 50 else c['converge_s'])
        r.check('split_s_this_run', 'soft', m['split_s'], '<=', c['split_max_s'])
    r.check('git_requests_per_s', 'char', round(sum(s['git'].values()) / 180.0, 1), '==', None)


def p1b(r, n, chaos=False, T=180.0):
    w = r.build(n=n, workload='w1', w1={'rate': 0.5})
    if chaos:
        chaos_phase(r, r.chaos(wide=True), 5.0, T)
    else:
        r.go(T)
    s = snap(r)
    cap = window(r, T / 3.0, T)['landed'] / (T * 2.0 / 3.0)
    r.heal()
    allow = s['pending'] / 10.0 + 60.0
    r.quiet(allow + 60.0)
    m = stress_eval.compute(r)
    lz = m['landing']
    r.extra.update(n=n, chaos=chaos, offered_per_s=0.5 * n, T=T, landed_per_s_60_180=round(cap, 2), backlog_at_180=s['pending'],
                   drain_allow_s=round(allow, 1), drain_s=r.conv, p50=lz['p50'], p95=lz['p95'], p99=lz['p99'],
                   msgs_per_s_180=round(s['msgs'] / T, 1), rejects_per_landed=m['rejects_per_landed'], elections=m['elections'],
                   suspicions=m['suspicions'], landed=m['fate']['landed'], created=m['fate']['created'], parked=m['parked'])
    r.check('p95_s', 'char', lz['p95'], '<=', 10, 'the knee is the largest n with p95 <= 10 s (stress_report.py)')
    r.check('backlog_drains_in_time', 'soft', r.conv, '<=', round(allow, 1))
    r.check('landed_per_s', 'char', round(cap, 2), '==', None)


# ================================================================ P2 hot-function contention
def p2(r, share, k, n):
    w = r.build(n=n, workload='w1', w1={'rate': 2.5 / n, 'hot_share': share, 'hot_k': k})
    th = TH()['P2']
    r.go(180.0)
    s = snap(r)
    r.heal()
    r.quiet(120.0)
    m = stress_eval.compute(r)
    r.extra.update(share=share, hot_k=k, n=n, rejects_per_landed=m['rejects_per_landed'], versions_per_landed=m['versions_per_landed'],
                   fairness=m['fairness'], max_wait=m['max_wait_s'], p50=m['landing']['p50'], p95=m['landing']['p95'],
                   landed=m['fate']['landed'], created=m['fate']['created'], abandoned=m['fate']['abandoned_total'],
                   elections=m['elections'], suspicions=m['suspicions'])
    if share == 0.5:
        r.check('versions_per_landed', 'soft', m['versions_per_landed'], '<=', th['hot_share_0.5']['versions_per_landed'])
        r.check('fairness', 'soft', m['fairness'], '>=', th['hot_share_0.5']['fairness'])
    r.check('max_wait_s', 'soft', m['max_wait_s'], '<=', th['max_wait_s'], 'every author reacts at once')
    r.check('rejects_per_landed', 'char', m['rejects_per_landed'], '==', None)


# ================================================================ P3 long runs: an office day
def office_day(r, T, rs, ids, lo=600.0):
    """Per hour: 6 laptop sleeps, 2 git outages of 30 s, 1 partition of 60 s, 1 restart. The first and the last ten
    minutes stay free of faults so that they can be compared."""
    w = r.w
    hours = int(round(T / 3600.0))
    def tpick(h):
        a, b = max(lo, h * 3600.0), min(T - 600.0, (h + 1) * 3600.0 - 70.0)
        return rs.uniform(a, b)
    for h in range(hours):
        for _ in range(6):
            mid, d = rs.choice(ids), rs.uniform(30.0, 300.0)
            r.at(tpick(h), (lambda mid=mid, d=d: r.freeze(mid, d)), None)
        for _ in range(2):
            def down():
                r.rec.ev('harness', None, msg='git down 30 s')
                w.remote_up = False
                w.at(30.0, setattr, w, 'remote_up', True)
            r.at(tpick(h), down)
        t = tpick(h)
        sh = list(ids)
        rs.shuffle(sh)
        k = max(1, len(sh) * 2 // 5)
        r.at(t, (lambda sh=sh, k=k: setattr(w, 'partition', [set(sh[:k]), set(sh[k:])])), 'partition for 60 s')
        r.at(t + 60.0, lambda: setattr(w, 'partition', None), 'partition healed')
        mid = rs.choice(ids)
        t = tpick(h)
        r.at(t, (lambda mid=mid: r.kill(mid)))
        r.at(t + 10.0, (lambda mid=mid: r.restart(mid)))


def drift(r, T):
    S = r.samples
    def rate(key, a, b):
        xs = [s for s in S if a <= s['t'] <= b]
        return (xs[-1][key] - xs[0][key]) / max(1e-9, xs[-1]['t'] - xs[0]['t']) if len(xs) > 1 else None
    first, last = window(r, 0.0, 600.0), window(r, T - 600.0, T)
    hourly = []
    for s in S:
        if abs(s['t'] % 3600.0) < 1e-6 or abs(s['t'] - T) < 1e-6:
            hourly.append({'t': s['t'], 'gpool': s['gpool'], 'tombs': s['tombs'], 'sus_terms': s['sus_terms'], 'lease_log': s['lease_log'],
                           'pool_max': s['pool_max'], 'late_max': s['late_max'], 'main': s['main']})
    by = [(s['t'], s['bytes']) for s in S if 'bytes' in s]
    return {'p95_first10': first['p95'], 'p95_last10': last['p95'], 'p50_first10': first['p50'], 'p50_last10': last['p50'],
            'msgs_per_s_first10': rate('msgs', 0.0, 600.0), 'msgs_per_s_last10': rate('msgs', T - 600.0, T),
            'served_pool_max': max(s['served_pool'] for s in S), 'hourly': hourly,
            'bytes_first': by[0] if by else None, 'bytes_last': by[-1] if by else None}


def p3(r, hours):
    T = hours * 3600.0
    w = r.build(n=5, workload='w1', w1={'rate': 0.5}, sample_every=10.0, bytes_every=600.0)
    th = TH()['P3']
    office_day(r, T, random.Random(r.seed * 13 + 7), w.ids)
    r.go(T)
    s = snap(r)
    r.heal()
    r.quiet(180.0)
    m = stress_eval.compute(r)
    d = drift(r, T)
    r.extra.update(hours=hours, drift=d, depositions_working=m['depositions_working'], parked=m['parked'],
                   overdue=m['fate']['overdue_pending'] + m['fate']['landed_after_900s_not_parked'], landed=m['fate']['landed'],
                   created=m['fate']['created'], elections=m['elections'], suspicions=m['suspicions'], split=m['split_s'])
    r.check('p95_last10_over_first10', 'soft', round(d['p95_last10'] / d['p95_first10'], 3) if d['p95_first10'] and d['p95_last10'] else None,
            '<=', th['p95_last10_over_first10'])
    r.check('msgs_last10_over_first10', 'soft', round(d['msgs_per_s_last10'] / d['msgs_per_s_first10'], 3), '<=', th['msgs_last10_over_first10'])
    r.check('served_pool_max', 'soft', d['served_pool_max'], '<=', th['served_pool_max'])
    r.check('parked', 'soft', m['parked'], '==', th['parked_in_calm'], 'parked anywhere in the run')
    r.check('overdue', 'soft', r.extra['overdue'], '==', th['overdue'])
    r.check('depositions_of_a_working_sequencer', 'soft', m['depositions_working'], '==', th['depositions_working'])
    r.check('ref_growth', 'char', d['hourly'][-1] if d['hourly'] else None, '==', None)


# ================================================================ P4 slow checks
def holds_used(r):
    """Share of rejected versions whose next version was submitted within the 4 s reservation."""
    sub = {}
    for e in r.rec.mem:
        if e['k'] == 'submit':
            sub.setdefault((e['cid'], e['v']), e['t'])
    tot = used = 0
    seen = set()
    for e in r.rec.mem:
        if e['k'] == 'reject' and isinstance(e.get('v'), int) and (e['cid'], e['v']) not in seen:
            seen.add((e['cid'], e['v']))
            tot += 1
            t2 = sub.get((e['cid'], e['v'] + 1))
            if t2 is not None and t2 - e['t'] <= 4.0:
                used += 1
    return tot, used


def p4(r, c, reading='B'):
    total = 2.5 if c == 0 else 0.5 / c
    T = max(180.0, 40.0 * c)
    w = r.build(n=5, workload='w1', w1={'rate': total / 5.0}, slow={'c': c, 'reading': reading} if c else None)
    th = TH()['P4']['reading_B']
    r.go(T)
    s = snap(r)
    timeouts = sum(1 for e in r.rec.mem if e['k'] == 'log' and 'step timed out' in e['msg'])
    r.heal()
    r.quiet(150.0 + 30.0 * c)
    m = stress_eval.compute(r)
    tot, used = holds_used(r)
    lz = m['landing']
    r.extra.update(c=c, reading=reading, offered_per_s=total, T=T, p50=lz['p50'], p95=lz['p95'], landed=m['fate']['landed'],
                   created=m['fate']['created'], parked=m['parked'], abandoned=m['fate']['abandoned_total'], pending_end=m['fate']['pending'],
                   landed_at_T=s['landed'], elections=m['elections'], suspicions=m['suspicions'],
                   depositions=len(m['depositions']), depositions_working=m['depositions_working'], step_timeouts_before_heal=timeouts,
                   rejected_versions=tot, rebuilt_within_4s=used, audit_lag_model_max=m.get('refs', {}).get('audit_lag_model_max'),
                   versions_per_landed=m['versions_per_landed'])
    kind = 'soft' if reading == 'B' else 'char'
    r.check('p95_s', kind, lz['p95'], '<=', 20 * c + 5)
    r.check('elections', kind, m['elections'], '==', th['elections'])
    r.check('suspicion_notes', kind, m['suspicions'], '==', th['suspicions'])
    if c <= 60:
        r.check('parked', kind, m['parked'], '==', th['parked_for_c_le_60'])
    else:
        r.check('parked_share', 'char', round(m['parked'] / max(1, m['fate']['created']), 3), '==', None, 'H4')
    r.check('depositions_of_a_working_sequencer', 'char', m['depositions_working'], '==', None, 'H2')
    r.check('rebuilt_within_reservation_share', 'char', round(used / tot, 3) if tot else None, '==', None, 'H3')
    r.check('landed_share', 'char', round(m['fate']['landed'] / max(1, m['fate']['created']), 3), '==', None)


def p4_burst(r, c, reading):
    """H1: eight ready changes at once; do the batch's checks fit in the 10 s step deadline?"""
    w = r.build(n=20, workload='none', drop=0.0, slow={'c': c, 'reading': reading, 'author': False})
    def down():
        w.remote_up = False
        w.at(10.0, setattr, w, 'remote_up', True)
    r.at(10.0, down, 'git down for 10 s')
    made = []
    for i in range(8):
        r.at(11.0 + 0.2 * i, (lambda i=i: made.append(w.machines[f'M{i + 2}'].make_change(('add', f'b.n{i}', (), 'b')))))
    r.go(200.0)
    land = landings(r)
    done = [land[x][0] for x in made if x in land]
    timeouts = sum(1 for e in r.rec.mem if e['k'] == 'log' and 'step timed out' in e['msg'])
    r.extra.update(c=c, reading=reading, batch_check_s=8 * c, landed_by_200=len(done), all_landed_after_release_s=round(max(done) - 20.0, 2) if len(done) == 8 else None,
                   step_timeouts=timeouts, elections=w.stats['elections'], suspicions=w.stats['suspicions'],
                   checks_started=sum(1 for e in r.rec.mem if e['k'] == 'check'))
    r.heal()
    r.quiet(150.0)
    r.check('landed_by_200s', 'char', len(done), '==', 8, 'H1: under reading A a batch whose checks exceed the 10 s deadline never lands')
    r.check('step_timeouts', 'char', timeouts, '==', None)


# ================================================================ P5 big refactors in a 200-function tree
def p5(r, size, react, claims, kind='multi', T=300.0):
    w = r.build(n=5, workload='w1', w1={'rate': {'M1': 0.5, 'M2': 0.5, 'M3': 0.5, 'M4': 0.5}, 'cap': 260,
                                        'honor_claims': claims, 'ops': (0.8, 0.2, 0.0)})
    th = TH()['P5']
    rs = random.Random(r.seed * 17 + 3)
    tree = w.main[0]['tree']                     # the root tree is one shared object: grow it before anything runs
    for i in range(180):
        tree[f"{'abcde'[i % 5]}.h{i}"] = (tuple(sorted(rs.sample(sorted(tree), rs.randint(0, 2)))), 'b0')
    if kind == 'hub':
        tree['hub.core'] = ((), 'b0')
        for u in rs.sample([x for x in sorted(tree) if x != 'hub.core'], size - 2):
            tree[u] = (tuple(sorted(set(tree[u][0]) | {'hub.core'})), tree[u][1])
    m5 = w.machines['M5']
    m5.profile = {'react': react, 'rate': 1.0}
    st = {}

    def start():
        view = m5.local_view()
        if kind == 'hub':
            units = ['hub.core'] + [u for u in sorted(view) if 'hub.core' in view[u][0]]
            intent = ('rename', 'hub.core', 'hub.core2')
        else:
            units = rs.sample(sorted(view), min(size, len(view)))
            intent = ('multi', [('modify', u, view[u][0], H('refactor', u)) for u in units])
        st['units'] = len(units)
        if claims:
            until = w.t + 5.0 + 30.0
            for u in units:
                m5.claims[u] = ('M5', until)
            w.broadcast('M5', {'k': 'CLAIM', 'units': units, 'until': until})
        w.at(5.0, lambda: st.__setitem__('cid', m5.make_change(intent, base_view=view)))
    r.at(30.0, start, f'M5 starts a refactor touching {size} functions ({kind})')
    r.go(T)
    s = snap(r)
    land = landings(r)
    cid = st.get('cid')
    others = [(mid, c) for (mid, c, t0) in w.st.created if mid != 'M5']
    ab = sum(1 for (_, c) in others if c in w.st.aband and c not in land)
    rej = [e for e in r.rec.mem if e['k'] == 'reject' and e['cid'] == cid]
    nver = max([e['v'] for e in r.rec.mem if e['k'] == 'submit' and e['cid'] == cid] or [0])
    fate = 'landed' if cid in land else ('parked' if cid in w.parked else ('abandoned: ' + w.st.aband[cid][0] if cid in w.st.aband else 'pending'))
    r.extra.update(size=size, react=react, claims=claims, kind=kind, units=st.get('units'), fate_at_T=fate,
                   landed_after_s=round(land[cid][0] - 35.0, 2) if cid in land else None, versions=nver, rejects=len(rej),
                   function_seconds_reserved_approx=len({e['v'] for e in rej}) * st.get('units', 0) * 4,
                   others_created=len(others), others_abandoned=ab, others_abandoned_share=round(ab / max(1, len(others)), 4),
                   others_p95=window(r, 30.0, T, {'M1', 'M2', 'M3', 'M4'})['p95'])
    m5.profile = None
    r.heal()
    r.quiet(120.0)
    if size == 10 and claims and react <= 1.0:
        r.check('lands_within_s', 'soft', r.extra['landed_after_s'], '<=', th['size10_claims_fast']['lands_within_s'])
        r.check('versions', 'soft', nver, '<=', th['size10_claims_fast']['versions_max'])
    r.check('others_abandoned_share', 'soft', r.extra['others_abandoned_share'], '<=', th['collateral_abandoned_share_max'])
    r.check('refactor_landed', 'char', cid in land, '==', None)
    r.check('refactor_fate_at_T', 'char', fate, '==', None)


# ================================================================ P6 sustained loss and partitions
def p6(r, kind, level=0.0, rate=0.5):
    w = r.build(n=5, workload='w1', w1={'rate': rate})
    th = TH()['P6']
    T = 600.0
    if kind == 'loss_all':
        r.at(20.0, lambda: setattr(w, 'drop', level), f'{level:.0%} loss on every link')
    elif kind == 'loss_git':
        r.at(20.0, lambda: setattr(w.st, 'link_drop', lambda s, d, b: level if 'REMOTE' in (s, d) else b), f'{level:.0%} loss towards git only')
    elif kind == 'loss_peer':
        r.at(20.0, lambda: setattr(w.st, 'link_drop', lambda s, d, b: b if 'REMOTE' in (s, d) else level), f'{level:.0%} loss between peers only')
    elif kind == 'minority':
        r.at(20.0, lambda: setattr(w, 'partition', [{'M1', 'M2'}, {'M3', 'M4', 'M5'}]), 'sequencer in a minority of 2 for the whole run')
    elif kind == 'git_flap':
        def down():
            w.remote_up = False
            w.at(5.0, setattr, w, 'remote_up', True)
        r.every(20.0, 20.0, T - 10.0, down)
    elif kind == 'git_down_120':
        def down():
            r.rec.ev('harness', None, msg='git down 120 s')
            w.remote_up = False
            w.at(120.0, setattr, w, 'remote_up', True)
        r.at(100.0, down)
    r.go(T)
    s = snap(r)
    win = window(r, 20.0, T)
    el = len(lease_events(r, 20.0, T))
    r.heal()
    r.quiet(150.0)
    m = stress_eval.compute(r)
    r.extra.update(kind=kind, level=level, p50=win['p50'], p95=win['p95'], landed_20_600=win['landed'], elections=el,
                   elections_per_10min=round(el / ((T - 20.0) / 600.0), 2), split=round(s['split'], 2), suspicions=s['suspicions'],
                   landed=m['fate']['landed'], created=m['fate']['created'], abandoned=m['fate']['abandoned_total'], conv=r.conv,
                   rejects_per_landed=m['rejects_per_landed'])
    if kind in ('loss_all', 'loss_git') and level <= 0.3:
        r.check('p95_s', 'soft', win['p95'], '<=', th['loss_le_30']['p95_s'])
        r.check('elections_per_10min', 'soft', r.extra['elections_per_10min'], '<=', th['loss_le_30']['elections_per_10min'])
    elif kind in ('loss_all', 'loss_git') and level == 0.6:
        r.check('p50_s', 'soft', win['p50'], '<=', th['loss_60']['p50_s'])
    elif kind == 'loss_peer':
        r.check('p50_s', 'soft', win['p50'], '<=', th['peer_only']['p50_s'])
        r.check('p95_s', 'soft', win['p95'], '<=', th['peer_only']['p95_s'])
        r.check('elections', 'soft', el, '==', th['peer_only']['elections'])
    r.check('elections', 'char', el, '==', None) if kind != 'loss_peer' else None
    r.check('split_s', 'char', round(s['split'], 2), '==', None)
    r.check('p50_p95', 'char', [win['p50'], win['p95']], '==', None)


# ================================================================ P7 combinations
def p7_combo(r, reading='B'):
    n, c = 20, 2.0
    w = r.build(n=n, workload='w1', w1={'rate': (0.5 / c) / n, 'hot_share': 0.8}, slow={'c': c, 'reading': reading})
    chaos_phase(r, r.chaos(wide=True), 5.0, 600.0)
    s = snap(r)
    r.heal()
    r.quiet(300.0)
    m = stress_eval.compute(r)
    r.extra.update(reading=reading, p50=m['landing']['p50'], p95=m['landing']['p95'], landed=m['fate']['landed'], created=m['fate']['created'],
                   parked=m['parked'], abandoned=m['fate']['abandoned_total'], elections=m['elections'], suspicions=m['suspicions'],
                   split=m['split_s'], conv=r.conv, depositions_working=m['depositions_working'])
    r.check('convergence_s', 'char', r.conv, '==', None)
    r.check('landed_share', 'char', round(m['fate']['landed'] / max(1, m['fate']['created']), 3), '==', None)


def p7_office(r):
    T = 3600.0
    rates = {f'M{i}': 0.25 for i in range(1, 9)}
    w = r.build(n=10, workload='w1', w1={'rate': rates, 'honor_claims': True}, sample_every=10.0)
    rs = random.Random(r.seed * 19 + 1)
    office_day(r, T, rs, w.ids)
    bot, ref = w.machines['M9'], w.machines['M10']
    ref.profile = {'react': 15.0, 'rate': 1.0}
    st = {'refactors': []}

    def lint():
        if bot.alive and not bot.frozen and w.generating:
            v = bot.local_view()
            us = rs.sample(sorted(v), min(len(v), rs.randint(6, 10)))
            bot.make_change(('multi', [('modify', u, v[u][0], H('lint', u, w.t)) for u in us]))
    r.every(1.0 / 0.15, 5.0, T, lint)

    def refactor():
        if not (ref.alive and not ref.frozen):
            return
        view = ref.local_view()
        units = rs.sample(sorted(view), min(30, len(view)))
        until = w.t + 15.0 + 30.0
        for u in units:
            ref.claims[u] = ('M10', until)
        w.broadcast('M10', {'k': 'CLAIM', 'units': units, 'until': until})
        intent = ('multi', [('modify', u, view[u][0], H('refactor', u, w.t)) for u in units])
        w.at(15.0, lambda: st['refactors'].append((w.t, ref.make_change(intent, base_view=view))))
    r.every(600.0, 300.0, T - 300.0, refactor)
    r.go(T)
    r.heal()
    ref.profile = None
    r.quiet(180.0)
    m = stress_eval.compute(r)
    land = landings(r)
    rf = [{'t': round(t, 1), 'landed_after_s': round(land[c][0] - t, 1) if c in land else None, 'v': land[c][1] if c in land else None,
           'fate': 'landed' if c in land else ('parked' if c in w.parked else ('abandoned' if c in w.st.aband else 'pending'))}
          for t, c in st['refactors'] if c]
    pa = m['per_author']
    r.extra.update(refactors=rf, lint=pa.get('M9'), p50=m['landing']['p50'], p95=m['landing']['p95'], landed=m['fate']['landed'],
                   created=m['fate']['created'], parked=m['parked'], abandoned=m['fate']['abandoned'], elections=m['elections'],
                   suspicions=m['suspicions'], depositions_working=m['depositions_working'], drift=drift(r, T))
    r.check('refactors_landed', 'char', sum(1 for x in rf if x['fate'] == 'landed'), '==', None, f'of {len(rf)}')
    r.check('parked', 'char', m['parked'], '==', None)


def p7_monday(r):
    n = 20
    w = r.build(n=n, workload='w1', w1={'rate': 0.0})
    th = TH()['P7']['monday']
    r.at(5.0, lambda: w.isolated.update(w.ids), 'all 20 machines offline')
    for i in range(50):
        for j, mid in enumerate(w.ids):
            r.at(10.0 + 2.0 * i + 0.05 * j, (lambda mid=mid: w.machines[mid].w1_change()))
    r.go(120.0)
    made = len(w.st.created)
    r.rec.ev('harness', None, msg='all machines return together')
    r.heal()
    r.quiet(400.0)
    m = stress_eval.compute(r)
    r.extra.update(created=made, landed=m['fate']['landed'], parked=m['parked'], abandoned=m['fate']['abandoned'], drained_after_s=r.conv,
                   versions_per_landed=m['versions_per_landed'], rejects=m['stats']['rejects'], elections=m['elections'],
                   msgs=m['stats']['msgs'], pool_max=m['refs']['pool_max']['max'] if 'refs' in m else None)
    r.check('drained_within_s', 'soft', r.conv, '<=', th['drain_s'])
    r.check('parked', 'soft', m['parked'], '==', th['parked'])
    r.check('landed_share', 'char', round(m['fate']['landed'] / max(1, made), 3), '==', None)


# ================================================================ P8 hostile members under load
HONEST = {'M1', 'M2', 'M3', 'M4'}
RATES4 = {'M1': 0.5, 'M2': 0.5, 'M3': 0.5, 'M4': 0.5}


def p8_push(r, rate):
    w = r.build(n=5, workload='w1', w1={'rate': dict(RATES4)})
    th = TH()['P8']
    k = [0]
    if rate:
        def strike():
            k[0] += 1
            names = sorted(w.main[-1]['tree'])
            u = names[k[0] % len(names)]
            ver = signed_version(w, 'M5', f'M5:c{k[0]}', [(f'm5.c{k[0]}', None, ((), 'b'))])
            def tam(t):
                t[u] = (t[u][0], f'EVIL{k[0]}')
                return t
            byz_push(w, 'M5', tr_of(ver, 'M5'), tam, tampered=True)
        r.every(1.0 / rate, 30.0, 150.0, strike)
    r.go(150.0)
    win = window(r, 30.0, 150.0, HONEST)
    r.heal()
    r.quiet(240.0 if rate < 5 else 600.0)
    m = stress_eval.compute(r)
    inv = m['invalid']
    r.extra.update(rate=rate, pushes=k[0], honest_landed_window=win['landed'], honest_p95=win['p95'], invalid=inv['n'],
                   detect_p50=inv['detect_p50'], detect_p95=inv['detect_p95'], repaired=inv['repaired'], escalated=inv['escalated'],
                   open=inv['open'], last_fix_after_end_s=round(inv['last_fix_t'] - 150.0, 1) if inv['last_fix_t'] else None,
                   main_len=m['main_len'])
    if rate:
        r.check('detect_p95_s', 'soft', inv['detect_p95'], '<=', th['detect_p95_s'])
        r.check('all_fixed_within_s_of_end', 'soft', r.extra['last_fix_after_end_s'] if inv['open'] == 0 else None, '<=', th['fixed_within_s_of_end'])
    r.check('honest_landed_window', 'char', win['landed'], '==', None, 'share of the baseline is computed by stress_report.py')


def p8_hold(r, attack):
    w = r.build(n=5, workload='w1', w1={'rate': dict(RATES4)})
    v = [0]
    if attack:
        w.st.attackers.add('M5')
        def strike():
            v[0] += 1
            names = sorted(w.main[-1]['tree'])
            inject(w, 'M5', signed_version(w, 'M5', 'M5:hold-attack', [(u, 'WRONG-BASE', ((), 'atk')) for u in names], None, v=v[0]))
        r.every(3.0, 30.0, 330.0, strike)
    r.go(330.0)
    win = window(r, 30.0, 330.0, HONEST)
    deps = [e for e in lease_events(r, 30.0, 335.0) if e['proof'] > 0]
    r.extra.update(attack=attack, honest_landed_window=win['landed'], elections=len(lease_events(r, 30.0, 335.0)), depositions=len(deps),
                   suspicions=w.stats['suspicions'], pending_at_330=sum(len(m.order) for m in w.machines.values()))
    r.heal()
    r.quiet(180.0)
    r.check('honest_landed_window', 'char', win['landed'], '==', None)
    r.check('depositions', 'char', len(deps), '==', None)


def p8_flood(r, kind):
    w = r.build(n=5, workload='w1', w1={'rate': dict(RATES4)}, bytes_every=10.0)
    k = [0]
    if kind != 'none':
        w.st.attackers.add('M5')
        def strike():
            k[0] += 1
            i = k[0]
            if kind == 'pool':               # correctly signed versions that can never land: they stay in the pool for ever
                inject(w, 'M5', signed_version(w, 'M5', f'M5:fl{i}', [(f'm5.fl{i}', None, ((), 'b'))], after='M5:never'))
            elif kind == 'tombs':
                cid = f'M5:inv{i}'
                t = {'cid': cid, 'author': 'M5', 'sig': w.sign('M5', H('tomb', cid))}
                w.broadcast('M5', {'k': 'ABANDON', 'tomb': t})
                w.send('M5', 'REMOTE', {'k': 'TOMB', 'tomb': t})
            else:
                term = 100000 + i
                w.send('M5', 'REMOTE', {'k': 'SUSPECT', 'note': {'term': term, 'member': 'M5', 'sig': w.sign('M5', H('suspect', term))}})
        r.every(0.1, 30.0, 150.0, strike)
    r.go(150.0)
    win = window(r, 30.0, 150.0, HONEST)
    by = [s for s in r.samples if 'bytes' in s]
    served = max(s['served_pool'] for s in r.samples)
    r.heal()
    r.quiet(180.0)
    b0 = next(s['bytes'] for s in by if abs(s['t'] - 30.0) < 1e-6)
    b1 = next(s['bytes'] for s in by if abs(s['t'] - 150.0) < 1e-6)
    r.extra.update(kind=kind, sent=k[0], honest_landed_window=win['landed'], honest_p95=win['p95'], served_pool_max=served,
                   served_pool_end=r.samples[-1]['served_pool'], tombs_end=len(w.tombs), sus_terms_end=len(w.suspicions),
                   bytes_30=b0, bytes_150=b1, bytes_added_per_attacker_s={x: round((b1[x] - b0[x]) / 120.0, 1) for x in b1},
                   pool_max_local=max(len(m.pool) for m in w.machines.values()))
    r.check('honest_landed_window', 'char', win['landed'], '==', None)
    r.check('served_pool_after_quiet', 'char', r.extra['served_pool_end'], '==', None, 'entries every later fetch still carries')


# ================================================================ registry
def register_all(reg):
    P = 'pressure'
    for share in (0.5, 0.8, 0.95, 1.0):
        for k in (4, 1):
            reg(P, f'P2@share{share}_k{k}_n5', p2, S5, share=share, k=k, n=5)
            reg(P, f'P2@share{share}_k{k}_n20', p2, S3, share=share, k=k, n=20)
    for lv in (0.1, 0.3, 0.6, 0.8, 0.95):
        for kind in ('loss_all', 'loss_git', 'loss_peer'):
            reg(P, f'P6@{kind}_{int(lv * 100)}', p6, S3, kind=kind, level=lv)
    for kind in ('minority', 'git_flap', 'git_down_120'):
        reg(P, f'P6@{kind}', p6, S3, kind=kind)
    for kind in ('multi', 'hub'):
        for size in (10, 50, 100, 200):
            for react in (0.5, 15.0):
                for claims in (True, False):
                    reg(P, f"P5@{kind}_{size}_react{react:g}_{'claims' if claims else 'noclaims'}", p5, S3, size=size, react=react, claims=claims, kind=kind)
    for size in (50, 200):
        for claims in (True, False):
            reg(P, f"P5@long_multi_{size}_react15_{'claims' if claims else 'noclaims'}", p5, S2, size=size, react=15.0, claims=claims, kind='multi', T=1100.0)
    for rate in (0, 0.1, 1, 5):
        reg(P, f'P8@push_{rate}', p8_push, S3, rate=rate)
    reg(P, 'P8@hold_control', p8_hold, S3, attack=False)
    reg(P, 'P8@hold_attack', p8_hold, S3, attack=True)
    for kind in ('none', 'tombs', 'suspect'):
        reg(P, f'P8@flood_{kind}', p8_flood, S3, kind=kind)
    reg(P, 'P8@flood_pool', p8_flood, S2, kind='pool')
    for n in (5, 10, 20, 35, 50):
        reg(P, f'P1a@n{n}_calm', p1a, S5 if n < 35 else S3, n=n)
        reg(P, f'P1a@n{n}_chaos', p1a, S3 if n < 35 else S2, n=n, chaos=True)
    for n in (5, 10, 20):
        reg(P, f'P1b@n{n}_calm', p1b, S2, n=n)
        reg(P, f'P1b@n{n}_chaos', p1b, S2, n=n, chaos=True)
    reg(P, 'P4@c0', p4, S3, c=0.0)
    for c in (0.5, 1.2, 1.3, 2.0, 10.0, 60.0, 300.0):
        for rd in ('A', 'B'):
            reg(P, f'P4@c{c:g}_reading{rd}', p4, S3 if c < 300 else S2, c=c, reading=rd)
    for c in (1.2, 1.3, 2.0):
        for rd in ('A', 'B'):
            reg(P, f'P4@burst8_c{c:g}_reading{rd}', p4_burst, S5, c=c, reading=rd)
    for rd in ('A', 'B'):
        reg(P, f'P7@combo_n20_c2_hot0.8_chaos_reading{rd}', p7_combo, S2, reading=rd)
    reg(P, 'P7@monday_20x50', p7_monday, S3)
    reg(P, 'P3@1h', p3, S3, hours=1)
    reg(P, 'P7@office_n10_refactor_lint', p7_office, [1])
    # past capacity: shortened to 60 s of load, one seed (a full 180 s run at n = 50 did not finish in 15 minutes of wall time)
    reg(P, 'P1b@n35_calm_60s', p1b, [1], n=35, T=60.0)
    reg(P, 'P1b@n50_calm_60s', p1b, [1], n=50, T=60.0)
    reg(P, 'P3@3h', p3, [1], hours=3)
    # AMENDMENTS.md item 6: the same loss towards git at a fifth of the load, to separate retry cost from queueing
    for lv in (0.1, 0.3):
        reg(P, f'P6@loss_git_{int(lv * 100)}_light', p6, S3, kind='loss_git', level=lv, rate=0.1)
    reg(P, 'P6@no_loss_light', p6, S3, kind='loss_git', level=0.01, rate=0.1)
