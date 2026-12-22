"""Run the simulator with models routed THROUGH THE MOD (every model call is a tool call made by Claude Code).

    python3 mod_run.py collect LINEUP SEED [chaos_end]   # run; write requests the cache cannot answer to mod_pending_<provider>.json
    python3 mod_run.py put PROVIDER answers.json         # answers.json: {key: reply text}; stored in the cache
    python3 mod_run.py report LINEUP SEED [chaos_end]    # final stats once nothing is pending

Loop: collect -> I dispatch each provider's prompts with the mod's tools (Agent subagents for Claude models and Codex,
gemini_run, ollama_run) -> put -> collect again, until no request is pending. Replies are cached, so the final run is exact.
Nominal latency (seconds charged as work time; tool calls do not expose wall time): measured earlier in this study.
"""
import sys, json, os
import run_models as rm
import model_agents as ma
ma.CACHE = os.path.join(ma.HERE, 'mod_cache.jsonl')      # fresh cache: nothing answered outside the mod counts
NOMINAL = {'qwen': 1.4, 'codex': 4.8, 'sonnet': 11.0, 'haiku': 16.0, 'opus': 21.0, 'gemini': 20.0}


def go(lineup, seed, chaos_end, collect):
    rm.CHAOS_END, rm.QUIET = float(chaos_end), 60.0
    orig = rm.Brain
    class B(orig):
        def __init__(self, *a, **k):
            super().__init__(*a, **k)
            self.collect = {} if collect else None
    rm.Brain = B
    w, bad, st = rm.run(seed, lineup, True, False)
    rm.Brain = orig
    return w, bad, st


if __name__ == '__main__':
    cmd = sys.argv[1]
    if cmd == 'collect':
        lineup, seed = sys.argv[2], int(sys.argv[3]); ce = sys.argv[4] if len(sys.argv) > 4 else 60
        w, bad, st = go(lineup, seed, ce, True)
        pend = w.brain.collect
        by = {}
        for r in pend.values():
            by.setdefault(r['provider'], []).append(r)
        for p, rs in by.items():
            f = f'mod_pending_{p}_{lineup}_{seed}.json'
            json.dump([{'id': i, **r} for i, r in enumerate(rs)], open(f, 'w'), indent=1)
        print(f'{lineup} seed {seed}: pending {len(pend)} ({ {p: len(r) for p, r in by.items()} }); landed so far {len(w.main) - 1}')
    elif cmd == 'put':
        prov, path = sys.argv[2], sys.argv[3]
        for k, text in json.load(open(path)).items():
            rec = {'k': k, 'model': prov, 'mode': 'x', 'text': text, 'latency': NOMINAL[prov]}
            open(ma.CACHE, 'a').write(json.dumps(rec) + '\n')
        print('stored')
    else:
        lineup, seed = sys.argv[2], int(sys.argv[3]); ce = sys.argv[4] if len(sys.argv) > 4 else 60
        w, bad, st = go(lineup, seed, ce, False)
        print(lineup, seed, 'invariants', 'FAIL ' + str(bad[:3]) if bad else 'ok', 'landed', len(w.main) - 1)
        for m, r in st.items():
            print(' ', m, r)
        for k, s in w.brain.stats.items():
            print(' brain', k, {'cached': s['cached'], 'valid': s['valid'], 'invalid': s['invalid'], 'ops': s['ops']})
