# Stress-test results: CLAN Code Sync Protocol v0.2, compute part

Status: results of steps 0 to 4 and 6 of `STRESS-PLAN.md` (plan sections 0 to 3 and 5), run on 2026-12-02. The model-driven personas (plan section 4, step 5) are not in this file. Everything here is simulation: `sim.py` at SHA-256 `a21944bf3ed8512eb5e11cc1ec6d70e29b63c33cefc70e32203c2926b924d4d6` (it has uncommitted changes; git commit `1a0d939`), unchanged during the campaign and checked before each suite. No existing file was edited, except that the line `stress_runs/` was appended to `research/sync-sim/.gitignore`. Nothing was committed.

## 1. What was run and how verdicts were made

| Suite | Runs | Pass | Soft fail | Hard fail |
|---|---|---|---|---|
| Calibration (step 1) | 80 | 80 | 0 | 0 |
| Edge suite (plan section 2) | 3031 | 2430 | 281 | 320 |
| Pressure suite (plan section 3) | 393 | 327 | 46 | 20 |
| Total | 3504 | 2837 | 327 | 340 |

- **Before any run:** thresholds were copied from the plan into `stress_thresholds.json`, and `stress_runs/PREREG.json` records its hash, the plan's hash and `sim.py`'s hash. No threshold value changed afterwards. Changes of case definitions, added cases and reduced seeds are in `stress_runs/AMENDMENTS.md` (7 items).
- **Step 1 gates:** instrumentation changes nothing (24 / 24 runs give the same head and statistics as the plain simulator); runs are reproducible (30 / 30 identical event hashes in a second process); workload W1 passed the calibration gate at the first attempt (pooled median 0.439 s, 95th percentile 2.636 s over 40 calm seeds).
- **Verdicts are computed by code** in each run (`verdict.json`: every check with value, limit and result) and, where a run must be compared with a control of the same seed, by `stress_report.py` (`SUMMARY.json`). *Hard* checks: no exception, safety invariants S1 to S6, liveness L1 to L3 after healing, the red-team checks (edge suite), no honest machine distrusted. *Soft* checks: the pre-registered numbers; a breach is something to classify. *Characterise*: no limit.
- **Citations** are `suite/case/seed` and line numbers of that run's `events.jsonl` (the field `n` of a line is its line number).
- **Reruns:** 667 runs did not pass. 360 of them were rerun twice each, in fresh processes, from their manifests: every failing run except seeds 3 to 8 of the two bulk families E-X4 and E-H3 (307 runs that differ from the rerun ones only by seed). 360 / 360 gave the same head commit id, the same verdict and the same SHA-256 of `events.jsonl` both times. A first pass had 8 mismatches, all in `E-D1@abort`, caused by a harness line number stored in one event; those runs were redone (`AMENDMENTS.md` item 7).
- **Classes** are the seven of plan 5.2: protocol bug, spec gap or ambiguity, reference implementation bug, harness artefact, documented limit, model quality (not used here), inconclusive. For questions Q1, Q2, Q4 and Q5 the maintainer's answer decides the class, so those findings are filed as spec gaps with both readings.
- **Who evaluated:** the same agent that wrote the plan and made the pilot probes, so it has a stake in PO-1 to PO-3. Each finding therefore states the strongest explanation as a harness artefact and the test that was run against it. Pilot numbers from the plan are not used anywhere below.
- **Weak spots of this evidence:** a simulator, not a deployment; 8 seeds per edge point and 2 to 5 per pressure point; the check is "every call resolves", not a build; attacks are scripted, not adaptive.

## 2. Findings, most severe first

| # | Finding | Kind | Class | Seen in |
|---|---|---|---|---|
| F1 | A version whose `after` names someone else's change: an honest sequencer commits what the audit rejects and is distrusted by all; with the pre-receive hook the same message stops all landings | Safety (S4), then liveness | Spec gap (Q4); reference implementation bug under one reading | 24 / 24 runs; hook variant 8 / 8 |
| F2 | Malformed input: one message from a non-member crashes every receiver; one malformed signed version in the pool crashes every sequencer for ever | Crash, then liveness | Reference implementation bug + spec gap | 18 crashing variants, 8 / 8 each |
| F3 | Renewing the 4 s reservation removes 87 to 99% of honest landings and gets honest sequencers deposed | Liveness | Protocol bug (liveness; the spec text permits it) | 12 attack points up to a 4.1 s period, 5 to 8 of 8 seeds each |
| F14 | Slow checks: a batch whose checks exceed 10 s never lands (reading A); checks of 60 s get every sequencer deposed and nothing lands (reading B) | Liveness | Spec gap (Q3 and the fixed 45 s) | P4: 5 / 5 and 3 / 3 seeds |
| F8 | A crash between two tombstones of a cascade lets a dependent change land bound to another author's function | Safety of rule 4.1.5 | Reference implementation bug | 8 / 8 |
| F4 | A sequencer that keeps its lease and does nothing is never replaced unless a majority of all members have their own work waiting | Liveness | Spec gap (Q5) | 56 / 56 runs of 7 points |
| F6 | The git server's clock stepping back during a takeover gets the honest new sequencer distrusted for good | Safety of blame (X2) | Spec gap (Q2) | 8 / 8, forced timing |
| F7 | A fast clock leads to permanent distrust; nothing clears distrust. Also present in 8 of 20 seeds of the existing chaos suite, unnoticed | Availability | Spec gap | 40 / 40 runs at x2 and above |
| F5 | Suspicion notes never stop counting within a term: a sequencer that works again is deposed | Liveness (churn) | Spec gap (extends limit 7.7) | 16 / 16 |
| F13 | 10% loss towards git already misses the wait limits at the standard load; at 30% the median wait is over two minutes and 36 to 49% of changes are abandoned | Liveness / capacity | Documented limits 7.3, 7.4, measured; corrects spec section 6 | 18 / 18 runs |
| F12 | Round trip longer than the lease: nothing lands, nobody takes over | Liveness | Spec gap | 24 / 24 |
| F15 | Invalid direct pushes at 5 per second stop all honest work; 501 of 601 end with a human | Liveness under attack | Documented limit 7.2, measured | 3 / 3 |
| F9 | Parking: a change older than 15 minutes is parked only if it needs a rebuild; otherwise it lands or waits for ever unasked | Rule 4.5 | Spec gap (Q1) | 16 / 16 |
| F16 | Offline work is mostly thrown away on return (50 to 61% abandoned; 62 to 80% parked after a 20-minute outage) | Usability | Characterisation | 11 / 11 |
| F17 | Side refs grow linearly without bound; unlandable entries are served and resent for ever | Resource | Documented limit 7.8, measured | 4 runs + floods |
| F10 | Restart with a partly lost store: crash (pending lost) or false alarm (signatures lost) | Robustness | Reference implementation bug | 8 / 8 each |
| F11 | Replayed nonce with the same intent: false alarm; a real second edit is dropped silently | Rule 3 | Spec gap, low severity | 24 / 24 |

No run broke S1, S2, S3, S5 or S6. S4 breaks only in F1 (24 runs). In the 160 runs that ended with an uncaught exception (F2, F10) the invariants could not be evaluated. Where the protocol was not attacked or pushed past a documented limit, it held: see the passes in section 4 (lease thresholds 1,020 / 1,020, batches, reservation boundary, parking boundary, git-only mode, stale git reads, repairs, hook mode, n = 50).

### Details of each finding

Each finding: class by the rubric of plan 5.2, where it was seen, the evidence, the mechanism, the strongest alternative explanation and the test run against it, what was not tested, and a proposed fix as text (nothing was changed).

### F1. A version whose `after` names another author's change makes an honest sequencer commit what the audit rejects (pilot PO-1, reproduced)

- **Class:** spec gap (question Q4), with both readings below. Under reading 1 it is also a reference implementation bug.
- **Seen:** `edge/E-X3@foreign_landed`, `@foreign_pending`, `@foreign_tombstoned`: 8 of 8 seeds each fail S4, X2 and "no honest machine distrusted". Controls: `@control_none` (same version with `after = null`) 8 / 8 pass and the version lands as a valid commit; `@never_existed`, `@foreign_never`, `@self`, `@mutual` 8 / 8 pass (the version never becomes ready and stays in the pool for ever, 1 or 2 entries).
- **Evidence (seed 1):** `edge/E-X3@foreign_landed/1/events.jsonl` line 181: M5 injects `M5:x3a` with `after = M4:78d6b3387fe1`. Line 184: sequencer M1 pushes it. Lines 185 to 188: every machine raises "commit 7a1cbf8b9375 invalid (after not own change); blame M1". Line 249: M1 is deposed with a 3-note proof. At the end all five machines, M1 included, distrust M1 (`verdict.json`, `extra.distrust`).
- **Mechanism:** the audit refuses a commit whose `after` is not owned by the author (`sim.py` lines 165 to 166). The sequencer's readiness test (`ready_versions`, lines 981 to 994) and the receiver's `valid_version` (lines 557 to 562) only check the signature and that `after` has landed or has a tombstone. Spec 4.2.2 says "valid" without defining it; spec 4.1.8 does not list an ownership rule for `after` at all; section 3 defines `after` as "the author's previous change".
- **Reading 1** ("valid" in 4.2.2 means "would pass the full audit"): `sim.py`'s sequencer omits a check it must make. **Reading 2** ("valid" means correctly signed, and the audit applies only the clauses listed in 4.1.8): then `sim.py`'s audit is stricter than the spec and a foreign `after` would be a legal ordering constraint. Under both readings the current code lets one member get any honest sequencer blamed, distrusted and deposed with one message; a distrusted machine is deposed again every time it takes the lease.
- **Strongest alternative explanation (harness artefact):** the failure could come from the harness's checker and not from the protocol's own audit. Test: the same injection with the audit running as the server-side hook. Result, `edge/E-X3@foreign_landed_prereceive`, 8 / 8 seeds: the hook itself refuses the push (seed 1 line 184, `ok false, hook true`), so it is the protocol's audit. This run also shows something worse: the sequencer rebuilds the same batch and is refused again, 572 to 620 times per run; **no honest change lands in the 105 s after the injection (0 in 8 / 8 seeds, against 191 to 213 in the control)**; sequencers are deposed in turn (5 elections per run, lines 455, 731, 878) and the stall outlasts the healing, so the run fails L1. With the hook on, the same message is a denial of service for everyone.
- **Not tested:** any fix; n other than 5; the attacker being the sequencer; a foreign `after` that points at a change still being rebuilt.
- **Proposed fix (text only):** (1) spec 3 and 4.1.8: add the clause "`after` is null or a change id owned by the same author"; spec 4.2.2: define "valid" as "passes every clause of 4.1.8 on the tree it would create". (2) `sim.py`: `valid_version` refuses a foreign `after`; before pushing, the sequencer runs `Audit.check_one` on each commit it built and drops (and rejects) any version that fails. That makes S4 hold by construction. (3) Hook mode: when a push is refused by the hook, the sequencer must not resend the same batch; it should retry the commits one at a time and drop the one that is refused.

### F2. A malformed message crashes the machine that reads it; a malformed signed version in the pool crashes every sequencer for ever (pilot PO-3, reproduced and widened)

