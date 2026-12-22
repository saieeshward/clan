# Adversarial review: CLAN Code Sync Protocol v0.2 (2026-12-02)

Scope: `spec/SYNC-PROTOCOL-DRAFT.md` as implemented in `sim.py` (uncommitted working-tree version, not edited).
All runs: one Mac, `PYTHONHASHSEED=0`, new files only (`fable_*.py`). Classes are those of `STRESS-PLAN.md` section 5.2.
Every number below is from a run made for this review; the commands are given so each can be repeated.

Headline: one protocol bug was found. A later change can land before an earlier, still pending change of the same
author (invariant S5), through honest sequencers, with no alarm, and the stock checker cannot see it. It shows in 22 % or
more of the spec's own 600 chaos seeds, which all "pass". A one-line rule change removes it in simulation.

Files

| File | Purpose |
|---|---|
| `fable_lib.py` | Independent checker (`strict_check`), change tracking that survives disk wipes, schedule-driven chaos with compound, threshold and replay faults |
| `fable_validate.py` | Re-derivation of the 600-seed chaos claim and tracing of persona scenarios |
| `fable_fuzz.py` | Fuzz campaigns (modes `honest`, `std`, `n3`, `n7`, `long`, `long8`, `honest_fix`) |
| `fable_minimize.py` | Delta-debugging of a failing seed's fault schedule; calm baseline |
| `fable_scenarios.py` | Targeted tests T1, T2, T3, T5, T8, T9, T10 and the two fixes as instance patches |
| `fable_fuzz_*.json`, `fable_validate_chaos.json` | Per-seed results |

## 1. Verified

### 1.1 Spec section 6: random chaos, 600 seeds

What it tests: the claim "600 / 600" for seeds 100 to 399 and 1000 to 1299. Metrics: the stock pass count (the claim
itself), the number of seeds where the stock checker switches its L1/L2 checks off because a human escalation is open
(a pass there would be hollow), and the strict checks of `fable_lib.strict_check` (fate of every change, strict author
order, honest machines distrusted), because the stock checker forgets a wiped author's changes and compares a commit
only with its own `after` trailer. How: `python3 fable_validate.py chaos` reruns `chaos.run_fuzz`'s loop on a tracked
world; a gate first shows that tracking does not change the run (10 / 10 seeds give the same head id).

| Claim | Result |
|---|---|
| 600 / 600 pass the stock invariants | Verified: 300 / 300 and 300 / 300, no crash |
| Passes are not hollow because of escalations | Verified: 0 of 600 seeds end with an open human escalation |
| About 2,000 suspicion notes per 300 runs (limit 7.7) | Verified: 1,940 and 2,100 |
| Nothing was parked | Verified, and that is a coverage hole: 0 parked in 600 seeds, because runs last 390 s and parking needs 900 s |
| Two-sequencer time 210 s per 300 runs | Close, not reproduced exactly: 228 s (100 to 399), 266 s (1000 to 1299) |
| Landing time under chaos 17.4 / 135 s and 13.9 / 125 s | Close, not reproduced exactly: 18.3 / 134.9 s and 16.0 / 128.3 s (`sim.py` has changed since the spec table was written) |

The strict checks on the same 600 runs found what the stock checker cannot:

- Strict author order broken in 66 + 69 = 135 seeds (finding F1). This count used creation time as the order key and so
  misses changes created at the same instant; the true count is at least this.
- An honest machine distrusted by every machine at the end, including by itself, in 76 + 85 = 161 seeds. All 161 runs
  contain a "clock x3.0" action (finding F7: harness artefact as to cause, spec gap as to permanence).
- 4,882 changes lost to disk wipes (outside L1 by definition; `chaos.kill` resets `w.created`, so the stock L1 never
  counts them) and 4,051 change ids left in the pool ref for ever (limit 7.8).

### 1.2 Persona scenarios (`PERSONA-RESULTS.md`)

What it tests: every sentence of the results file. Metrics: the printed report lines, and for each scenario the time
of every model edit against the time of the faults, because "invariants ok under faults" only means something if
work was in flight when the faults happened. How: `python3 persona_run.py report R<k> 0` for all eight scenarios, and
`python3 fable_validate.py persona R<k>`, which replays the same cache on a tracked world and prints the trace.

