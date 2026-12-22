"""Models as conflict predictors on REAL commit pairs (from replay_real.py output).

    python3 replay_models.py build REPO ROWS.json          # write the sample and one prompt file per batch
    python3 replay_models.py run PROVIDER                  # qwen | haiku | sonnet | opus | codex  (CLI models)
    python3 replay_models.py score                         # score every answers_*.json against the labels

Gemini (Antigravity) answers come from the `gemini_run` tool: save its JSON reply as answers_gemini.json.
Each model sees only what an agent could state before working: both commits' subject lines, files touched and
function contexts from the hunk headers. It never sees history, the other commits that followed, or labels.
It returns a probability (0-100) per pair that the two changes interfere. Label = textual conflict OR a fix-up
commit followed (noisy; reported with that caveat). Sample is stratified: all positives up to 30, and as many
random negatives, so base rate here is ~50%, NOT the real 10%.
"""
import sys, json, random, re, glob, os
import replay_real as rr
from model_agents import PROVIDERS

BATCH = 12


def build(repo, rows_path):
    rows = json.load(open(rows_path))
    hist = rr.history(repo, 6000)
    rng = random.Random(5)
    pos = [r for r in rows if r['textual'] or r['fixup']]
    neg = [r for r in rows if not (r['textual'] or r['fixup'])]
    rng.shuffle(pos); rng.shuffle(neg)
    pos = pos[:30]; neg = neg[:len(pos)]
    sample = pos + neg
    rng.shuffle(sample)
    pairs = []
    for k, r in enumerate(sample):
        a, b = hist[r['i']], hist[r['j']]
        pairs.append(dict(id=k, label=bool(r['textual'] or r['fixup']), textual=r['textual'], file_overlap=r['file_overlap'],
                          func_overlap=r['func_overlap'], co_score=r['co_score'],
                          A=dict(subject=a['s'], files=r['fa'][:12], funcs=[f[1] for f in r['ua']][:12]),
                          B=dict(subject=b['s'], files=r['fb'][:12], funcs=[f[1] for f in r['ub']][:12])))
    json.dump(pairs, open('replay_models_pairs.json', 'w'), indent=1)
    for n in range(0, len(pairs), BATCH):
        open(f'replay_models_prompt_{n // BATCH}.txt', 'w').write(prompt(pairs[n:n + BATCH]))
    print(len(pairs), 'pairs,', sum(p['label'] for p in pairs), 'positive;', -(-len(pairs) // BATCH), 'batches')


def prompt(batch):
    out = ["Two developers (or coding agents) in the same repository start work at the same moment, each against the same",
           "starting code. For each pair below, estimate the probability (0-100) that the two changes will interfere once",
           "both are merged: a textual merge conflict, or a broken build or tests that someone has to fix afterwards.",
           "You only see subject lines, files touched and function contexts. Be calibrated: about half of these pairs are risky.",
           'Reply with ONLY a JSON object mapping each pair id to an integer, like {"0": 12, "1": 80}.', '']
    for p in batch:
        out.append(f"Pair {p['id']}")
        for n in 'AB':
            out.append(f"  {n}: {p[n]['subject']}")
            out.append(f"     files: {', '.join(p[n]['files'])}")
            out.append(f"     functions: {'; '.join(p[n]['funcs']) or '(none shown)'}")
    return '\n'.join(out)


def parse_answer(text):
    m = re.search(r'\{.*\}', text or '', re.S)
    if not m:
        return {}
    try:
        d = json.loads(m.group(0))
        return {int(k): float(v) for k, v in d.items()}
    except Exception:
        return {}


def run(provider):
    import time
    ans, lat, bad = {}, [], 0
    n = len(glob.glob('replay_models_prompt_*.txt'))
    for i in range(n):
        t = time.time()
        got = parse_answer(PROVIDERS[provider](open(f'replay_models_prompt_{i}.txt').read()))
        lat.append(round(time.time() - t, 1))
        ids = range(i * BATCH, min((i + 1) * BATCH, len(json.load(open('replay_models_pairs.json')))))
        bad += sum(1 for k in ids if k not in got)
        ans.update(got)
    json.dump({'answers': ans, 'latency_per_batch_s': lat, 'missing': bad}, open(f'answers_{provider}.json', 'w'))
    print(provider, 'answered', len(ans), 'missing', bad, 'latency', lat)


def score():
    pairs = json.load(open('replay_models_pairs.json'))
    labels = [p['label'] for p in pairs]
    rows = {'file overlap': [float(p['file_overlap']) for p in pairs],
            'function overlap': [float(p['func_overlap']) for p in pairs],
            'history co-change': [float(p['co_score']) for p in pairs]}
    sh = [p['co_score'] for p in pairs]; random.Random(3).shuffle(sh)
    rows['history shuffled (control)'] = [float(x) for x in sh]
    for f in sorted(glob.glob('answers_*.json')):
        d = json.load(open(f))
        a = {int(k): v for k, v in d['answers'].items()}
        rows['model: ' + f[8:-5]] = [a.get(p['id'], 50.0) for p in pairs]
        rows['  missing replies'] = [d['missing']] * len(pairs) if False else rows.get('  missing replies', [])
    print(f"{'predictor':30s} AUROC   recall@top30  precision@top30  (n={len(pairs)}, {sum(labels)} positive)")
    for name, s in rows.items():
        if name.startswith('  '):
            continue
        order = sorted(range(len(pairs)), key=lambda i: -s[i])
        top = order[:30]
        tp = sum(labels[i] for i in top)
        print(f"{name:30s} {rr.auroc(s, labels)}   {tp / max(sum(labels), 1):.2f}          {tp / 30:.2f}")
    for f in sorted(glob.glob('answers_*.json')):
        d = json.load(open(f))
        print(f[8:-5], 'missing replies:', d['missing'], 'latency/batch s:', d['latency_per_batch_s'])


if __name__ == '__main__':
    cmd = sys.argv[1]
    if cmd == 'build':
        build(sys.argv[2], sys.argv[3])
    elif cmd == 'run':
        run(sys.argv[2])
    else:
        score()
