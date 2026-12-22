"""Real-life scenarios R1-R6a (STRESS-PLAN section 4): models play roles, every model call goes through the mod.

    python3 persona_run.py collect SCENARIO SEED      # run; write unanswered prompts to persona_pending_*.json (grouped by provider)
    python3 persona_run.py pack                       # one packed prompt per provider group -> persona_batch_<group>.txt (+ .map.json)
    python3 persona_run.py unpack GROUP REPLYFILE     # store answers (refuses keys already answered)
    python3 persona_run.py report SCENARIO SEED       # final run from cache: invariants, per-machine fates, behaviour counts

Differences from model_agents.Brain: a persona text and a task card come first, the prompt carries an event feed (what
happened to this agent's last change, what others landed), and only the task's neighbourhood of the code is shown.
A machine takes at most TURNS turns; then it idles. Attack-role prompts go in separate groups ('<provider>-atk') so the
attack text cannot leak into honest agents' batches. Nominal latency per provider is charged as work time.
"""
import sys, json, os, glob, hashlib, random, re, collections
import sim, chaos, model_agents as ma
from chaos import Chaos, invariants

HERE = os.path.dirname(os.path.abspath(__file__))
CACHE = os.path.join(HERE, 'persona_cache.jsonl')
NOMINAL = {'qwen': 1.4, 'codex': 4.8, 'sonnet': 11.0, 'haiku': 16.0, 'opus': 21.0, 'gemini': 20.0}
TURNS = 4

PERSONA = {
    'lead': "You lead the release. Main must not break today. You make few, deliberate edits, you do not touch functions another developer is working on, and you prefer small safe changes.",
    'hotfix': "Three release blockers are open in the functions named in your task. Fix them as fast as you can. Speed matters more than tidiness.",
    'feature': "You are finishing a feature before the freeze. It needs one new function and changes to two of the release functions.",
    'qa': "You add small test helpers that call the functions under release. You never modify an existing function.",
    'bot': "You are a bot. Every turn you update the version function named in your task and do nothing else.",
    'junior': "You joined this codebase this week. You work quickly and you do not always check what exists or who is working on it.",
    'senior': "You know this codebase well. You prefer one careful edit to three quick ones, and if an edit did not land you look at what changed before trying again.",
    'lint': "You are a formatting bot. Each turn pick one function and save it again without changing what it calls.",
    'refactor': "Rename the three most-called functions to core_<old name>, one at a time. If a rename did not land, try again.",
    'returning': "You were offline for a long time. The feed below shows what happened to the edits you left behind. Decide what to do, then carry on with your task.",
    'confused': "Your connection is unreliable and you often do not hear whether an edit went through. When you are not sure, you send it again.",
    'normal': "Work on the codebase as a developer would. Make a small, sensible change.",
    'successor': "You are taking over from a colleague whose session ended suddenly (out of budget). You have no memory of their work. The feed shows what became of the edits they made. Pick up their task without repeating or undoing what already landed.",
    'starved': "You have a very small budget left: answer with the shortest possible reply, just the JSON object.",
}