Verified exactly: invariants ok in R1 to R8; landed totals 10, 14, 9, 2539, 11, 10 (R1 to R6a), 13 (R7), 7 (R8);
abandoned 7 (R4) and 1 (R6a); parked 0; invalid replies Codex 1, Qwen 1, Opus 1, Haiku 2 within R1 to R6a; R7 Haiku
successor made one valid edit that landed; R7 Codex successor had no answered turn; R8 one invalid edit (Qwen).
`persona_report.txt` contains three R7 blocks (8, 10 and 13 landed); only the last matches the current cache.

## 2. Not verified, overstated or wrong

| Claim | Finding |
|---|---|
| "the protocol runs with its usual faults (a 20 s git outage at ~70 s, a 10 s sequencer freeze at ~110 s)" | Overstated. In R1, R2, R3, R5, R6a and R8 the last model edit landed at 57.6, 58.8, 41.4, 45.7, 43.4 and 21.9 s. No model work was in flight during either fault. These six runs show behaviour in calm conditions only |
| R4 "stale work after a long partition" | Not tested. Haiku's two edits were made at 16.6 s and 40.6 s, before the cut at 60 s: one landed at 20 s, one was abandoned at 43.7 s (target renamed). Turns 3 and 4 were invalid replies (the 4th while offline) and used up the 4-turn budget, so on return at 1,100 s the agent had nothing pending and no turn left |
| R6a "designed outcome of the 15-minute rule" | Wrong cause. Gemini's edit was abandoned at 46.5 s as "target gone" (the attacker renamed `e.f4`). Parking played no part; the run is 390 s long |
| "Haiku once invented `m3.g6`, `m5.g0`" | Wrong. Both names existed in its view at that turn and the edit was valid. Separately, `model_agents.parse` checks only the edited unit; unknown callee names are accepted and silently dropped, so "made of existing names" is not what "valid" measures |
| R7 "killed at 25 s with its disk wiped, so its unpushed work is lost" | Misleading. Opus's only edit had landed at 21.8 s. The feed said "Edits you left behind: none" because `chaos.kill(wipe=True)` empties `w.created`, which the feed reads: the successor was told nothing although its predecessor had landed `c.f2_check` (harness artefact) |
| R7 report line "M2 ('codex', 'successor') {'landed': 1}" | Misattributed: that landing is Sonnet's edit from before the kill |
| R7 successor answer | Depends on the relaxed cache key (prompt text not in the key). The answer was written for a different prompt; not a result about the model |
| R5 "duplicate sends" | Tests duplicate intents, not duplicate messages. Qwen and Gemini each sent the same edit twice; each copy got a new change id and landed (the second as a commit that changes nothing). The protocol does not deduplicate, and the spec is silent on empty changes |
| "4 turns per machine", R8 "3 turns per machine" | Overstated. Answered turns were 1 to 4 (R1: 1, 2, 2, 3, 2); R8: 1, 1, 1, 2, 3. "Validity held for Opus, Sonnet, Haiku" in R8 rests on one reply each |
| `STRESS-RESULTS.md` | Does not exist at the time of writing; nothing to validate. `stress_runs/` (selftest and partial folders) was not examined |
| PO-1, PO-2, PO-3 | Not re-run here (left to the compute campaign). F1(c) below adds a related fact to PO-1: the audit accepts a commit signed "as sequencer" by any member, lease or not |
| `scenarios.py`, `mixed.py`, `redteam.py`, `run_models.py` results in the spec | Not re-run |
| That the cached model answers came from the named models | Cannot be checked from the files |

## 3. Break campaign

### 3.1 Compound-fault fuzz

What it tests: fault combinations the stock fuzz does not produce: 1 to 3 faults at the same instant; a kill, freeze,
heal or git outage fired at the exact moment a lease takeover reaches git or a sequencer step runs; durations on both
sides of 3 s, 6 s and 45 s; replays of old signed versions and of tombstoned changes; every message duplicated; bursts
of 9 to 40 changes; same new name from 2 to 5 authors; rename away and back. Metrics: stock invariants and the strict
checks, as above. How: `python3 fable_fuzz.py MODE FIRST COUNT`; the schedule is drawn before the run so that
`fable_minimize.py` can delete entries.

