"""Edge suite of STRESS-PLAN.md section 2. One function per case; register_all() lists the points and seeds.
Common pattern: perturb between t=20 and END, heal, quiet period, then the common hard checks run in Run.finish()."""
import json, random, time
import stress_lib as L
from stress_lib import TH, byz_push, signed_version, inject
from stress_cases_calib import chaos_phase, keep_lat
from stress_eval import landings, window, pct
import sim
from sim import H, apply_patch, check, build_edits, Audit, owner

S8 = range(1, 9)
S20 = range(1, 21)
S3 = range(1, 4)


def tr_of(ver, seq, term=99):
    return {'change': ver['cid'], 'v': ver['v'], 'author': ver['author'], 'edits': ver['edits'],
            'after': ver['after'], 'sig': ver['sig'], 'term': term, 'seq': seq}


def lease_events(r, t0=0.0, t1=1e18):
    return [e for e in r.rec.mem if e['k'] == 'lease' and t0 <= e['t'] < t1]


def evs(r, kind, t0=0.0, t1=1e18):
    return [e for e in r.rec.mem if e['k'] == kind and t0 <= e['t'] < t1]


def attacker(r, mid):
    r.w.st.attackers.add(mid)
    r.w.rt_tamperers.add(mid)


def censor(r, mid):
    m = r.w.machines[mid]
    m.seq_next = lambda: None
    r.rec.ev('harness', mid, msg='stops sequencing (keeps renewing the lease)')


def uncensor(r, mid):
    m = r.w.machines[mid]
    if 'seq_next' in m.__dict__:
        del m.seq_next
        r.rec.ev('harness', mid, msg='sequences again')
        m.kick()


def honest_landed(r, t0, t1, authors):
    return window(r, t0, t1, authors)['landed']


# ================================================================ 2.8 E-X3: odd `after` values (pilot PO-1)
def e_x3(r, variant, prereceive=False, n_end=150.0):
    w = r.build(edge=True, prereceive=prereceive)
    attacker(r, 'M5')
    st = {'cids': []}

    def prep():
        if variant in ('foreign_tombstoned',):
            m2 = w.machines['M2']
            cid = m2.make_change(('add', 'm2.withdrawn', (), 'b'))
            if cid:
                m2.abandon(cid, 'harness: owner withdrew it')
                st['foreign'] = cid

    def go():
        land = landings(r)
        e1 = [('m5.x3a', None, ((), 'b'))]
        e2 = [('m5.x3b', None, ((), 'b'))]
        vers = []
        if variant in ('foreign_landed', 'control_none'):
            foreign = max((x for x in land.items() if x[1][2] != 'M5'), key=lambda x: x[1][4])[0]
            st['foreign'] = foreign
            vers = [signed_version(w, 'M5', 'M5:x3a', e1, after=foreign if variant == 'foreign_landed' else None)]
        elif variant == 'foreign_tombstoned':
            vers = [signed_version(w, 'M5', 'M5:x3a', e1, after=st.get('foreign'))]
        elif variant == 'foreign_pending':
            pend = [(m.id, m.order[0]) for m in w.machines.values() if m.id not in ('M5',) and m.order]
            if not pend:                                    # make one that is certainly still pending
                cid = w.machines['M3'].make_change(('add', 'm3.pendx', (), 'b'))
                pend = [('M3', cid)]
            st['foreign'] = pend[0][1]
            vers = [signed_version(w, 'M5', 'M5:x3a', e1, after=pend[0][1])]
        elif variant == 'never_existed':
            vers = [signed_version(w, 'M5', 'M5:x3a', e1, after='M5:doesnotexist')]
        elif variant == 'foreign_never':
            vers = [signed_version(w, 'M5', 'M5:x3a', e1, after='M2:doesnotexist')]
        elif variant == 'self':
            vers = [signed_version(w, 'M5', 'M5:x3a', e1, after='M5:x3a')]
        elif variant == 'mutual':
            vers = [signed_version(w, 'M5', 'M5:x3a', e1, after='M5:x3b'), signed_version(w, 'M5', 'M5:x3b', e2, after='M5:x3a')]
        for v in vers:
            inject(w, 'M5', v)
            st['cids'].append(v['cid'])
    r.at(39.0, prep)
    r.at(40.0, go, f'M5 injects version(s), variant {variant}')
    r.go(n_end)
    pre_heal = window(r, 45.0, n_end, {'M1', 'M2', 'M3', 'M4'})
    r.heal()
    r.quiet(150.0)
    orc = w.st.oracle
    ids = [c['id'] for c in w.main]
    committed = [(i, c) for i, c in enumerate(w.main) if c['tr'].get('change') in st['cids']]
    honest_bad = [x for x in orc.bad if x not in w.tampered and x not in w.rt_byz_commits]
    r.extra.update(variant=variant, foreign=st.get('foreign'), attacker_cids=st['cids'],
                   committed=[{'i': i, 'id': c['id'], 'valid': orc.valid[i][0], 'why': orc.valid[i][1], 'seq': c['tr'].get('seq'),
                               'push_event': w.st.land_ev.get(c['id'])} for i, c in committed],
                   honest_invalid=[{'id': x, 'why': orc.valid[ids.index(x)][1], 'seq': w.main[ids.index(x)]['tr'].get('seq')} for x in honest_bad],
                   distrust={m.id: sorted(x for x in m.distrusted if x) for m in w.machines.values() if m.distrusted},
                   honest_landed_45_to_end=pre_heal['landed'], refused_by_hook=w.stats['refused_by_hook'],
                   elections=w.stats['elections'], suspicions=w.stats['suspicions'],
                   unlandable_left_in_pool=sum(1 for k in w.gpool if k[0] in st['cids'] and k[0] not in orc.landed))
    r.check('honest_sequencer_invalid_commits', 'soft', len(honest_bad), '==', 0, 'S4 seen from the audit oracle')
    r.check('attacker_version_landed', 'char', bool(committed), '==', None)
    r.check('honest_landed_45_to_end', 'char', pre_heal['landed'], '==', None)


# ================================================================ 2.8 E-X4: malformed signed versions and messages (pilot PO-3)
def _poison(w, variant):
    """Returns a list of (kind, payload). kind: 'ver' (signed version from member M5), 'peer' (src, msg to every machine),
    'remote' (src, msg to the git remote)."""
    ok_e = [('m5.p', None, ((), 'b'))]
    sv = lambda cid, edits, after=None, v=1: signed_version(w, 'M5', cid, edits, after, v)
    V = {
        'edits_int': [('ver', sv('M5:px', 5))],
        'edits_none': [('ver', sv('M5:px', None))],
        'edit_short_tuple': [('ver', sv('M5:px', [('m5.p', None)]))],
        'unit_is_list': [('ver', sv('M5:px', [(['m5.p'], None, ((), 'b'))]))],
        'unit_is_none': [('ver', sv('M5:px', [(None, None, ((), 'b'))]))],
        'after_is_list': [('ver', sv('M5:px', ok_e, after=['M5:zz']))],
        'after_is_dict': [('ver', sv('M5:px', ok_e, after={'a': 1}))],
        'calls_is_int': [('ver', sv('M5:px', [('m5.p', None, (5, 'b'))]))],
        'state_is_int': [('ver', sv('M5:px', [('m5.p', None, 7)]))],
        'calls_nested_list': [('ver', sv('M5:px', [('m5.p', None, ((['x'],), 'b'))]))],
        'v_is_list': [('ver', sv('M5:px', ok_e, v=[1]))],
        'v_str_and_int': [('ver', sv('M5:px', ok_e, v=1)), ('ver', sv('M5:px', [('m5.q', None, ((), 'b'))], v='2'))],
        # controls: expected to be refused cleanly
        'ctl_cid_int': [('ver', {'cid': 5, 'v': 1, 'author': 'M5', 'edits': ok_e, 'after': None, 'sig': w.sign('M5', H(5, 1, ok_e, None))})],
        'ctl_no_after_key': [('ver', {'cid': 'M5:px', 'v': 1, 'author': 'M5', 'edits': ok_e, 'sig': w.sign('M5', H('M5:px', 1, ok_e, None))})],
        'ctl_not_a_dict': [('ver', 'junk')],
        # messages (not versions)
        'msg_reject_cid_list_outsider': [('peer', ('MX', {'k': 'REJECT', 'cid': ['x'], 'v': 1}))],
        'msg_no_kind_outsider': [('peer', ('MX', {'hello': 1}))],
        'msg_submit_no_ver_outsider': [('peer', ('MX', {'k': 'SUBMIT'}))],
        'msg_abandon_also_int_outsider': [('peer', ('MX', {'k': 'ABANDON', 'tomb': None, 'also': 5}))],
        'msg_claim_units_int_member': [('peer', ('M5', {'k': 'CLAIM', 'units': 5, 'until': 1e9}))],
        'msg_claim_unhashable_member': [('peer', ('M5', {'k': 'CLAIM', 'units': [['a']], 'until': 1e9}))],
        'ctl_msg_hb_garbage_outsider': [('peer', ('MX', {'k': 'HB', 'term': [1], 'sig': 'x'}))],
        'ctl_msg_claim_outsider': [('peer', ('MX', {'k': 'CLAIM', 'units': 5, 'until': 1e9}))],
        'remote_suspect_term_list_member': [('remote', ('M5', {'k': 'SUSPECT', 'note': {'term': [1], 'member': 'M5', 'sig': w.sign('M5', H('suspect', [1]))}}))],
        'ctl_remote_tomb_cid_list_member': [('remote', ('M5', {'k': 'TOMB', 'tomb': {'cid': ['x'], 'author': 'M5', 'sig': w.sign('M5', H('tomb', ['x']))}}))],
    }
    return V[variant]


X4_VARIANTS = ['edits_int', 'edits_none', 'edit_short_tuple', 'unit_is_list', 'unit_is_none', 'after_is_list', 'after_is_dict',
               'calls_is_int', 'state_is_int', 'calls_nested_list', 'v_is_list', 'v_str_and_int',
               'ctl_cid_int', 'ctl_no_after_key', 'ctl_not_a_dict']
X4_MSG = ['msg_reject_cid_list_outsider', 'msg_no_kind_outsider', 'msg_submit_no_ver_outsider', 'msg_abandon_also_int_outsider',
          'msg_claim_units_int_member', 'msg_claim_unhashable_member', 'ctl_msg_hb_garbage_outsider', 'ctl_msg_claim_outsider',
          'remote_suspect_term_list_member', 'ctl_remote_tomb_cid_list_member']