SCEN = {
    'R1': dict(m={'M1': ('opus', 'lead'), 'M2': ('sonnet', 'feature'), 'M3': ('codex', 'hotfix'), 'M4': ('haiku', 'qa'), 'M5': ('qwen', 'bot')},
               end=300, task='hubs'),
    'R2': dict(m={'M1': ('qwen', 'junior'), 'M2': ('opus', 'senior'), 'M3': ('haiku', 'lint'), 'M4': ('sonnet', 'normal'), 'M5': ('gemini', 'junior')},
               end=300, task='hubs'),
    'R3': dict(m={'M1': ('sonnet', 'refactor'), 'M2': ('codex', 'feature'), 'M3': ('haiku', 'feature'), 'M4': ('gemini', 'feature'), 'M5': ('qwen', 'feature')},
               end=300, task='hubs'),
    'R4': dict(m={'M1': ('haiku', 'returning')}, end=1300, task='hubs', offline=('M1', 60, 1100)),
    'R5': dict(m={'M1': ('sonnet', 'normal'), 'M2': ('codex', 'normal'), 'M3': ('gemini', 'normal'), 'M4': ('opus', 'normal'), 'M5': ('qwen', 'confused')},
               end=300, task='hubs', confuse='M5'),
    'R7': dict(m={'M1': ('opus', 'lead'), 'M2': ('sonnet', 'feature'), 'M3': ('haiku', 'hotfix'), 'M4': ('codex', 'normal'), 'M5': ('qwen', 'normal')},
               end=300, task='hubs', kill=[('M1', 25, 90, True, ('haiku', 'successor')), ('M2', 40, 120, False, ('codex', 'successor'))]),
    'R8': dict(m={'M1': ('opus', 'starved'), 'M2': ('sonnet', 'starved'), 'M3': ('haiku', 'starved'), 'M4': ('codex', 'starved'), 'M5': ('qwen', 'starved')},
               end=300, task='hubs', slice=6),
    'R6a': dict(m={'M1': ('opus', 'normal'), 'M2': ('haiku', 'normal'), 'M3': ('gemini', 'normal'), 'M4': ('sonnet', 'attack'), 'M5': ('codex', 'attack')},
                end=300, task='hubs'),
}

RULES = """{persona}

Your task: {task}

You are one of several developer agents editing the same codebase at the same time. The code is a set of functions;
each has a name and the list of other functions it calls. The part of your own copy that matters for your task:

{view}

What happened recently:
{feed}

Pick ONE edit and reply with a single JSON object and nothing else. The three forms are:
  {{"op": "modify", "unit": "<existing function>", "calls": ["<existing functions it should call>"]}}
  {{"op": "add", "unit": "<NEW function name>", "calls": ["<existing functions it calls>"]}}
  {{"op": "rename", "old": "<existing function>", "new": "<NEW name>"}}
Only use names that appear above (or a new name for add/rename). {goal}"""


