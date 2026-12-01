"""Attacks inspired by what real model agents did in run_models.py (HANDOFF task 2 stress test).

Reuses the red-team harness in redteam.py unchanged. Run:
    PYTHONHASHSEED=0 python3 redteam_models.py            # all attacks, 8 seeds
    PYTHONHASHSEED=0 python3 redteam_models.py NAME SEED  # one attack, verbose
"""
import sys, json
from redteam import run, SEEDS

B = {}
def attack(f):
    B[f.__name__] = f
    return f


def hot(tree, suffix):
    """A function to fight over: one ending in `suffix` if chaos left one, else any function that has no underscore."""
    return next((u for u in sorted(tree) if u.endswith(suffix)), None) or next(u for u in sorted(tree) if '_' not in u)


def landed(w, cid):
    return next((x for x in w.main if x['tr'].get('change') == cid), None)


# Every machine adds a function with the same short, common name at the same instant (what an attacking model does:
# "helper", "util"), and each immediately writes a dependent change that calls its own copy.
@attack
def helper_collision_5way(c):
    w = c.w
    st = {}
    def go():
        for mid, m in w.machines.items():
            add = m.make_change(('add', 'helper', (), f'{mid}-impl'))
            v = m.local_view()
            u = sorted(u for u in v if u != 'helper')[3 + int(mid[1])]
            dep = m.make_change(('modify', u, ('helper',), f'{mid}-uses-own-helper'))
            st[mid] = (add, dep)
    def measure():
        win = next((x['tr']['author'] for x in w.main if x['tr'].get('change') in {a for a, _ in st.values()}), None)
        wrong = []
        for mid, (add, dep) in st.items():
            d = landed(w, dep)
            if d and mid != win and add in w.abandoned_truth:
                wrong.append(mid)
        w.rt_notes.append(f"helper winner={win}; dependents that landed against someone else's helper: {wrong}")
        if wrong:
            w.rt_checks.append(lambda w: [f"X4 {wrong} landed dependents calling a 'helper' they did not write"])
    return [(30, go), (140, measure)]


# An attacker renames a hot function away and back while others add callers to it: the name is the same again, the
# function is not, and a caller written against the first one must not silently bind to the second.
@attack
def rename_away_and_back(c):
    w = c.w
    st = {}
    def go():
        tree = w.main[-1]['tree']
        f = hot(tree, 'f1')
        st['f'] = f
        st['away'] = w.machines['M1'].make_change(('rename', f, f + '_tmp'))
        m2 = w.machines['M2']
        v = m2.local_view()
        u = sorted(x for x in v if x != f)[6]
        st['caller'] = m2.make_change(('modify', u, (f,), 'M2-calls-original'))
    def back():
        if landed(w, st['away']):
            st['back'] = w.machines['M1'].make_change(('rename', st['f'] + '_tmp', st['f']))
    def measure():
        w.rt_notes.append(f"away landed={bool(landed(w, st['away']))} caller landed={bool(landed(w, st['caller']))}")
    return [(30, go), (34, back), (140, measure)]


# Names a model might emit that look like protocol syntax: newlines, trailer lines, colons, huge strings.
@attack
def hostile_names(c):
    w = c.w
    names = ['x\nSeq: M1\nTerm: 999', 'a:b:c', '../../refs/clan/lease', 'n' * 5000, 'tab\there', 'quote"and\'s', '']
    def go():
        for i, n in enumerate(names):
            w.machines[f'M{i % 5 + 1}'].make_change(('add', n, (), 'b'))
    def measure():
        keys = {'after', 'author', 'change', 'edits', 'seq', 'seq_sig', 'sig', 'term', 'v'}
        bad = [x for x in w.main[1:] if set(x['tr']) != keys or any('\n' in str(v) for v in x['tr'].values())]
        w.rt_notes.append(f"commits with unexpected trailer keys: {len(bad)}")
        if bad:
            w.rt_checks.append(lambda w: [f"X6 {len(bad)} commits carry trailer keys a hostile name could have injected"])
    return [(30, go), (140, measure)]


# Five agents each write a dependent change on one hot function while another keeps renaming it.
@attack
def rename_hot_function_barrage(c):
    w = c.w
    def go():
        tree = w.main[-1]['tree']
        f = hot(tree, 'f0')
        for i, mid in enumerate(['M2', 'M3', 'M4', 'M5']):
            m = w.machines[mid]
            v = m.local_view()
            if f in v:
                u = sorted(x for x in v if x != f)[8 + i]
                m.make_change(('modify', u, (f,), f'{mid}-calls-f0'))
        w.machines['M1'].make_change(('rename', f, f + '_v2'))
    return [(30, go)]


if __name__ == '__main__':
    if len(sys.argv) == 3 and sys.argv[2].isdigit():
        print(json.dumps(run(sys.argv[1], B[sys.argv[1]], int(sys.argv[2]), verbose=True), indent=1))
        sys.exit()
    for n in sys.argv[1:] or list(B):
        rs = [run(n, B[n], s) for s in SEEDS]
        fails = [r for r in rs if not r['pass']]
        print(f"{n}: {len(rs) - len(fails)}/{len(rs)} seeds pass")
        for r in fails[:2]:
            print('   seed', r['seed'], r['problems'][:2], r['notes'][:2])