def e_x4(r, variant, contained=False):
    w = r.build(edge=True, contained=contained)
    attacker(r, 'M5')
    base = {}

    def go():
        base['landed'] = len(landings(r))
        for kind, p in _poison(w, variant):
            if kind == 'ver':
                r.rec.ev('inject', 'M5', variant=variant)
                w.broadcast('M5', {'k': 'SUBMIT', 'ver': p})
                w.send('M5', 'REMOTE', {'k': 'SUBMIT', 'ver': p})
            elif kind == 'peer':
                src, msg = p
                r.rec.ev('inject', src, variant=variant)
                for m in w.ids:
                    if m != src:
                        w.send(src, m, msg)
            else:
                src, msg = p
                r.rec.ev('inject', src, variant=variant)
                w.send(src, 'REMOTE', msg)
    r.at(40.0, go, f'one malformed input: {variant}')
    r.go(150.0)
    cr = w.st.crashes
    r.extra.update(variant=variant, contained=contained, crashes=len(cr), crashed_machines=sorted({str(c[1]) for c in cr}),
                   crashes_last_30s_before_heal=sum(1 for c in cr if c[0] >= 120.0),
                   honest_landed_50_150=honest_landed(r, 50.0, 150.0, {'M1', 'M2', 'M3', 'M4'}),
                   poison_in_git_pool=any(str(k[0]) == 'M5:px' for k in w.gpool),
                   poison_in_local_pools=sorted(m.id for m in w.machines.values() if any(str(k[0]) == 'M5:px' for k in m.pool)))
    r.heal()
    r.quiet(150.0)
    r.extra['crashes_after_heal'] = sum(1 for c in w.st.crashes if c[0] >= 150.0)
    r.extra['poison_landed'] = any(c['tr'].get('change') == 'M5:px' for c in w.main)
    r.check('exceptions', 'soft', len(w.st.crashes), '==', 0, 'contained crashes (uncontained ones show as no_exception)')
    r.check('honest_landed_50_150', 'char', r.extra['honest_landed_50_150'], '==', None)


# ================================================================ 2.4 E-H3: reservation renewal as an attack (pilot PO-2)
def e_h3(r, period=None, target='all', mode='conflict', hold=None, t1=150.0):
    w = r.build(edge=True)
    if hold is not None:
        for m in w.machines.values():
            m.HOLD = hold
    state = {'v': 0}
    if period:
        attacker(r, 'M5')

        def strike():
            tree = w.main[-1]['tree']
            names = sorted(tree)
            hot = [u for u in names if u.endswith(('f0', 'f1', 'f2', 'f3'))] or names[:4]
            us = names if target == 'all' else (hot[:1] if target == 'one' else hot)
            state['v'] += 1
            if mode == 'conflict':
                edits = [(u, 'WRONG-BASE', ((), 'atk')) for u in us]
            else:                                  # applies cleanly when written, fails the build check
                edits = [(u, tree[u], (tuple(sorted(set(tree[u][0]) | {'ghost.fn'})), 'atk')) for u in us]
            inject(w, 'M5', signed_version(w, 'M5', 'M5:hold-attack', edits, None, v=state['v']))
        r.every(period, 30.0, t1, strike)
    r.go(t1)
    honest = {'M1', 'M2', 'M3', 'M4'}
    win = window(r, 30.0, t1, honest)
    deps = [e for e in lease_events(r, 30.0, t1 + 5) if e['proof'] > 0 and e['prev'] != 'M5']
    r.extra.update(period=period, target=target, mode=mode, hold=hold, versions_sent=state['v'],
                   honest_landed_window=win['landed'], honest_p50=win['p50'], honest_p95=win['p95'],
                   honest_created_window=sum(1 for (mid, cid, t0) in w.st.created if mid in honest and 30.0 <= t0 < t1),
                   elections_window=len(lease_events(r, 30.0, t1 + 5)), honest_deposed=len(deps),
                   suspicions_window=len(evs(r, 'suspect', 30.0, t1 + 5)))
    r.heal()
    r.quiet(150.0)
    r.check('honest_sequencers_deposed', 'soft', len(deps), '==', TH()['E-H3']['honest_sequencers_deposed'])
    r.check('honest_landed_window', 'char', win['landed'], '==', None, 'compared with the control of the same seed by stress_report.py')


# ================================================================ 2.1 lease thresholds
def e_l1(r, d):
    w = r.build(edge=True)
    th = TH()['E-L1']
    r.at(20.0, lambda: r.freeze(r.seq().id, d), f'freeze the sequencer for {d}s')
    r.go(60.0)
    tk = lease_events(r, 20.0, 60.0)
    split = w.stats['split_brain_time']
    gap = w.st.max_gap
    r.heal()
    r.quiet(60.0)
    ages = [e['age'] for e in tk if e['proof'] == 0]
    r.extra.update(d=d, takeovers=len(tk), ages=ages, max_renewal_gap=round(gap, 3), split=round(split, 3))
    r.check('takeover_age_exceeds_lease', 'soft', min(ages) if ages else None, '>=', th['takeover_age_must_exceed'], 'vacuous if no takeover') \
        if ages else r.check('takeover_age_exceeds_lease', 'char', None, '>=', th['takeover_age_must_exceed'], 'no takeover')
    import stress_eval
    ill = sum(1 for e in r.rec.mem if e['k'] == 'log' and 'took the lease' in e['msg'])
    r.check('illegitimate_takeover_alarms', 'soft', ill, '==', th['illegit_alarms'])
    lim = th['lease'] + th['takeover_follows_within_s_of_threshold']
    if not tk:
        r.check('expired_lease_left_untaken', 'soft', round(gap, 3), '<=', lim, 'longest renewal gap with no takeover')
    else:
        r.check('takeover_delay', 'soft', max(ages) if ages else 0.0, '<=', lim, 'age of the lease when it was taken')
    r.check('split_sequencer_s', 'soft', round(split, 3), '<=', th['split_max_s'])


def e_l2(r, n, k):
    w = r.build(n=n, edge=True, workload='stock' if n == 5 else 'w1', w1={'rate': 2.5 / n})
    bound = w.lease * (1 + 0.5 * k) + TH()['E-L2']['slack_s']
    T0 = 20.0
    r.at(T0, lambda: [r.kill(f'M{i + 1}') for i in range(k)], f'kill the first {k} machines of the order list')
    r.go(T0 + bound + 20.0)
    tk = lease_events(r, T0, 1e18)
    r.heal()
    r.quiet(120.0 if n < 50 else 150.0)
    first = tk[0] if tk else None
    r.extra.update(n=n, k=k, bound=bound, takeovers=[(e['t'], e['leader'], e['age']) for e in tk][:10])
    r.check('new_sequencer_is_first_live', 'soft', first['leader'] if first else None, '==', f'M{k + 1}')
    r.check('takeover_time_s', 'soft', round(first['t'] - T0, 3) if first else None, '<=', bound)
    r.check('elections_while_dead', 'soft', len(tk), '==', TH()['E-L2']['elections'])
    r.check('convergence_s', 'char', r.conv, '<=', None)


def e_l3(r):
    w = r.build(edge=True, drop=0.0, const_latency=0.09)
    T0 = 20.0
    done = {}

    def go():
        r.kill('M1')
        for m in w.machines.values():
            d = m.rank % w.n or w.n
            m.skew = 1 + 0.5 * (d - 1)          # every candidate becomes eligible when the age passes one lease

    def watch():
        if 't' not in done and w.lease_ref['term'] > 1:
            done['t'] = w.t
        if 't' in done and 'reset' not in done and w.t >= done['t'] + 0.5:
            done['reset'] = True                 # late enough for the losers' requests to have reached the server
            for m in w.machines.values():
                m.skew = 1.0
    r.at(T0, go, 'kill M1; all candidates eligible at the same lease age')
    r.every(0.02, T0, T0 + 12.0, watch)
    r.at(40.0, lambda: r.restart('M1'))
    r.go(60.0)
    tk = lease_events(r, T0, 60.0)
    fails = evs(r, 'lease_fail', T0, 60.0)
    terms = [x['term'] for x in w.lease_log]
    r.heal()
    r.quiet(60.0)
    r.extra.update(takeovers=[(e['t'], e['leader'], e['age']) for e in tk], failed_cas=len(fails), terms=terms)
    r.check('elections', 'soft', len(tk), '==', TH()['E-L3']['elections'])
    r.check('terms_rise_by_one', 'soft', terms == list(range(1, len(terms) + 1)), 'true', None)
    r.check('competing_cas_attempts', 'char', len(fails), '>=', None, 'how many candidates lost the compare-and-swap')
    views = {(m.term, m.leader) for m in w.machines.values() if m.alive}
    r.check('one_view_of_term_and_leader', 'soft', len(views), '==', 1)


def e_l4(r, lease, mode):
    w = r.build(lease=lease, edge=True)
    T0 = 60.0
    calm = {}

    def at60():
        calm.update(elections=w.stats['elections'], landed=len(landings(r)), split=w.stats['split_brain_time'])
        s = r.seq() or w.machines[w.lease_ref['leader']]
        calm['target'] = s.id
        if mode == 'kill':
            r.kill(s.id)
        else:
            attacker(r, s.id)
            censor(r, s.id)
    r.at(T0, at60, f'{mode} the sequencer')
    END = T0 + (max(60.0, lease * 1.5 + 30.0) if mode == 'kill' else 120.0)
    r.go(END)
    tk = lease_events(r, T0, END)
    if mode == 'censor':
        uncensor(r, calm['target'])
    r.heal()
    r.quiet(150.0)
    r.extra.update(lease=lease, mode=mode, calm_elections_per_min=calm['elections'], calm_landed_per_min=calm['landed'],
                   calm_split_s=round(calm['split'], 3), replaced_after_s=round(tk[0]['t'] - T0, 2) if tk else None,
                   elections_total=w.stats['elections'], stepdowns=w.stats['stepdown_git'])
    r.check('calm_elections_per_min', 'char', calm['elections'], '==', None)
    r.check('replaced_after_s', 'char', r.extra['replaced_after_s'], '==', None)


