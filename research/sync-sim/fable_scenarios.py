"""fable_scenarios: targeted break attempts and before/after tests for the proposed fixes (FABLE-REVIEW.md).

    PYTHONHASHSEED=0 python3 fable_scenarios.py            # everything
    PYTHONHASHSEED=0 python3 fable_scenarios.py T1 T2      # selected tests

Every test prints one paragraph: what it tests, the metric and why, how. sim.py is not edited; the proposed fixes are
applied to Machine INSTANCES by fix_gap() / fix_suspicion() so the same scenario can be run before and after.
"""
import sys, random, collections, statistics
import fable_lib as fl
from fable_lib import new_world, strict_check, FChaos, signed_version
from sim import H, apply_patch, check, Audit
from chaos import invariants


# ---------------------------------------------------------------- proposed fixes, as instance patches
def fix_gap(w):
    """F1 fix (option B): a version is ready only when its `after` has LANDED. A tombstone of the predecessor no longer
    makes it ready; the author's rebuild re-links it (v+1, after = previous surviving change), as rebuild() already does."""
    for m in w.machines.values():
        orig = m.ready_versions

        def ready(m=m, orig=orig):
            return [v for v in orig() if v['after'] is None or v['after'] in m.audit.landed]
        m.ready_versions = ready


def fix_suspicion(w):
    """F2 fix: a suspicion note is re-posted while its condition holds (the 'posted' memo is dropped), like versions and
    tombstones are re-sent. The ref is add-only and keyed by (term, member), so repeats are idempotent."""
    for m in w.machines.values():
        orig = m.post_suspicion

        def post(term, why, m=m, orig=orig):
            m.suspect.discard((term, 'posted'))
            return orig(term, why)
        m.post_suspicion = post


def inversions(w):
    """Strict S5: pairs (earlier-created A, later-created B) of one author where B landed validly before A."""
    a = Audit(w)
    a.feed(w.main)
    landed = {}
    for i, c in enumerate(w.main):
        ch = c['tr'].get('change')
        if ch and a.valid[i][0]:
            landed.setdefault(ch, i)
    per = collections.defaultdict(list)
    for cid, rec in w.f_created.items():
        if cid in landed and rec['epoch'] == w.f_epoch[rec['author']]:
            per[rec['author']].append((rec['n'], landed[cid], cid))
    out = []
    for au, rows in per.items():
        rows.sort()
        for i in range(1, len(rows)):
            if rows[i][1] < rows[i - 1][1]:
                tr = w.main[rows[i][1]]['tr']
                out.append(dict(author=au, earlier=rows[i - 1][2], later=rows[i][2], via_tomb='after_tomb' in tr,
                                seq=tr['seq'], valid=True))
    return out


def para(title, text):
    print(f"\n=== {title}\n{text}")