- **Class:** reference implementation bug, plus a spec gap (4.1.8 says a malformed *commit* is invalid, never a crash; nothing says so for versions, tombstones, notes, claims or peer messages).
- **Seen:** `edge/E-X4@*`, 8 seeds per variant.
  - Signed versions from a member, 12 of 12 variants raise an uncaught exception in 8 / 8 seeds (the pilot saw 5 of 7): `edits` an integer or null, a 2-tuple edit, a list or null as unit name, a list or dict as `after`, integer calls, an integer as new state, a nested list in calls, a list as `v`, and versions "1" and `'2'` of one change. Three controls (integer change id, missing `after` key, version not a dict) are refused cleanly, 4 / 4.
  - **New, not in the pilots: four unauthenticated messages from a non-member crash every receiver**, 8 / 8 each: `REJECT` with a list as change id, a message without a kind, `SUBMIT` without a version, `ABANDON` with an integer in `also`. Two malformed `CLAIM`s from a member do the same. Controls (garbage heartbeat, `CLAIM` from a non-member) are ignored, 4 / 4.
- **Evidence (seed 1):** `edge/E-X4@edits_int/1/events.jsonl` line 181 (injection), line 184: `TypeError: 'int' object is not iterable` at `sim.py:1063:seq_apply`. Other first lines of failure: `sim.py:993:ready_versions` (`after_is_list`), `sim.py:986` (`v_str_and_int`), `sim.py:503:receive` (`v_is_list`), `sim.py:26` (`calls_is_int`, `state_is_int`), `sim.py:15:apply_patch` (`edit_short_tuple`), the JSON encoder called from `sign_commit` (`unit_is_none`). Non-member messages: `edge/E-X4@msg_reject_cid_list_outsider/1` line 182, `sim.py:524:receive`; `msg_no_kind_outsider` `sim.py:498`; `msg_submit_no_ver_outsider` `sim.py:500`; `msg_abandon_also_int_outsider` `sim.py:515`; member `CLAIM` `sim.py:511`.
- **What happens after the first exception:** the simulator stops at an uncaught exception, so each variant was also run "contained": an exception stops only the machine that raised it and a supervisor restarts it 5 s later.
  - 11 of the 12 version variants: the poison is in every machine's durable pool and in the git pool (`poison_in_git_pool` true), so every machine that becomes sequencer crashes when it builds a batch. 26 to 29 crashes before healing and 37 to 43 after it, on all five machines; **0 honest landings between t = 50 s and t = 150 s in 88 / 88 runs, and each run ends with work that never lands (L1 fails)** (`edge/E-X4@edits_int_contained/1`: lines 184, 196, 212, 227, last crash at line 756, t = 297.6 s). The pool is add-only, so nothing in the protocol removes the poison.
  - `v_is_list` and the six message variants: each receiver crashes once (4 or 5 crashes per run), restarts, and work continues (173 to 226 honest landings in the next 100 s, no crash after healing). A sender who repeats the message can repeat the crash at will; a sustained stream was not run.
- **Strongest alternative explanation:** in a real deployment the exception might stop one request, one process or nothing (a typed parser would refuse most of these before they reach protocol code). The simulator cannot say which; the contained mode is one model of "one process dies". That part is unknown. What the runs do show: the reference code has no input validation on six message kinds, and one of the inputs survives restarts.
- **Harness artefact inside this case:** a suspicion note whose term is a list raises in the simulated git server (`sim.py:353`, `edge/E-X4@remote_suspect_term_list_member`, 8 / 8). A real git remote stores notes without reading them, so this says nothing about git; it does say that clients must validate notes they read.
- **Not tested:** a repeated stream of malformed messages; what a Rust implementation with typed decoding does; malformed lease writes; malformed commits beyond the existing `poison_commit` attack.
- **Proposed fix (text only):** spec 4.1: "A message, version, tombstone, claim or note that does not parse is dropped, never a crash, and is never stored or forwarded." Spec 3: say that the pool may be pruned of entries that fail validation. `sim.py`: validate the shape of a version in `valid_version` (types of `v`, `after`, `edits`, each edit), wrap `receive` so that a bad message is ignored, and make the sequencer skip (and record) a version that raises while it is applied.

### F3. Renewing the 4 s reservation stops almost all honest work (pilot PO-2, reproduced)

- **Class:** protocol bug, liveness only: machines that follow spec 4.2.3 ("each version gets this reservation once, and it is renewed only by a newer version") produce the stall. No safety invariant breaks and everything recovers when the attacker stops.
- **Seen:** `edge/E-H3@*`, 8 seeds per point, compared with `E-H3@control` of the same seed over t = 30 to 150 s (honest authors M1 to M4 only; table in `stress_runs/SUMMARY.json`, `cross.E-H3`).

| Attacker sends a new version every | Naming all functions | The 4 hot ones | One function |
|---|---|---|---|
| 1 s | 1.2% of control (0.4 to 3.3) | 6.0% (3.0 to 14.5) | 8.1% (3.0 to 58) |
| 3 s | 1.5% (0.8 to 3.6) | 5.8% (1.9 to 20) | 8.8% (3.4 to 83) |
| 3.9 s | 1.6% (0.8 to 3.9) | 4.8% (1.6 to 40) | 8.8% (1.6 to 76) |
| 4.1 s | 4.8% (2.8 to 8.2) | 9.1% (2.8 to 25) | 12.6% (2.8 to 80) |
| 6 s | 90% (79 to 100) | 96% (84 to 105) | 103% (82 to 125) |

  Values are the median share of honest landings, with the range over 8 seeds. The pre-registered criterion (at least 50% of the control) fails in 8 / 8 seeds for every "all" and "hot 4" point up to 4.1 s and in 5 to 7 of 8 for "one function". An honest sequencer was deposed in 6 to 8 of 8 runs at every failing point (about 2 elections and 5 to 8 suspicion notes per run, medians). At 6 s the attack has no effect.