| Mode | Seeds | Stock pass | Strict clean | Strict problems |
|---|---|---|---|---|
| `honest` (no Byzantine action) | 0 to 299 | 300 / 300 | 203 / 300 | F-S5 in 97 seeds |
| `std` | 1000 to 1299 | 300 / 300 | 212 / 300 | F-S5 in 88 |
| `n3` | 0 to 99 | 100 / 100 | 87 / 100 | F-S5 in 13 |
| `n7` | 0 to 99 | 100 / 100 | 53 / 100 | F-S5 in 47 |
| `long` (2 simulated hours) | 0 to 99 | 100 / 100 | 76 / 100 | F-OVR in 23, F-S5 in 1 |
| `long8` (8 simulated hours) | 0 to 19 | 20 / 20 | 8 / 20 | F-OVR in 12 |
| `honest_fix` (fix F1 applied) | 0 to 299 | 300 / 300 | 299 / 300 | F-S5 in 1 (a zombie, spec rule 4.1.10) |

920 runs, no crash, no stock invariant failure, no S1, S2, S3, S4 or S6 problem, no change without a fate, no honest
machine distrusted (fast clocks were left out of these modes on purpose, see F7). The lease-race and sequencer-step
combinations produced nothing beyond F1. Parking was exercised only in the long modes (968 and 829 parked).

Failed or discarded runs, for the record: the first `honest` campaign reported 8 stock L1/L2/L3 failures. They were my
harness artefact (a "duplicate storm" restored a 60 % loss after the final heal); fixed and rerun, 0 failures. The
first `n3` run crashed in my own sampling code; fixed and rerun. Early campaigns that ordered changes by creation time
undercounted F-S5 and were rerun with a sequence number. The `long` seed 89 inversion was not minimised.

### 3.2 Minimisation

What it tests: whether a failure needs the faults. Metric: actions left. How: `python3 fable_minimize.py MODE SEED F-S5`.

| Seed | Actions before | After | Remaining action |
|---|---|---|---|
| `honest` 8 | 79 | 1 | `lossy(0.6, 0.3)` at t = 60 s |
| `std` 1007 | 80 | 1 | `lossy(0.3, 0.05)` at t = 10.6 s |
| `n7` 0 | 87 | 1 | `lossy(0.6, 0.3)` at t = 35.3 s |

Calm baseline (`fable_minimize.py calm 0 60`): no problem of any kind in 60 seeds. So F1 needs message loss or a
backlog under the default workload, nothing more. The scripted reproducer T1 is smaller still (5 changes).

## 4. Findings

### F1. A tombstoned predecessor lets a later change overtake an earlier one (S5)

Class: **protocol bug** (spec 4.1.8 clause 4 and 4.2.2: "`after` landed earlier or has a valid tombstone").
Severity: **high**. Safety invariant S5 is broken by honest machines with ordinary message loss, silently.

Mechanism: an author's chain is A, X, B (`X.after = A`, `B.after = X`). A is rejected, the author rebuilds, X is
abandoned. The sequencer still holds B v1, sees X's tombstone, and by the rule B is ready although A has not landed. The
author's B v2 (`after = A`) arrives too late. A tombstone says nothing about the abandoned change's own predecessor.

What T1 tests: that rule against S5. Metric: strict author order on main, because `chaos.invariants` excuses a
tombstoned predecessor. How: `python3 fable_scenarios.py T1`: M3 renames `u`; M2, not having seen it, submits A = modify
`g`, X = modify `u`, B = modify `f` while the sequencer M1 modifies `g`.

| Variant | As specified | With fix |
|---|---|---|
| (a) M2's two v2 resubmits lost once | inversion in 40 / 40 seeds | 0 / 40 |
| (b) no message lost at all | 19 / 300 seeds (message timing alone) | 0 / 300 |
| (c) a member that is not the lease holder pushes B v1 with X's tombstone itself | 40 / 40; every audit says valid; 0 alarms | not stopped by a client-side fix |

Also seen with chaos off: T8 (a chain of 500 changes) shows it in 2 of 5 seeds. Variant (c) contradicts the spec's
red-team row "Malicious member reorders or replays commits: Fixed". The stock checker reported nothing in any of these.

### F2. Suspicion notes are posted once and never re-sent

Class: **reference implementation bug** plus **spec gap** (4.1.7 lists versions and tombstones for resend, not
suspicions). Severity: **medium** (liveness; needs a censoring sequencer, which is what 4.3 exists for).