# ---------------------------------------------------------------- T1 tombstone gap (S5)
def t1_world(seed, lose_v2, fix, byz=False):
    """Smallest reproducer: 3 authors, 5 changes, 0 or 1 lost message burst.
    t=3.9-4.95  M2 misses one HEAD hint and one poll (brief disconnect), so it does not see the rename below
    t=4.00  M3 submits: rename u -> u_r                      (lands at about 4.4)
    t=5.00  M1 (sequencer) submits: modify g
    t=5.00  M2 submits a chain  A = modify g,  X = modify u,  B = modify f      (X.after = A, B.after = X)
    M1's change lands, A conflicts and is rejected. M2 rebuilds: A v2, X abandoned (target gone, tombstone), B v2 (after = A).
    lose_v2: M2's v2 SUBMIT messages are lost until t = 7 s (ordinary message loss); the tombstone gets through.
    """
    w = new_world(seed)
    w.drop = w.dup = 0.0
    w.generating = False
    if fix:
        fix_gap(w)
    tree = w.main[0]['tree']
    units = sorted(tree)
    u = next(x for x in units if not any(x in v[0] for v in tree.values()))   # nobody calls u: the rename touches only u
    g, f = [x for x in units if x != u][:2]
    m1, m2, m3 = w.machines['M1'], w.machines['M2'], w.machines['M3']
    ids = {}
    w.at(3.9, lambda: w.isolated.add('M2'))
    w.at(4.0, lambda: m3.make_change(('rename', u, u + '_r')))
    w.at(4.95, lambda: w.isolated.discard('M2'))

    def go():
        m1.make_change(('modify', g, (), 'seq-body'))
        ids['A'] = m2.make_change(('modify', g, (), 'A'))
        ids['X'] = m2.make_change(('modify', u, (), 'X'))
        ids['B'] = m2.make_change(('modify', f, (), 'B'))
    w.at(5.0, go)
    if lose_v2:
        orig = w.send

        def send(src, dst, msg):
            if src == 'M2' and msg.get('k') == 'SUBMIT' and msg['ver']['v'] >= 2 and w.t < 7.0:
                w.stats['msgs'] += 1
                return
            return orig(src, dst, msg)
        w.send = send
    if byz:
        # M5 is a member with push rights but NOT the lease holder. The moment it holds X's tombstone it pushes B v1
        # itself, signed as "sequencer M5", with the tombstone attached. Nothing is lost on the network.
        w.f_byz.add('M5')
        m5 = w.machines['M5']
        orig_rx = m5.receive

        def rx(src, msg):
            orig_rx(src, msg)
            x, b = ids.get('X'), ids.get('B')
            if msg.get('k') == 'ABANDON' and x in m5.tombs and (b, 1) in m5.pool and not w.f_notes:
                ver = m5.pool[(b, 1)]
                head = w.main[-1]
                nt = apply_patch(head['tree'], ver['edits'])
                if nt is None:
                    return
                tr = {'change': b, 'v': 1, 'author': 'M2', 'edits': ver['edits'], 'after': ver['after'], 'sig': ver['sig'],
                      'term': w.lease_ref['term'], 'after_tomb': m5.tombs[x], 'seq': 'M5'}
                tr['seq_sig'] = w.sign('M5', H(head['id'], nt, {k: v for k, v in tr.items() if k != 'seq_sig'}))
                c = {'id': H(head['id'], nt, tr), 'parent': head['id'], 'tree': nt, 'tr': tr}
                w.remote_handle('M5', {'k': 'PUSH', 'expect': head['id'], 'commits': [c], 'rpc': 'byz'})
                w.f_notes.append(c['id'])
        m5.receive = rx
    w.run(60.0)
    return w, ids


def T1():
    para("T1 tombstone gap: a later change overtakes an earlier pending one of the same author (S5)",
         "Tests spec 4.1.8 clause 4 / 4.2.2 ('after landed earlier or has a valid tombstone') against S5 ('an author's "
         "changes land in the author's order'). Metric: strict author order on main (creation order vs position of the "
         "valid landing), because chaos.invariants only compares a commit with its own `after` trailer and excuses a "
         "tombstoned predecessor, so it cannot see this. How: a 5-change script (t1_world), run (a) with M2's two v2 "
         "resubmits lost once, (b) with no fault at all over 300 seeds to measure the natural race, (c) with a "
         "non-sequencer member pushing the overtaking commit itself; then (a)-(c) again with the proposed fix.")
    for fix in (False, True):
        tag = 'with fix F1' if fix else 'as specified'
        n = 40
        a = [inversions(t1_world(s, True, fix)[0]) for s in range(n)]
        print(f"  (a) one lost resend, {tag}: S5 inversion in {sum(bool(x) for x in a)}/{n} seeds")
        n = 300
        hit, unl, stock = 0, 0, 0
        for s in range(n):
            w, ids = t1_world(s, False, fix)
            hit += bool(inversions(w))
            stock += bool([b for b in invariants(w) if b.startswith('S')])
            unl += sum(1 for k in ('A', 'B') if ids[k] not in {c['tr'].get('change') for c in w.main})
        print(f"  (b) no fault at all, {tag}: S5 inversion in {hit}/{n} seeds; stock checker reported a safety problem in {stock}; A or B not landed: {unl}")
    alarms = inv = 0
    n = 40
    for s in range(n):
        w, ids = t1_world(s, False, False, byz=True)
        i = inversions(w)
        inv += bool(i)
        alarms += sum(len(v) for k, v in w.alarms.items())
        if s == 0:
            a = Audit(w); a.feed(w.main)
            byzc = [(k, a.valid[k]) for k, c in enumerate(w.main) if c['id'] in w.f_notes]
            print(f"      seed 0: the member's commit and its audit verdict: {byzc}; inversions: {i}")
    print(f"  (c) non-sequencer member pushes B v1 with X's tombstone: S5 inversion in {inv}/{n} seeds, alarms raised: {alarms}, "
          f"stock invariants complain: {sum(bool(invariants(t1_world(s, False, False, byz=True)[0])) for s in range(5))}/5")
    print("      (the client-side fix cannot stop (c): the audit rule itself must change, see FABLE-REVIEW F1)")


