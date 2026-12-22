"""Pack every pending request into ONE prompt per provider, and unpack the reply into the cache.

    python3 mod_batch.py pack              # -> mod_batch_<provider>.txt (+ .map.json); prints sizes
    python3 mod_batch.py unpack PROVIDER REPLYFILE   # REPLYFILE holds the model's reply; stores each answer in the cache

Each request keeps its own full prompt and is answered independently. One reply per provider per pass.
"""
import sys, json, glob, re, collections
import mod_run, model_agents as ma


def pack():
    by = collections.defaultdict(list)
    for f in sorted(glob.glob('mod_pending_*.json')):
        by[f.split('_')[2]] += json.load(open(f))
    for p, rs in by.items():
        out = [f"You will receive {len(rs)} independent tasks. Treat each as its own conversation with no knowledge of the others.",
               'For each task, give the single JSON edit object it asks for. Reply with ONLY one JSON object mapping the task',
               'id (a string) to that task\'s edit object, e.g. {"0": {"op": "modify", ...}, "1": {...}}.', '']
        for i, r in enumerate(rs):
            out.append(f"===== TASK {i} =====\n{r['prompt']}\n")
        open(f'mod_batch_{p}.txt', 'w').write('\n'.join(out))
        json.dump({str(i): r['key'] for i, r in enumerate(rs)}, open(f'mod_batch_{p}.map.json', 'w'))
        print(p, len(rs), 'tasks', len('\n'.join(out)), 'chars')


def unpack(p, path):
    m = json.load(open(f'mod_batch_{p}.map.json'))
    text = open(path).read()
    mt = re.search(r'\{.*\}', text, re.S)
    try:
        d = json.loads(mt.group(0)) if mt else {}
    except ValueError:
        d = {}
    stored = 0
    for i, k in m.items():
        v = d.get(i)
        reply = json.dumps(v) if isinstance(v, (dict, list)) else (str(v) if v is not None else '')
        rec = {'k': k, 'model': p, 'mode': 'x', 'text': reply, 'latency': mod_run.NOMINAL[p]}
        open(ma.CACHE, 'a').write(json.dumps(rec) + '\n'); stored += 1
    print(p, 'stored', stored, 'of', len(m), '; replies with no edit:', sum(1 for i in m if d.get(i) is None))


if __name__ == '__main__':
    pack() if sys.argv[1] == 'pack' else unpack(sys.argv[2], sys.argv[3])