What T2 tests: deposition by majority suspicion under loss. Metrics: deposed by 400 s or not, and notes in the ref.
How: M1 keeps its lease but stops sequencing at 20 s; loss is raised from 20 s to 150 s, then back to 1 %. 20 seeds.

| Loss | As is | With fix |
|---|---|---|
| 1 % | deposed 20 / 20 | 20 / 20 |
| 10 % | 19 / 20; one run stuck with 2 notes | 20 / 20 |
| 30 % | 12 / 20; eight runs stuck with 2 notes, 250 s after the network recovered | 20 / 20 |

`post_suspicion` records "posted" before sending and sends one unacknowledged message. A stuck run stays stuck until a
member restarts or the censor's lease lapses.

### F3. A lease renewal can be replayed by another member

Class: **spec gap** (the lease record is signed over leader and term only; nothing binds a renewal to its pusher or to
time). Severity: **medium** (liveness, needs one malicious member).

What T3 tests: takeover by expiry. Metric: seconds from the sequencer's death to its successor. How: M1 is killed at
30 s; M5 re-sends M1's last renewal every 0.4 s. 20 seeds per cell.

| Workload | No replay | Replay |
|---|---|---|
| All authors have work | median 3.9 s, max 4.0 s | median 49.0 s, max 52.3 s (ended only by majority suspicion) |
| One author has work | 3.9 s | no successor within 370 s in 20 / 20 runs |

The second row combines with the plan's E-S2 gap (only a member with waiting work may post a note).

### F4. Changes older than 15 minutes land or wait without being parked

Class: **reference implementation bug** against spec 4.5 (predicted as case E-P2 in the plan; reproduced here with an
independent checker). Severity: **low to medium**. Reproducer: `fable_scenarios.py T5`, first block: a change that
still applies lands at age 924 s and 1,004 s in 10 / 10 seeds, owner never asked. `long`: 23 / 100 seeds; `long8`:
12 / 20. The simulator parks only inside `rebuild()`, and a parked change is tombstoned, which is irreversible, where
the spec says "parked and its owner is asked".

### F5. A stale modify is silently applied to a different function that re-uses the name