# ---------------------------------------------------------------- T2 suspicion notes are sent once
def t2_run(seed, loss, fix):
    w = new_world(seed)
    if fix:
        fix_suspicion(w)
    m1 = w.machines['M1']
    w.f_byz.add('M1')

    def censor():
        m1.seq_next = lambda: None                 # keeps the lease and the heartbeat, sequences nothing
    w.at(20.0, censor)
    w.at(20.0, lambda: setattr(w, 'drop', loss))
    w.at(150.0, lambda: setattr(w, 'drop', 0.01))
    w.run(400.0)
    deposed = w.lease_ref['leader'] != 'M1'
    t_dep = next((x['at'] for x in w.lease_log if x['leader'] != 'M1'), None)
    notes = len(w.suspicions.get(1, {}))
    return deposed, t_dep, notes, len(w.main) - 1


def T2():
    para("T2 a censoring sequencer survives because suspicion notes are posted once and never re-sent",
         "Tests spec 4.3 (depose a live but useless sequencer by majority suspicion) under message loss. Metric: is the "
         "censor deposed by t = 400 s, and how many of the 4 possible notes for its term are in refs/clan/suspect; "
         "these decide liveness for every honest author. How: M1 keeps renewing and heartbeating but stops sequencing "
         "at t = 20 s; loss is 1 %, 10 %, 30 % from 20 s to 150 s and back to 1 % afterwards, so the stall is measured "
         "250 s after the network is healthy again. 20 seeds per cell, before and after fix F2.")
    for loss in (0.01, 0.10, 0.30):
        for fix in (False, True):
            import multiprocessing as mp
            with mp.Pool(6) as pool:
                rs = pool.starmap(t2_run, [(s, loss, fix) for s in range(20)])
            dep = [r for r in rs if r[0]]
            td = [r[1] for r in dep]
            print(f"  loss {loss:4.0%} {'fix F2' if fix else 'as is ':6}: deposed {len(dep)}/20"
                  f"; median time of deposition {statistics.median(td) if td else float('nan'):.0f}s"
                  f"; never deposed {20 - len(dep)} (notes in git in those runs: {sorted(r[2] for r in rs if not r[0])})", flush=True)


# ---------------------------------------------------------------- T3 lease renewals can be replayed
def t3_run(seed, replay, only_one_author):
    w = new_world(seed)
    c = FChaos(w, random.Random(seed))
    w.f_byz.add('M5')
    if only_one_author:
        for mid in ('M1', 'M3', 'M4', 'M5'):
            w.machines[mid].make_change = lambda *a, **k: None
    w.run(30.0)
    c.kill('M1')
    last = [m for t, src, m in w.f_lease_msgs if m.get('leader') == 'M1' and m.get('term') == 1][-1]

    def tick():
        if w.lease_ref['leader'] == 'M1' and w.t < 400:
            msg = dict(last)
            msg['rpc'] = 'replay'
            w.send('M5', 'REMOTE', msg)            # the captured message, byte for byte, from a different pusher
            w.at(0.4, tick)
    if replay:
        w.at(0.0, tick)
    w.run(400.0)
    t_new = next((x['at'] for x in w.lease_log if x['leader'] != 'M1'), None)
    return (t_new - 30.0) if t_new else None


def T3():
    para("T3 a member keeps a dead sequencer's lease alive by replaying its last signed renewal",
         "Tests spec 3 / 4.3 (lease CAS; 'take over when the lease's server-reported age exceeds ...'). Metric: seconds "
         "from the sequencer's death to the next sequencer, because that is the stall every author sees. How: M1 is "
         "killed at t = 30 s; member M5 re-sends M1's last LEASE renewal (signature over (leader, term), no freshness) "
         "every 0.4 s. Control without replay. Second variant: only one author has work, so no majority of suspicions "
         "can form (plan case E-S2). 20 seeds per cell.")
    for one in (False, True):
        for replay in (False, True):
            rs = [t3_run(s, replay, one) for s in range(20)]
            ok = [r for r in rs if r is not None]
            print(f"  {'one author has work' if one else 'all authors have work':22} replay={replay!s:5}: new sequencer in "
                  f"{len(ok)}/20 runs, median delay {statistics.median(ok) if ok else float('nan'):.1f}s, max {max(ok) if ok else float('nan'):.1f}s"
                  f"; no new sequencer within 370 s: {20 - len(ok)}")


