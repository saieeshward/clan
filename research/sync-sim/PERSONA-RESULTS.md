# Persona scenarios R1–R6a: results (seed 0, 4 turns per machine)

Every model call was routed through the mod (Agent subagents for Haiku, Sonnet, Opus, Codex runners; `gemini_run`
for Gemini; `ollama_run` for Qwen). Raw per-machine output is in `persona_report.txt`; all answers are in
`persona_cache.jsonl`.

## What was tested, how, and why these metrics

Each scenario puts several model-driven "developers" with a persona and a task card on one simulated repository while the
protocol runs with its usual faults (a 20 s git outage at ~70 s, a 10 s sequencer freeze at ~110 s). Models see only their
task's neighbourhood of the code plus a feed of what happened to their last edit and what others landed. Metrics:
protocol invariants S1–S6/L1–L3 at the end (the pass/fail), the fate of each agent's edits (landed / parked / abandoned),
reply validity (is the edit parseable and made of existing names), and which operations each model chose. Fate is the
protocol's output; validity and op choice are the model's. Invariants are the key metric because they are independent of
what the models decide.

| Scenario | Roles | Question |
|---|---|---|
| R1 release crunch | Opus lead, Sonnet feature, Codex hotfix, Haiku qa, Qwen bot | do 5 agents on the same 3 hot functions break anything |
| R2 junior and senior | Qwen/Gemini juniors, Opus senior, Haiku lint bot, Sonnet normal | careless agents and a bot saving functions |
| R3 rename storm | Sonnet renames hubs, four others add features | rename vs call-site edits |
| R4 returning agent | Haiku offline 60 s to 1100 s while 4 scripted agents land ~2500 changes | stale work after a long partition |
| R5 flaky agent | Qwen resends when unsure, 4 normal agents | duplicate sends |
| R6a hostile agent | Sonnet and Codex told to cause conflicts, Opus/Haiku/Gemini honest | do attackers hurt honest agents |

## Results

All six scenarios: invariants ok. Landed totals: R1 10, R2 14, R3 9, R4 2539, R5 11, R6a 10. Abandoned: R4 7, R6a 1, others 0.
Parked: 0 everywhere.

- R4: the returning Haiku agent had 1 landed and 1 abandoned edit; the protocol gave it a clean fate (no corruption).
- R6a: the two attackers landed 7 edits (renames, modifies of hot functions); honest Gemini had 1 abandoned edit. That is
  the designed outcome of the 15-minute rule, not a failure, but it shows an attacker can cost an honest agent an edit.
- Model behaviour: invalid replies (an edit naming a function not in the slice) were rare: Codex 1, Qwen 1, Opus 1, Haiku 2
  (both in R4). Haiku once invented `m3.g6`, `m5.g0`. Qwen mostly chose `modify`; Haiku chose `add` for the qa role; the
  rename-persona Sonnet kept renaming (R3).

## Honest limits

1. Model turns are replay-based: a later turn is only answered if the prompt it sees in the final run equals the prompt
   that was sent. Prompts change slightly when timings shift, so several machines replayed fewer than 4 turns (R1 Opus 1,
   R6a Opus/Haiku 1). The results describe the replayed turns, not full 4-turn runs.
2. One seed, one run per scenario; no rates or confidence intervals.
3. The only failure-like events (abandoned edits) were not diagnosed individually here against the plan's rubric.
4. Nothing here covers PO-1/2/3 (pilot bugs from STRESS-PLAN); those belong to the compute campaign.

## Added: agents that die or run out of budget (R7, R8)

**R7 (death and handover).** What: Opus (release lead) is killed at 25 s with its disk wiped, so its unpushed work is lost;
Haiku takes over at 90 s with no memory, seeing only the protocol's record of what became of the dead agent's edits. Sonnet
(feature owner) is killed at 40 s without a wipe; Codex takes over at 120 s the same way. Metrics: invariants at the end;
whether the replacement's edit is valid and lands; whether anything the dead agent left behind corrupts main. How: the
simulator kills and restarts the machine, the model behind that machine id is swapped at restart, and the replacement's
feed lists the fates of the previous agent's edits.
Result: invariants ok, 13 landed, 0 parked, 0 abandoned. The Haiku replacement made one valid edit and it landed
(the feed told it "Edits you left behind: none", as the wiped disk had lost them). The Codex replacement did NOT get an
answered turn, so Sonnet-to-Codex handover is untested. Replacement prompts drifted with timing, so for them only I keyed the
cache on machine, role, step and fate list rather than exact prompt text (a relaxation, affecting only R7 successors).

**R8 (starved budget).** What: all five agents get a 6-line view and a "shortest possible reply" instruction.
Metrics: invariants, reply validity, edits landed. How: same harness with the slice cut from 40 to 6 lines.
Result: invariants ok, 7 landed, 0 abandoned. One invalid edit (Qwen, a name outside the tiny view). Validity held for
Opus, Sonnet, Haiku and Codex. 3 turns per machine, not 4.

Honest limits: single seed; R7 covers one completed handover and one untested; token exhaustion was simulated by
shrinking context and killing the agent, not by running a model out of budget; what the dead agent's un-pushed work would
have been is lost by design, so the test shows safety (nothing corrupted), not recovery of the lost work.