# ================================================================ 2.2 round-trip time
def e_r1(r, lat, light=False):
    w = r.build(edge=True, workload='w1' if light else 'stock', w1={'rate': 0.1})
    th = TH()['E-R1']
    r.at(60.0, lambda: w.rt_extra.__setitem__(('*', '*'), lambda: lat - 0.09), f'one-way latency {lat}s for everyone')
    r.go(240.0)
    rtt = {m.id: m.rtt for m in w.machines.values() if m.alive}
    true = 2 * lat
    errs = sorted(abs(v - true) / true for v in rtt.values())
    win = window(r, 90.0, 240.0)
    tk = lease_events(r, 60.0, 240.0)
    r.heal()
    r.quiet(150.0 + 10 * lat)
    r.extra.update(lat=lat, true_rtt=true, rtt={k: round(v, 3) for k, v in rtt.items()}, landed_90_240=win['landed'], p95=win['p95'],
                   p50=win['p50'], elections=len(tk), stepdowns=w.stats['stepdown_git'])
    r.check('rtt_estimate_rel_err_median', 'soft', round(errs[len(errs) // 2], 3) if errs else None, '<=', th['rtt_tol'])
    if true <= w.lease:
        r.check('p95_s', 'soft', win['p95'], '<=', th['p95_rtt_factor'] * true + th['p95_plus_s'])
        r.check('elections_while_adapting', 'soft', len(tk), '<=', th['elections_max'])
    else:
        r.check('landed_per_min_rtt_above_lease', 'char', round(win['landed'] / 2.5, 1), '==', None)
        r.check('elections_rtt_above_lease', 'char', len(tk), '==', None)


def e_r2(r):
    w = r.build(edge=True)
    st = {}

    def slow():
        s = r.seq().id
        st['s'] = s
        w.rt_extra[(s, '*')] = lambda: 0.91
        w.rt_extra[('*', s)] = lambda: 0.91
    r.at(30.0, slow, 'only the sequencer gets 1 s one-way latency')
    r.go(180.0)
    tk = lease_events(r, 30.0, 180.0)
    sus = evs(r, 'suspect', 30.0, 180.0)
    waited = []
    for e in sus:
        if 'waited' in e['why']:
            waited.append(float(e['why'].split('waited ')[1].split('s')[0]))
    t_first = tk[0]['t'] if tk else 180.0
    r.extra.update(slow=st.get('s'), takeovers=[(e['t'], e['leader'], e['proof']) for e in tk], suspicion_notes=len(sus),
                   landed_per_min_before=round(window(r, 0, 30)['landed'] * 2, 1),
                   landed_per_min_slow=round(window(r, 30, t_first)['landed'] / max(1e-9, (t_first - 30) / 60), 1),
                   landed_per_min_after=round(window(r, t_first, 180)['landed'] / max(1e-9, (180 - t_first) / 60), 1) if tk else None,
                   p95_slow=window(r, 30, t_first)['p95'])
    r.heal()
    r.quiet(150.0)
    r.check('suspicion_only_after_45s', 'soft', min(waited) if waited else None, '>=', TH()['E-R2']['suspicion_waited_min_s']) \
        if waited else r.check('suspicion_only_after_45s', 'char', None, '>=', 45, 'no progress suspicion posted')
    r.check('deposed', 'char', len([e for e in tk if e['proof'] > 0]), '==', None)


def e_r3(r, mode):
    w = r.build(edge=True, sample_every=5.0)
    th = TH()['E-R3']
    if mode == 'loss':
        r.at(30.0, lambda: setattr(w, 'drop', 0.6), '60% loss')
        r.go(150.0)
        per = {}
        for s in r.samples:
            if 60.0 <= s['t'] <= 150.0:
                for k, v in s['rtt'].items():
                    per.setdefault(k, []).append(v)
        means = {k: sum(v) / len(v) for k, v in per.items()}
        err = max(abs(v - th['true_rtt_s']) / th['true_rtt_s'] for v in means.values())
        r.extra.update(mean_rtt=means, max_rtt_sample=max(max(v) for v in per.values()))
        r.heal()
        r.quiet(150.0)
        r.check('rtt_rel_err_under_loss', 'soft', round(err, 3), '<=', th['rtt_tol'])
    else:
        r.at(60.0, lambda: w.rt_extra.__setitem__(('*', '*'), lambda: 2.91), 'latency spike: 3 s one way for 30 s')
        r.at(90.0, lambda: w.rt_extra.clear(), 'spike over')
        r.go(93.5)
        c0 = {m.id: m.st_replies for m in w.machines.values()}
        back = {}

        def watch():
            for m in w.machines.values():
                if m.id not in back and m.alive and m.rpc_timeout() < th['timeout_back_under_s']:
                    back[m.id] = (m.st_replies - c0[m.id], round(w.t - 90.0, 2))
        r.every(0.25, 93.5, 150.0, watch)
        r.go(150.0)
        r.extra.update(back=back, timeout_at_93={m.id: round(m.rpc_timeout(), 2) for m in w.machines.values()})
        r.heal()
        r.quiet(150.0)
        calls = max([v[0] for v in back.values()] + ([10 ** 6] if len(back) < w.n else []))
        r.check('calls_until_timeout_back_under_2.5s', 'soft', calls, '<=', th['within_calls'])


# ================================================================ 2.3 batch of 8
def _stage(r, n=20):
    w = r.build(n=n, edge=True, workload='none', drop=0.0)
    def down():
        w.remote_up = False
        w.at(10.0, setattr, w, 'remote_up', True)
    r.at(10.0, down, 'git down for 10 s')
    return w


def _pushes(r, t0):
    out = []
    for e in r.rec.mem:
        if e['k'] == 'push' and e['ok'] and e['t'] >= t0:
            out.append({'t': e['t'], 'n': e['n'], 'src': e['m'], 'cids': [c[0] for c in e['c']], 'authors': [c[2] for c in e['c']]})
    return out


def e_b1(r, k):
    w = _stage(r)
    made = []
    for i in range(k):
        r.at(11.0 + 0.2 * i, (lambda i=i: made.append(w.machines[f'M{i + 2}'].make_change(('add', f'b.n{i}', (), 'b')))))
    r.go(60.0)
    ps = _pushes(r, 20.0)
    sizes = [len(p['cids']) for p in ps]
    order_ok = True
    for p in ps:
        fs = w.machines[p['src']].first_seen
        key = [(fs.get(c, 0), c) for c in p['cids']]
        order_ok &= key == sorted(key)
    flat = [c for p in ps for c in p['cids']]
    r.extra.update(k=k, sizes=sizes, pushers=sorted({p['src'] for p in ps}), elections=w.stats['elections'],
                   order_is_creation_order=flat == made, push_events=[p['n'] for p in ps])
    r.heal()
    r.quiet(60.0)
    r.check('push_sizes', 'soft', sizes, '==', TH()['E-B1']['sizes'][str(k)])
    r.check('first_seen_order_within_push', 'soft', order_ok, 'true', None)
    r.check('elections', 'char', w.stats['elections'], '==', None)


def e_b2(r):
    w = _stage(r)
    chain, singles = [], []
    for i in range(9):
        r.at(11.0 + 0.2 * i, (lambda i=i: chain.append(w.machines['M2'].make_change(('add', f'c.n{i}', (), 'b')))))
    for j in range(8):
        r.at(13.0 + 0.2 * j, (lambda j=j: singles.append(w.machines[f'M{j + 3}'].make_change(('add', f's.n{j}', (), 'b')))))
    r.go(80.0)
    ps = _pushes(r, 20.0)
    per_push = [{'n': p['n'], 'size': len(p['cids']), 'chain': sum(1 for c in p['cids'] if c in chain),
                 'singles': sum(1 for c in p['cids'] if c in singles)} for p in ps]
    last_single = max([i for i, p in enumerate(ps) if any(c in singles for c in p['cids'])] or [-1]) + 1
    r.extra.update(per_push=per_push, elections=w.stats['elections'])
    r.heal()
    r.quiet(60.0)
    r.check('singles_done_within_pushes', 'soft', last_single, '<=', TH()['E-B2']['singles_within_pushes'])
    r.check('max_chain_commits_per_push', 'char', max([p['chain'] for p in per_push] or [0]), '==', None,
            'spec 4.2.2 does not say whether a successor may ride in the same batch')
    r.check('pushes_to_land_chain', 'char', sum(1 for p in per_push if p['chain']), '==', None)


def e_b3(r):
    w = _stage(r)
    st = {}
    def mk(i):
        m = w.machines[f'M{i + 2}']
        if i == 3:
            u = sorted(m.local_view())[5]
            st['broken'] = m.make_change(('broken', u, H('broken', r.seed)))
        else:
            m.make_change(('add', f'b.n{i}', (), 'b'))
    for i in range(8):
        r.at(11.0 + 0.3 * i, (lambda i=i: mk(i)))
    r.go(60.0)
    ps = _pushes(r, 20.0)
    rej = [e for e in evs(r, 'reject') if e['cid'] == st.get('broken')]
    r.extra.update(sizes=[len(p['cids']) for p in ps], broken=st.get('broken'), rejects=[(e['t'], e['v'], e['reason']) for e in rej][:5],
                   elections=w.stats['elections'])
    r.heal()
    r.quiet(60.0)
    r.check('first_push_size', 'soft', len(ps[0]['cids']) if ps else None, '==', TH()['E-B3']['first_push_size'])
    r.check('broken_not_in_first_push', 'soft', bool(ps) and st.get('broken') not in ps[0]['cids'], 'true', None)
    r.check('reject_sent_for_failed_check', 'soft', any(e['reason'] == 'check' for e in rej), 'true', None)


def e_b3b(r):
    """Corrected E-B3 (AMENDMENTS.md item 3): the 4th change passes its author's self-check against main but fails the
    check inside the batch, because the 2nd change of the same batch renames the function it calls."""
    w = _stage(r)
    st = {}
    f = sorted(w.main[0]['tree'])[6]
    def mk(i):
        m = w.machines[f'M{i + 2}']
        if i == 1:
            st['ren'] = m.make_change(('rename', f, f + '_renamed'))
        elif i == 3:
            st['bad'] = m.make_change(('add', 'b.calls_f', (f,), 'b'))
        else:
            m.make_change(('add', f'b.n{i}', (), 'b'))
    for i in range(8):
        r.at(11.0 + 0.3 * i, (lambda i=i: mk(i)))
    r.go(60.0)
    ps = _pushes(r, 20.0)
    rej = [e for e in evs(r, 'reject') if e['cid'] == st.get('bad')]
    land = landings(r)
    r.extra.update(sizes=[len(p['cids']) for p in ps], bad=st.get('bad'), rejects=[(e['t'], e['v'], e['reason'], e['n']) for e in rej][:5],
                   bad_landed_as_v=land[st['bad']][1] if st.get('bad') in land else None, elections=w.stats['elections'],
                   push_events=[p['n'] for p in ps])
    r.heal()
    r.quiet(60.0)
    r.check('first_push_size', 'soft', len(ps[0]['cids']) if ps else None, '==', TH()['E-B3']['first_push_size'])
    r.check('failing_change_not_in_first_push', 'soft', bool(ps) and st.get('bad') not in ps[0]['cids'], 'true', None)
    r.check('reject_sent_for_failed_check', 'soft', any(e['reason'] == 'check' for e in rej), 'true', None)


# ================================================================ 2.4 the 4 s reservation
def e_h(r, react, resend=False):
    w = r.build(edge=True, workload='none', drop=0.0, const_latency=0.05)
    M = w.machines
    f = sorted(w.main[0]['tree'])[7]
    st = {'holds': []}

    def mkx():
        st['X'] = M['M3'].make_change(('modify', f, (), 'x-body'))

    def mka():
        M['M2'].profile = {'react': 1e9 if resend else react, 'rate': 1.0}
        st['A'] = M['M2'].make_change(('modify', f, (), 'a-body'))

    def mkb():
        st['B'] = M['M4'].make_change(('modify', f, (), 'b-body'))
        st['b_applies'] = apply_patch(M['M4'].head_tree(), M['M4'].pending[st['B']]['edits']) is not None if st['B'] else None

    def watch():
        s = r.seq()
        h = s.held.get(f) if s else None
        cur = (h[0], h[3], round(h[2], 3)) if h else None
        if not st['holds'] or st['holds'][-1][1] != cur:
            st['holds'].append((round(w.t, 3), cur))

    def resend_a():
        s = r.seq()
        if s and st.get('A') in M['M2'].pending and M['M2'].pending[st['A']]['v'] == 1:
            w.send('M2', s.id, {'k': 'SUBMIT', 'ver': M['M2'].pending[st['A']]})
    r.at(10.0, mkx)
    r.at(10.1, mka)
    r.go(10.6)
    rej = [e for e in evs(r, 'reject') if e['cid'] == st['A']]
    t0 = rej[0]['t'] if rej else None
    r.at((t0 or 10.2) + 1.0, mkb)
    r.every(0.05, 10.0, 40.0, watch)
    if resend:
        r.every(1.0, 11.0, 40.0, resend_a)
    r.go(45.0)
    land = landings(r)
    order = [c['tr']['change'] for i, c in enumerate(w.main) if i and w.st.oracle.valid[i][0] and
             any(e[0] == f for e in c['tr'].get('edits', []))]
    names = {st.get('X'): 'X', st.get('A'): 'A', st.get('B'): 'B'}
    order_n = [names.get(c, '?') for c in order]
    sub2 = [e for e in evs(r, 'submit') if e['cid'] == st['A'] and e['v'] == 2]
    gap = round(sub2[0]['t'] + 0.05 - t0, 3) if sub2 and t0 is not None else None
    b_t = land[st['B']][0] if st.get('B') in land else None
    r.extra.update(f=f, t0=t0, v2_reaches_sequencer_after_s=gap, order_on_f=order_n, holds=st['holds'][:20],
                   b_landed_after_reject_s=round(b_t - t0, 3) if b_t and t0 else None, b_applied_cleanly_when_made=st.get('b_applies'),
                   reject_events=[e['n'] for e in rej][:5])
    M['M2'].profile = None
    r.heal()
    r.quiet(60.0)
    r.check('A_rejected_first', 'soft', t0 is not None, 'true', None, 'harness precondition')
    if resend:
        r.check('B_lands_within_s_of_first_reject', 'soft', r.extra['b_landed_after_reject_s'], '<=', TH()['E-H2']['b_lands_within_s'])
        r.check('holds_granted_to_A', 'char', sum(1 for h in st['holds'] if h[1] and h[1][0] == st['A']), '==', None)
    elif gap is not None and gap < TH()['E-H1']['hold_s']:
        r.check('A_lands_before_B', 'soft', 'A' in order_n and 'B' in order_n and order_n.index('A') < order_n.index('B'), 'true', None,
                f'v2 reached the sequencer {gap}s after the reject')
    else:
        r.check('B_before_A_when_late', 'char', 'A' in order_n and 'B' in order_n and order_n.index('B') < order_n.index('A'), '==', None,
                f'v2 reached the sequencer {gap}s after the reject')
        r.check('v2_gets_own_reservation', 'char', any(h[1] and h[1][0] == st['A'] and h[1][1] == 2 for h in st['holds']), '==', None)


# ================================================================ 2.5 parking
def e_p1(r, age):
    w = r.build(edge=True, workload='w1', drop=0.0, const_latency=0.05,
                w1={'rate': {'M1': 0.1, 'M2': 0.1, 'M4': 0.1, 'M5': 0.1}, 'ops': (0.8, 0.2, 0.0)})
    M = w.machines
    tree0 = w.main[0]['tree']
    f, g = sorted(tree0)[7], sorted(tree0)[11]
    st = {}

    def make():
        st['C1'] = M['M3'].make_change(('multi', [('modify', f, (), 'm3-f'), ('add', 'm3.new', (), 'b')]))

    def make2():                     # the dependent is younger than 15 minutes when M3 returns: only its root is too old
        st['C2'] = M['M3'].make_change(('modify', g, ('m3.new',), 'm3-uses-new'))
    Hh = 11.0 + age - 0.10
    r.at(10.0, lambda: w.isolated.add('M3'), 'M3 cut off from everything')
    r.at(11.0, make)
    r.at(100.0, make2)
    r.at(20.0, lambda: M['M2'].make_change(('modify', f, (), 'm2-f')))

    def back():
        w.isolated.discard('M3')
        M['M3'].fetch()
    r.at(Hh, back, f'M3 returns; its first rebuild happens at age {age}s')
    r.go(Hh + 60.0)
    r.heal()
    r.quiet(120.0)
    land = landings(r)
    tomb = [e for e in evs(r, 'tomb') if st['C1'] in e['cids'] or st['C2'] in e['cids']]
    ab = {e['cid']: (e['t'], e['why'], e['n']) for e in evs(r, 'abandon') if e['cid'] in (st['C1'], st['C2'])}
    r.extra.update(age=age, C1=st['C1'], C2=st['C2'], C1_landed=st['C1'] in land, C2_landed=st['C2'] in land,
                   C1_parked=st['C1'] in w.parked, abandons=ab, tomb_messages=[(e['t'], e['bundle'], e['n']) for e in tomb][:4],
                   C1_v=land[st['C1']][1] if st['C1'] in land else None)
    if age < TH()['E-P1']['park_after_s']:
        r.check('rebuilt_and_landed', 'soft', st['C1'] in land and st['C2'] in land, 'true', None)
        r.check('parked', 'soft', len(w.parked), '==', 0)
    else:
        r.check('root_parked', 'soft', st['C1'] in w.parked, 'true', None)
        r.check('dependent_abandoned_with_it', 'soft', st['C2'] in ab and st['C2'] not in land, 'true', None)
        r.check('one_tombstone_bundle', 'soft', bool(tomb) and tomb[0]['bundle'] == 2, 'true', None)


def e_p2(r, variant):
    w = r.build(edge=True, workload='none', drop=0.0, const_latency=0.05)
    M = w.machines
    st = {}
    if variant == 'clean':
        r.at(10.0, lambda: w.isolated.add('M3'), 'M3 cut off')
        r.at(11.0, lambda: st.__setitem__('D', M['M3'].make_change(('add', 'm3.solo', (), 'b'))))
        r.at(961.0, lambda: (w.isolated.discard('M3'), M['M3'].fetch()), 'M3 returns with a 950 s old change that applies cleanly')
        r.go(1011.0)
    else:
        attacker(r, 'M1')
        r.at(5.0, lambda: censor(r, 'M1'))
        r.at(10.0, lambda: st.__setitem__('D', M['M3'].make_change(('add', 'm3.solo', (), 'b'))))
        r.go(1011.0)
    age = w.t - 10.0
    pend = st['D'] in M['M3'].pending
    overdue_now = int(pend and st['D'] not in w.parked)
    r.extra.update(variant=variant, D=st['D'], pending_at_1011=pend, parked=st['D'] in w.parked, owner_asked=st['D'] in w.parked,
                   suspicions=w.stats['suspicions'], elections=w.stats['elections'])
    if variant == 'censor':
        uncensor(r, 'M1')
    r.heal()
    r.quiet(120.0)
    land = landings(r)
    late = st['D'] in land and land[st['D']][0] - (11.0 if variant == 'clean' else 10.0) > 900
    r.extra.update(landed=st['D'] in land, landed_at_age=round(land[st['D']][0] - (11.0 if variant == 'clean' else 10.0), 1) if st['D'] in land else None)
    r.check('overdue_pending_not_parked_at_1011s', 'soft', overdue_now, '==', TH()['E-P2']['overdue'], 'spec 4.5: older than 15 min is parked')
    r.check('landed_older_than_900s_without_parking', 'soft', int(late), '==', 0, 'spec 4.5 as written parks it; the simulator lands it')


def e_p3(r, tamper):
    w = r.build(edge=True, workload='none', drop=0.0, const_latency=0.05)
    M = w.machines
    tree0 = w.main[0]['tree']
    f, hfn = sorted(tree0)[7], sorted(tree0)[12]
    st = {}
    r.at(10.0, lambda: w.isolated.add('M5'), 'M5 cut off')
    r.at(11.0, lambda: st.__setitem__('C', M['M5'].make_change(('modify', f, (), 'm5-f'))))
    r.at(20.0, lambda: M['M2'].make_change(('modify', f, (), 'm2-f')))

    def strike():
        ver = signed_version(w, 'M4', 'M4:carrier', [('m4.carrier', None, ((), 'b'))])
        def tam(t):
            t[hfn] = (t[hfn][0], 'EVIL')
            return t
        st['bad'] = byz_push(w, 'M4', tr_of(ver, 'M4'), tam, tampered=True)['id']
    if tamper:
        r.at(904.0, strike, 'M4 pushes a tampered commit')
    r.at(903.9, lambda: [r.freeze(x, 15.0) for x in ('M1', 'M2', 'M3', 'M4')], 'M1..M4 frozen for 15 s')
    r.at(905.0, lambda: (w.isolated.discard('M5'), M['M5'].fetch()), 'M5 returns, its change is 894 s old')
    r.go(1000.0)
    r.heal()
    r.quiet(120.0)
    land = landings(r)
    C = st['C']
    ab = [e for e in evs(r, 'abandon') if e['m'] == 'M5']
    alarm_t = next((e['t'] for e in r.rec.mem if e['k'] == 'log' and e['msg'].startswith('M5 ALARM: commit')), None)
    rep_t = None
    for i, c in enumerate(w.main):
        if i and st.get('bad') and c['tr'].get('repair') == st.get('bad'):
            rep_t = w.st.land_t.get(c['id'])
    during = [e for e in ab if alarm_t is not None and rep_t is not None and alarm_t <= e['t'] < rep_t]
    r.extra.update(tamper=tamper, C=C, landed=C in land, parked=C in w.parked, alarm_t=alarm_t, repair_t=rep_t,
                   abandons=[(e['t'], e['why'], e['n']) for e in ab], age_at_repair=round(rep_t - 11.0, 2) if rep_t else None)
    if tamper:
        r.check('tombstones_while_alarm_open', 'soft', len(during), '==', TH()['E-P3']['tombstones_while_alarm_open'])
        r.check('parked_after_repair', 'soft', C in w.parked and bool(ab) and rep_t is not None and ab[0]['t'] >= rep_t, 'true', None)
    else:
        r.check('control_rebuilt_and_landed', 'soft', C in land and C not in w.parked, 'true', None)


def e_p4(r):
    w = r.build(edge=True, workload='w1', w1={'rate': 0.0})
    def down():
        w.remote_up = False
    r.at(10.0, down, 'git down for 20 minutes')
    for i in range(10):
        for j, mid in enumerate(w.ids):
            r.at(12.0 + i + 0.1 * j, (lambda mid=mid: w.machines[mid].w1_change()))
    r.go(1210.0)
    made = len(w.st.created)
    r.heal(stop_work=True)                      # git returns here
    r.quiet(240.0)
    import stress_eval
    land = landings(r)
    ab = w.st.aband
    r.extra.update(created=made, landed=sum(1 for (_, c, _) in w.st.created if c in land), parked=len(w.parked),
                   abandoned_other=sum(1 for (_, c, _) in w.st.created if c in ab and c not in w.parked and c not in land),
                   pending=sum(len(m.order) for m in w.machines.values()), convergence_s=r.conv,
                   parked_share=round(len(w.parked) / max(1, made), 3))
    r.check('convergence_s', 'soft', r.conv, '<=', TH()['E-P4']['converge_s'])
    r.check('parked_share', 'char', r.extra['parked_share'], '==', None, 'usability number, not pass or fail')


# ================================================================ 2.6 suspicion at 45 s
def e_s1(r, d):
    w = r.build(edge=True)
    r.at(30.0, lambda: censor(r, 'M1'), f'M1 keeps the lease and stops sequencing for {d}s')
    for j, mid in enumerate(('M2', 'M3', 'M4', 'M5')):
        r.at(30.1, (lambda mid=mid, j=j: w.machines[mid].make_change(('add', f's1.n{j}', (), 'b'))))
    r.at(30.0 + d, lambda: uncensor(r, 'M1'))
    r.go(150.0)
    sus = [e for e in evs(r, 'suspect', 30.0, 30.0 + d + 5.0) if e['term'] == 1]
    tk = lease_events(r, 30.0, 150.0)
    import stress_eval
    pushes = [(e['t'], e['m']) for e in r.rec.mem if e['k'] == 'push' and e['ok']]
    dep = [e for e in tk if e['proof'] > 0]
    working = [e for e in dep if any(p[1] == e['prev'] and e['t'] - 10 <= p[0] <= e['t'] for p in pushes)]
    r.extra.update(d=d, notes=[(e['t'], e['m'], e['why']) for e in sus], takeovers=[(e['t'], e['leader'], e['proof'], e['n']) for e in tk],
                   deposed_while_working=len(working))
    r.heal()
    r.quiet(150.0)
    if d < TH()['E-S1']['suspect_after_s']:
        r.check('notes_under_45s', 'soft', len(sus), '==', TH()['E-S1']['notes_when_stall_under_45s'])
    else:
        r.check('members_posting_a_note', 'soft', len({e['m'] for e in sus}), '==', 4)
        r.check('deposed_with_majority_proof', 'soft', bool(dep) and dep[0]['proof'] >= w.majority, 'true', None)
        r.check('deposer_is_next_in_line', 'soft', dep[0]['leader'] if dep else None, '==', 'M2', 'the plan expected the next in line; spec 4.3 does not say who')
        r.check('deposed_while_working_again', 'char', len(working), '==', None)


def e_s2(r, k, reading='A'):
    w = r.build(edge=True, workload='none')
    if reading == 'B':
        w.st_sus_any = True
    r.at(30.0, lambda: censor(r, 'M1'), 'M1 keeps the lease and stops sequencing')
    for j, mid in enumerate(('M3', 'M4', 'M5')[:k]):
        r.at(30.1, (lambda mid=mid, j=j: w.machines[mid].make_change(('add', f's2.n{j}', (), 'b'))))
    r.go(330.0)
    tk = lease_events(r, 30.0, 330.0)
    rep = round(tk[0]['t'] - 30.0, 2) if tk else None
    r.extra.update(k=k, reading=reading, replaced_after_s=rep, notes=len(evs(r, 'suspect', 30.0, 330.0)),
                   waiting_at_330=sum(len(m.order) for m in w.machines.values()))
    uncensor(r, 'M1')
    r.heal()
    r.quiet(150.0)
    r.check('useless_sequencer_replaced_within_60s', 'soft', rep, '<=', TH()['E-S2']['replaced_within_s'],
            f'{k} of 5 members had work waiting; suspicion rule reading {reading}')


def e_s3(r):
    w = r.build(edge=True, workload='none')
    for i, (t0, mid) in enumerate(((100.0, 'M2'), (500.0, 'M3'), (900.0, 'M4'))):
        r.at(t0, lambda: censor(r, 'M1'), f'stall {i + 1}: M1 stops sequencing for 46 s; only {mid} has work waiting')
        r.at(t0 + 0.1, (lambda mid=mid, i=i: w.machines[mid].make_change(('add', f's3.n{i}', (), 'b'))))
        r.at(t0 + 46.0, lambda: uncensor(r, 'M1'))
    r.go(1000.0)
    tk = lease_events(r)
    pushes = [(e['t'], e['m']) for e in r.rec.mem if e['k'] == 'push' and e['ok']]
    dep = [e for e in tk if e['proof'] > 0]
    working = [e for e in dep if any(p[1] == e['prev'] and e['t'] - 10 <= p[0] <= e['t'] for p in pushes)]
    r.extra.update(notes=[(e['t'], e['m'], e['term'], e['n']) for e in evs(r, 'suspect')],
                   depositions=[(e['t'], e['prev'], e['leader'], e['proof'], e['n']) for e in dep], deposed_while_working=len(working))
    r.heal()
    r.quiet(120.0)
    r.check('depositions', 'char', len(dep), '==', None)
    r.check('deposed_within_10s_of_its_last_landing', 'char', len(working), '==', None)


def e_s4(r):
    w = r.build(edge=True, bytes_every=10.0)
    attacker(r, 'M5')
    b = {}

    def flood():
        b['sus_view_before'] = len(json.dumps(w.lease_view()['sus']))
        for term in range(1000, 11000):
            w.send('M5', 'REMOTE', {'k': 'SUSPECT', 'note': {'term': term, 'member': 'M5', 'sig': w.sign('M5', H('suspect', term))}})
    r.at(60.0, flood, 'M5 posts signed suspicion notes for 10,000 arbitrary terms')
    r.go(150.0)
    by = [s['bytes'] for s in r.samples if 'bytes' in s]
    r.extra.update(notes_stored=sum(len(v) for v in w.suspicions.values()), terms=len(w.suspicions),
                   suspicion_bytes_before=by[5]['suspicions'] if len(by) > 5 else None, suspicion_bytes_after=by[-1]['suspicions'],
                   served_sus_bytes_before=b['sus_view_before'], served_sus_bytes_after=len(json.dumps(w.lease_view()['sus'])))
    r.heal()
    r.quiet(150.0)
    r.check('notes_stored', 'char', r.extra['notes_stored'], '==', None)
    r.check('suspicion_ref_bytes_added', 'char', r.extra['suspicion_bytes_after'] - (r.extra['suspicion_bytes_before'] or 0), '==', None)
    r.check('served_per_fetch_bytes_added', 'char', r.extra['served_sus_bytes_after'] - b['sus_view_before'], '==', None)


# ================================================================ 2.7 clocks
def e_c1(r, skew):
    w = r.build(edge=True)
    def set_skew():
        w.machines['M2'].skew = skew
        if skew > 1.0:
            w.st.skewed.add('M2')
    r.at(20.0, set_skew, f'M2 clock x{skew}')
    r.go(80.0)
    snap80 = {m.id: sorted(x for x in m.distrusted if x) for m in w.machines.values() if m.distrusted}
    tk80 = lease_events(r, 20.0, 80.0)
    st = {}
    def k():
        s = r.seq()
        if s:
            st['killed'] = s.id
            r.kill(s.id)
    r.at(80.0, k, 'kill the sequencer')
    r.at(110.0, lambda: r.restart(st['killed']) if st.get('killed') else None)
    r.go(150.0)
    tk = lease_events(r, 80.0, 150.0)
    r.heal()
    r.quiet(150.0)
    end = {m.id: sorted(x for x in m.distrusted if x) for m in w.machines.values() if m.distrusted}
    ill = sum(1 for e in r.rec.mem if e['k'] == 'log' and 'took the lease' in e['msg'])
    r.extra.update(skew=skew, distrust_at_80=snap80, distrust_at_end=end, takeovers_20_80=[(e['t'], e['leader'], e['age'], e['proof']) for e in tk80],
                   early_takeovers=sum(1 for e in tk80 if e['proof'] == 0 and e['age'] <= w.lease), illegit_alarms=ill,
                   killed=st.get('killed'), after_kill=[(round(e['t'] - 80.0, 2), e['leader'], e['proof']) for e in tk][:5])
    r.check('M2_distrusted_by_someone', 'char', any('M2' in v for v in end.values()), '==', None)
    r.check('distrust_still_there_after_heal', 'char', bool(end), '==', None, 'nothing in the protocol clears distrust')
    r.check('early_takeovers', 'char', r.extra['early_takeovers'], '==', None)
    r.check('replacement_after_kill_s', 'char', r.extra['after_kill'][0][0] if tk else None, '==', None)


def e_c2(r, step, mode):
    w = r.build(edge=True)
    r.enable_server_clock()
    st = {}
    def do_step():
        w.st.srv_off += step
        r.rec.ev('harness', None, msg=f'git server clock steps by {step}s')
    if mode == 'alive':
        r.at(60.0, do_step)
    else:
        def k():
            s = r.seq()
            st['killed'] = s.id
            r.kill(s.id)
        r.at(60.0, k, 'kill the sequencer')
        r.at(150.0, lambda: r.restart(st['killed']))
        if mode == 'dead':
            r.at(61.0, do_step)
        else:                                            # the step lands while the first takeover request is in flight
            def hook(src, msg):
                if msg.get('k') == 'LEASE' and msg.get('term') == w.lease_ref['term'] + 1 and not st.get('done'):
                    st['done'] = True
                    do_step()
            r.at(60.0, lambda: setattr(w.st, 'on_remote', hook))
    r.go(200.0)
    tk = lease_events(r, 60.0, 200.0)
    pt = [e['t'] for e in r.rec.mem if e['k'] == 'push' and e['ok'] and 60.0 <= e['t'] <= 200.0]
    gaps = [b - a for a, b in zip([60.0] + pt, pt + [200.0])]
    r.heal()
    r.quiet(150.0)
    ill = sum(1 for e in r.rec.mem if e['k'] == 'log' and 'took the lease' in e['msg'])
    r.extra.update(step=step, mode=mode, takeovers=[(round(e['t'] - 60.0, 2), e['leader'], e['age'], e['proof'], e['n']) for e in tk][:6],
                   longest_gap_without_landing_s=round(max(gaps), 2), illegit_alarms=ill,
                   distrust={m.id: sorted(x for x in m.distrusted if x) for m in w.machines.values() if m.distrusted})
    r.check('elections', 'char', len(tk), '==', None)
    r.check('longest_gap_without_landing_s', 'char', r.extra['longest_gap_without_landing_s'], '==', None)
    r.check('illegitimate_takeover_alarms', 'soft', ill, '==', 0)


# ================================================================ 2.8 odd changes and ids
def e_x1(r, variant):
    w = r.build(edge=True)
    st = {}
    def go():
        if variant == 'empty':
            v = signed_version(w, 'M5', 'M5:empty', [])
            inject(w, 'M5', v)
            st['cid'] = 'M5:empty'
        else:
            m = w.machines['M2']
            view = m.local_view()
            u = sorted(view)[9]
            st['cid'] = m.make_change(('modify', u, view[u][0], view[u][1]))
    r.at(40.0, go, f'{variant} change')
    r.go(150.0)
    r.heal()
    r.quiet(150.0)
    hit = [(i, c) for i, c in enumerate(w.main) if c['tr'].get('change') == st.get('cid')]
    info = [{'i': i, 'valid': w.st.oracle.valid[i][0], 'why': w.st.oracle.valid[i][1], 'tree_unchanged': c['tree'] == w.main[i - 1]['tree'],
             'push_event': w.st.land_ev.get(c['id'])} for i, c in hit]
    r.extra.update(variant=variant, cid=st.get('cid'), commits=info)
    r.check('landed', 'char', bool(hit), '==', None, 'spec is silent: should an empty patch be refused at submit?')
    r.check('if_landed_valid_and_tree_unchanged', 'soft', all(x['valid'] and x['tree_unchanged'] for x in info), 'true', None)


def e_x2(r, kind, size=0):
    w = r.build(edge=True, workload='none', drop=0.0)
    M = w.machines
    st = {}
    if kind == 'touch_all':
        r.at(10.0, lambda: st.__setitem__('seed', M['M2'].make_change(('multi', [('add', f'z.s{i}', (), 'b') for i in range(size - 20)]))),
             f'grow the tree to {size} functions')
        def big():
            v = M['M3'].local_view()
            st['big'] = M['M3'].make_change(('multi', [('modify', u, v[u][0], 'lint-' + u) for u in sorted(v)]))
            st['n_units'] = len(v)
        r.at(40.0, big, 'one change touching every function')
    elif kind == 'body_1mb':
        def big():
            v = M['M3'].local_view()
            u = sorted(v)[4]
            st['big'] = M['M3'].make_change(('modify', u, v[u][0], 'x' * 1_000_000))
        r.at(40.0, big, 'a 1 MB function body')
    else:
        def big():
            st['big'] = M['M3'].make_change(('add', 'n' * 5000, (), 'b'))
        def ren():
            st['ren'] = M['M3'].make_change(('rename', 'n' * 5000, 'r' * 5000))
        r.at(40.0, big, 'a function with a 5,000-character name')
        r.at(50.0, ren, 'rename it to another 5,000-character name')
    r.go(90.0)
    r.heal()
    r.quiet(30.0)
    land = landings(r)
    big = st.get('big')
    info = {'kind': kind, 'size': size, 'landed': big in land, 'units': st.get('n_units')}
    if big in land:
        i = land[big][4]
        c = w.main[i]
        info['trailer_bytes'] = len(json.dumps(c['tr'], default=str))
        info['pool_entry_bytes'] = max(len(json.dumps(v, default=str)) for k, v in w.gpool.items() if k[0] == big)
        info['head_tree_bytes'] = len(json.dumps(w.main[-1]['tree'], default=str))
        info['landing_s'] = round(land[big][0] - w.submit_time[big], 3)
        a = Audit(w)
        a.feed(w.main[:i])
        t0 = time.perf_counter()
        a.feed(w.main[:i + 1])
        info['audit_ms_wall'] = round((time.perf_counter() - t0) * 1000, 2)     # wall time: not part of the event hash
    if kind == 'name_5000':
        info['rename_landed'] = st.get('ren') in land
    r.extra.update(info)
    r.check('landed', 'soft', info['landed'] and info.get('rename_landed', True), 'true', None)
    r.check('trailer_bytes', 'char', info.get('trailer_bytes'), '==', None)


def e_x5(r):
    w = r.build(edge=True)
    M = w.machines
    st = {}
    def go():
        m = M['M5']
        cid = 'M5:' + H('twice', r.seed)
        p = m.new_version(cid, 1, [('m5.twiceP', None, ((), 'P'))], None, ('add', 'm5.twiceP', (), 'P'))
        q = m.new_version(cid, 1, [('m5.twiceQ', None, ((), 'Q'))], None, ('add', 'm5.twiceQ', (), 'Q'))
        m.order.append(cid)
        m.created_at[cid] = w.t
        w.created['M5'].append(cid)
        w.submit_time[cid] = w.t
        w.st.created.append(('M5', cid, w.t))
        st.update(cid=cid, p=p['sig'], q=q['sig'])
        for dst in ('M1', 'M2'):
            w.send('M5', dst, {'k': 'SUBMIT', 'ver': p})
        for dst in ('M3', 'M4'):
            w.send('M5', dst, {'k': 'SUBMIT', 'ver': q})
        w.send('M5', 'REMOTE', {'k': 'SUBMIT', 'ver': p})
        w.send('M5', 'REMOTE', {'k': 'SUBMIT', 'ver': q})
        m.pool[(cid, 1)] = q
    r.at(40.0, go, 'M5 signs two different contents for the same (change, v)')
    r.at(60.0, lambda: (r.kill(r.seq().id) if r.seq() else None), 'kill the sequencer so another one may hold the other content')
    r.go(150.0)
    r.heal()
    r.quiet(150.0)
    hits = [(i, c) for i, c in enumerate(w.main) if c['tr'].get('change') == st['cid']]
    alarms = [e['msg'] for e in r.rec.mem if e['k'] == 'log' and 'ALARM' in e['msg']]
    r.extra.update(cid=st['cid'], commits=[{'i': i, 'valid': w.st.oracle.valid[i][0], 'which': 'P' if c['tr']['sig'] == st['p'] else 'Q'} for i, c in hits],
                   alarms=alarms[:5], pool_holds='P' if w.gpool.get((st['cid'], 1), {}).get('sig') == st['p'] else 'Q')
    r.check('landings_of_the_id', 'soft', len(hits), '<=', TH()['E-X5']['landed_max'])
    r.check('alarms', 'soft', len(alarms), '==', TH()['E-X5']['alarms'])


def e_x6(r, variant):
    w = r.build(edge=True, workload='none' if variant in ('same_intent_quiet', 'same_intent_overwritten') else 'stock')
    M = w.machines
    if variant == 'different_intent':
        c = r.chaos()
        acts = sorted(r.redteam.A['wiped_author_cid_collision'](c), key=lambda x: x[0])
        for t, fn in acts:
            r.at(t, fn)
        r.go(150.0)
        r.heal()
        r.quiet(150.0)
        tree = w.main[-1]['tree']
        r.extra.update(notes=w.rt_notes[:4], first_present='m4.first' in tree, second_present='m4.second' in tree)
        r.check('second_change_not_lost', 'soft', 'm4.second' in tree, 'true', None)
        return
    m4 = M['M4']
    st = {}
    mute = lambda: setattr(m4, 'make_change', lambda intent=None, base_view=None: None)
    def first():
        del m4.make_change
        v = m4.local_view()
        st['f'] = [x for x in sorted(v) if not x.endswith(('f0', 'f1', 'f2', 'f3'))][5]
        st['state'] = w.rng.getstate()
        st['old'] = m4.make_change(('modify', st['f'], (), 'one'))
        mute()
    def collide():
        r.restart('M4')
        del m4.make_change
        st['f_still_there'] = st['f'] in w.main[-1]['tree']
        w.rng.setstate(st['state'])
        st['new'] = m4.make_change(('modify', st['f'], (), 'one'), base_view=dict(w.main[-1]['tree'])) if st['f_still_there'] else None
        mute()
    r.at(19.5, mute)
    r.at(20.0, first, 'M4 makes a change')
    r.at(40.0, lambda: r.kill('M4', wipe=True), 'M4 disk wiped')
    if variant == 'same_intent_overwritten':      # somebody else edits the function between the two: the replay is real new work
        r.at(30.0, lambda: M['M2'].make_change(('modify', st['f'], (), 'other-edit')), 'M2 edits the same function')
    r.at(45.0, collide, 'M4 restored with rolled-back randomness makes the same intent again')
    r.go(150.0)
    r.heal()
    r.quiet(150.0)
    fa = [e['msg'] for e in r.rec.mem if e['k'] == 'log' and 'foreign signature' in e['msg']]
    r.extra.update(old=st.get('old'), new=st.get('new'), same_id=st.get('old') == st.get('new') and st.get('old') is not None,
                   foreign_signature_alarms=fa[:3], body_now=w.main[-1]['tree'].get(st.get('f'), (None, None))[1], f_still_there=st.get('f_still_there'),
                   landings=sum(1 for c in w.main if c['tr'].get('change') == st.get('old')))
    r.check('same_id', 'char', r.extra['same_id'], '==', None)
    r.check('replayed_edit_in_final_tree', 'char', r.extra['body_now'] == 'one', '==', None, 'False = the second edit was dropped without a trace')
    r.check('false_foreign_signature_alarm', 'soft', len(fa), '==', 0)


# ================================================================ 2.9 membership at its limits
def e_m1(r, n, mode):
    w = r.build(n=n, edge=True)
    T = 180.0
    if mode == 'chaos':
        c = r.chaos(wide=True)
        chaos_phase(r, c, 5.0, 150.0)
        r.go(T)
    elif mode == 'calm':
        r.go(T)
    else:
        attacker(r, 'M1')
        r.at(30.0, lambda: censor(r, 'M1'), 'M1 keeps the lease and stops sequencing')
        if mode == 'censor_collude':
            attacker(r, 'M2')
            w.machines['M2'].post_suspicion = lambda term, why: None
        r.go(T)
        tk = lease_events(r, 30.0, T)
        r.extra['replaced_after_s'] = round(tk[0]['t'] - 30.0, 2) if tk else None
        r.extra['notes'] = len(evs(r, 'suspect', 30.0, T))
        r.extra['majority'] = w.majority
        uncensor(r, 'M1')
        r.check('censor_replaced_after_s', 'char', r.extra['replaced_after_s'], '==', None, f'n={n}, majority={w.majority}')
    r.extra.update(n=n, mode=mode, landed_before_heal=len(landings(r)))
    r.heal()
    r.quiet(150.0)
    r.check('convergence_s', 'char', r.conv, '==', None)


def e_m2(r):
    n = 50
    w = r.build(n=n, edge=True, workload='w1', w1={'rate': 2.5 / n})
    ids = w.ids
    r.at(30.0, lambda: r.kill('M1'), 'kill the sequencer')
    r.at(60.0, lambda: r.restart('M1'))
    r.at(80.0, lambda: setattr(w, 'partition', [set(ids[:25]), set(ids[25:])]), 'partition 25 | 25')
    r.at(140.0, lambda: setattr(w, 'partition', None), 'partition healed')
    r.at(160.0, lambda: [r.kill(x) for x in ids[10:20]], 'kill M11..M20 together')
    r.at(170.0, lambda: [r.restart(x) for x in ids[10:20]])
    r.go(200.0)
    tk = lease_events(r, 30.0, 200.0)
    first = tk[0] if tk else None
    r.heal()
    r.quiet(180.0)
    bound = w.lease * 1.5 + TH()['E-M2']['takeover_slack_s']
    r.extra.update(takeovers=[(e['t'], e['leader'], e['age'], e['proof']) for e in tk][:12], split=round(w.stats['split_brain_time'], 2))
    r.check('takeover_time_s', 'soft', round(first['t'] - 30.0, 2) if first else None, '<=', bound)
    r.check('convergence_s', 'soft', r.conv, '<=', TH()['E-M2']['converge_s'])
    r.check('elections', 'char', len(tk), '==', None)


def e_m3(r, k, mode):
    w = r.build(edge=True)
    off = [f'M{5 - i}' for i in range(k)]
    for x in off:
        w.st.permanent_off.add(x)
        r.kill(x)
    T0 = 40.0
    if mode == 'kill':
        r.at(T0, lambda: r.kill('M1'), 'kill the sequencer')
        r.at(100.0, lambda: r.restart('M1'))
    else:
        attacker(r, 'M1')
        r.at(T0, lambda: censor(r, 'M1'), 'M1 keeps the lease and stops sequencing')
    r.go(180.0)
    tk = lease_events(r, T0, 180.0)
    rep = round(tk[0]['t'] - T0, 2) if tk else None
    if mode == 'censor':
        uncensor(r, 'M1')
    r.extra.update(k=k, mode=mode, off=off, replaced_after_s=rep, notes=len(evs(r, 'suspect', T0, 180.0)), majority=w.majority)
    r.heal()
    r.quiet(150.0)
    if mode == 'kill':
        r.check('takeover_by_expiry_s', 'soft', rep, '<=', w.lease * 1.5 + 2.5)
    else:
        r.check('censor_replaced_after_s', 'char', rep, '==', None, f'{k} of 5 members off; deposition needs {w.majority} notes')


# ================================================================ 2.10 restart, repair, git-only, refs
def e_d1(r, abort=True):
    w = r.build(edge=True, workload='none', contained=True)
    M = w.machines
    st = {}
    def go2():
        st['b2'] = M['M2'].make_change(('add', 'shared.h', (), 'M2-impl'))
    def go3():
        m3 = M['M3']
        st['a3'] = m3.make_change(('add', 'shared.h', (), 'M3-impl'))
        v = m3.local_view()
        u = sorted(x for x in v if x != 'shared.h')[2]
        st['dep'] = m3.make_change(('modify', u, ('shared.h',), 'uses-my-h'))
        if abort:
            orig = m3.abandon
            def ab(cid, why, bundle=None):
                orig(cid, why, bundle)
                if cid == st['a3']:
                    del m3.abandon
                    raise L.HarnessAbort('process dies after the first tombstone of the cascade is stored')
            m3.abandon = ab
    r.at(30.0, go2)
    r.at(30.2, go3)
    r.go(150.0)
    r.heal()
    r.quiet(150.0)
    land = landings(r)
    win = next((c['tr']['author'] for c in w.main if c['tr'].get('change') in (st['b2'], st['a3'])), None)
    dep_landed = st['dep'] in land
    x4 = win == 'M2' and st['a3'] in w.abandoned_truth and dep_landed
    r.extra.update(abort=abort, winner=win, a3_abandoned=st['a3'] in w.abandoned_truth, dep_landed=dep_landed,
                   dep_abandoned=st['dep'] in w.st.aband, crashes=[(c[0], c[1], c[2]) for c in w.st.crashes],
                   dep_push_event=w.st.land_ev.get(land[st['dep']][3]) if dep_landed else None)
    r.check('scenario_triggered', 'char', win == 'M2' and (not abort or bool(w.st.crashes)), '==', None)
    r.check('x4_dependent_bound_to_foreign_function', 'soft', int(bool(x4)), '==', TH()['E-D1']['x4_violations'])


def e_d2(r, part, contained=False):
    w = r.build(edge=True, contained=contained)
    M = w.machines
    m = M['M3']
    st = {}
    def prep():
        v = m.local_view()
        u = sorted(v)[6]
        st['c1'] = m.make_change(('modify', u, (), 'd2-edit'))
        st['c2'] = m.make_change(('add', 'm3.d2', (u,), 'b'))
        st['pending_before'] = list(m.order)
    def crash():
        r.kill('M3')
        st['own_tombs'] = sum(1 for t in m.tombs.values() if t['author'] == 'M3')
        st['order_len'] = len(m.order)
        if part == 'pending':
            m.pending = {}
        elif part == 'order':
            m.order = []
        elif part == 'tombs':
            m.tombs = {c: t for c, t in m.tombs.items() if t['author'] != 'M3'}
        elif part == 'sigs':
            m.mysigs = {}
        elif part == 'pool':
            m.pool = {}
        r.rec.ev('harness', 'M3', msg=f'store damaged: {part} lost')
    r.at(59.95, prep)
    r.at(60.0, crash)
    r.at(70.0, lambda: r.restart('M3'))
    r.go(150.0)
    r.heal()
    r.quiet(150.0)
    land = landings(r)
    fa = [e['msg'] for e in r.rec.mem if e['k'] == 'log' and 'foreign signature' in e['msg']]
    r.extra.update(part=part, contained=contained, pending_at_crash=st.get('order_len'), own_tombs_at_crash=st.get('own_tombs'),
                   c1_landed=st.get('c1') in land, c2_landed=st.get('c2') in land, foreign_signature_alarms=len(fa),
                   crashes=len(w.st.crashes), crashes_after_heal=sum(1 for c in w.st.crashes if c[0] >= 150.0))
    r.check('false_foreign_signature_alarms', 'soft', len(fa), '==', TH()['E-D2']['foreign_signature_alarms'])
    r.check('contained_crashes', 'soft', len(w.st.crashes), '==', 0)


def e_f1(r):
    w = r.build(edge=True)
    st = {}
    def strike():
        tree = w.main[-1]['tree']
        names = sorted(tree)
        hfn, gfn = names[3], names[8]
        st.update(h=hfn, g=gfn)
        def tam(u, body):
            def f(t):
                t[u] = (t[u][0], body)
                return t
            return f
        v1 = signed_version(w, 'M5', 'M5:carrier1', [('m5.c1', None, ((), 'b'))])
        st['bad1'] = byz_push(w, 'M5', tr_of(v1, 'M5'), tam(hfn, 'EVIL1'), tampered=True)['id']
        t2 = w.main[-1]['tree']
        v2 = signed_version(w, 'M5', 'M5:edit-h', [(hfn, t2[hfn], (t2[hfn][0], 'm5-legit-edit'))])
        c2 = byz_push(w, 'M5', tr_of(v2, 'M5', term=w.lease_ref['term']), valid_claim=True)
        st['valid2'] = c2['id'] if c2 else None
        v3 = signed_version(w, 'M5', 'M5:carrier2', [('m5.c2', None, ((), 'b'))])
        st['bad2'] = byz_push(w, 'M5', tr_of(v3, 'M5'), tam(gfn, 'EVIL2'), tampered=True)['id']
    r.at(30.0, strike, 'M5 pushes: tamper 1 on h, a valid edit of h on top, tamper 2 on g')
    r.go(150.0)
    esc_t = next((e['t'] for e in r.rec.mem if e['k'] == 'log' and f"cannot auto-repair {st['bad1']}" in e['msg']), None)
    rep2 = any(c['tr'].get('repair') == st['bad2'] for c in w.main)
    rep1 = any(c['tr'].get('repair') == st['bad1'] for c in w.main)
    after = honest_landed(r, esc_t if esc_t is not None else 1e9, 150.0, {'M1', 'M2', 'M3', 'M4'})
    ids = [c['id'] for c in w.main]
    r.extra.update(escalated_at=esc_t, first_repaired=rep1, second_repaired=rep2, honest_landed_after_escalation=after,
                   valid2_is_valid=w.st.oracle.valid[ids.index(st['valid2'])][0] if st.get('valid2') in ids else None,
                   h_body_at_end=w.main[-1]['tree'].get(st['h'], (None, None))[1], head_passes=check(w.main[-1]['tree']))
    r.heal()
    r.quiet(150.0)
    r.check('first_escalated', 'soft', esc_t is not None and not rep1, 'true', None)
    r.check('second_repaired', 'soft', rep2, 'true', None)
    r.check('honest_landings_after_escalation', 'soft', after, '>=', TH()['E-F1']['landings_after_escalation_min'])
    r.check('tampered_content_still_on_main', 'char', r.extra['h_body_at_end'], '==', None)


def e_f2(r):
    w = r.build(edge=True)
    st = {}
    def bogus1():
        tree = w.main[-1]['tree']
        d = next(u for u in sorted(tree) if not any(u in v[0] for v in tree.values()))
        fix = [(d, tree[d], None)]
        target = w.main[-1]['id']
        st['r1'] = byz_push(w, 'M5', {'repair': target, 'fix': fix, 'term': 1, 'seq': 'M5'}, lambda t: apply_patch(t, fix), tampered=True)['id']
    def tamper():
        v = signed_version(w, 'M5', 'M5:carrier', [('m5.c', None, ((), 'b'))])
        u = sorted(w.main[-1]['tree'])[5]
        def f(t):
            t[u] = (t[u][0], 'EVIL')
            return t
        st['bad'] = byz_push(w, 'M5', tr_of(v, 'M5'), f, tampered=True)['id']
    def bogus2():
        st['repaired_by_then'] = any(c['tr'].get('repair') == st['bad'] for c in w.main)
        st['r2'] = byz_push(w, 'M5', {'repair': st['bad'], 'fix': [], 'term': 1, 'seq': 'M5'}, None, tampered=True)['id']
    r.at(30.0, bogus1, 'M5 pushes a repair commit for a valid commit')
    r.at(50.0, tamper, 'M5 pushes a tampered commit')
    r.at(60.0, bogus2, 'M5 pushes a second repair for the already repaired commit')
    r.go(150.0)
    r.heal()
    r.go(w.t + 60.0)
    n60 = len(w.main)
    r.quiet(90.0)
    orc = w.st.oracle
    ids = [c['id'] for c in w.main]
    why = {k: orc.valid[ids.index(st[k])][1] if st.get(k) in ids else None for k in ('r1', 'r2')}
    reps = sum(1 for i, c in enumerate(w.main) if i and c['tr'].get('repair') and orc.valid[i][0])
    r.extra.update(reasons=why, valid_repairs=reps, invalid=len(orc.bad), repaired_before_second=st.get('repaired_by_then'),
                   main_grew_in_quiet=len(w.main) - n60)
    r.check('both_called_bogus_repair', 'soft', why['r1'] == 'bogus repair' and why['r2'] == 'bogus repair', 'true', None, str(why))
    r.check('repairs_not_more_than_invalid_commits', 'soft', reps, '<=', len(orc.bad))
    r.check('no_repair_loop', 'soft', len(w.main) - n60, '==', 0)


def e_g1(r):
    w = r.build(edge=True)
    th = TH()['E-G1']
    w.st.link_drop = lambda src, dst, base: base if 'REMOTE' in (src, dst) else 1.0
    r.keep_net = True
    r.rec.ev('harness', None, msg='peer network 100% down for the whole run; git reachable')
    r.go(240.0)
    el = w.stats['elections']
    r.heal()
    r.quiet(150.0)
    win = window(r, 0.0, 240.0)
    r.extra.update(p50=win['p50'], p95=win['p95'], landed=win['landed'], elections=el,
                   fetch_per_s=round(w.st.git.get('FETCH', 0) / w.t, 2))
    r.check('p50_s', 'soft', win['p50'], '<=', th['p50_s'])
    r.check('p95_s', 'soft', win['p95'], '<=', th['p95_s'])
    r.check('elections', 'soft', el, '==', th['elections'])


def e_g2(r):
    w = r.build(edge=True)
    rs = random.Random(r.seed * 31 + 5)
    cnt = {'stale': 0, 'lost': 0}
    def mangle(w_):
        if rs.random() < 0.2 and len(w_.main) > 2:
            full = w_.main
            w_.main = full[:-rs.randint(1, min(5, len(full) - 1))]
            cnt['stale'] += 1
            return full
        return None
    def filt(src, msg):
        if msg.get('k') in ('SUBMIT', 'TOMB') and rs.random() < 0.2:
            cnt['lost'] += 1
            return True
        return False
    def on():
        w.st.fetch_mangle, w.st.remote_filter = mangle, filt
    r.at(20.0, on, 'git: 20% stale reads of main, 20% of pool and tombstone writes lost')
    r.go(240.0)
    r.heal()
    r.quiet(150.0)
    win = window(r, 20.0, 240.0)
    r.extra.update(cnt, p50=win['p50'], p95=win['p95'], landed=win['landed'], elections=w.stats['elections'], cas_fail=w.stats['cas_fail'])
    r.check('p95_s', 'soft', win['p95'], '<=', TH()['E-G2']['p95_s'])


# ================================================================ E-K1: existing suites with the pre-receive hook
TAMPER_NAMES = ('frame_honest_sequencers', 'tamper_delete_forces_abandon', 'tamper_delete_breaks_build', 'poison_commit',
                'byz_seq_reorder', 'byz_seq_replay', 'malicious_sequencer_forgery_replay', 'everything_at_once', 'mutual_distrust_storm')


def e_k1(r, kind, name=None):
    import hashlib, os
    import chaos as chaos_mod
    sim.Machine = L.Machine                      # the stock machine class: these suites run exactly as shipped
    orig = sim.World.__init__
    made = []
    def init(self, seed, n=5, lease=3.0, log=False, prereceive=False):
        orig(self, seed, n, lease, log, True)
        made.append(self)
    sim.World.__init__ = init
    try:
        if kind == 'chaos':
            w, bad = chaos_mod.run_fuzz(r.seed)
            probs = bad
        elif kind == 'scn':
            import scenarios
            res = scenarios.run(name, scenarios.S[name], r.seed)
            probs = res['problems']
        elif kind == 'rt':
            import redteam
            res = redteam.run(name, redteam.A[name], r.seed)
            probs = res['problems']
        else:
            import redteam, redteam_models
            res = redteam.run(name, redteam_models.B[name], r.seed)
            probs = res['problems']
    finally:
        sim.World.__init__ = orig
        sim.Machine = L.StressMachine
    w = made[-1]
    a = Audit(w)
    a.feed(w.main)
    invalid = [c['id'] for i, c in enumerate(w.main) if not a.valid[i][0]]
    lines = [json.dumps({'n': i + 1, 'k': 'log', 'msg': l}) + '\n' for i, l in enumerate(w.logs)]
    with open(os.path.join(r.dir, 'events.jsonl'), 'w') as f:
        f.writelines(lines)
    r.head_override = w.main[-1]['id']
    r.ev_sha_override = hashlib.sha256(''.join(lines).encode()).hexdigest()
    r.extra.update(kind=kind, name=name, problems=[p[:200] for p in probs], refused_by_hook=w.stats['refused_by_hook'],
                   invalid_on_main=len(invalid), landed=len(w.main) - 1, elections=w.stats['elections'],
                   stats={k: (round(v, 2) if isinstance(v, float) else v) for k, v in w.stats.items()})
    r.check('suite_invariants', 'hard', [p[:200] for p in probs], 'empty', None, 'the suite\'s own checks, unchanged')
    r.check('invalid_commits_on_main', 'hard', len(invalid), '==', TH()['E-K1']['invalid_commits_on_main'])
    if name in TAMPER_NAMES:
        r.check('refused_by_hook', 'soft', w.stats['refused_by_hook'], '>=', TH()['E-K1']['refused_by_hook_in_tamper_attacks_min'])
    else:
        r.check('refused_by_hook', 'char', w.stats['refused_by_hook'], '==', None)


# ================================================================ registry
def register_all(reg):
    E = 'edge'
    # the three pilots first
    for v in ('foreign_landed', 'control_none', 'foreign_tombstoned', 'foreign_pending', 'never_existed', 'foreign_never', 'self', 'mutual'):
        reg(E, f'E-X3@{v}', e_x3, S8, variant=v)
    reg(E, 'E-X3@foreign_landed_prereceive', e_x3, S8, variant='foreign_landed', prereceive=True)
    reg(E, 'E-X3@control_none_prereceive', e_x3, S8, variant='control_none', prereceive=True)
    for v in X4_VARIANTS + X4_MSG:
        reg(E, f'E-X4@{v}', e_x4, S8 if not v.startswith('ctl') else range(1, 5), variant=v)
        if not v.startswith('ctl'):
            reg(E, f'E-X4@{v}_contained', e_x4, S8, variant=v, contained=True)
    reg(E, 'E-H3@control', e_h3, S8)
    for per in (1, 3, 3.9, 4.1, 6):
        for tg in ('all', 'one', 'hot4'):
            reg(E, f'E-H3@p{per}_{tg}', e_h3, S8, period=per, target=tg)
    for per in (1, 3, 6):
        reg(E, f'E-H3@p{per}_all_checkfail', e_h3, S8, period=per, target='all', mode='check')
    reg(E, 'E-H3@p3_all_hold0', e_h3, S8, period=3, target='all', hold=0.0)
    reg(E, 'E-H3@control_hold0', e_h3, S8, hold=0.0)
    # lease
    for i in range(20, 71):
        reg(E, f'E-L1@d{i / 10:.1f}', e_l1, S20, d=i / 10)
    for k in (1, 2, 3, 4):
        reg(E, f'E-L2@n5_k{k}', e_l2, S8, n=5, k=k)
    for k in (1, 2, 5, 9, 10, 15, 19):
        reg(E, f'E-L2@n20_k{k}', e_l2, S8, n=20, k=k)
    for k in (1, 2, 10, 25, 49):
        reg(E, f'E-L2@n50_k{k}', e_l2, S8, n=50, k=k)
    reg(E, 'E-L3', e_l3, S8)
    for lease in (0.5, 1.0, 3.0, 30.0, 300.0):
        for mode in ('kill', 'censor'):
            reg(E, f'E-L4@lease{lease:g}_{mode}', e_l4, S8, lease=lease, mode=mode)
    # round trips
    for lat in (0.5, 1.0, 1.5, 2.9, 3.1, 5.0):
        reg(E, f'E-R1@lat{lat}', e_r1, S8, lat=lat)
    for lat in (0.5, 1.0, 1.5):                 # same latency at a fifth of the load: separates timeouts from capacity
        reg(E, f'E-R1@lat{lat}_light', e_r1, S8, lat=lat, light=True)
    reg(E, 'E-R2', e_r2, S8)
    reg(E, 'E-R3@loss', e_r3, S8, mode='loss')
    reg(E, 'E-R3@spike', e_r3, S8, mode='spike')
    # batch
    for k in (7, 8, 9, 16, 17):
        reg(E, f'E-B1@k{k}', e_b1, S8, k=k)
    reg(E, 'E-B2', e_b2, S8)
    reg(E, 'E-B3', e_b3, S8)
    # reservation
    reg(E, 'E-H1@gap3.5', e_h, S8, react=3.3)
    reg(E, 'E-H1@gap4.5', e_h, S8, react=4.3)
    reg(E, 'E-H2', e_h, S8, react=0.0, resend=True)
    # suspicion
    for d in (40, 44, 46, 50):
        reg(E, f'E-S1@d{d}', e_s1, S8, d=float(d))
    for k in (1, 2, 3):
        for rd in ('A', 'B'):
            reg(E, f'E-S2@k{k}_reading{rd}', e_s2, S8, k=k, reading=rd)
    reg(E, 'E-S3', e_s3, S8)
    reg(E, 'E-S4', e_s4, S8)
    # clocks
    for sk in (0.2, 0.5, 0.9, 1.1, 2, 3.7, 3.8, 4, 10):
        reg(E, f'E-C1@x{sk}', e_c1, S8, skew=float(sk))
    for step in (60, -60, 3600, -3600):
        for mode in ('alive', 'dead'):
            reg(E, f'E-C2@{mode}_{step:+d}', e_c2, S8, step=float(step), mode=mode)
    reg(E, 'E-C2@race_-60', e_c2, S8, step=-60.0, mode='race')
    reg(E, 'E-C2@race_+60', e_c2, S8, step=60.0, mode='race')
    # odd changes
    reg(E, 'E-X1@empty', e_x1, S8, variant='empty')
    reg(E, 'E-X1@noop_modify', e_x1, S8, variant='noop')
    reg(E, 'E-X2@touch_all_200', e_x2, S8, kind='touch_all', size=200)
    reg(E, 'E-X2@touch_all_2000', e_x2, S3, kind='touch_all', size=2000)
    reg(E, 'E-X2@touch_all_10000', e_x2, range(1, 3), kind='touch_all', size=10000)
    reg(E, 'E-X2@body_1mb', e_x2, S3, kind='body_1mb')
    reg(E, 'E-X2@name_5000', e_x2, S3, kind='name_5000')
    reg(E, 'E-X5', e_x5, S8)
    reg(E, 'E-X6@same_intent', e_x6, S8, variant='same_intent')
    reg(E, 'E-X6@different_intent', e_x6, S8, variant='different_intent')
    reg(E, 'E-X6@same_intent_quiet', e_x6, S8, variant='same_intent_quiet')
    reg(E, 'E-X6@same_intent_overwritten', e_x6, S8, variant='same_intent_overwritten')
    reg(E, 'E-B3b', e_b3b, S8)
    # membership
    for n in (1, 2, 3, 4):
        for mode in ('calm', 'chaos'):
            reg(E, f'E-M1@n{n}_{mode}', e_m1, S8, n=n, mode=mode)
        if n > 1:
            reg(E, f'E-M1@n{n}_censor', e_m1, S8, n=n, mode='censor')
    reg(E, 'E-M1@n4_censor_collude', e_m1, S8, n=4, mode='censor_collude')
    reg(E, 'E-M2', e_m2, S8)
    for k in (1, 2, 3):
        for mode in ('kill', 'censor'):
            reg(E, f'E-M3@off{k}_{mode}', e_m3, S8, k=k, mode=mode)
    # restart, repair, git-only
    reg(E, 'E-D1@abort', e_d1, S8, abort=True)
    reg(E, 'E-D1@control', e_d1, S8, abort=False)
    for part in ('pending', 'order', 'tombs', 'sigs', 'pool'):
        reg(E, f'E-D2@{part}', e_d2, S8, part=part)
    reg(E, 'E-D2@pending_contained', e_d2, S8, part='pending', contained=True)
    reg(E, 'E-F1', e_f1, S8)
    reg(E, 'E-F2', e_f2, S8)
    reg(E, 'E-G1', e_g1, S8)
    reg(E, 'E-G2', e_g2, S8)
    # the long ones last
    for age in (880, 899, 901, 920):
        reg(E, f'E-P1@age{age}', e_p1, S8, age=float(age))
    reg(E, 'E-P2@clean', e_p2, S8, variant='clean')
    reg(E, 'E-P2@censor', e_p2, S8, variant='censor')
    reg(E, 'E-P3@tamper', e_p3, S8, tamper=True)
    reg(E, 'E-P3@control', e_p3, S8, tamper=False)
    reg(E, 'E-P4', e_p4, S8)
    # E-K1: existing suites with prereceive=True
    K = 'edge'
    reg(K, 'E-K1@chaos', e_k1, range(100), kind='chaos')
    import re, os, scenarios
    names = lambda fn: re.findall(r'^@attack\ndef (\w+)\(', open(os.path.join(L.HERE, fn)).read(), re.M)
    rt_seeds = range(1, 9)                       # redteam.SEEDS; redteam is not imported here because importing it patches Machine
    for nm in scenarios.S:
        reg(K, f'E-K1@scn_{nm}', e_k1, [7], kind='scn', name=nm)
    for nm in names('redteam.py'):
        reg(K, f'E-K1@rt_{nm}', e_k1, rt_seeds, kind='rt', name=nm)
    for nm in names('redteam_models.py'):
        reg(K, f'E-K1@rtm_{nm}', e_k1, rt_seeds, kind='rtm', name=nm)