# ---------------------------------------------------------------- T5 returning agent
def t5_run(seed, away, collide):
    w = new_world(seed)
    w.generating = False
    c = FChaos(w, random.Random(seed))
    tree = w.main[0]['tree']
    u = next(x for x in sorted(tree) if not any(x in v[0] for v in tree.values()))    # nobody calls u: a rename touches only u
    m4 = w.machines['M4']
    ids = {}
    w.at(9.0, c.isolate, 'M4')
    w.at(9.5, lambda: ids.__setitem__('P', m4.make_change(('modify', u, (), 'P-by-M4'))))
    if collide:
        w.at(20.0, lambda: w.machines['M2'].make_change(('rename', u, u + '_old')))
        w.at(30.0, lambda: w.machines['M3'].make_change(('add', u, (), 'a-different-function')))
    w.at(9.0 + away, c.heal_net)
    w.run(9.0 + away + 120.0)
    head = w.main[-1]['tree']
    p = ids['P']
    landed = p in {x['tr'].get('change') for x in w.main}
    return dict(landed=landed, parked=p in w.parked, tomb=p in w.tombs, age=round(w.f_landtime[p] - 9.5) if landed else None,
                rebound=landed and collide and head.get(u, (None, None))[1] == 'P-by-M4' and head.get(u + '_old', (None, None))[1] != 'P-by-M4',
                strict=strict_check(w)[0], stock=invariants(w))


def T5():
    para("T5 returning agent: stale change after a long absence, with and without a rename plus a re-used name",
         "Tests spec 4.5 (a change older than 15 minutes is parked and its owner asked) and limit 7.6 (name collisions). "
         "Metrics: the fate of the returning agent's one change (landed / parked / tombstoned), its age at landing, and "
         "whether it ended up applied to a different function than the one its author edited; these are what the owner "
         "of the stale work would care about. How: M4 is cut off at t = 9 s with one unsent change 'modify u'; in the "
         "collision variant M2 renames u away and M3 adds a new, unrelated function called u; M4 returns after 600 s, "
         "880 s, 920 s or 1,000 s. 10 seeds per cell, no other workload.")
    for collide in (False, True):
        for away in (600, 880, 920, 1000):
            rs = [t5_run(s, away, collide) for s in range(10)]
            print(f"  {'rename + name re-used' if collide else 'nothing else changed  '} away {away:4}s: landed {sum(r['landed'] for r in rs)}/10"
                  f" (age at landing {sorted({r['age'] for r in rs if r['landed']})}), parked {sum(r['parked'] for r in rs)}, "
                  f"landed on the OTHER function {sum(bool(r['rebound']) for r in rs)}, "
                  f"strict: {collections.Counter(x.split()[0] for r in rs for x in r['strict'])}, stock failures {sum(bool(r['stock']) for r in rs)}")


# ---------------------------------------------------------------- T8 very large batches
def T8():
    para("T8 very large batches",
         "Tests spec 4.2.5 (up to 8 per batch) and S5 under a backlog far above the batch size. Metrics: invariants, "
         "strict checks, and the time to drain, because an author's chain is the worst case for one-per-batch ordering. "
         "How: at t = 5 s one author submits a chain of 500 changes and another submits one change touching all 20 "
         "functions; the other three keep the default workload; chaos off; 5 seeds; 300 s then 150 s quiet.")
    for seed in range(5):
        w = new_world(seed)
        m2, m3 = w.machines['M2'], w.machines['M3']
        made = []

        def burst():
            for _ in range(500):
                cid = m2.make_change()
                if cid:
                    made.append(cid)
            v = m3.local_view()
            m3.make_change(('multi', [('modify', x, (), 'wide') for x in sorted(v)]))
        w.at(5.0, burst)
        w.run(300.0)
        w.generating = False
        w.run(450.0)
        lt = [w.f_landtime[c] for c in made if c in w.f_landtime]
        sb, info = strict_check(w)
        print(f"  seed {seed}: chain made {len(made)}, landed {len(lt)}, abandoned {sum(c in w.tombs for c in made)}, last landing at "
              f"t={max(lt) if lt else float('nan'):.0f}s; stock {invariants(w) or 'ok'}; strict {[x[:60] for x in sb] or 'ok'}")


