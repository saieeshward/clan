"""Real models as agents, called directly through their CLIs / a local llama-server (no routing mod). HANDOFF task 2.

    PYTHONHASHSEED=0 python3 run_direct.py SEED [end=60] [quiet=90] [rate=0.3] [replay]

Calm run, one model per machine. Models that can answer at the same time are asked at the same time:
  1. run the simulation; a machine whose reply is not cached waits, everything else continues;
  2. fetch the earliest missing replies in parallel (only those asked within WINDOW simulated seconds of the first,
     since a later question may change once the first answer is in);
  3. repeat until nothing is missing. The last pass is a pure replay of the cache, and is the one reported.
Every reply is cached with its (seed, machine, step) in direct_cache.jsonl. A failed call (non-zero exit, timeout, HTTP
error) is not a reply: it is never cached and stops the run.
"""
import json, os, statistics, subprocess, sys, tempfile, time, urllib.request
from concurrent.futures import ThreadPoolExecutor
import model_agents as ma
from sim import World
from chaos import Chaos, invariants

ma.CACHE = os.path.join(ma.HERE, 'direct_cache.jsonl')      # separate: replies of earlier studies do not count here
LINEUP = {'M1': 'qwen3.5-4b', 'M2': 'haiku', 'M3': 'sonnet', 'M4': 'opus', 'M5': 'gemini-4-hydrogen-low'}
LLAMA_URL = os.environ.get('LLAMA_URL', 'http://127.0.0.1:8791')
WINDOW, WAIT, TIMEOUT = 4.0, 1e9, 120


