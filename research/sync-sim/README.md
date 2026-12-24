# sync-sim — chaos simulator for the CLAN Code Sync Protocol

Discrete-event simulation of `spec/SYNC-PROTOCOL-DRAFT.md` (v0.2). It models five machines, a git remote (main plus lease, pool, tombstone and suspicion refs, all compare-and-swap), an unreliable network, the rotating sequencer lease, and a chaos agent that keeps injecting failures. Pure Python 3, no dependencies.

Always run with a fixed hash seed so runs are reproducible:

```bash
export PYTHONHASHSEED=0
python3 no_fault.py 40              # no-fault baseline: landing median and p95 (about 0.4 s and 2.4 s)
python3 chaos.py 50                 # 50 random chaos runs, prints any invariant failures
python3 fuzz_report.py 100 400      # 300 runs with aggregate stats (JSON)
python3 scenarios.py                # 20 scripted, narrated scenarios; logs in logs/
python3 mixed.py 30                 # five different agent types, calm/chaos x claims on/off
python3 redteam.py                  # 30 adversarial attacks x 8 seeds
python3 redteam.py cid_hijack 1     # one attack, one seed, verbose; log in logs/rt_cid_hijack_1.log
```

| File | What it is |
|---|---|
| `sim.py` | Protocol v0.2: machines, git refs, lease, sequencer, audit, forward-fix |
| `chaos.py` | Chaos agent and invariant checker (S1–S6, L1–L3) |
| `no_fault.py` | No-fault baseline: stock workload, no chaos, pooled landing times |
| `scenarios.py` | Scripted failures, for example "kill the sequencer right after its push is sent" |
| `mixed.py` | Heterogeneous agents: fast/small, slow/large, careless, lint bot, slow reactor |
| `redteam.py` | Adversarial attacks written by an independent red-team pass, plus extra checks (X1–X5, F1–F3) |
| `fuzz_report.py` | Batch runner with aggregate statistics |
| `model_agents.py`, `run_models.py` | Real models (Qwen, Haiku, Sonnet, Opus, Codex) as the agents; replies cached in `model_cache.jsonl` |
| `run_direct.py` | Real models called directly (claude and agy CLIs, local llama-server), one per machine, calm; replies cached in `direct_cache.jsonl` |
| `redteam_models.py` | Attacks written after watching what the models did |
| `graph_exp.py` | Graph-aware versus plain claims on a larger codebase (HANDOFF task 13) |
| `sim_v01.py`, `chaos_v01.py` | v0.1 snapshot and its invariant checker, kept for reference |
| `redteam_v02_summary.txt` | Last red-team run against v0.2 |

## Model

- Code is modelled at function granularity: a tree maps a function name to its (calls, body). Edits carry base and new state, so collisions are real.
- The "check" stands in for build and tests: every call must resolve to an existing function. That catches rename-versus-new-call conflicts.
- Latency is 30–150 ms one way, with 1% background loss.
- Faults:
  - crashes, with or without disk loss, and freezes;
  - partitions, isolation, one-way links, loss, duplication and reordering;
  - git outages and ambiguous pushes;
  - clock skew;
  - forced same-function edits;
  - the sequencer killed or frozen at exact steps;
  - malicious members: tampering, forged messages, change-id hijack, lease seizure, reordering and replaying commits, framing.

## Plugging in real models

The simulated agents are scripted. An agent decides what to do in `Machine.start_work()` (with a profile) or `Machine.make_change()` (without one). Both produce an **intent**:

- `('modify', unit, calls, body)`
- `('add', unit, calls, body)`
- `('rename', old, new)`
- `('multi', [intents…])`

To drive agents with real models, replace that choice with a call to your model router. Give it the agent's local view (`self.local_view()`: function → (calls, body)) and parse its answer into an intent. Everything else stays the same: signing, submission, rebuilds, chaos and the invariant checks. Keep model calls outside the simulated clock (or charge them as `work` time), and cache answers per (seed, step) so runs stay reproducible.

## Results at the time of the draft (v0.2)

- 600/600 random chaos runs, 20/20 scenarios and 120/120 mixed-agent runs pass every invariant.
- 26/30 red-team attacks pass outright. The remaining 4 are two harness artefacts and two documented limitations.
- See the spec draft, section 6, for numbers and the v0.1 → v0.2 comparison.
