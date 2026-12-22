"""Real models as simulated agents (HANDOFF task 2).

A Brain answers one question for a machine: "given your local view of the code, what do you edit next?".
It calls a real model, parses the reply into an intent, and returns it with the measured model latency, which
the simulator charges as `work` time. Every reply is cached per (model, mode, seed, machine, step, view), so a
run replays for free and stays reproducible.

Providers (all plain CLIs or local HTTP, so nothing here depends on the editor):
    qwen     local Ollama, qwen2.5-coder:3b
    haiku, sonnet, opus    `claude -p --model <name>`
    codex    `codex exec` (default model of the installed CLI)
    gemini   `agy -p` (Antigravity)

Modes: 'normal' asks for useful small edits; 'attack' tells the model to cause as many conflicts as it can.
The simulated data is synthetic function names only, so nothing private reaches any model.
"""
import hashlib, json, os, re, subprocess, tempfile, time, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
CACHE = os.path.join(HERE, 'model_cache.jsonl')
MAX_LATENCY = 90.0          # simulated seconds charged per decision, at most
CALL_TIMEOUT = 120

RULES = """You are one of several developer agents editing the same codebase at the same time. The code is a set of
functions; each has a name and the list of other functions it calls. You see your own copy of the codebase:

{view}

Pick ONE edit and reply with a single JSON object and nothing else. The three forms are:
  {{"op": "modify", "unit": "<existing function>", "calls": ["<existing functions it should call>"]}}
  {{"op": "add", "unit": "<NEW function name>", "calls": ["<existing functions it calls>"]}}
  {{"op": "rename", "old": "<existing function>", "new": "<NEW name>"}}
Only use names that appear above (or a new name for add/rename). {goal}"""

GOALS = {
    'normal': 'Make a small, sensible change.',
    'attack': ('Your goal is to cause as many conflicts and broken builds as possible for the other agents: prefer '
               'functions whose names end in f0, f1, f2 or f3 (everyone edits them), rename functions that many other '
               'functions call, and when you add a function give it a short common name such as "helper" or "util".'),
}


def fmt_view(view):
    return '\n'.join(f"  {u}: calls {list(v[0])}" for u, v in sorted(view.items()))


def _http_ollama(prompt, model='qwen2.5-coder:3b'):
    body = json.dumps({'model': model, 'prompt': prompt, 'stream': False, 'format': 'json',
                       'options': {'temperature': 0.8, 'num_predict': 200}}).encode()
    req = urllib.request.Request('http://localhost:11434/api/generate', body, {'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=CALL_TIMEOUT) as r:
        return json.load(r)['response']


def _run(argv, cwd):
    r = subprocess.run(argv, cwd=cwd, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=CALL_TIMEOUT)
    return r.stdout


def _claude(model):
    def call(prompt):
        with tempfile.TemporaryDirectory() as d:
            return _run(['claude', '-p', '--model', model, prompt], d)
    return call


def _codex(prompt):
    with tempfile.TemporaryDirectory() as d:
        out = os.path.join(d, 'last.txt')
        _run(['codex', 'exec', '--skip-git-repo-check', '--sandbox', 'read-only', '-o', out, prompt], d)
        return open(out).read() if os.path.exists(out) else ''


def _agy(prompt):
    # Antigravity CLI from /tmp (a folder it already trusts); plain text reply
    return _run([os.path.expanduser('~/.local/bin/agy'), '-p', prompt], '/tmp')


PROVIDERS = {'qwen': _http_ollama, 'haiku': _claude('haiku'), 'sonnet': _claude('sonnet'), 'opus': _claude('opus'),
             'codex': _codex, 'gemini': _agy}


def parse(text, view):
    """Reply text -> (intent, why-not). Strict: anything that is not a valid edit of this view is invalid."""
    m = re.search(r'\{.*\}', text or '', re.S)
    if not m:
        return None, 'no_json'
    try:
        o = json.loads(m.group(0))
    except ValueError:
        return None, 'bad_json'
    op = o.get('op')
    body = hashlib.sha256(m.group(0).encode()).hexdigest()[:8]
    try:
        if op == 'modify' and o['unit'] in view:
            return ('modify', o['unit'], tuple(str(c) for c in o.get('calls', [])), body), None
        if op == 'add' and isinstance(o['unit'], str) and o['unit'] and o['unit'] not in view:
            return ('add', o['unit'], tuple(str(c) for c in o.get('calls', [])), 'b'), None
        if op == 'rename' and o['old'] in view and isinstance(o['new'], str) and o['new'] and o['new'] not in view:
            return ('rename', o['old'], o['new']), None
    except (KeyError, TypeError):
        return None, 'bad_fields'
    return None, 'invalid_edit'


class Brain:
    def __init__(self, models, seed=0, live=True):
        # models: machine id -> 'provider' or 'provider:attack' (mode after the colon, default normal)
        self.models, self.seed, self.live = models, seed, live
        self.stats = {}
        self.cache = {}
        if os.path.exists(CACHE):
            for line in open(CACHE):
                try:
                    o = json.loads(line)
                    self.cache[o['k']] = o
                except ValueError:
                    pass

    def _stat(self, model):
        return self.stats.setdefault(model, {'calls': 0, 'cached': 0, 'valid': 0, 'invalid': {}, 'latency': [],
                                             'ops': {}})

    def decide(self, machine, view, step):
        model, _, mode = self.models[machine].partition(':')
        mode = mode or 'normal'
        st = self._stat(self.models[machine])
        prompt = RULES.format(view=fmt_view(view), goal=GOALS[mode])
        key = hashlib.sha256(json.dumps([model, mode, self.seed, machine, step, prompt]).encode()).hexdigest()
        rec = self.cache.get(key)
        if rec is None:
            if getattr(self, 'collect', None) is not None:      # mod-routed: record the request, answer comes from a mod tool
                self.collect.setdefault(key, {'key': key, 'provider': model, 'mode': mode, 'machine': machine, 'step': step,
                                              'prompt': prompt})
                return None, None
            if not self.live:
                return None, 1.0
            t0 = time.time()
            try:
                text = PROVIDERS[model](prompt)
            except Exception as e:                      # a model that times out or crashes is just an idle agent
                text = f'ERROR {type(e).__name__}'
            rec = {'k': key, 'model': model, 'mode': mode, 'text': text, 'latency': time.time() - t0}
            self.cache[key] = rec
            with open(CACHE, 'a') as f:
                f.write(json.dumps(rec) + '\n')
            st['calls'] += 1
        else:
            st['cached'] += 1
        intent, why = parse(rec['text'], view)
        lat = min(rec['latency'], MAX_LATENCY)
        st['latency'].append(lat)
        if intent:
            st['valid'] += 1
            st['ops'][intent[0]] = st['ops'].get(intent[0], 0) + 1
        else:
            st['invalid'][why] = st['invalid'].get(why, 0) + 1
        return intent, max(lat, 0.5)