def llama(prompt):
    body = json.dumps({'messages': [{'role': 'user', 'content': prompt}], 'temperature': 0.8, 'max_tokens': 300,
                       'chat_template_kwargs': {'enable_thinking': False}}).encode()
    req = urllib.request.Request(LLAMA_URL + '/v1/chat/completions', body, {'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=TIMEOUT) as r:
        return json.load(r)['choices'][0]['message']['content']


def claude(model):
    def call(prompt):
        with tempfile.TemporaryDirectory() as d:            # empty folder, no tools, no user customizations
            r = subprocess.run(['claude', '-p', '--model', model, '--tools', '', '--safe-mode',
                                '--no-session-persistence'], cwd=d, input=prompt, capture_output=True, text=True,
                               timeout=TIMEOUT)
        if r.returncode:
            raise RuntimeError(f'claude {model} exit {r.returncode}: {(r.stderr or r.stdout)[-300:]}')
        return r.stdout
    return call


def gemini(prompt, model='gemini-4-hydrogen-low'):
    with tempfile.TemporaryDirectory() as d:
        r = subprocess.run(['agy', '--model', model, '--sandbox', '--disable-slash-commands', '-p', prompt], cwd=d,
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=TIMEOUT)
    if r.returncode or not r.stdout.strip():
        raise RuntimeError(f'agy exit {r.returncode}: {(r.stderr or r.stdout)[-300:]}')
    return r.stdout


PROVIDERS = {'qwen3.5-4b': llama, 'haiku': claude('haiku'), 'sonnet': claude('sonnet'), 'opus': claude('opus'),
             'gemini-4-hydrogen-low': gemini}


class Brain(ma.Brain):
    """Cache-only brain: a missing reply is recorded in `missing` and the machine waits."""
    def __init__(self, world, seed):
        super().__init__(LINEUP, seed, live=False)
        self.w, self.missing, self.used, self.collect = world, [], [], {}

    def decide(self, machine, view, step):
        n = len(self.collect)
        intent, delay = super().decide(machine, view, step)
        if len(self.collect) > n:
            self.missing.append((self.w.t, step, list(self.collect.values())[-1]))
            return None, WAIT
        self.used.append((machine, intent, delay))
        return intent, delay


def simulate(seed, end, quiet, rate):
    w = World(seed, log=False)
    w.brain = Brain(w, seed)
    for mid, m in LINEUP.items():
        w.machines[mid].profile = dict(name=m, rate=rate, units=(1, 1), work=0, react=3, model=True)
    rejects = {}                                            # author -> {(change, version): reason}
    send = w.broadcast

    def broadcast(src, msg):
        if msg.get('k') == 'REJECT' and msg.get('reason'):
            rejects.setdefault(msg['cid'].split(':')[0], {})[(msg['cid'], msg['v'])] = msg['reason']
        return send(src, msg)
    w.broadcast = broadcast
    w.run(end)
    if not w.brain.missing:
        Chaos(w, None).heal_all()                           # calm run: only stops new work
        w.run(end + quiet)
    return w, rejects


def fetch(seed, item):
    _, step, r = item
    t0 = time.time()
    text = PROVIDERS[r['provider']](r['prompt'])
    return {'k': r['key'], 'model': r['provider'], 'mode': r['mode'], 'seed': seed, 'machine': r['machine'], 'step': step,
            'text': text, 'latency': time.time() - t0}


def main():
    seed = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    opt = dict(a.split('=') for a in sys.argv[2:] if '=' in a)
    end, quiet, rate = float(opt.get('end', 60)), float(opt.get('quiet', 90)), float(opt.get('rate', 0.3))
    calls, t0 = 0, time.time()
    with ThreadPoolExecutor(5) as ex:
        while True:
            w, rejects = simulate(seed, end, quiet, rate)
            miss = w.brain.missing
            if not miss:
                break
            if 'replay' in sys.argv:
                sys.exit(f'replay: {len(miss)} replies are not cached')
            first = min(t for t, _, _ in miss)
            futs = [ex.submit(fetch, seed, i) for i in miss if i[0] <= first + WINDOW]
            errors = []
            for f in futs:
                try:
                    rec = f.result()
                except Exception as e:
                    errors.append(f'{type(e).__name__}: {e}')
                    continue
                with open(ma.CACHE, 'a') as out:
                    out.write(json.dumps(rec) + '\n')
                calls += 1
            if errors:
                sys.exit('model call failed, stopping (nothing cached for it):\n' + '\n'.join(errors))
    bad = invariants(w)
    trailers = {c['tr']['change']: c['tr'] for c in w.main if c['tr'].get('change')}
    print(f'seed {seed}: {end:.0f} s calm + {quiet:.0f} s quiet, rate {rate}/s; {calls} live calls, {time.time() - t0:.0f} s wall')
    print('| machine | model | replies | invalid | made | landed | abandoned | parked | rejected versions | mean latency | max |')
    print('|---|---|---|---|---|---|---|---|---|---|---|')
    for mid, m in LINEUP.items():
        used = [(i, d) for x, i, d in w.brain.used if x == mid]
        made, rj = w.created[mid], rejects.get(mid, {})
        why = {r: list(rj.values()).count(r) for r in set(rj.values())}
        lat = [d for _, d in used]
        print(f"| {mid} | {m} | {len(used)} | {sum(i is None for i, _ in used)} | {len(made)} | {sum(c in trailers for c in made)} "
              f"| {sum(c in w.abandoned_truth and c not in w.parked for c in made)} | {sum(c in w.parked for c in made)} "
              f"| {len(rj)} {why or ''} | {statistics.mean(lat):.1f} s | {max(lat):.1f} s |" if lat else f'| {mid} | {m} | 0 |')
    for m, s in w.brain.stats.items():
        print('  ', m, 'ops', s['ops'], 'invalid', s['invalid'])
    for i in ('S1', 'S2', 'S3', 'S4', 'S5', 'S6', 'L1', 'L2', 'L3'):
        hit = [b for b in bad if b.startswith(i)]
        print(i, 'FAIL ' + '; '.join(hit) if hit else 'ok')
    print('sim stats', {k: v for k, v in w.stats.items() if v}, '; head', w.main[-1]['id'])


if __name__ == '__main__':
    if os.environ.get('PYTHONHASHSEED') != '0':
        sys.exit('set PYTHONHASHSEED=0')
    main()