Class: **spec gap** (4.1.5 and limit 7.6 cover only dependents of the author's own abandoned add). Severity: **medium**
(silent wrong-target edit; needs a rename plus a new function with the old name).

What T5 tests: a returning agent's change against a rename and a re-used name. Metric: which function the landed
change modified. How: M4 is cut off holding "modify `u`"; M2 renames `u` away; M3 adds a new `u`; M4 returns.

| Away | Result (10 seeds) |
|---|---|
| 600 s, 880 s | landed 10 / 10 on the other function; no alarm, no invariant affected |
| 920 s, 1,000 s | parked 10 / 10 (the age rule happens to cover it) |

### F6. A commit with a malformed tree crashes the repair path

Class: **reference implementation bug**, mostly a harness-level concern. Severity: **low**. `fable_scenarios.py T10`:
a member's commit whose tree is `None` or a list is judged invalid by the audit, then `repair_edits` (sim.py line 199)
raises `TypeError` in 3 / 3 seeds each. Trees of strings, `edits = 7` and a garbage repair did not crash. A real git
commit always has a well-formed tree, so this cannot occur as such in deployment; it shows that "never a crash" is
enforced in `Audit.check_one` only.

### F7. An honest machine with a fast clock is distrusted for ever

Class: **harness artefact** as to cause, **spec gap** as to permanence. Severity: **low**.

What T9 tests: 4.3 legitimacy against a fast clock. Metric: seeds in which honest M2 ends distrusted. How: the
sequencer is killed so that M2 takes over; M2's clock runs at f times real time, either with the simulator's knob (which
also scales the server-reported age) or scaling only the time M2 measured itself. 30 seeds per cell.

| Clock rate | Simulator knob | Faithful model |
|---|---|---|
| 1.01, 1.05, 1.2 | 0 / 30 | 0 / 30 |
| 1.5 | 4 / 30 | 0 / 30 |
| 3.0 | 29 / 30 | 0 / 30 |

The 161 distrust cases in section 1.1 are therefore produced by the knob. What remains real: the spec has no rule that
ever clears distrust, and a machine can end up distrusting itself.

### Tried and found sound

T8 (chain of 500 changes plus one change touching all 20 functions): drained by about 160 s, stock invariants ok, 161
to 225 of the chain abandoned as conflicts. Duplicate storms, replayed old versions, replayed tombstoned changes, kills
and heals at the takeover instant, n = 3 and n = 7, and 360 simulated hours of long runs: no safety failure other than F1.

## 5. Proposed fixes (not applied to `spec/` or `sim.py`)

**F1.** Spec 4.2.2, replace "`after` landed or tombstoned" with "`after` landed"; 4.1.8 clause 4, replace "`after`
landed earlier or has a valid tombstone" with "`after` landed earlier"; delete the `after_tomb` trailer; add to 4.1.5:
"when a change is abandoned, every later pending change of the author is re-issued as `v+1` with `after` set to the
previous surviving change, in the same rebuild" (the simulator already does this). Implementation: in
`ready_versions()` and `seq_apply()` drop `or a in self.tombs`; in `Audit.check_one` drop the `valid_tomb` branch.
Test: T1 (a) 40 / 40 to 0 / 40, (b) 19 / 300 to 0 / 300; `fable_fuzz.py honest_fix 0 300`: 97 seeds to 1, stock still
300 / 300, landed 134,364 against 134,219. The audit half is needed for (c) and cannot be tested without editing
`sim.py`. Cost: if an author's disk is wiped after a tombstone, its later pooled changes no longer land (outside L1).
Alternative that keeps them: the tombstone carries the abandoned change's own `after`, signed, and readiness follows
the chain to the nearest change that is not abandoned. Also strengthen `chaos.invariants` S5 to compare landing order
with creation order.

**F2.** Spec 4.1.7: "Resend pending versions, own tombstones and own suspicion notes for the current term while their
condition holds." Implementation: remove the `(term, 'posted')` memo or clear it on every resend tick; the ref is keyed
by term and member, so repeats are idempotent. Test: T2, 30 % loss, 12 / 20 to 20 / 20.

**F3.** Sign the lease record over `(leader, term, previous renewed value)` so a captured renewal cannot be applied
twice, and add to 4.3: "a renewal is valid only if its authenticated pusher is the leader; a renewal pushed by anyone
else is an illegitimate act by that pusher". Test: T3 with replay should return to about 4 s. Not implemented: it
needs a change in `World.remote_handle`.

**F4.** Spec 4.5: say who parks and when: "on every fetch the author parks each pending change older than 15 minutes,
whether or not it still applies; a parked change is withheld, not tombstoned, until its owner answers; the sequencer
skips versions whose signed creation time is older than 15 minutes". Add the "overdue" check to the invariants. Test:
T5 first block and `long` should show F-OVR 0.

**F5.** Record identity, not only name: each edit carries the id of the change that created the unit it touches (the
handoff's task 5 idea), and a rebuild abandons a change whose target was created by a different change than the one it
was written against. Test: T5 collision rows should show 0 landings on the other function and 10 abandoned or parked.

**F6.** Wrap `try_repair` and `repair_edits` like `check_one`: a commit that cannot be repaired mechanically is
escalated, never raised. Test: T10 `none` and `list` should report no crash.

**F7.** Spec 4.3: give distrust an end (for example, cleared when a majority-signed note says so, or after the machine
serves one legitimate term) and forbid self-distrust. In the simulator, apply skew to locally measured time only.

## 6. Residual risks that these fixes do not remove

1. Any member with push rights can push commits the audit accepts without holding the lease (F1c shows the audit never
   checks that the signer was the lease holder). After fix F1 that no longer breaks S5, but ordering fairness (4.2.3)
   remains unenforceable against a member.
2. A malicious sequencer or member can still land a tombstoned change (rule 4.1.10 accepts it), so "abandoned" is a
   request, not a guarantee. 21 such landings occurred in 300 honest fuzz runs through timing alone.
3. Tombstones are signed one by one; the "one bundle" rule of 4.1.5 is a transport convention that a relay can split.
   Not tested here.
4. Deposition needs a majority of members with waiting work (E-S2); F3's second row shows a stall that fix F2 does not
   cure. Fix F3 does.
5. Work on a wiped disk is lost without a record (4,882 changes in 600 chaos runs), and its pooled versions stay in the
   ref for ever.
6. Everything is simulation: function-level edits, an instant check, simulated signatures. The fixes were tested as
   instance patches on the simulator, not in an implementation.
7. Semantic conflicts that do not show as a changed base state or a failed check are invisible to every rule here.