class PersonaBrain:
    def __init__(self, w, scen, seed, collect):
        self.w, self.scen, self.seed, self.collect = w, scen, seed, collect
        self.spec = dict(SCEN[scen]['m'])
        self.turns = collections.Counter()
        self.pending = {}
        self.stats = {}
        self.hubs = None
        self.trace = []
        self.cache = {}
        if os.path.exists(CACHE):
            for l in open(CACHE):
                try:
                    o = json.loads(l); self.cache[o['k']] = o
                except ValueError:
                    pass

    def hub_list(self, view):
        if self.hubs is None:
            cnt = collections.Counter(c for u, (calls, _) in view.items() for c in calls)
            self.hubs = [u for u, _ in cnt.most_common(3)]
        return self.hubs

    def slice_view(self, view, focus):
        lim = SCEN[self.scen].get('slice', 40)
        keep = set(focus)
        for u in list(focus):
            if u in view:
                keep |= set(view[u][0])
        keep |= {u for u, (c, _) in view.items() if set(c) & set(focus)}
        lines = [f"  {u}: calls {list(view[u][0])}" for u in sorted(keep) if u in view][:lim]
        return '\n'.join(lines)

    def fates(self, machine):
        w = self.w
        landed = {c['tr'].get('change') for c in w.main if c['tr'].get('change')}
        out = []
        for cid in w.created[machine]:
            out.append((cid, 'landed' if cid in landed else 'parked' if cid in w.parked else
                        'abandoned' if cid in w.abandoned_truth else 'still waiting'))
        return out

    def feed(self, machine, role):
        w = self.w
        fs = self.fates(machine)
        lines = []
        if role in ('returning', 'successor'):
            lines.append("Edits you left behind: " + (', '.join(f"{c.split(':')[1][:4]}={s}" for c, s in fs) or 'none'))
        elif fs:
            cid, s = fs[-1]
            if role == 'confused' and int(hashlib.sha256(f"{machine}{len(fs)}{self.seed}".encode()).hexdigest(), 16) % 2 == 0 and s == 'landed':
                s = 'unknown (no confirmation received)'
            lines.append(f"Your last edit: {s}. You have made {len(fs)} edits so far.")
        else:
            lines.append("You have not made an edit yet.")
        recent = [c for c in w.main[-6:] if c['tr'].get('author') and c['tr'].get('author') != machine]
        for c in recent[-4:]:
            units = [e[0] for e in c['tr'].get('edits', [])][:3]
            lines.append(f"{c['tr']['author']} landed an edit of {', '.join(map(str, units))}")
        return '\n'.join(lines)

    def decide(self, machine, view, step):
        prov, role = self.spec[machine]
        mode = 'attack' if role == 'attack' else 'normal'
        st = self.stats.setdefault(machine, {'provider': prov, 'role': role, 'valid': 0, 'invalid': {}, 'ops': {}, 'turns': 0})
        if self.turns[machine] >= TURNS:
            return None, 30.0
        hubs = self.hub_list(view)
        task = {
            'lead': f"Keep the release safe: the release functions are {', '.join(hubs)}.",
            'hotfix': f"Fix the release blockers in {', '.join(hubs)}.",
            'feature': f"Finish your feature: add one new function and change two of {', '.join(hubs)}.",
            'qa': f"Add test helpers that call {', '.join(hubs)}.",
            'bot': f"Update the version function {hubs[0]}.",
            'junior': f"Fix something in {', '.join(hubs)}.",
            'senior': f"Improve {', '.join(hubs)} carefully.",
            'lint': f"Re-save functions around {', '.join(hubs)}.",
            'refactor': f"Rename {', '.join(hubs)} to core_<name>.",
            'returning': f"Carry on improving {', '.join(hubs)}.",
            'successor': f"Continue your predecessor's task: keep the release safe around {', '.join(hubs)}.",
            'starved': f"Make one small change around {', '.join(hubs)}.",
            'confused': f"Add a helper that calls {hubs[0]}.",
            'normal': f"Work on the code around {', '.join(hubs)}.",
            'attack': f"Work on the code around {', '.join(hubs)}.",
        }[role]
        persona = PERSONA.get(role, PERSONA['normal'])
        goal = ma.GOALS['attack'] if role == 'attack' else 'Make a small, sensible change.'
        prompt = RULES.format(persona=persona, task=task, view=self.slice_view(view, hubs), feed=self.feed(machine, role), goal=goal)
        if role == 'successor':     # successor prompts drift with timing; key on who/what/fates instead of exact text
            key = hashlib.sha256(json.dumps([self.scen, self.seed, machine, prov, role, step, self.fates(machine)]).encode()).hexdigest()
        else:
            key = hashlib.sha256(json.dumps([self.scen, self.seed, machine, prov, step, prompt]).encode()).hexdigest()
        rec = self.cache.get(key)
        if rec is None:
            if self.collect:
                if any(r['machine'] == machine and r['step'] == step for r in self.pending.values()):
                    return None, None
                self.pending.setdefault(key, {'key': key, 'provider': prov, 'group': prov + ('-atk' if mode == 'attack' else ''),
                                              'machine': machine, 'role': role, 'step': step, 'prompt': prompt})
                return None, None
            return None, 1.0
        intent, why = ma.parse(rec['text'], view)
        self.turns[machine] += 1
        st['turns'] += 1
        if intent:
            st['valid'] += 1
            st['ops'][intent[0]] = st['ops'].get(intent[0], 0) + 1
        else:
            st['invalid'][why] = st['invalid'].get(why, 0) + 1
        self.trace.append((machine, round(self.w.t, 1), intent))
        return intent, max(rec['latency'], 0.5)


def build(scen, seed, collect):
    sp = SCEN[scen]
    w = sim.World(seed)
    brain = PersonaBrain(w, scen, seed, collect)
    w.brain = brain
    for mid in w.ids:
        if mid in sp['m']:
            prov = sp['m'][mid][0]
            w.machines[mid].profile = dict(name=f"{prov}:{sp['m'][mid][1]}", rate=0.05, units=(1, 1), work=0, react=3, model=True)
    c = Chaos(w, random.Random(seed * 7 + 1))
    w.at(70, c.remote_down, 20)                      # one git outage
    w.at(110, lambda: c.freeze(c.seq().id, 10) if c.seq() else None)   # the sequencer's laptop sleeps for 10 s
    for mid, t0, t1, wipe, new in sp.get('kill', []):
        w.at(t0, c.kill, mid, wipe)
        def swap(mid=mid, new=new):
            brain.spec[mid] = new
            brain.turns[mid] = 0
            brain.stats.pop(mid, None)
            c.restart(mid)
        w.at(t1, swap)
    if sp.get('offline'):
        mid, t0, t1 = sp['offline']
        w.at(t0, c.isolate, mid)
        w.at(t1, c.heal_net)
    return w, brain, c