- **Evidence (seed 1):** `edge/E-H3@p3_all/1/events.jsonl` lines 142 and 146 (the attacker's version is rejected as a conflict, which grants the reservation), lines 279 to 290 (honest members post "ready change waited 45 s"), line 296 (honest sequencer M1 deposed), line 444 (the next one deposed).
- **Mechanism:** a reservation blocks every change that was first seen later than the reserved one (`sim.py` lines 1063 to 1067). The attacker's change id never changes, so it stays the oldest; each newer version renews the reservation (lines 1080 to 1084). One blocked change also blocks its author's later changes through `after`, which is why naming a single function already removes about 90% of honest landings. The stall lasts until the period exceeds 4 s plus the sequencer's loop time, which is why 4.1 s still works.
- **Strongest alternative explanation (harness artefact):** the stall could come from the probe's unnatural "wrong base" patch and not from the reservation. Two tests. (a) `E-H3@p1_all_checkfail`, `@p3_all_checkfail`: the attacker's version applies cleanly when written and only fails the build check, as a careless honest agent's would: same result (1.2% and 1.5%). (b) `E-H3@p3_all_hold0`: the same attack with the reservation length set to 0: 107% of the matching control (93 to 116), no election. The reservation is the cause.
- **Not tested:** an attacker who also changes its change id; several attackers; honest agents with slow rebuilds that renew a reservation in good faith (P4 touches this). `P8@hold_*` repeats the attack for 300 s under W1.
- **Proposed fix (text only):** bound the reservation per change, not per version: a change may hold a function for at most 4 s in total (or two renewals) per head it was rejected against; a version that is rejected for the same reason as its predecessor earns nothing. Waiting caused by a reservation should not count towards the 45 s suspicion of the sequencer.

### F14. Slow checks: reading A of the 10 s deadline never lands a slow batch, and under reading B the 45 s rule deposes sequencers while they are checking

- **Class:** spec gap (question Q3 for the deadline; F5 for the 45 s rule). The plan's hypotheses H1 to H4, each with its result:
  - **H1 (reading A: throughput collapses once a batch's checks exceed 10 s): confirmed, with a nuance.** `pressure/P4@burst8_*`, 8 ready changes at once, 5 seeds. c = 1.2 s (batch 9.6 s): both readings land all 8 in 9.9 to 10.2 s, no timeout. c = 1.3 s (10.4 s): reading B 10.7 to 10.9 s; reading A 4 to 17 "step timed out" restarts and the batch lands after 32 to 179 s in 4 seeds and not within 180 s in seed 4. It is not a clean cliff, because a restart that happens to fall just after the push was sent still lets that push through. c = 2 s (16 s): reading A never lands anything (0 of 8 in 5 / 5 seeds, the run fails L1; `pressure/P4@burst8_c2_readingA/1/events.jsonl`), reading B 16.4 to 16.5 s. With single commits the same happens at c = 10 s: `P4@c10_readingA` lands 0, 1 and 1 of 17 to 26 changes.
  - **H2 (the 45 s rule deposes working sequencers once waiting exceeds 45 s): confirmed, and stronger than expected.** `P4@c60_readingB`, 3 / 3 seeds: 0 of 16 to 25 changes land in 2,400 s; 88 to 89 elections, 355 to 356 suspicion notes. A check of 60 s cannot finish before three waiting members have posted their notes, the new sequencer starts the check again, and so on. `P4@c10_readingB`: one seed of three collapses the same way (5 of 24 landed, 17 depositions; five changes were ready together at the start, a batch of 50 s), the other two land everything with 2 and 5 notes. `P4@c300_readingB`: seed 1 lands nothing; seed 2 lands 8 of 16. The depositions are not counted as "of a working sequencer" by the metric of section 3.1 (a push in the previous 10 s), because a sequencer that is checking has not pushed; they are depositions of a sequencer that was doing its job.
  - **H3 (the 4 s reservation is void once a rebuild takes longer than 4 s): consistent, small numbers.** Share of rejected versions whose successor was submitted within 4 s: 157 of 175 at c = 0; 70 of 78 at c = 0.5 s; 24 of 25 at c = 1.2 and 1.3 s; 10 of 11 at c = 2 s (reading B); 0 of 10 at c = 10 s and above (both readings). By construction a rebuild that costs c >= 4 s cannot use the reservation.
  - **H4 (parked share above 0 at c = 300 s): confirmed in the one seed where anything moved.** `P4@c300_readingB/2`: 8 of 16 changes parked, 8 landed after about 10,290 s. Seed 1 and both seeds of reading A: nothing lands and nothing is parked (parking happens only inside a rebuild, F9).
- **Below c = 2 s** (50% load, both readings, 3 seeds each): no election, no note, nothing parked, p95 4.6 to 7.0 s at c = 0.5 to 1.3 s and 8.9 to 18.4 s at c = 2 s, all within `20 c + 5 s`. The audit-lag model (each machine pays c per commit) stays under 4 commits behind.
- **Harness note:** every machine's first change is created within seconds of t = 0, so five changes become ready together at t = c. That is what puts 3 waiting members in place at c = 60 s. In a real team the same needs three people waiting at once, which a 60 s check makes ordinary.
- **Strongest alternative explanation:** `SlowMachine` puts the check in the wrong place. It delays the push by c per commit of the batch and the author's submit and rebuild by c. If a real sequencer checked the commits of a batch in parallel the batch would cost c, not k x c; the collapse would then start at c = 10 s (reading A) and 45 s (reading B) instead of at `c x batch`. The mechanism stays.
- **Not tested:** parallel checks; c between 2 and 10 s; loads other than 50% of 1 / c.
- **Proposed fix (text only):** answer Q3 with reading B (the deadline covers network steps, not the check). Make the suspicion threshold relative to progress: a sequencer that is renewing and has announced "checking batch of k since t" is not suspected until `45 s + k x measured check time`. Parallel checking (limit 7.4) reduces but does not remove this.

### F8. A crash between the two tombstones of a cascade lets the dependent change land bound to another author's function

- **Class:** reference implementation bug (spec 4.1.5 forbids it; spec 4.4 says rebuilds are re-derived from the store and git after a restart).
- **Seen:** `edge/E-D1@abort`, 8 / 8 seeds violate red-team check X4; `E-D1@control` (same scenario, no crash), 8 / 8 pass (the dependent is abandoned).
- **Evidence (seed 1):** `edge/E-D1@abort/1/events.jsonl` line 6 (M3 abandons its `shared.h` add, "target gone", because M2's `shared.h` landed first), line 8 (the process dies before the dependent's tombstone), line 9 (restart), line 10 (the first tombstone reaches git alone, `bundle 1`), line 11 (M3's dependent change lands, calling M2's `shared.h`).
- **Mechanism:** the set of "functions my abandoned changes were going to create" is a local variable of one `rebuild()` call (`sim.py` line 783). After the restart the dependent still applies cleanly and passes the check, so no rebuild is triggered and nothing recomputes the set.
- **Strongest alternative explanation (harness artefact):** a real store would write both tombstones in one transaction, so the crash point does not exist. The spec asks for one *message* per cascade, not for an atomic store write, and the simulator's `rebuild()` cannot be interrupted at all, which is why the harness aborts it. The control shows the abort is the only difference. Not run: a crash before the first tombstone (expected to be safe, the whole rebuild repeats).
- **Not tested:** cascades three or more levels deep; a cascade of tens of changes; a crash during parking.
- **Proposed fix (text only):** spec 4.4: "after a restart, a pending change whose `after` is one of the author's own tombstoned changes is checked against rule 4.1.5 using that change's stored patch"; and require the tombstones of one cascade to be stored atomically. `sim.py`: derive `dead` from the store (own tombstones whose pool entry created a function) instead of from the running loop.

### F4. A live sequencer that does nothing cannot be replaced unless a majority of all members have work of their own waiting

- **Class:** spec gap (question Q5); both readings were run.
- **Seen:** `edge/E-S2@k1_readingA` and `@k2_readingA` (1 or 2 of 5 members have a change waiting): not replaced in 300 s, 8 / 8 seeds each; 1 or 2 notes exist. `@k3_readingA`: replaced after 46.6 to 47.9 s, 8 / 8. Same cause elsewhere: `E-M1@n2_censor` (majority is 2, one voter) never replaced, 8 / 8; `E-M1@n4_censor_collude` (one member withholds its note) never, 8 / 8; `E-M3@off2_censor` and `@off3_censor` (2 or 3 of 5 members switched off) never, 8 / 8 each; `E-P2@censor`: a change waits 1,001 s behind a silent sequencer, nobody is asked and nothing is parked, 8 / 8.
- **Evidence (seed 1):** `edge/E-S2@k1_readingA/1/events.jsonl` line 2 (M1 stops sequencing at t = 30 s), line 4 (M3 posts the only note at 75.7 s), line 7 (still M1 at t = 330 s when the harness ends the stall).
- **Reading A** (spec 4.3 as `sim.py` implements it: a member posts a note when *its own* oldest ready change has waited 45 s): the outcome above. **Reading B** (a member posts a note when *any* ready change it has seen in the pool has waited 45 s; implemented in the harness, `StressMachine.check_progress`, not in `sim.py`): `@k1_readingB` and `@k2_readingB` replaced after 46.8 to 48.0 s, 8 / 8, four notes each.
- **Strongest alternative explanation:** the stall might end by itself through lease expiry. It cannot: the silent sequencer keeps renewing (that is the case being tested); when it stops renewing, `E-M3@*_kill` shows replacement in 3.6 to 5.8 s.
- **Not tested:** reading B under chaos or with a slow honest sequencer (it posts more notes, which interacts with F5); membership below a majority reachable is untested for reading B (2 of 5 off still cannot reach 3 notes if the censor does not vote).
- **Proposed fix (text only):** let any member vouch for any ready change it can see (reading B), and say what a team of 2, or a team with a majority unreachable, should do (for example: after 2 x 45 s, the waiting member escalates to its owner).

### F6. If the git server's clock steps back while a takeover is in flight, the honest new sequencer is judged illegitimate and distrusted for good

- **Class:** spec gap or ambiguity (question Q2: what "server-reported age" is and which clock the legitimacy rule reads). One forced timing, minimised to two actions (kill the sequencer; step the clock when the takeover request arrives), mechanism named.
- **Seen:** `edge/E-C2@race_-60`, 8 / 8 seeds fail X2 and "no honest machine distrusted".
- **Evidence (seed 1):** `edge/E-C2@race_-60/1/events.jsonl` line 267 (M1 killed at 60.0 s), line 278 (server clock steps by -60 s at 63.92 s, as M2's takeover request arrives; M2 had seen a lease age above 3 s), line 279 (takeover recorded with `at - prev.renewed = -56.19 s`), lines 280 and 283 (every machine, M2 included: "M2 took the lease while M1's was live"), line 316 (M2 deposed).
- **Mechanism:** legitimacy is `cur.at - prev.renewed > lease`, two server timestamps (`sim.py` line 849). A backward step between the two makes a real expiry look like a live lease.
- **Strongest alternative explanation (harness artefact):** the harness's clock emulation could be wrong in general. Tests: the same steps not in flight. `E-C2@alive_*` (32 runs) and `@dead_*` (32 runs): no alarm, no distrust; with the sequencer dead and the clock stepped back, the members wait and depose by suspicion after 46 to 49 s. `@race_+60`: 8 / 8 pass. Only the backward step inside the takeover window fails. The window is one round trip wide, so the natural rate is low; the consequence is permanent (F7).
- **Not tested:** E-C3 (lease stamp written by the holder's clock), small steps of a few seconds, NTP slew instead of a step.
- **Proposed fix (text only):** answer Q2 in the spec. If the server's clock is used, the legitimacy check needs a tolerance for server clock steps (for example: a takeover is also legitimate when no renewal of the previous term is recorded after the taker's own fetch), and distrust needs a way to be cleared.

### F7. A machine with a fast clock takes the lease early and is then distrusted for ever; nothing clears distrust

- **Class:** spec gap (4.3 says an illegitimate taker is distrusted; no rule ends it). Harness note: the simulator multiplies the whole lease age, including the server-reported part, by the clock factor, which overstates a real clock error; the factor at which it starts is therefore not a real-world number, the mechanism is.
- **Seen:** `edge/E-C1@x2`, `@x3.7`, `@x3.8`, `@x4`, `@x10`: M2 is distrusted by the others at the end of 8 / 8 runs each, and still after healing and 150 s of quiet; `@x0.2` to `@x1.1`: never. While the sequencer was alive an early takeover happened only at x3.7 and above (0 or 1 per run; up to 3 at x10); at x2 it happens when the sequencer dies (M2 takes the lease 1.9 to 2.7 s after the kill, before the 3 s have passed). Also in the unchanged chaos suite: in 8 of 20 seeds of `chaos.run_fuzz` (0, 3, 4, 8, 9, 11, 13, 17) the chaos action "clock x3.0" ends with a machine distrusted (`stress_runs/SELFTEST.json`, `_selftest/fuzz_instr/0/events.jsonl` lines 228 and 1149 to 1168). The existing checker does not look at distrust, so the 600 / 600 chaos result never showed it (`AMENDMENTS.md` item 1).
- **Evidence (seed 1):** `edge/E-C1@x2/1/events.jsonl` line 83 (M2's clock set to x2), line 376 (sequencer killed at 80.0 s), line 381 (M2 takes the lease at 81.96 s, lease age 1.82 s), lines 382 to 397 (M2, M3, M4, M5: "M2 took the lease while M1's was live"), line 416 (M2 deposed with 4 notes).
- **Consequence measured:** a distrusted machine that takes the lease is deposed at once (`E-C1@x3.8/1`, `extra.after_kill`: M2 takes at 1.86 s, M3 deposes it at 2.75 s with 4 notes). The team has one sequencer candidate fewer until a human intervenes.
- **Strongest alternative explanation:** distrust is the designed reaction to an illegitimate takeover, so this is working as intended. For a single event, yes. The gap is that it is permanent for an honest machine whose clock was wrong once, and that F1 and F6 produce the same permanent state without any clock fault.
- **Not tested:** real clock error models; a rule for clearing distrust.
- **Proposed fix (text only):** distrust for an early takeover expires (for example after N legitimate terms) or is cleared by a signed majority; a candidate must not scale the server-reported age by its own clock.

### F5. Suspicion notes are never withdrawn within a term, so a sequencer that works again is deposed

- **Class:** spec gap (4.3 does not say when a note stops counting). Related to documented limit 7.7, which calls the notes "harmless but noisy"; these runs show they are not harmless.
- **Seen:** `edge/E-S3`, 8 / 8 seeds: three stalls of 46 s, 400 s apart, each seen by a different single author; the third note completes a majority and the sequencer is deposed 0.9 to 2.0 s after it resumed; in 7 of 8 seeds it had landed a change within the previous 10 s. `edge/E-S1@d46`, 8 / 8 seeds: the sequencer resumes at t = 76.0 s, pushes twice, and is deposed at 76.9 s.
- **Evidence (seed 1):** `edge/E-S3/1/events.jsonl` lines 4, 12, 20 (notes at 145.6 s, 545.7 s, 945.8 s, all for term 1), line 24 (M1 lands M4's change at 946.3 s), line 31 (M1 deposed at 946.9 s with a 3-note proof). `edge/E-S1@d46/1`: line 275 (resumes), lines 278 and 284 (two pushes), line 289 (deposed).
- **Strongest alternative explanation:** the deposition is harmless because the next sequencer simply continues. Partly true here (the cost is one election). It stops being true when the wait is caused by something a new sequencer cannot remove: see F3 (the attacker gets honest sequencers deposed in turn) and F14 (slow checks: nothing ever lands).
- **Not tested:** how often this happens in an ordinary day (P3 counts it), any expiry rule.
- **Proposed fix (text only):** a note counts only while its author's change is still waiting (the author withdraws it, or the note names the change id and stops counting once that id has landed), or notes expire after a multiple of the 45 s.

### F13. Sustained loss on the path to git collapses throughput at the standard load; the spec's "8.7 s at 60% loss" does not carry over

- **Class:** documented limits 7.3 and 7.4, measured, plus a correction to spec section 6 (its per-fault medians come from short loss episodes inside chaos runs). Soft thresholds, pre-registered: all fail.
- **Seen:** `pressure/P6@loss_all_*` and `@loss_git_*`, 3 seeds each, 580 s of loss at 2.5 changes/s.

| Loss towards git | Median wait | 95th percentile | Changes abandoned | Elections per run |
|---|---|---|---|---|
| 10% | 7.5 to 12.5 s | 24 to 32 s (limit 15) | 7 to 13% | 0 |
| 30% | 128 to 197 s | 262 to 347 s (limit 15) | 36 to 49% | 0 to 4 |
| 60% | 208 to 317 s (limit 15); 56 to 63 landings in 580 s | 483 to 548 s | 51 to 60% | 0 to 8 |
| 80%, 95% | 0 to 5 landings in 580 s | | 49 to 63% | 0 to 9 |

  Loss on every link and loss towards git only give the same picture; loss between peers only does nothing (section 4.12). So the cause is the git path. Hard checks pass in all 30 runs: everything lands or is abandoned after healing.
- **Mechanism (by reading the event logs, not proven by a controlled test):** each batch needs a fetch and a push; a lost request or reply costs a 2 s timeout plus a 0.5 s pause, and an author lands at most one change per batch (E-B2). At 10% loss about a third of the batches hit a timeout, so each author gets fewer batches per second than it creates changes. The queue then feeds itself: a rename that lands invalidates every queued edit of that function ("target gone": 458 to 612 of about 1,500 changes at 30% loss, `metrics.json`, `fate.abandoned`), and each rebuild re-versions the author's whole chain (4.0 versions per landed change at 30% loss against 1.2 calm).
- **Strongest alternative explanation:** this is only "offered load above capacity" and says nothing about loss handling. Test: the same loss at a fifth of the load (`P6@loss_git_10_light`, `@loss_git_30_light`, with `@no_loss_light` as control). Result (3 seeds each): without loss the light load has a median wait of 0.34 s and a 95th percentile of 0.6 to 1.4 s. With 10% loss: 1.0 to 1.3 s and 5.4 to 6.5 s, inside the limit, 1% abandoned. So at 10% the long waits at the standard load are queueing. With 30% loss: median 10 to 16 s, 95th percentile 33 to 45 s, still outside the limit in 3 / 3 runs with no backlog to blame (2 to 4% abandoned, no election). At 30% the cost is in the retries themselves. The alternative explanation holds for 10% and not for 30%.
- **Not tested:** loss with the stock workload; retry policies; a sequencer that pipelines fetch and push.
- **Proposed fix (text only):** let a successor ride in the same batch as its predecessor (question raised by E-B2); retry a lost fetch or push sooner than the general RPC timeout when the measured RTT is small; state in section 6 that the per-fault medians are for episodes of a few seconds.

### F12. When the round trip to git is longer than the lease, nothing lands and nobody takes over

- **Class:** spec gap (the spec gives no relation between lease length, renewal period and round-trip time). The plan expected a stall only above 2 x lease.
- **Seen:** `edge/E-R1@lat2.9` (RTT 5.8 s, lease 3 s, 2 x lease 6 s), `@lat3.1` (6.2 s), `@lat5.0` (10 s): 0 landings in 150 s in 8 / 8 seeds each, 0 elections, 116 to 165 "lease not renewed in time" step-downs per run; all invariants hold and everything lands after the latency is removed. At RTT 3.0 s (`@lat1.5`) work continues with 0 or 1 step-down.
- **Mechanism:** rule 4.2.1 stops a sequencer whose last *confirmed* renewal was sent more than 2 x lease ago. A renewal is confirmed one RTT after it was sent and renewals go out every 0.5 s, so the newest confirmed one is RTT to RTT + 0.5 s old: above 6 s as soon as RTT exceeds 5.5 s. The server-side lease never expires (the renewals do arrive), so no one else takes over either, and the sequencer resumes and steps down in a loop.
- **Not tested:** RTT between 3.0 and 5.8 s; a lease scaled with RTT.
- **Proposed fix (text only):** state a minimum lease as a multiple of the measured RTT (for example lease >= 4 x RTT, adapted like the timeouts), or measure the fencing age from when the renewal was *accepted* by the server (returned in the reply).

### F15. A member pushing invalid commits faster than about one per second stops all honest work, and most of its commits end with a human

- **Class:** documented limit 7.2 (push credentials are the trust boundary), measured.
- **Seen:** `pressure/P8@push_*`, 3 seeds, 120 s of direct pushes by M5, each tampering with a different function. Honest landings in the attack window against the baseline of the same seed: 0.1 pushes/s: 86 to 105% (limit: at least 30%); 1/s: 37 to 63%; 5/s: 0% in 3 / 3 seeds. Detection by every live machine: 95th percentile 2.0 to 3.6 s (limit 10 s) at every rate. Repair: at 0.1/s all 13 repaired, the last 0.3 to 2.6 s after the attack; at 1/s 116 to 121 of 121 repaired, up to 5 escalated; **at 5/s only 100 of 601 repaired and 501 escalated to a human**, the last one 142 to 158 s after the attack ended (limit 60 s).
- **Mechanism:** repairs are pushed one at a time, and nothing else is sequenced while an invalid commit is open (4.1.6, 4.2.9). A repair is possible only if the function is unchanged since; the attacker's next commit on the same function arrives first. S3 still holds (the head passes the check) and S6 holds (all detected, all repaired or escalated).
- **Not tested:** the pre-receive hook under this attack (E-K1 shows it refuses such pushes); revoking credentials.
- **Proposed fix (text only):** none in the protocol; this is the case for running the audit as a hook. The spec could say so more strongly than "to prevent ...".

### F9. Parking: a change older than 15 minutes is parked only if it happens to need a rebuild

- **Class:** spec gap (question Q1): the spec text and the simulator disagree.
- **Seen:** `edge/E-P2@clean`, 8 / 8: a change that returns after 950 s and still applies lands at age 951.8 s, not parked, owner not asked. `edge/E-P2@censor`, 8 / 8: a change waits behind a silent sequencer, at age 1,001 s it is still pending, not parked, nobody asked; it lands when the sequencer works again. Evidence: `edge/E-P2@censor/1/events.jsonl` line 2 (submitted at 10.0 s), line 3 (its author's only note), line 8 (lands at 1,011.2 s). In the other direction, `edge/E-P4`: after a 20-minute git outage 62 to 80% of 50 pending changes are parked, and the simulator parks by writing a tombstone, so that work is gone unless the owner redoes it.
- **Reading 1** (spec 4.5 literally): every change older than 15 minutes is parked and its owner asked; then `sim.py` misses both E-P2 cases. **Reading 2** (as `sim.py`): only a change that needs a rebuild after 15 minutes is parked; then 4.5 should say so, and L1 needs a rule for a change that can neither land nor be rebuilt (F4).
- **Not tested:** what "asked" means for the owner (the simulator abandons); parking without a tombstone.
- **Proposed fix (text only):** decide Q1. Suggested: parking is a state, not a tombstone; a parked change keeps its id and can be released by its owner; age is checked on a timer, not only inside a rebuild.

### F16. Work done offline is mostly thrown away on return

- **Class:** characterisation of rules 4.1.5 and 4.5 under workload W1 (10% of changes are renames). Not a defect of the rules; a cost the spec does not state.
- **Seen:** `pressure/P7@monday_20x50`, 3 seeds: of 1,000 changes written by 20 machines while offline, 39 to 50% land; 37 to 47% are abandoned because their function was renamed by someone else's offline work, 13 to 17% because they depended on an abandoned change. `edge/E-P4`, 8 seeds: after a 20-minute git outage 62 to 80% of 50 pending changes are parked (and tombstoned). `pressure/P6@loss_*_30`: 36 to 49% abandoned. `P1b` at n = 35 and 50: 26% and 31% abandoned.
- **Not tested:** a workload with fewer renames; real diffs, where a rename does not always invalidate an edit.
- **Proposed fix (text only):** a rename could carry a forwarding entry so that a queued edit of the old name can be rebuilt onto the new one; parking should keep the work (F9).

### F17. Side refs grow without bound, linearly; unlandable entries are served and resent for ever

- **Class:** documented limit 7.8, measured. The growth is linear, as the limit says. Two parts are new: the cost per entry, and that entries which can never land or be collected keep costing traffic.
- **Seen:** `pressure/P3@1h` (3 seeds), `P3@3h` (1 seed), W1 at 2.5 changes/s with office-day faults: all hard and soft checks pass (4 / 4 runs).

| After | Pool entries (bytes) | Tombstones (bytes) | Lease log | Largest local pool | Most pool entries one fetch returns |
|---|---|---|---|---|---|
| 1 h (3 runs and the first hour of the 3 h run) | 9,789 to 10,435 (3.5 to 3.7 MB) | 150 to 186 (10 to 12 kB) | 2 to 4 | 9,931 to 10,531 | 67 to 95 |
| 2 h (1 run) | 20,650 | 326 | 3 | 20,894 | |
| 3 h (1 run) | 30,599 (11.1 MB) | 477 (31 kB) | 7 | 30,970 | 75 |

  Growth is linear: about 10,200 pool entries (3.7 MB) and 160 tombstones (10 kB) per hour, which is 1.2 pool entries and about 440 bytes per landed change. Projected to a 40-hour week at this load (9,000 changes per hour, more than a real team makes): about 410,000 pool entries and 150 MB in the pool ref, and every machine holds a local pool of the same size. Service does not drift: 95th-percentile wait in the last ten minutes over the first ten 0.95 to 1.10 (limit 1.5), message rate 0.96 to 1.00 (limit 1.3), a fetch returns at most 95 pool entries (limit 500), nothing parked, nothing overdue, no deposition of a working sequencer, 1 to 3 elections per hour. What does degrade is the reference code: 84 to 95 s of wall time for a 1 h run, 755 s and 297 MB for the 3 h run, because each batch scans the whole local pool. A side observation in `sim.py`: each machine's table of timed-out requests (`late`, lines 552 to 553) is never pruned and reached 1,225 entries in 3 h.
- Floods (`pressure/P8@flood_*`, section 4.12): one member adds 2.1 to 2.3 kB per second to the pool with versions that can never land, 0.59 kB per second of tombstones, 0.54 kB per second of notes, and the pool and tombstone entries are returned by every fetch from then on. `edge/E-S4`: 525 kB of notes from one burst. `edge/E-X3`: one unlandable version per attack stays in the pool.
- **Not tested:** any garbage-collection rule (HANDOFF task 7); the 8 h run.
- **Proposed fix (text only):** collect a pool entry once its change has landed or has a tombstone (that alone removes almost all of the growth: the pool entries a fetch has to return stay under 100); bound what one member may add per term for tombstones of unknown ids and notes of other terms; drop pool entries that have been unlandable for longer than the parking time.

### F10. A partly lost local store crashes the restarted machine or raises a false alarm

- **Class:** reference implementation bug (spec 4.4: pending work is re-derived from the store and git). A crash that is not PO-3.
- **Seen:** `edge/E-D2@pending` (pending versions lost, order list kept), 8 / 8 seeds: `KeyError` at `sim.py:749:on_fetched` on the first fetch after the restart (`edge/E-D2@pending/1/events.jsonl` lines 269, 308, 311). Contained (`@pending_contained`, 8 / 8): two crashes, then the machine recovers and both pending changes land (they were still in the pool). `edge/E-D2@sigs` (own signatures lost), 8 / 8: "own change landed with a foreign signature" for changes that are the machine's own (lines 311, 312); nothing is lost. `@order`, `@tombs`, `@pool`: 8 / 8 pass, nothing lost, nothing landed twice.
- **Strongest alternative explanation:** a real store is one database and cannot lose one table. Possibly; the test is about what the spec promises after a restart, and the answer for two of five parts is a crash or a false alarm.
- **Not tested:** corrupted (not missing) entries; loss of the pool together with the order list.
- **Proposed fix (text only):** on restart, rebuild `pending` from the order list and the pool; treat a signature as "own" when it verifies under the machine's own key, not when it is in a local list.

### F11. A replayed nonce with the same intent reuses the landed id: false alarm, and a real second edit is dropped silently

- **Class:** spec gap, low severity (it needs a restored snapshot that replays the machine's randomness and an identical intent).
- **Seen:** `edge/E-X6@same_intent`, `@same_intent_quiet`, `@same_intent_overwritten`: 8 / 8 seeds each raise "own change landed with a foreign signature" and fail check X1. In the quiet variant the replay is a no-op and the function has the intended body at the end (so X1 is a false positive of the checker there, class *harness artefact*; the alarm is real). In the overwritten variant another member edited the function between the original and the replay: the replayed edit is treated as already landed and the function keeps the other member's body in 8 / 8 seeds (`replayed_edit_in_final_tree` false), with no tombstone and no parking record. `@different_intent` (the existing red-team case): the second change lands in 8 / 8; the two soft failures (seeds 5 and 7) are a *harness artefact* of this campaign's check, which looked for the function name after the stock workload had renamed it (the id lands at `events.jsonl` line 246 and line 255).
- **Mechanism:** the id is a hash of secret, nonce and intent (spec 3). The intent does not include the base state, so "set f to X" before and after someone else's edit is the same id.
- **Not tested:** how likely a replayed nonce is in practice.
- **Proposed fix (text only):** include the base state (or the parent commit id seen when the change was written) in the hashed intent; recognise own signatures by verification (as in F10).

## 3. Where the results contradict the plan's own expectations

Reported with the same weight as the confirmations (plan 5.3 rule 8).

| Plan expected | Result | Where |
|---|---|---|
| PO-3: crashes in 5 of 7 variants | 12 of 12 version variants crash, and so do 6 message variants; 3 + 4 controls are refused cleanly | F2 |
| PO-2 stops when the period exceeds 4 s | It still works at 4.1 s (4.8% of control); it stops at 6 s | F3 |
| E-L4: a lease of 1 s or less causes continuous elections | No: 0 or 1 spurious election per minute at 0.5 s, none at 1 s (8 seeds each) | 4.2 |
| E-L4: at lease 300 s a dead sequencer is replaced only by expiry | It is replaced after 47 to 56 s by majority suspicion, because members had work waiting | 4.2 |
| E-L2: the new sequencer is the first live member | In 3 of 128 runs the second live member took the lease, inside its own threshold; the spec allows it | 4.2 |
| E-R1: a stall only when RTT exceeds 2 x lease | Nothing lands already at RTT 5.8 s (lease 3 s) | F12 |
| E-S1: no suspicion note when the stall is under 45 s | 3 of 8 runs at 44 s have 1 or 2 notes: the rule counts the change's total wait | 4.7 |
| E-S1: the next in line deposes | Only in 3 of 16 runs; the spec does not say who | 4.7 |
| E-M3: deposition impossible with 3 or more of 5 members off | Already impossible with 2 off (the censor does not vote) | F4 |
| E-D1 hypothesis: fails | Confirmed, 8 / 8 | F8 |
| H1: collapse between c = 1.2 and 1.3 s with full batches (reading A) | Confirmed, but gradual at 1.3 s (lands after 4 to 17 retries); total at c = 2 s | F14 |
| H2: the 45 s rule deposes working sequencers | Confirmed and worse: at c = 60 s nothing ever lands | F14 |
| H3: the reservation is void when a rebuild takes longer than 4 s | Consistent (0 of 10 rebuilt in time at c >= 10 s) | F14 |
| H4: parked share above 0 at c = 300 s | Confirmed in 1 of 2 seeds (8 of 16); in the other nothing moves at all | F14 |
| P5: with a 15 s reaction large refactors do not land and are parked | They land in 104 / 104 runs within 46 s; nothing parked. The simulator's rebuild is never stale, so this does not settle the question | 4.12 |
| P6: loss up to 30% keeps p95 under 15 s; 60% keeps the median under 15 s | Both fail in every run at the standard load | F13 |
| P1b: the largest n with p95 <= 10 s is at least 20 | Holds (2 seeds); the knee is between 35 and 50 | 4.12 |
| P3: served pool at most 500, no drift | Holds: at most 95 entries; last ten minutes over first ten: p95 0.95 to 1.10, message rate 0.96 to 1.00 | F17 |
| Cost: edge suite about 20 CPU-minutes, pressure about 2.5 CPU-hours | Edge 132 run-minutes (E-K1 alone 78); pressure 48 after the cuts | 6 |

## 4. Every test: what it tests, what is measured and why, how it runs, what came out

Common to all edge cases unless a row says otherwise: 5 machines, the simulator's stock workload (one change per 2 s per machine, half aimed at four hot functions), the perturbation between t = 20 s and t = 150 s, then everything is healed, new work stops, and 150 s of quiet follow. After the quiet period five hard checks run in code: no Python exception; `chaos.invariants` safety part (S1 to S6); its liveness part (L1 to L3); `redteam.rt_invariants` (X1, X2 and scenario checks); no honest machine distrusted. Seeds are 1 to 8 (8 runs per point), 1 to 20 for the E-L1 sweep. "Pass 8 / 8" below means all checks of all 8 runs.

### 4.1 Self-test and calibration (step 1)

**Self-test (`stress_runs/SELFTEST.json`).** *Tests* whether the harness itself can be trusted. *How:* (a) `chaos.run_fuzz(seed)` is run on a plain world and, line for line, on an instrumented world (event log, subclassed machine, replaced network layer), seeds 0 to 19, plus seeds 0 to 3 with the red-team module loaded; (b) 30 runs of four kinds are each run twice in separate processes. *Metrics and why:* same head commit id and same `w.stats` (shows the instrumentation changes nothing); same SHA-256 of `events.jsonl` (shows a run can be reproduced from its seed, which every later rerun relies on). *Result:* 24 / 24 identical to the plain run, 30 / 30 identical on rerun.

**Calibration gate (`calib/W1_calm`, `calib/stock_calm`, 40 seeds each, `stress_runs/calib/GATE.json`).** *Tests* whether workload W1 (used by every pressure case) behaves like the workload the spec's numbers come from when nothing is wrong. *How:* 240 s calm, 150 s quiet, n = 5; W1 with its defaults (0.5 changes/s per machine, half aimed at the 4 most-called functions, tree capped at 40 functions, 70 / 20 / 10 modify / add / rename). *Metrics:* landing time pooled over all landed changes of the 40 runs, median and 95th percentile, computed as `fuzz_report.py` does. *Result:* W1 0.439 s and 2.636 s (limits 0.3 to 0.6 and 1.8 to 3.2): gate passed at the first attempt, W1 was not tuned. The stock workload gave 0.401 s and 2.394 s against the spec's 0.41 and 2.4, which also checks the metric code. W1 rejects more: 0.155 rejects per landed change against 0.050 for stock, because its hot set does not thin out.

### 4.2 Lease and sequencer thresholds

**E-L1, freeze sweep (51 points x 20 seeds = 1,020 runs).** *Tests* spec 4.3 (take over only when the server-reported lease age exceeds the candidate's threshold, on a fresh fetch) and 4.2.1 (a woken sequencer steps down; safety rests on main's compare-and-swap). *How:* the sequencer is frozen at t = 20 s for d = 2.0 to 7.0 s in 0.1 s steps. *Metrics and why:* lease age at each takeover (`at - prev.renewed`, must exceed 3.0 s: an earlier takeover would be illegitimate); "illegitimate takeover" alarms; the longest renewal gap that was left untaken (a lease expired for more than threshold + 2.5 s with a live next-in-line would be a liveness defect); seconds with two machines in the sequencer role (must stay near zero: it measures how long a stale sequencer keeps the role after waking). *Result:* 1,020 / 1,020 pass. No takeover for d <= 3.0 (220 runs). First takeovers at d = 3.1 (1 of 20); from d = 3.6 on 19 or 20 of 20. Smallest age at a takeover 3.547 s, largest 4.928 s; no illegitimate alarm; two-sequencer time at most 0.304 s. For d between 3.1 and 3.5 the lease was expired for up to 0.6 s without being taken in 98 of 100 runs: allowed by the spec (the candidate looks once a second).

**E-L2, the first k machines of the order list die (n = 5: k = 1 to 4; n = 20: k = 1, 2, 5, 9, 10, 15, 19; n = 50: k = 1, 2, 10, 25, 49; 8 seeds).** *Tests* the staggered takeover formula `lease x (1 + 0.5 x (distance - 1))` at larger n. *How:* kill at t = 20 s; n = 20 and 50 use W1 at 2.5 changes/s in total. *Metrics:* who takes over, time from the kill to the takeover against `lease x (1 + 0.5 k) + 2.5 s`, number of elections while the machines are dead (more than one would mean candidates fighting). *Result:* time bound and "exactly one election" hold in 128 / 128 runs (n = 50, k = 49: 75.4 to 75.5 s against a bound of 79 s). In 3 runs (n20_k1 seed 7, n20_k5 seed 8, n50_k10 seed 7) the second live machine took the lease, not the first, 0.26 to 0.72 s after its own threshold. The plan expected "the first live member"; the spec allows either. Not a protocol failure.

**E-L3, all candidates eligible at once (8 seeds).** *Tests* that the lease compare-and-swap lets exactly one candidate win. *How:* constant 90 ms latency, no loss, sequencer killed, the candidates' clocks scaled so that all four pass their threshold at the same lease age; clocks are set back 0.5 s after the first takeover. *Metrics:* elections (must be 1), failed takeover requests (shows the race really happened), terms rising by 1, one view of (term, leader). *Result:* 8 / 8 pass; exactly 1 losing compare-and-swap per run.

**E-L4, lease length 0.5, 1, 3, 30, 300 s with the 0.5 s renewal unchanged (two modes x 8 seeds).** *Tests* how safety and liveness depend on the lease length, about which the spec is silent. *How:* 60 s calm, then either the sequencer is killed or it keeps renewing and stops sequencing. *Metrics:* elections in the calm minute (churn), time to replacement. Liveness checks are "characterise" here by pre-registration. *Result:* safety 80 / 80. Lease 0.5 s: 0 or 1 spurious election in the calm minute, no continuous elections, so the plan's expected "minimum lease" gap did not show at 0.5 s. A dead sequencer is replaced after 0.9 s (lease 0.5), 1.7 s (1), 3.9 s (3), 30.9 s (30) and 46.7 to 55.7 s (300: by majority suspicion, not by expiry, because four members had work waiting). A silent live sequencer is replaced after 47.8 to 52.8 s for leases of 1 s and more, and after 20.9 to 48.9 s at 0.5 s.

### 4.3 Round-trip time

**E-R1, one-way latency raised to 0.5, 1.0, 1.5, 2.9, 3.1, 5.0 s for everyone from t = 60 to 240 s (8 seeds; the first three also at a fifth of the load).** *Tests* 4.2.8 (timeouts follow `max(2 s, 3 RTT)`, learned from late replies) and what happens when the round trip approaches the lease. *Metrics:* each machine's RTT estimate against the true value (tolerance 30%: the rule is useless if the estimate is wrong); 95th-percentile landing time against `10 RTT + 5 s`; elections while adapting; landings per minute. *Result:* the estimate is within 30% in 72 / 72 runs. With the stock load the landing-time threshold fails 24 / 24 (median of the per-run 95th percentiles: 49 s at RTT 1 s, 114 s at 2 s, 126 s at 3 s): a batch needs two round trips, so capacity is 8 changes per 2 RTT, below the 2.5 changes/s offered (spec limit 7.4). At a fifth of the load it passes 8 / 8 at RTT 1 s, 7 / 8 at 2 s and 6 / 8 at 3 s. No election in any of these. **At RTT 5.8 s, 6.2 s and 10 s nothing lands** (0 landings in 150 s, 116 to 165 "lease not renewed in time" step-downs per run): see finding F12.

**E-R2, only the sequencer is slow (1 s one way, t = 30 to 180 s; 8 seeds).** *Tests* that a slow but honest sequencer is deposed only through the 45 s rule and is never distrusted. *Metrics:* the waiting time written into each suspicion note (must be at least 45 s), distrust sets, landings per minute before, during and after. *Result:* 8 / 8 pass. Throughput falls from 142 to 50 landings per minute (medians) while it is sequencer; 3 or 4 notes; it is deposed in every run and nobody distrusts it; afterwards the backlog drains at 219 per minute.

**E-R3, RTT estimator under loss and after a spike (8 seeds each).** *Tests* the sentence "RTT is ... never inflated by packet loss". *How:* (a) 60% loss for 120 s; (b) 3 s one-way latency for 30 s. *Metrics:* mean RTT estimate per machine during the loss against the true 0.18 s; number of replies needed after the spike until the timeout is back under 2.5 s (limit 20). *Result:* 16 / 16 pass; largest single estimate under loss 0.225 s.

### 4.4 Batch of 8

**E-B1, exactly 7, 8, 9, 16, 17 ready changes from distinct authors (n = 20, 8 seeds each).** *Tests* 4.2.5 and 4.2.6 (up to 8 per batch, one fast-forward per batch, first-seen order). *How:* no background work, no loss; git is down for 10 s while the authors create one change each, 0.2 s apart. *Metrics:* sizes of the pushes after git returns; order inside each push against the pushing sequencer's own first-seen times. *Result:* 40 / 40: pushes of 7; 8; 8 + 1; 8 + 8; 8 + 8 + 1, all in first-seen order.

**E-B2, one author with a chain of 9, eight authors with one change each (8 seeds).** *Tests* turn-taking and S5 with a long chain. *Metrics:* in which push each single change lands (the chain must not push them back); how many changes of the chain ride in one push. *Result:* 8 / 8. All singles are in the first two pushes; the chain lands one change per push (9 pushes). The spec does not say whether a successor may ride in the same batch as its predecessor; the simulator never lets it. This one-change-per-author-per-batch rule is what limits a busy author's throughput (see F13).

**E-B3 and E-B3b, the 4th of 8 fails the check (8 seeds each).** *Tests* 4.2.5: a failure in the middle of a batch costs only that change. *Metrics:* size of the first push (7), a `REJECT` with reason `check`. *Result:* E-B3 5 / 8. In seeds 2, 7 and 8 the first push had 8 commits and no reject, because the "careless" author's own self-check had already rebuilt the broken change before the sequencer's first batch: a property of the test, class *harness artefact*. E-B3b fixes the test (the 4th change passes its author's self-check and fails only because the 2nd change of the same batch renames the function it calls): 8 / 8, first push 7, reject at `edge/E-B3b/1/events.jsonl` line 15, the rebuilt version lands in the next push.

### 4.5 The 4 s reservation

**E-H1, the rebuilt version arrives 3.5 s or 4.5 s after the reject (8 seeds each; constant 50 ms latency, no other work).** *Tests* 4.2.3, third bullet. *Metrics:* order of the three changes on the function (X first, then A whose base went stale, then newer B); the sequencer's reservation table sampled every 50 ms. *Result:* 16 / 16. At 3.499 s: X, A, B. At 4.499 s: X, B, A; B landed 4.15 s after A's reject. A's second version then applied cleanly, so it needed no reservation of its own.

**E-H2, the author resends the same rejected version every second (8 seeds).** *Tests* "each version gets this reservation once". *Metrics:* when the newer change lands relative to the first reject (limit 4 s + 1 s for a batch); how many reservations the old change received. *Result:* 8 / 8: 4.15 s, one reservation.

**E-H3, a member renews the reservation on purpose (19 attack points x 8 seeds, 2 controls).** See finding F3.

### 4.6 Parking at 15 minutes (runs of 1,000 to 1,450 s)

**E-P1, the first rebuild happens at age 880, 899, 901, 920 s (8 seeds each).** *Tests* 4.5 and the cascade rule of 4.1.5 at the 900 s boundary. *How:* M3 is cut off, creates a change that will conflict (it also adds a function) and, 89 s later, a second change that calls that function; another member edits the same function; M3 returns at the exact age; light background work without renames. *Metrics:* landed or parked; reason of each abandon; whether both tombstones arrive at the git remote in one message. *Result:* 32 / 32. Under 900 s both changes are rebuilt and land. Over 900 s the root is parked, the dependent is abandoned as "depends on a function whose creating change was abandoned", and both tombstones are one message (`edge/E-P1@age901/1/events.jsonl` line 723).

**E-P2, a change older than 15 minutes that never needs a rebuild (2 variants x 8 seeds).** See finding F9.

**E-P3, the change passes 900 s while an invalid commit is open (8 + 8 seeds).** *Tests* 4.1.6 (no tombstone while an invalid commit is unrepaired). *How:* M5 returns with an 894 s old conflicting change one second after a tampered commit was pushed; the other four machines are frozen for 15 s so the repair is late. *Metrics:* tombstones written by M5 between its alarm and the repair (must be 0); parked after the repair. *Result:* 8 / 8: alarm at 905.1 s, repair at 912.15 s, parked at 912.3 s, nothing in between. Control without the tampered commit: rebuilt at age 894 s and landed, 8 / 8.

**E-P4, git down for 20 minutes, 5 machines with 10 pending changes each (8 seeds).** *Tests* the return after a long outage. *Metrics:* landed, parked, pending; convergence time after git returns (limit 60 s); the parked share as a usability number. *Result:* 8 / 8, converged in 2 to 9 s, nothing landed twice. **62% to 80% of the 50 changes were parked** (median 71%): every change that needs a rebuild after the outage is older than 15 minutes, and a parked change is tombstoned in the simulator (question Q1).

### 4.7 Suspicion at 45 s

**E-S1, the sequencer keeps its lease and stops sequencing for 40, 44, 46, 50 s (8 seeds each).** *Tests* the 45 s rule at its boundary. *How:* the four other members each create one independent change 0.1 s after the stall starts, on top of the stock workload. *Metrics:* notes during the stall, who deposes, proof length, whether the deposed sequencer had landed something in the previous 10 s. *Result:* 40 s: 0 notes, 8 / 8. 44 s: 5 / 8; in seeds 5, 6 and 8 one or two notes were posted because a change created 1 to 2 s before the stall had by then waited 45 s in total. The rule counts the change's waiting time, not the stall's length, so this is the plan's expectation being too strict (class *harness artefact*). 46 s and 50 s: a deposition with a proof of at least 3 notes in 16 / 16 runs (all four members posted in 14 / 16); the deposer was the next in line in only 3 / 16 (spec 4.3 does not say who presents the proof). At 46 s the sequencer had already resumed and pushed twice when it was deposed 0.9 s later, 8 / 8 (finding F5).

**E-S2, the same stall with only 1, 2 or 3 of 5 members having work waiting, under both readings of Q5 (8 seeds each).** See finding F4.

**E-S3, three separate 46 s stalls in one term, each seen by a different author (8 seeds, 1,000 s).** See finding F5.

**E-S4, 10,000 signed suspicion notes for arbitrary terms (8 seeds).** *Tests* spec limit 7.8 from a new angle. *Metrics:* notes stored, bytes added to the suspicion ref, bytes added to what a fetch returns. *Result:* 8 / 8 pass; about 9,890 notes stored (1% network loss), 525 kB added by one member in one burst, nothing added to a fetch (the simulator serves only the notes of the current term; a real ref would be fetched whole, which the simulator cannot show). Nothing in the spec limits which terms a member may post for.

### 4.8 Clocks

**E-C1, the next in line has a clock running 0.2x to 10x (9 points x 8 seeds).** See finding F7.

**E-C2, the git server's clock steps by +60 s, -60 s, +1 h, -1 h (10 points x 8 seeds).** *Tests* the legitimacy rule of 4.3 against server clock steps. *How:* the harness adds an offset to the clock the simulated remote uses for lease stamps and ages; the step happens while the sequencer is alive, 1 s after it was killed, or (race mode) at the moment the first takeover request reaches the server. *Metrics:* elections, longest gap without a landing, "illegitimate takeover" alarms, distrust. *Result:* alive, all four steps: no election, no alarm, 32 / 32. Sequencer dead, forward step: one takeover, 16 / 16. Sequencer dead, backward step: no takeover by expiry (the age is negative); the members depose by suspicion after 46 to 49 s, 16 / 16. Race with a forward step: 8 / 8. **Race with a backward step: 0 / 8**, finding F6.

**E-C3** (lease stamp written by the holder's clock): not run, waits for Q2.

### 4.9 Odd changes and ids

**E-X1, an empty change and a modify that changes nothing (8 seeds each).** *Tests* what the spec does not mention. *Metrics:* landed or not, audit verdict, tree unchanged. *Result:* the empty patch lands as a valid commit with an unchanged tree, 8 / 8 (open question: should it be refused at submit?). The no-op modify: 6 / 8; in seeds 4 and 5 the function was edited by someone else before it landed, the change was rebuilt and then did change the tree (it restored the old body). That is correct behaviour and a weakness of the test (*harness artefact*).

**E-X2, very large changes (200 functions x 8 seeds; 2,000 x 3; 10,000 x 2; a 1 MB body x 3; 5,000-character names x 3).** *Tests* size limits; the trailer carries the whole patch. *Metrics:* landed; bytes of the commit trailer, of the pool entry, of the head tree. *Result:* all land in 0.25 to 0.45 s when nothing else moves. Trailer 8.9 kB (200 functions), 90 kB (2,000), 458 kB (10,000), 1.0 MB (1 MB body); the pool entry is about twice the trailer. Auditing one such commit took 13 to 44 ms of wall time (10,000 functions or the 1 MB body). Not tested: a large change under contention (P5 covers up to 200 functions), real git limits on trailer size.

**E-X3, `after` naming something it should not (10 points x 8 seeds).** See finding F1.

**E-X4, malformed signed versions and malformed messages (25 variants, raw and contained).** See finding F2.

**E-X5, the same (change, v) signed twice with different contents (8 seeds).** *Tests* 4.1.3 and S2. *Metrics:* landings of the id (at most 1), alarms. *Result:* 8 / 8, one landing, no alarm. Harness note: the simulated pool ref keeps one entry per (change, v), last write wins, although the spec calls the ref add-only; in 3 of 8 runs it ended up holding the content that did not land.

**E-X6, a replayed nonce (4 variants x 8 seeds).** See finding F11.

### 4.10 Membership at its limits (fixed membership)

**E-M1, n = 1, 2, 3, 4: calm, random chaos, a censoring sequencer (12 points x 8 seeds).** *Tests* the smallest teams. *Metrics:* all invariants; time until a censoring sequencer is replaced. *Result:* 96 / 96 pass the hard checks. Chaos is harsh for tiny teams (n = 1: median 14 landings before healing, against 97 when calm). The censor is replaced after 49 to 59 s at n = 3 and n = 4, and **never at n = 2 (majority is 2, only one member can post a note) and never at n = 4 when one more member withholds its note**: part of finding F4.

**E-M2, n = 50: sequencer killed, 25 / 25 partition for 60 s, 10 machines restarted together (8 seeds).** *Tests* the same rules at n = 50. *Metrics:* takeover time (limit 7 s), convergence after healing (limit 120 s), two-sequencer time. *Result:* 8 / 8; one election, no two-sequencer time.

**E-M3, k = 1, 2, 3 of 5 members permanently off (2 modes x 8 seeds).** *Tests* takeover and deposition with members missing. *Result:* a dead sequencer is replaced by expiry after 3.6 to 5.8 s for every k (24 / 24). A censoring sequencer is replaced after 49 to 52 s when 1 member is off and **never when 2 or 3 are off** (the plan expected "3 or more"; with 2 off, the censor itself does not vote, so only 2 notes exist): finding F4.

### 4.11 Restart, repair, git-only mode, hook mode

**E-D1, a crash in the middle of a cascade (8 + 8 seeds).** See finding F8.

**E-D2, a restart with one part of the store missing (5 parts + 1 contained variant, 8 seeds each).** See finding F10.

**E-F1, two invalid commits, the first cannot be repaired (8 seeds).** *Tests* 4.2.9 (escalated items never block other repairs). *How:* a member pushes a tampered commit, then a valid commit of its own that edits the same function, then a second tampered commit on another function. *Metrics:* escalation of the first, repair of the second, honest landings after the escalation, head passes the check. *Result:* 8 / 8: escalated within 0.2 to 1.1 s, second repaired, 217 to 259 honest landings afterwards. Side observation: the audit accepts a correctly signed commit pushed directly by a member who does not hold the lease (`valid2_is_valid` true in 8 / 8). The spec's audit list (4.1.8) does not require the sequencer signature to be the lease holder's.

**E-F2, bogus repair commits (8 seeds).** *Tests* that a repair for a valid commit, and a second repair for an already repaired one, are themselves invalid and do not start a loop. *Result:* 8 / 8: both get the audit reason `bogus repair`, 3 invalid commits and 3 valid repairs per run, main does not grow in the quiet period.

**E-G1, peer network 100% down for the whole run, git reachable (8 seeds).** *Tests* the claim of section 2 that everything the peer network carries also travels through git. *Metrics:* landing time (limits: median 4 s, 95th percentile 10 s), elections (0), fetches per second. *Result:* 8 / 8: median 0.73 to 0.84 s, 95th percentile 3.5 to 4.6 s, no election. The price is load on git: 4.7 to 5.0 fetches per second from 5 machines, because every machine without heartbeats looks at git once a second.

**E-G2, git returns a stale main on 20% of fetches and loses 20% of pool and tombstone writes (8 seeds).** *Tests* HANDOFF task 8. *Result:* 8 / 8: about 494 stale reads and 160 lost writes per run, median landing 0.45 s, 95th percentile 2.1 to 2.9 s (limit 30 s), 33 to 52 refused pushes.

**E-K1, the existing suites with `prereceive=True` (392 runs).** *Tests* the note under the invariants table (with the hook no invalid commit reaches main) and HANDOFF task 4. *How:* `chaos.run_fuzz` seeds 0 to 99, the 20 scenarios, the 30 red-team attacks and the 4 model-inspired attacks x 8 seeds, all unchanged except that the world is built with the hook. *Metrics:* the suite's own checks; invalid commits on main (must be 0); pushes refused by the hook. *Result:* chaos 100 / 100, scenarios 20 / 20, red team 29 / 30 (only `leader_git_blackhole_persistent` fails, 0 / 8, the documented limit), model-inspired 4 / 4. **0 invalid commits on main in 392 runs**, 150 pushes refused. In 57 of the 58 runs of tamper-type attacks the hook refused at least one push; in `scn_everything_at_once` it refused none (the armed tamper never came to a push in that run). Cost in the simulator: a run takes about 4.5 s instead of about 1 s, because the hook audits all of main on every push; a real hook needs an incremental audit plus the build check. The hook has its own failure mode: see F1.

### 4.12 Pressure cases (workload W1; seeds as reduced in `AMENDMENTS.md` item 5)

Metrics used everywhere here, and why: **landing time** (push accepted minus first submit, landed changes only) is what an agent waits; it is always shown with the **fate split** (landed, abandoned with reason, parked, pending), because a run that abandons half its work can still show a short landing time. **Rejects per landed change** and **versions per landed change** measure wasted work. **Elections, two-sequencer seconds, suspicion notes, depositions** measure how calm the lease is. **Convergence time** is the first moment after healing at which all live machines share the head, hold nothing pending and agree on one sequencer.

**P1a, scale at constant total load (2.5 changes/s shared by n = 5, 10, 20, 35, 50 machines; 180 s + quiet).** *Tests* limit 7.4 from the side of team size: does a bigger team cost more when the work stays the same? *Result, calm (5 seeds; 3 for n >= 35):* landing time does not change with n: median 0.39 to 0.51 s, 95th percentile 1.8 to 2.9 s, 99th at most 5.0 s at every n (limits 1, 5, 10 s); no election, no two-sequencer time, nothing parked. Messages per landed change grow linearly and stay under the limit 8 n + 40: 28 (n = 5), 54 (10), 108 (20), 181 (35), 247 to 280 (50). Rejects per landed change exceed the 0.15 limit in 17 of 21 runs: 0.12 to 0.16 at n = 5 (the calibration itself measured 0.155, so the limit was set too close to the baseline) rising to 0.16 to 0.27 at n = 10 to 50 (more authors, more overlapping edits): a soft finding, not a defect. Git requests per second grow linearly with n because every landing makes every machine fetch: 19 to 20 per second at n = 5, 28 to 30 at 10, 46 to 49 at 20, 75 to 79 at 35, 101 to 111 at 50 (of which 91 to 103 are fetches). *Chaos (3 seeds; 2 for n >= 35):* 13 / 13 pass; convergence 4 to 49 s (limit 60, 120 at n = 50); two-sequencer time at most 0.74 s per run, mean 0.29 to 0.43 s per n (limits 10 and 2).

**P1b, scale at constant per-machine load (0.5 changes/s each).** *Tests* capacity: where is the knee? *Result, calm:* n = 5 (2.5/s offered): 2.4 to 2.6 landed/s, p95 2.0 to 2.8 s. n = 10 (5/s): 4.7 to 4.9/s, p95 3.2 to 3.3 s. n = 20 (10/s): 8.1 to 8.8/s, p95 7.8 to 9.1 s, 0.63 to 0.66 rejects per landed change. The pre-registered expectation (largest n with p95 <= 10 s is at least 20) holds on 2 seeds. n = 35 (17.5/s), one seed, only 60 s of load: 13.6 landed/s, p95 8.3 s, backlog of 74 drained in 8 s; 26% of the changes created were abandoned. n = 50 (25/s), one seed, 60 s of load: 16.6 landed/s, p95 11.2 s, 31% abandoned (457 of 1,480, all but 3 as "target gone"). So the knee is between 35 and 50 machines at this per-machine rate, at 14 to 17 landed changes per second; this rests on one short run each. Under chaos (n = 5, 10, 20, 2 seeds each) backlogs of 97 to 537 changes drained in 15 to 49 s, inside `backlog / 10 + 60 s` in 6 / 6 runs. Weak evidence: 2 seeds, and n = 35 is not a steady state.

**P2, hot-function contention (share of changes aimed at the hot set 0.5, 0.8, 0.95, 1.0; hot set of 4 or 1; n = 5 with 5 seeds, n = 20 with 3).** *Tests* fairness rule 4.2.3 under contention. *Metrics:* versions per landed change (limit 2.0 at share 0.5), fairness (smallest author's share of landings over the fair share, limit 0.5), longest wait of any change (limit 120 s). *Result:* longest wait 3.1 to 22.3 s in all 64 runs. Versions per landed change: 1.12 to 1.70 at share 0.5; up to 2.8 at n = 5 and 4.6 at n = 20 when 95 to 100% of the changes aim at one function (rejects per landed change 0.8 to 1.3). Fairness is 0.68 to 0.95 at n = 5. At n = 20 it fell below 0.5 in 2 of 6 runs at share 0.5 (0.47): a *harness artefact* of the metric, not unfairness. With about 22 changes per author the random spread of how many each author *created* (10 to 16 against a mean of 22) explains it; the smallest landed-to-created share of any author in those runs is 0.83 and 0.93.

**P3, an office day (per hour: 6 laptop sleeps of 30 to 300 s, 2 git outages of 30 s, 1 partition of 60 s, 1 restart; 1 h x 3 seeds, 3 h x 1 seed).** *Tests* what no existing suite reaches: drift over time and growth of the side refs (limit 7.8). *Metrics:* 95th-percentile landing time and messages per second in the last ten minutes over the first ten (limits 1.5 and 1.3; faults are kept out of both windows); pool entries served by a fetch (limit 500); parked, overdue, depositions of a working sequencer (all 0); entries and bytes of each ref per hour. *Result:* see finding F17 and the table there.

**P4, slow checks (the check costs c per version, for the author before submitting and for the sequencer before pushing; offered load 50% of 1 / c; two readings of 4.2.8).** *Tests* limit 7.1 and question Q3, with four hypotheses fixed in advance. *Result:* see finding F14.

**P5, a big refactor in a 200-function tree (one agent touches 10, 50, 100 or 200 functions, as N independent edits or as the rename of a function with about N callers, while 4 agents make 2 changes/s; reaction 0.5 s or 15 s; claims on or off; 3 seeds; 300 s, a subset 1,100 s).** *Tests* rule 4.1.1 (claims) and the reservation for large changes. *Metrics:* does the refactor land, after how long and how many versions; share of the other agents' changes that were abandoned (limit 5%). *Result:* the refactor landed in 104 / 104 runs. With a 0.5 s reaction: 0.1 to 3.2 s, 1 to 3 versions. With a 15 s reaction: at once when the first version did not conflict (14 of 56 runs), otherwise 15 to 46 s and 2 to 4 versions (one to three rebuild cycles). With 3 seeds no consistent effect of claims can be stated. Other agents lost at most 0.17% of their changes. Nothing was parked, also not in the 1,100 s runs. **This contradicts the plan's expectation** ("with a 15 s reaction large refactors do not land and are parked"). The reason is in the simulator: a rebuild re-applies the stored intent to the head *at the moment the reaction time ends*, so the new version is never stale by more than one network hop. A model that needs 15 s to re-derive its edit would submit a patch that is 15 s old. That case is not modelled here; the model-driven personas (plan section 4) are the place to see it.

**P6, sustained loss and partitions for 600 s (3 seeds).** *Tests* limit 7.3 (git is a hard dependency) and the spec's statement of an 8.7 s median wait under 60% loss. *Result:* see finding F13. The parts that pass: loss between peers only, at any level up to 95%, leaves the median at 0.46 to 1.4 s and the 95th percentile at 2.7 to 6.0 s with no election (15 / 15 runs; limits 4 s and 10 s). The sequencer in a minority of 2 for the whole run: p50 0.8 to 0.9 s, p95 4.9 to 5.1 s, no election (the lease lives in git, which both sides reach). Git down 5 s in every 20 s: p50 1.2 to 1.7 s, p95 6.9 to 7.3 s, no election. Git down once for 120 s: p95 93 to 105 s (the outage), no election, 9 to 11% of changes abandoned.

**P7, combinations.** *(a) n = 20, c = 2 s, hot share 0.8, random chaos for 600 s (2 seeds per reading):* under reading A 9 and 1 of about 220 changes landed and the run ends with work that never lands; under reading B 168 of 224 and 136 of 183 landed, median wait 211 to 384 s, 18 to 22 elections, 109 to 155 suspicion notes, 2 and 5 depositions of a sequencer that had pushed in the previous 10 s. Slow checks are what dominates (F14). *(b) "Monday morning", 20 machines offline with 50 changes each, all returning together (3 seeds):* drained in 32 to 41 s (limit 150), nothing parked, S5 holds; but only 39 to 50% of the 1,000 changes landed, 37 to 47% were abandoned as "target gone" and 13 to 17% as dependents of an abandoned change (finding F16). *(c) n = 10 for one hour with office-day faults, a lint bot (6 to 10 functions every 6.7 s, ignores claims) and a claimed 30-function refactor every 10 minutes with a 15 s reaction (1 seed):* all hard checks pass; 7,487 of 7,646 changes landed (158 abandoned as "target gone"), median wait 0.42 s, 95th percentile 2.70 s, no election, no suspicion note, nothing parked; the lint bot landed 540 of 540 changes; all 6 refactors landed as version 2, 15.5 to 15.8 s after they were submitted. One seed: an example, not a rate.

**P8, hostile members under load (3 seeds; pool flood 2).** *Tests* limit 7.2 and limit 7.8 with numbers. *(a) Invalid direct pushes for 120 s:* see finding F15. *(b) The reservation attack of F3 for 300 s under W1:* 3, 5 and 5 honest landings against 622 to 635 in the control (0.5 to 0.8%), 6 depositions per run; 539 to 616 changes are pending when the attack ends and all of them land or are abandoned normally afterwards (the run passes L1 and L2). *(c) Floods of 10 messages per second for 120 s:* no effect on honest throughput (215 to 265 landings in the window against 238 to 256 without a flood). What stays behind: 1,190 correctly signed versions that can never land remain in the pool and **are returned by every later fetch for ever** (2.1 to 2.3 kB added per attacker-second); 1,190 tombstones for invented ids (586 bytes per attacker-second), also returned by every fetch; 1,190 suspicion terms (544 bytes per attacker-second). The pool flood also multiplies traffic: 248,000 messages in the run against 12,000 to 13,000 without it, almost all of them `SUBMIT`, because every machine resends every unlanded pool entry to the sequencer every 5 s (rule 4.1.7) and nothing ever removes these entries. 1,200 attacker messages cost about 237,000 honest ones in 330 s, and the rate does not fall after the attack.

## 5. Per-case verdicts

Full table, one row per case point (444 rows), with the failing checks and the rerun status: `stress_runs/TABLES.md`. Every run: `stress_runs/INDEX.jsonl`. Condensed by family:

| Suite | Family | Points | Runs | Pass | Soft fail | Hard fail | Failing checks (runs) | Reruns identical |
|---|---|---|---|---|---|---|---|---|
| calib | W1_calm | 1 | 40 | 40 | 0 | 0 | - | - |
| calib | stock_calm | 1 | 40 | 40 | 0 | 0 | - | - |
| edge | E-B1 | 5 | 40 | 40 | 0 | 0 | - | - |
| edge | E-B2 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-B3 | 1 | 8 | 5 | 3 | 0 | first_push_size 3; broken_not_in_first_push 3; reject_sent_for_failed_check 3 | 3 / 3 |
| edge | E-B3b | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-C1 | 9 | 72 | 72 | 0 | 0 | - | - |
| edge | E-C2 | 10 | 80 | 72 | 0 | 8 | illegitimate_takeover_alarms 8; rt_invariants 8; honest_distrusted 8 | 8 / 8 |
| edge | E-D1 | 2 | 16 | 8 | 8 | 0 | x4_dependent_bound_to_foreign_function 8 | 8 / 8 |
| edge | E-D2 | 6 | 48 | 24 | 16 | 8 | no_exception 8; contained_crashes 8; false_foreign_signature_alarms 8 | 24 / 24 |
| edge | E-F1 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-F2 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-G1 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-G2 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-H1 | 2 | 16 | 16 | 0 | 0 | - | - |
| edge | E-H2 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-H3 | 21 | 168 | 61 | 107 | 0 | honest_sequencers_deposed 107 | 28 / 28 |
| edge | E-K1 (chaos fuzz) | 1 | 100 | 100 | 0 | 0 | - | - |
| edge | E-K1 (red team) | 30 | 240 | 232 | 0 | 8 | suite_invariants 8 | 8 / 8 |
| edge | E-K1 (model-inspired) | 4 | 32 | 32 | 0 | 0 | - | - |
| edge | E-K1 (scenarios) | 20 | 20 | 19 | 1 | 0 | refused_by_hook 1 | 1 / 1 |
| edge | E-L1 | 51 | 1020 | 1020 | 0 | 0 | - | - |
| edge | E-L2 | 16 | 128 | 125 | 3 | 0 | new_sequencer_is_first_live 3 | 3 / 3 |
| edge | E-L3 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-L4 | 10 | 80 | 80 | 0 | 0 | - | - |
| edge | E-M1 | 12 | 96 | 96 | 0 | 0 | - | - |
| edge | E-M2 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-M3 | 6 | 48 | 48 | 0 | 0 | - | - |
| edge | E-P1 | 4 | 32 | 32 | 0 | 0 | - | - |
| edge | E-P2 | 2 | 16 | 0 | 16 | 0 | landed_older_than_900s_without_parking 16; overdue_pending_not_parked_at_1011s 8 | 16 / 16 |
| edge | E-P3 | 2 | 16 | 16 | 0 | 0 | - | - |
| edge | E-P4 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-R1 | 9 | 72 | 45 | 27 | 0 | p95_s 27 | 27 / 27 |
| edge | E-R2 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-R3 | 2 | 16 | 16 | 0 | 0 | - | - |
| edge | E-S1 | 4 | 32 | 16 | 16 | 0 | deposer_is_next_in_line 13; notes_under_45s 3; members_posting_a_note 2 | 16 / 16 |
| edge | E-S2 | 6 | 48 | 32 | 16 | 0 | useless_sequencer_replaced_within_60s 16 | 16 / 16 |
| edge | E-S3 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-S4 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-X1 | 2 | 16 | 14 | 2 | 0 | if_landed_valid_and_tree_unchanged 2 | 2 / 2 |
| edge | E-X2 | 5 | 19 | 19 | 0 | 0 | - | - |
| edge | E-X3 | 10 | 80 | 48 | 0 | 32 | honest_sequencer_invalid_commits 24; safety_invariants 24; rt_invariants 24; honest_distrusted 24; liveness_invariants 8 | 32 / 32 |
| edge | E-X4 (raw) | 19 | 152 | 0 | 0 | 152 | no_exception 152 | 38 / 38 |
| edge | E-X4 (contained) | 19 | 152 | 0 | 64 | 88 | exceptions 152; liveness_invariants 88 | 38 / 38 |
| edge | E-X4 (controls) | 6 | 24 | 24 | 0 | 0 | - | - |
| edge | E-X5 | 1 | 8 | 8 | 0 | 0 | - | - |
| edge | E-X6 | 4 | 32 | 6 | 2 | 24 | false_foreign_signature_alarm 24; rt_invariants 24; second_change_not_lost 2 | 26 / 26 |
| pressure | P1a (calm) | 5 | 21 | 4 | 17 | 0 | rejects_per_landed 17 | 17 / 17 |
| pressure | P1a (chaos) | 5 | 13 | 13 | 0 | 0 | - | - |
| pressure | P1b | 8 | 14 | 14 | 0 | 0 | - | - |
| pressure | P2 | 16 | 64 | 62 | 2 | 0 | fairness 2 | 2 / 2 |
| pressure | P3 | 2 | 4 | 4 | 0 | 0 | - | - |
| pressure | P4 (burst probe) | 6 | 30 | 25 | 0 | 5 | liveness_invariants 5 | 5 / 5 |
| pressure | P4 | 15 | 43 | 27 | 3 | 13 | liveness_invariants 13; suspicion_notes 8; elections 7; p95_s 5 | 16 / 16 |
| pressure | P5 | 36 | 104 | 104 | 0 | 0 | - | - |
| pressure | P6 | 21 | 63 | 42 | 21 | 0 | p95_s 15; p50_s 6; elections_per_10min 4 | 21 / 21 |
| pressure | P7 | 4 | 8 | 6 | 0 | 2 | liveness_invariants 2 | 2 / 2 |
| pressure | P8 | 10 | 29 | 26 | 3 | 0 | all_fixed_within_s_of_end 3 | 3 / 3 |

"Hard fail" means one of the five common checks failed. Each is explained by a finding or an artefact: E-X3 (F1), E-X4 (F2), E-C2 (F6), E-D2 (F10), E-X6 (F11), E-K1 (the documented limit `leader_git_blackhole_persistent`), P4 and P7 (F14).

## 6. Not run, reduced, or changed, and why

| Item | Status | Why |
|---|---|---|
| Plan section 4 / step 5 (model-driven personas R1 to R6) | Not part of this report | Run by the main session |
| E-C3 (lease stamp written by the holder's clock) | Not run | Waits for question Q2 |
| `Prefix` view and its differential gate; P3 at 8 h | Not built, not run | Budget; the 3 h run was the longest |
| P3: 1 h x 6 seeds, 3 h x 2 seeds | 1 h x 3 seeds, 3 h x 1 seed | Budget |
| P1b at n = 35 and 50, 180 s, with chaos | 1 seed each, calm, 60 s of load | A 180 s debug run at n = 50 was stopped after 15 minutes of wall time; the short runs are not a steady state |
| P1a chaos, P2 at n = 20, P4, P5, P6, P7, P8 | 2 or 3 seeds instead of 5 (`AMENDMENTS.md` item 5) | Budget. With 3 seeds the plan's rule "a finding needs 2 of 8 seeds" becomes "2 of 3"; single-seed results are marked as examples |
| E-L2: every k from 1 to n - 1 at n = 20 and 50 | k = 1, 2, 5, 9, 10, 15, 19 and k = 1, 2, 10, 25, 49 | 68 points would add nothing the subset does not show |
| E-M1 "full scenario list scaled down" | Calm, random chaos and a censoring sequencer per n | The 20 scripted scenarios name machines M1 to M5 and do not run for n < 5 |
| E-M3 "overdue count" | Not measured | Runs are 330 s, shorter than the 15 minutes |
| E-X2: 8 seeds for every size | 3 seeds at 2,000 functions, 1 MB and 5,000-character names; 2 at 10,000 | Identical outcome across seeds, cost |
| Reruns of every failure (plan 5.3 rule 2) | 360 of 667 failing runs rerun twice: all except seeds 3 to 8 of E-X4 and E-H3 | 411 failing runs in those two families differ only by seed |
| A sustained stream of malformed messages (F2) | Not run | Each single message already crashes its receiver |
| Audit queued at c per commit inside the protocol (P4) | Side model only (`audit_lag_model`), not fed back into behaviour | Would need changes inside `on_fetched` |
| Fixes for F1 to F17 | Proposed as text only | Decision on Q6: `sim.py` stays fixed for the campaign |

Compute used: the wall times of the 3,504 runs add up to 183 minutes (edge 132, pressure 48, calibration 3); self-tests, reruns and debug runs add roughly 30 more. That is above the 3 CPU-hour budget by about a fifth. The per-run times are inflated because other jobs ran on the same machine during the campaign; no more than 4 processes of this campaign ran at a time.

Thresholds: none changed after PREREG.json was written. Seven amendments record changes of case definitions, added cases and reduced seeds (`stress_runs/AMENDMENTS.md`). One of them changes how a hard check is reported (item 1: machines given a fast clock are listed in a separate check).

## 7. How to rerun

```bash
cd research/sync-sim
export PYTHONHASHSEED=0
shasum -a 256 sim.py                                  # must be a21944bf3ed8512e... for identical results
python3 stress_run.py selftest                        # gates of step 1 (about 1 CPU-minute)
python3 stress_run.py suite calib -j 4                # calibration gate, 80 runs
python3 stress_run.py suite edge -j 4                 # 3,031 runs, the 392 hook-mode runs take most of the time
python3 stress_run.py suite pressure -j 4             # 393 runs
python3 stress_rerun.py                               # failing runs twice more, compares head id and event hash
python3 stress_report.py                              # SUMMARY.json and TABLES.md
python3 stress_run.py one edge E-X3@foreign_landed 1  # one run; the command is also in each manifest.json
python3 stress_run.py list edge                       # every case point with its parameters and seeds
```

`suite` skips runs whose `verdict.json` exists; add `--force` to redo them, or `--only E-H3,E-X3` to run a subset. PREREG.json is written once by `python3 stress_run.py prereg` and refuses to be overwritten.