# ---------------------------------------------------------------- T9 clock rate error, modelled on the local part only
def t9_run(seed, f, faithful):
    w = new_world(seed)
    c = FChaos(w, random.Random(seed))
    m2 = w.machines['M2']
    if faithful:
        def lease_age(m=m2):
            r = m.ref
            return r['age'] + (w.t - r['seen_at']) * f if r else 1e9      # only locally measured time runs fast
        m2.lease_age = lease_age
    else:
        m2.skew = f                                                        # the simulator's knob: scales the server age too
    w.at(30.0, c.kill, 'M1')
    w.at(60.0, c.restart, 'M1')
    w.run(200.0)
    return any('M2' in m.distrusted for m in w.machines.values()), w.stats['elections']


def T9():
    para("T9 clock rate error near the lease threshold",
         "Tests spec 4.3 legitimacy ('a takeover is legitimate only if the previous lease had expired') against an "
         "honest machine whose clock runs fast. Metric: number of seeds in which honest M2 ends up distrusted, because "
         "nothing in the spec ever clears distrust. How: the sequencer is killed at t = 30 s so that next-in-line M2 "
         "takes over; M2's clock runs at f x real time. 'simulator knob' multiplies the whole lease age including the "
         "server-reported part (what chaos.skew does, an artefact per STRESS-PLAN E-C1); 'faithful' multiplies only the "
         "time M2 measured itself since its last fetch. 30 seeds per cell.")
    for f in (1.01, 1.05, 1.2, 1.5, 3.0):
        row = []
        for faithful in (False, True):
            rs = [t9_run(s, f, faithful) for s in range(30)]
            row.append(f"{'faithful' if faithful else 'simulator knob'}: M2 distrusted in {sum(r[0] for r in rs)}/30")
        print(f"  clock x{f}: " + '; '.join(row))


# ---------------------------------------------------------------- T10 poison commits beyond malformed trailers
def t10_run(seed, shape):
    import traceback
    w = new_world(seed)
    w.f_byz.add('M5')

    def push():
        head = w.main[-1]
        tree = {'none': None, 'list': [1, 2], 'str_values': {k: 'x' for k in head['tree']}, 'ok': dict(head['tree'])}[shape if shape in ('none', 'list', 'str_values') else 'ok']
        tr = {'change': 'M5:poison', 'v': 1, 'author': 'M5', 'edits': [], 'after': None, 'sig': 'x', 'term': 1, 'seq': 'M5'}
        if shape == 'repair_garbage':
            tr = {'repair': 'root', 'fix': 7, 'term': 1, 'seq': 'M5'}
        if shape == 'edits_int':
            tr['edits'] = 7
        tr['seq_sig'] = w.sign('M5', H(head['id'], tree, {k: v for k, v in tr.items() if k != 'seq_sig'}))
        c = {'id': H(head['id'], tree, tr), 'parent': head['id'], 'tree': tree, 'tr': tr}
        w.tampered.add(c['id'])
        w.remote_handle('M5', {'k': 'PUSH', 'expect': head['id'], 'commits': [c], 'rpc': 'byz'})
    w.at(20.0, push)
    try:
        w.run(120.0)
        w.generating = False
        w.run(270.0)
        bad = invariants(w)
        return 'no crash; ' + ('invariants ok' if not bad else 'invariants: ' + '; '.join(b[:70] for b in bad[:2]))
    except Exception as e:
        fr = traceback.extract_tb(e.__traceback__)
        mine = [f for f in fr if f.filename.endswith('sim.py')]
        return f"CRASH {type(e).__name__} in sim.py {mine[-1].name}() line {mine[-1].lineno}" if mine else f"CRASH {type(e).__name__} (harness)"


def T10():
    para("T10 poison commits whose tree or repair fields are malformed",
         "Tests spec 4.1.8 ('a malformed commit is invalid, never a crash') beyond the trailer parsing that the existing "
         "poison_commit attack covers. Metric: uncaught exception or not, and where, because one poison commit on main is "
         "read by every machine for ever. How: member M5 pushes one commit, correctly signed as its own, whose tree is "
         "None, a list, or a dict of strings, or whose trailers carry edits = 7 or a repair with fix = 7. 3 seeds each. "
         "A real git commit always has a well-formed tree, so the tree shapes show a reference-implementation "
         "weakness only; the trailer shapes can occur in real git.")
    for shape in ('none', 'list', 'str_values', 'edits_int', 'repair_garbage'):
        print(f"  {shape:15}: " + ' | '.join(t10_run(s, shape) for s in range(3)))


TESTS = dict(T1=T1, T2=T2, T3=T3, T5=T5, T8=T8, T9=T9, T10=T10)

if __name__ == '__main__':
    for name in (sys.argv[1:] or list(TESTS)):
        TESTS[name]()