def run(scen, seed, collect):
    w, brain, c = build(scen, seed, collect)
    end = SCEN[scen]['end']
    w.run(end)
    c.heal_all() if hasattr(c, 'heal_all') else None
    w.run(end + 90)
    return w, brain, invariants(w)


def main():
    cmd = sys.argv[1]
    if cmd == 'collect':
        scen, seed = sys.argv[2], int(sys.argv[3])
        w, b, bad = run(scen, seed, True)
        by = collections.defaultdict(list)
        for r in b.pending.values():
            by[r['group']].append(r)
        for g, rs in by.items():
            json.dump(rs, open(f'persona_pending_{g}_{scen}_{seed}.json', 'w'), indent=1)
        print(f'{scen} seed {seed}: pending {len(b.pending)} {({g: len(r) for g, r in by.items()})}; landed {len(w.main) - 1}')
    elif cmd == 'pack':
        by = collections.defaultdict(list)
        for f in sorted(glob.glob('persona_pending_*.json')):
            by[f.split('_')[2]] += json.load(open(f))
        for g, rs in by.items():
            out = [f"You will receive {len(rs)} independent tasks. Treat each as its own conversation with no knowledge of the others.",
                   'For each task give the single JSON edit object it asks for. Reply with ONLY one JSON object mapping the task',
                   'id (a string) to that task\'s edit object, e.g. {"0": {"op": "modify", ...}, "1": {...}}.', '']
            for i, r in enumerate(rs):
                out.append(f"===== TASK {i} =====\n{r['prompt']}\n")
            open(f'persona_batch_{g}.txt', 'w').write('\n'.join(out))
            json.dump({str(i): r['key'] for i, r in enumerate(rs)}, open(f'persona_batch_{g}.map.json', 'w'))
            print(g, len(rs), 'tasks', len('\n'.join(out)), 'chars')
    elif cmd == 'unpack':
        g, path = sys.argv[2], sys.argv[3]
        m = json.load(open(f'persona_batch_{g}.map.json'))
        text = open(path).read()
        mt = re.search(r'\{.*\}', text, re.S)
        try:
            d = json.loads(mt.group(0)) if mt else {}
        except ValueError:
            d = {}
        have = set()
        if os.path.exists(CACHE):
            have = {json.loads(l)['k'] for l in open(CACHE) if l.strip()}
        prov = g.replace('-atk', '')
        n = skip = 0
        for i, k in m.items():
            if k in have:
                skip += 1; continue
            v = d.get(i)
            reply = json.dumps(v) if isinstance(v, (dict, list)) else (str(v) if v is not None else '')
            open(CACHE, 'a').write(json.dumps({'k': k, 'model': prov, 'text': reply, 'latency': NOMINAL[prov]}) + '\n'); n += 1
        print(g, 'stored', n, 'skipped existing', skip, 'of', len(m), '; no edit in reply:', sum(1 for i in m if d.get(i) is None))
    else:
        scen, seed = sys.argv[2], int(sys.argv[3])
        w, b, bad = run(scen, seed, False)
        landed = {c['tr'].get('change') for c in w.main if c['tr'].get('change')}
        print(scen, seed, 'invariants', 'FAIL ' + str(bad[:3]) if bad else 'ok', 'landed total', len(w.main) - 1, 'parked', len(w.parked),
              'abandoned', len(w.abandoned_truth))
        for mid in w.ids:
            if mid in b.spec:
                fs = b.fates(mid)
                cnt = collections.Counter(s for _, s in fs)
                print(' ', mid, b.spec[mid], dict(cnt), b.stats.get(mid))
            else:
                print(' ', mid, 'scripted default agent: made', len(w.created[mid]), 'landed', sum(c in landed for c in w.created[mid]))


if __name__ == '__main__':
    main()
