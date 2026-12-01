# Handoff: CLAN Code Sync Protocol

## Prompt for the next session

Paste this into a new chat that has this repo (and your model-routing mod) available:

```
You are continuing work on the CLAN Code Sync Protocol in this repo (CLAN: Rust CLI/SDK for the .clan
file format; read AGENTS.md first and follow its rules, including "never list an AI as contributor").

Read, in order:
1. spec/SYNC-PROTOCOL-DRAFT.md   - the protocol (v0.2), invariants, results, limits
2. research/sync-sim/README.md   - how the simulator works and how to run it
3. research/sync-sim/HANDOFF.md  - the task list below; work through it in order

What exists:
- research/sync-sim/sim.py implements v0.2:
  - git is the only authority: main is fast-forward only, and the sequencer role is a lease held
    in refs/clan/lease by compare-and-swap;
  - signed versions, tombstones, heartbeats and suspicion notes;
  - change ids bound to their author;
  - a protocol-level audit of every commit, with forward-fix repairs and blame on the
    authenticated pusher;
  - fairness: first-seen order, authors taking turns, a 4 s hold per function;
  - adaptive timeouts.
- chaos.py (random faults and invariants S1-S6, L1-L3), scenarios.py (20 scripted), mixed.py
  (5 agent types) and redteam.py (30 attacks).
- Current status: 600/600 random runs, 20/20 scenarios and 120/120 mixed runs pass. 26/30
  red-team attacks pass; the rest are 2 harness artefacts and 2 documented limitations.

Always run Python with PYTHONHASHSEED=0. Before changing sim.py, run `python3 chaos.py 50`,
`python3 scenarios.py` and `python3 redteam.py` to get a baseline, and rerun all three after
every change. Treat any new safety failure (S1-S6) as a stop-and-explain event. Do not weaken
an invariant to make a test pass. Report numbers only from runs you actually did.

First task: plug real models into the simulator through my model-routing mod (task 2 below),
then continue down the list.
```

## Tasks

Work top to bottom. Each has a definition of done.

### Progress (2026-12-01 session)

| # | Status |
|---|---|
| 1 | Reproduced: chaos 50/50, scenarios 20/20, mixed 10 with 0 failures, red-team 26/30 (the four known failures) |
| 2 | Done: `model_agents.py` and `run_models.py`; five model families, normal and attacking; all invariants held (spec §6.2). Not yet done: stats per model over many seeds (runs so far are 2 to 3 seeds), and the per-machine "made" count resets on a disk wipe |
| 3 | Done: both artefacts fixed. Rewriting the id-collision attack found a real flaw (nonce replay), fixed by binding the change id to its intent |
| 5 | Done: dependents of an abandoned add are abandoned, and a cascade's tombstones travel in one message; `same_new_name_binding` passes 8/8 |
| 13 | Done: `graph_exp.py`; graph-aware claims beat plain claims modestly, mostly under chaos (spec §6.3) |

After these fixes: chaos 50/50, scenarios 20/20, mixed 0 failures, red-team 29/30 (the remaining failure is `leader_git_blackhole_persistent`, a stated limit), `redteam_models.py` 4/4.
Next: task 4 (pre-receive hook mode), then 6 to 12 and 14. Rerun all suites after any change to `sim.py`.

| # | Task | Done when |
|---|---|---|
| 1 | **Reproduce locally.** Run `chaos.py 50`, `scenarios.py`, `mixed.py 10`, `redteam.py` on your machine. | Same pass counts as the spec draft, §6 |
| 2 | **Real models as agents.** Replace the scripted intent choice in `Machine.start_work()` / `make_change()` with calls through your router to several models: give each its local view, parse its reply into an intent, cache replies per (seed, machine, step) for reproducibility. Charge model latency as `work` time. | `mixed.py`-style run with ≥3 different models, all invariants pass, per-model landing / rejection / park stats reported |
| 3 | **Fix the two harness artefacts** in `redteam.py`: rewrite `wiped_author_cid_collision` for 128-bit ids (try a genuine collision via a reused nonce), and make the `starvation_*` checks tell "abandoned because the target was renamed" apart from starvation. | Both report correctly; no protocol change needed, or a real flaw is found and fixed |
| 4 | **Pre-receive hook mode.** Run all suites with `World(prereceive=True)` and confirm invalid commits never reach main. Write down what a real hook needs (the audit plus the build check) and its cost. | Hook-mode results table added to the spec |
| 5 | **Name collisions** (attack `same_new_name_binding`). Detect when a dependent change's callee changed identity between its version and landing (e.g. record the callee's creating `change_id` in the patch and check it). | Attack passes 8/8, other suites unchanged |
| 6 | **Membership changes.** Specify adding and removing members and rotating keys (signed by a quorum of owners, stored in a ref). Simulate a removal mid-run. | Spec section + scenario passes |
| 7 | **Side-ref garbage collection** for pool, tombs and suspicions. Add a long-run test (≥3,000 simulated seconds) checking pool and ref sizes stay bounded. | Sizes bounded; invariants hold |
| 8 | **Untested areas from the red team:** disk corruption (not just wipes); git server misbehaviour (stale reads, lost ref updates); a malicious member combining framing with censorship; clock skew on real wall clocks. | New attacks in `redteam.py` with results |
| 9 | **Tune suspicion** (45 s threshold, ~2,000 notes per 300 runs). Try progress-relative thresholds. | Fewer notes, no loss in red-team results |
| 10 | **Prototype in Rust.** Implement in the CLAN workspace: a `clan sync` daemon on a real git remote (lease ref, side refs, trailers, audit). Then add a conformance case to `conformance.json`. | Two real machines land changes through a real remote |
| 11 | **Real-world benchmark.** Ireland ↔ India over a real git host, with real build/test checks (see the earlier research brief's benchmark plan). | Measured latencies replace simulated ones in the spec |
| 12 | **Spec review.** Align field names with `decision-chain.yaml`, map trailers to the decision chain, and decide whether this becomes `CLAN-SPEC.md` §28 in v1.2. | Maintainer decision recorded |

## Known limitations (do not "fix" by weakening checks)

- A member that can never reach git cannot confirm or rebuild its own work (`leader_git_blackhole_persistent`); the others continue.
- Without a pre-receive hook, a member with push rights can put invalid commits on main. They are detected, blamed and forward-fixed, not prevented.
- Two authors adding the same new function name can bind a dependent change to the wrong one (task 5).
