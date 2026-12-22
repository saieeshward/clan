# Stress-test plan: CLAN Code Sync Protocol v0.2

Status: plan only, written 2026-12-02. Nothing in this file is a campaign result. The few numbers marked **pilot** come from throwaway probes of a few seconds each, run while reading the code; they exist to size the work and to check that a planned case is real. Every pilot observation must be reproduced by the campaign before it is reported as a finding.

Scope: `spec/SYNC-PROTOCOL-DRAFT.md` (v0.2) as implemented in `research/sync-sim/sim.py`. One Mac, Python 3, no new dependencies, `PYTHONHASHSEED=0` always.

Not repeated here (already running or done): `chaos.py` random fuzz, `scenarios.py` (20), `mixed.py` (4 configurations), `redteam.py` (30 x 8), `redteam_models.py` (4 x 8), the `run_models.py` lineups.

## 0. What the files allow, and three pilot observations

### 0.1 Knobs that exist today

| Knob | Where | Note |
|---|---|---|
| Machines | `World(seed, n=...)` | Works for n > 5 with no code change (pilot: n = 10, 20, 50 ran and passed invariants). `chaos.split()` only cuts off 1 or 2 machines and `mixed.PROFILES` names M1 to M5 only |
| Lease length | `World(lease=3.0)` | Renewal period (0.5 s), poll (3 s), resend (5 s), worker election tick (1 s) are hard-coded in `Machine` |
| Batch, hold, suspicion, parking, step deadline | `Machine.BATCH=8`, `HOLD=4.0`, `SUSPECT_AFTER=45.0`, `PARK_AFTER=900.0`, `STEP_DEADLINE=10.0` | Class attributes, can be set per run from a harness |
| Latency | `World.latency()` uniform 30 to 150 ms | Method, can be replaced; `redteam.install()` already adds per-link extra latency and one-way cuts |
| Loss, duplication, partition, isolation, git down, ambiguous push | `w.drop`, `w.dup`, `w.partition`, `w.isolated`, `w.remote_up`, `w.ambiguous` | |
| Clock skew | `m.skew` | Applied only to the takeover decision (it scales the whole lease age, including the server-reported part) |
| Change rate and shape | `m.profile` (`rate`, `units`, `work`, `react`, `careless`, `lint`, `claims`, `honor_claims`, `model`) | Without a profile the rate is fixed at one change per 2 s |
| Server-side audit | `World(prereceive=True)` | No suite uses it yet (HANDOFF task 4) |
| Sequencer step hooks | `w.hooks[('S', step)]` for `after_fetch`, `after_apply`, `before_push`, `after_push_sent`, `after_push_ok` | |

### 0.2 What does not exist and needs code (all in new files, `sim.py` untouched)

| Need | Change |
|---|---|
| Check that takes time | The check is instant. New `stress_lib.SlowMachine(Machine)` installed by setting `sim.Machine` before `World()` is built. It delays `seq_push` by `c` per version applied, delays `make_change` and `rebuild` by `c` (author's check), and optionally queues the audit at `c` per commit |
| Steady workload for long runs | The default workload thins out: hot functions are "names ending f0 to f3", a rename removes the suffix, and 20% of changes add a function (pilot: 941 functions after 1,800 s; rejects fell from 29 per 240 s to 50 per 1,800 s). New workload `W1`: hot set tracked by identity (the k most-called functions, re-derived each time), configurable hot share, tree size capped (an add becomes a modify above the cap), op mix 70 / 20 / 10 modify / add / rename |
| Rate per machine | `W1` takes a per-machine rate, so n can be scaled at constant total load |
| Event log | `w.logs` only has chaos actions, alarms, abandons and elections. New instrumentation wraps `World.log`, `World.remote_handle`, `Machine.submit / abandon / become_leader / step_down / post_suspicion / seq_apply` and writes one JSON line per event |
| Samplers | Every 10 s of simulated time: sizes of `w.gpool`, `w.tombs`, `w.suspicions`, `w.lease_log`, each machine's `pool`, `late`, `rpcs`; served fetch size; git requests by kind; `m.rtt`; head index minus audited index |
| Long-run speed | A fetch copies all of main (`list(self.main)`), and `ready_versions()` scans the whole local pool. Pilot wall time: 240 s simulated = 0.8 s, 1,800 s = 28 s (about quadratic), 126 MB. Optional `Prefix` view (an O(1) read-only slice of main) behind a differential gate: same seed must give the same head id and stats with and without it on 50 standard runs |
| Bigger partitions | `Chaos` subclass whose `split()` can cut up to n // 2 machines |

### 0.3 Pilot observations (to be reproduced, not yet findings)

| # | Probe | Seeds | Observed |
|---|---|---|---|
| PO-1 | One member (not the sequencer) submits a correctly signed version whose `after` is another author's landed change | 2 | An honest sequencer commits it, the audit calls the commit invalid (`after not own change`), `chaos.invariants` reports S4, and every machine distrusts the honest sequencer (two of them on seed 2). `ready_versions()` and `valid_version()` do not apply the audit's `after` ownership rule |
| PO-2 | One member resubmits a never-landing change every 3 s as a new version that names every function (wrong base, so always a conflict) | 2, with control | Landings in t = 30 to 150 s: 260 and 310 without the attack, 2 and 4 with it; 3 elections and 11 to 12 suspicion notes against honest sequencers. Invariants pass after the attack stops. Spec 4.2.3 says a reservation "is renewed only by a newer version", which is what the attacker uses |
| PO-3 | One member submits a signed version with malformed fields (`edits` an integer, a list as a unit name, a list as `after`, non-iterable calls) | 1 | Uncaught `TypeError` in the sequencer path in 5 of 7 variants. Spec 4.1.8 says a malformed *commit* is invalid, never a crash; there is no such rule for a version in the pool, and the pool is add-only |

Other pilot numbers used below: n = 50 at one change per 2 s per machine is past capacity (p50 landing 6.0 s after 60 s, 541,779 messages in 150 s); n = 20 at the same per-machine rate is fine (p95 2.5 s).

## 1. Coverage map

"Covered" means an existing test would fail if the rule were broken. "Exercised" means the code path runs but nothing asserts the rule.

### 1.1 Worker rules (spec 4.1)

| Rule | Existing coverage | Gap |
|---|---|---|
| 1 Advisory `CLAIM` before a 3+ function edit | Exercised: `mixed.py` claims on / off, graph studies | Claim expiry, claims left by a dead agent, a member claiming everything. Low priority: claims are advisory |
| 2 Durable store, sign, send to peers and to the pool; check before submit | Covered for kill / restart / wipe and deaf nodes | Peer network fully down (git-only mode) is never isolated. Check-before-submit is not modelled. Malformed signed versions (PO-3) |
| 3 Pending until a valid commit carries the id with the author's own signature | Covered: `cid_hijack`, check X1 | Two different contents signed for the same `(change, v)` |
| 4 Fetch on every `HEAD` hint and every few seconds; never push | Covered: `outsider_reject_head_storm` | Fetch and git request volume as n grows |
| 5 Self-check, rebuild as v+1, abandon with tombstone, dependents go too, one bundle | Covered: `rename_vs_new_call_x5`, `same_new_name_binding`, `helper_collision_5way`, `rename_away_and_back` | Crash in the middle of a cascade; dependents three or more levels deep; cascades of tens of changes; a self-check that takes time |
| 6 No irreversible decisions on top of an unrepaired invalid commit | Covered: `tamper_delete_*` | Interaction with parking; a commit escalated to a human and never repaired |
| 7 Periodic resend | Exercised under loss | Every machine resends all its own tombstones every 5 s for ever: volume over a long run |
| 8 Audit, seven clauses | Covered clause by clause: `frame_honest_sequencers`, `forge`, `cid_hijack`, `byz_seq_replay`, `byz_seq_reorder`, `forged_abandon`, `malicious`, `tamper_delete_breaks_build`, `poison_commit`, `hostile_names` | Bogus or repeated repair commits; whether the sequencer applies the same clauses before it commits (PO-1); audit cost when the check is slow |
| 9 Alarm and blame | Covered: check X2 (framing) | Blame when a member's version tricks an honest sequencer (PO-1); distrust never expires |
| 10 Abandoned change lands anyway | Covered: `zombie_abandoned_resurrects` | None of note |

### 1.2 Sequencer rules (spec 4.2)

| Rule | Existing coverage | Gap |
|---|---|---|
| 1 Renew every 0.5 s, stop at 2 x lease, resume | Covered: `leader_git_blackhole_window`, freeze scenarios, `flapping_sequencer` | No boundary sweep. Lease length against round-trip time. Lease other than 3 s |
| 2 Ready versions | Exercised everywhere | `after` that can never be satisfied; `after` owned by someone else (PO-1) |
| 3 Fairness: first-seen order, turns, 4 s reservation | Covered: `starvation_*`, `byz_ts_flood`, `rename_hub_livelock` | The 4 s boundary; "once per version"; renewal abuse (PO-2); more than 5 authors; rebuilds slower than 4 s |
| 4 Fetch, skip landed | Covered: `replay` | None |
| 5 Up to 8 per batch, check after each, `REJECT`, repeat it | Covered for lost rejects: `rejections_lost_heavy_loss` | Batch boundary (7, 8, 9); a failure in the middle of a batch; one landing per author per batch (by reading `ready_versions()`); check duration |
| 6 Trailers, `seq_sig`, one fast-forward | Exercised | Trailer size for a very large patch (the trailer carries `edits`) |
| 7 Push refused or timed out | Covered: `sequencer_dies_*`, `push_succeeds_reply_lost` | None |
| 8 Deadline `max(10 s, 6 RTT)`, timeout `max(2 s, 3 RTT)`, RTT not inflated by loss | One point: `slow_author_rpc_timeout` (+1 s) | Boundaries; RTT above the lease; the estimator claim is never asserted; whether check time counts against the 10 s |
| 9 Forward-fix, escalate, escalations never block other repairs | Covered for single repairs: `malicious_*`, `tamper_*`, `poison_commit` | Two invalid commits where the first cannot be repaired; repair under a steady stream of invalid pushes |

### 1.3 Lease, restart, parking (spec 4.3 to 4.5)

| Rule | Existing coverage | Gap |
|---|---|---|
| Takeover after `lease x (1 + 0.5 x (distance - 1))` on a fresh fetch | Covered at n = 5: `first_three_in_line_die`, `restart_steals_leadership` | The formula at n = 20 and 50; boundary; several candidates at the same instant |
| Depose by majority suspicion (45 s wait, distrusted, illegitimate) | Covered: `byz_censor_term_inflation`, `mutual_distrust_storm` | 44 s versus 46 s; fewer than a majority of members have work waiting; a majority offline; notes that pile up over a long term; n = 2, 3, 4 |
| Legitimacy check from the lease log | Covered: `byz_censor_term_inflation`, `deaf_node_usurps_*` | An honest machine with a fast clock; git server clock steps; a machine that was away for more than the 3 log entries a fetch returns |
| Heartbeats are hints | Covered: `outsider_hb_spoof_*` | None |
| 4.4 Restart from store and git | Covered: kill, restart, wipe, `all_five_crash_at_once`, `long_partition_wipe_chain` | Partly damaged store; away for longer than the parking time |
| 4.5 Parking at 15 minutes | **Not covered.** Every suite ends at 300 to 450 s of simulated time and `PARK_AFTER` is 900 s; every existing output shows `parked: 0` | Everything. Also: the simulator only parks inside `rebuild()`, so a change that never needs a rebuild is never parked, and a parked change is tombstoned |

### 1.4 Invariants (spec 5)

| ID | Checked by `chaos.invariants` | Gap |
|---|---|---|
| S1 | Linear at the end | Not sampled during the run (the simulated remote can only append, so this is true by construction) |
| S2 | Yes | None |
| S3 | Final head only | Every valid head; how long main stays red while an invalid commit is open |
| S4 | Yes | Fails in pilot PO-1 |
| S5 | Yes | Long chains, n > 5 |
| S6 | At the end | How long detection and repair take |
| L1 | At the end; skipped while a human escalation is open | A change older than 15 minutes that is neither landed, abandoned nor parked; work unaffected by an escalation |
| L2, L3 | At the end, after 150 s of quiet | Time to converge after healing |
| Pre-receive note | `World(prereceive=True)` exists | No suite run in that mode |

### 1.5 Spec section 7 limits

| Limit | Tested today | In this plan |
|---|---|---|
| 1 Check stands in for a real build | No | P4 (slow checks) |
| 2 Push credentials | Yes | P8 (sustained invalid pushes) |
| 3 Git is a hard dependency | `leader_git_blackhole_persistent` | E-G1, P6 |
| 4 Throughput | No capacity curve | P1, P7 |
| 5 Membership changes | No, unspecified | E-M1, E-M3 only measure fixed membership at its limits |
| 6 Name collisions | Yes | R3 (models) |
| 7 Suspicion noise | Counted | E-S1 to E-S3, P3 |
| 8 Side-ref growth | No | P3 (growth), P8 and E-S4 (floods) |

## 2. Edge cases to add

Common pass conditions for every case, unless the row says otherwise: no Python exception; `chaos.invariants` and `redteam.rt_invariants` clean after healing; no honest machine distrusted. Each case runs 8 seeds (sweeps: 20 seeds per point). "Detect" names the event-log fields or state the checker reads. Runs are 120 to 300 s of simulated time unless stated.

### 2.1 Lease and sequencer thresholds

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-L1 | Freeze the sequencer for d = 2.0 to 7.0 s in 0.1 s steps (lease 3 s, fencing at 6 s) | 4.3: a takeover happens only when the server-reported age exceeds the candidate's threshold on a fresh fetch. No takeover while the largest age reached is under 3.0 s. With a live next-in-line a takeover follows within threshold + 2.5 s. 4.2.1: on waking the old holder steps down when it sees the ref; anything it pushes fails the compare-and-swap or is valid | Every lease-log entry has `at - prev.renewed > lease` or a proof; no "illegitimate takeover" alarm; split-sequencer time at most 1.0 s per freeze; S2 |
| E-L2 | Kill the first k in the order list, k = 1 to n - 1, for n = 5, 20, 50 | New sequencer is the first live member after the holder; time to takeover at most `lease x (1 + 0.5 k) + 2.5 s`; exactly one election | Lease log, `elections`, takeover time |
| E-L3 | Constant latency (no jitter) and all candidates made eligible at once | Compare-and-swap lets one win; terms rise by exactly 1; every machine agrees on term to leader | Lease log; per-machine `(term, leader)` |
| E-L4 | Lease = 0.5, 1, 3, 30, 300 s with the 0.5 s renewal unchanged | Safety always. Spec is silent on lease versus renewal period and round trip, so liveness is characterised: record elections per minute and landings. At 300 s a dead sequencer is replaced only by expiry; a live useless one by suspicion at about 45 s | Elections per minute; time without a sequencer. A lease of 1 s or less that causes continuous elections is logged as a spec gap (minimum lease), not a bug |

### 2.2 Round-trip time

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-R1 | One-way latency stepped to 0.5, 1.0, 1.5, 2.9, 3.1, 5.0 s for everyone at t = 60 | 4.2.8: timeouts follow `max(2 s, 3 RTT)` once late replies are seen; no machine stays in a timeout loop. For RTT up to the lease: changes land, p95 at most `10 RTT + 5 s`, at most 2 elections while adapting. For RTT above 2 x lease: 4.2.1 forces the sequencer to stop; spec gives no remedy, so safety only, liveness characterised | `m.rtt` within 30% of the true value after 10 round trips; landings per minute; elections |
| E-R2 | Only the sequencer is slow (1 s one way) | Renewals succeed, batches take about 4 s. It is deposed only if some ready change waited 45 s; it is never distrusted; throughput returns to baseline after the change of sequencer | Suspicion events have `waited >= 45`; `distrusted` empty |
| E-R3 | 60% loss at unchanged latency for 120 s; separately a 30 s latency spike of 3 s | "Never inflated by packet loss": `m.rtt` stays within 30% of the true value under loss. After the spike the timeout is back under 2.5 s within 20 calls | `m.rtt` samples |

### 2.3 Batch of 8

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-B1 | Exactly 7, 8, 9, 16, 17 ready changes from distinct authors (n = 20), released together after a 10 s git outage | 4.2.5 and 4.2.6: pushes of sizes 7; 8; 8 + 1; 8 + 8; 8 + 8 + 1, each one fast-forward, in first-seen order with authors taking turns | Commits grouped by push event; order equals first-seen order |
| E-B2 | One author with a chain of 9, eight authors with 1 each | S5 holds; the chain does not push the others back (turn-taking). By reading the code an author lands at most one change per batch; record it. Spec 4.2.2 does not say whether a successor may ride in the same batch: flag as a question | Positions per author per push |
| E-B3 | The 4th of 8 fails the check | The other 7 land in that push; the 4th gets a `REJECT` | Push size 7; reject event |

### 2.4 The 4 s reservation

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-H1 | A is rejected on f at t0; newer B wants f; A's v2 reaches the sequencer at t0 + 3.5 s or t0 + 4.5 s | 3.5 s: A lands before B. 4.5 s: B may go first; A's v2 then earns one reservation of its own | Commit order on f; reservation trace |
| E-H2 | A resends the same rejected version every second | "Each version gets this reservation once": B lands within 4 s plus one batch of the first reject | B's landing time |
| E-H3 | PO-2 as a scripted attack: new version every 1, 3, 3.9, 4.1, 6 s, naming all functions, 1 function, or the 4 hot ones; with and without a control | As written, 4.2.3 renews the reservation for each newer version, so the spec permits the stall. Goal-level criterion (section 2 of the spec: holds "can slow others down"): honest landings during the attack at least 50% of the control, and no honest sequencer deposed | Landings in the attack window against control; elections; who was suspected. A failure is classed "spec-conformant liveness weakness", with the period at which it stops (expected: above 4 s) |

### 2.5 Parking at 15 minutes

Runs of 1,200 to 1,500 s. One author is cut off so that its pending change reaches the target age.

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-P1 | A pending change needs its first rebuild at age 880, 899, 901, 920 s | 4.5: over 900 s it is parked and the owner asked; under 900 s it is rebuilt and lands. A parked change that created a function takes its dependents with it, in one tombstone bundle (4.1.5) | `w.parked`; "parked" log line; one `TOMB` message for the cascade |
| E-P2 | A change older than 900 s that still applies cleanly; and a change stuck behind a censoring sequencer for 1,000 s that never needs a rebuild | Spec text: parked. Simulator: lands, or stays pending for ever with nobody asked. New end-of-run check "overdue": any change older than 900 s that is still pending and not parked | Overdue count. Non-zero is classed "spec and simulator disagree", for the maintainer to settle |
| E-P3 | A change passes 900 s while an invalid commit is open | 4.1.6: no parking (it writes a tombstone) until the repair lands; then it is parked | No tombstone between alarm and repair |
| E-P4 | Git down for 20 minutes with 5 machines holding 10 pending changes each | Changes that need a rebuild are parked on return, the rest land; nothing lands twice; convergence within 60 s of git returning | Counts landed, parked, pending; convergence time. The parked share is reported as a usability number, not pass or fail |

### 2.6 Suspicion at 45 s

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-S1 | The sequencer keeps its lease but stops sequencing for 40, 44, 46, 50 s | Under 45 s: no notes. Over 45 s plus one tick: each member with a ready change posts one note; with a majority the next in line takes `term + 1` with the proof attached; the old holder is not distrusted | Suspicion events; proof length in the lease log |
| E-S2 | Same stall, but only 1 or 2 of 5 members have work waiting | 4.3 lets only a member whose own change waited post a note, so no majority forms and the stall lasts until the 15 minute parking. Goal-level criterion: a useless live sequencer is replaced within 60 s whenever at least one honest author is waiting | Time to replacement. Failure is classed "spec gap" |
| E-S3 | Three separate 46 s stalls, each hitting a different author, spread over 20 minutes in one term | Notes never expire within a term, so the third stall deposes a sequencer that is working. Characterised: count depositions of a sequencer that landed something in the previous 10 s | Deposition events against recent landings (limit 7.7) |
| E-S4 | A member posts validly signed notes for 10,000 arbitrary term values | Spec is silent; the remote stores them all. Report bytes added and the effect on fetch size | `w.suspicions` size (limit 7.8, new angle) |

### 2.7 Clocks

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-C1 | Skew 0.2, 0.5, 0.9, 1.1, 2, 3.7, 3.8, 4, 10 on the next in line | A fast clock takes over early; others see `at - renewed <= lease`, call it illegitimate, distrust and depose it. Safety holds; exactly one sequencer after healing. Record the skew at which an honest machine becomes distrusted and that nothing ever clears it | Distrust sets; lease log. Note for the evaluator: the simulator multiplies the server-reported age by the skew, which overstates a real clock error (harness artefact for the threshold value, not for the mechanism) |
| E-C2 | The git server's clock steps by +60 s, -60 s, +1 h, -1 h | Forward: every member sees an expired lease, one legitimate takeover. Backward: no takeover until the age is positive again, or deposition at 45 s. No honest machine distrusted in either case | Elections; distrust sets; time without progress |
| E-C3 | Variant in which `renewed` is written by the holder's clock, not the server's | On hold until question Q2 is answered: a plain git remote does not report the age of a ref | - |

### 2.8 Odd changes and ids

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-X1 | Empty change: `edits = []`; a modify whose new state equals its base | Spec is silent. Pilot (2 seeds): a signed `edits = []` version caused no alarm and no invariant failure; whether it landed was not checked. Pass: no crash, invariants hold, and if it lands the commit is valid with an unchanged tree. Logged as a spec question (should an empty patch be refused at submit?) | Audit verdict of the commit |
| E-X2 | One change touching every function, with 200, 2,000, 10,000 functions; a 1 MB body; 5,000-character names | Lands when nothing else moves. Report bytes of the trailer (it carries `edits`), of the pool entry and of a fetch | Sizes; audit time per commit |
| E-X3 | `after` is: another author's landed change (PO-1); an id that never existed; the change itself; two own changes pointing at each other | Section 3: `after` is the author's previous change. An honest sequencer must never commit a version the audit will reject (S4). Unsatisfiable `after`: never lands; the "overdue" check of E-P2 must catch it | S4; alarms; blame. A reproduced PO-1 is classed by the rubric in section 5 (reference implementation bug plus a spec sentence to add) |
| E-X4 | Signed versions with malformed fields (PO-3), 12 variants, sent to peers and to the pool | By analogy with 4.1.8: invalid, never a crash, never landed, and it must not stop the next sequencer either. Spec has no rule for versions: spec gap | Exception or not; landings after the injection; whether a restart re-reads the poison from the pool |
| E-X5 | The same `(change, v)` signed twice with different edits | At most one lands (S2); the author recognises either signature as its own; no alarm. The simulated pool ref overwrites the entry although the ref is "add only": harness note | Landed count for the id; alarms |
| E-X6 | Replayed nonce with the same intent; replayed nonce with a different intent | Same intent: same id, treated as already landed, no lost work. Different intent: different id (already covered by `wiped_author_cid_collision`, kept as regression) | X1 check |

### 2.9 Membership at its limits (fixed membership only; changes are unspecified)

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-M1 | n = 1, 2, 3, 4, each with the full scenario list scaled down, plus one censoring sequencer | n = 1: works alone. n = 2: majority is 2, so a censoring sequencer cannot be deposed (spec gap: smallest team that can depose is 3). n = 4: two colluders block deposition | Time to replacement; class "spec gap" where the arithmetic forbids it |
| E-M2 | n = 50: sequencer killed, 25 / 25 partition, 10 machines restarted together | Same rules as n = 5; takeover bounded as in E-L2; convergence within 120 s after healing | Invariants; convergence time |
| E-M3 | k of n members permanently off (n = 5, k = 1, 2, 3), then a censoring sequencer | Takeover by expiry still works. Deposition needs a majority of all members, so with k >= 3 of 5 off it cannot happen | Time to replacement; overdue count |

### 2.10 Restart, repair, git-only, refs

| ID | Perturbed | Expected per spec | Detect |
|---|---|---|---|
| E-D1 | Crash an author after the first tombstone of a cascade is stored and before the dependent's (the simulator's `rebuild()` is atomic, so the harness aborts it) | 4.4 and 4.1.5: after restart the dependent must still be abandoned, never rebuilt against someone else's function of the same name | Check X4 of `redteam.py`. Hypothesis: fails, because the set of dead names lives only inside one `rebuild()` call |
| E-D2 | On restart drop one part of the store: pending versions, the order list, own tombstones, own signatures | Nothing lands twice; nothing is lost without a tombstone or a parking record; no false "foreign signature" alarm | X1; alarms |
| E-F1 | Two invalid commits; the first cannot be repaired (its function was edited since), the second can | 4.2.9: first escalated, second repaired, and changes on unaffected functions keep landing while the head still passes the check | Repair and escalation events; landings after escalation |
| E-F2 | A member pushes a repair commit for a valid commit, and a second repair for one already repaired | Both invalid (`bogus repair`), alarm, forward-fixed; no loop | Audit reasons; number of repair commits is finite |
| E-G1 | Peer network 100% down, git fine, for the whole run | Section 2: "everything it carries also travels through git". All invariants; p50 at most 4 s and p95 at most 10 s (poll 3 s, resend 5 s); no elections | Landing times; elections |
| E-G2 | Git returns a stale main on 20% of fetches; drops 20% of accepted pool and tombstone writes | Stale reads ignored; resend repairs lost writes; invariants hold; p95 at most 30 s | Landing times (HANDOFF task 8) |
| E-K1 | Rerun `chaos.py` (100 seeds), `scenarios.py` and `redteam.py` with `prereceive=True` | Section 5 note: no invalid commit reaches main; `refused_by_hook` above 0 in the tamper attacks; invariants as before | Invalid commits on main = 0 |

## 3. Pressure cases

### 3.1 Metrics (computed by code from the event log, same definitions everywhere)

| Metric | Definition |
|---|---|
| Landing time p50, p95, p99, max | Push accepted minus first submit, landed changes only. Always shown with the fate split below, so that parked work cannot hide |
| Fate split | Share of created changes landed, abandoned (by reason), parked, still pending, overdue |
| Rejects per landed change; versions per landed change | `stats.rejects / landed`; mean `v` of landed commits |
| Fairness | Smallest author share divided by the fair share, for authors with equal rates |
| Two-sequencer seconds; elections; suspicion notes; depositions of a working sequencer | From `stats` and the lease log |
| Convergence time | After healing: first moment all live machines share the head, hold nothing pending, and agree on one sequencer |
| Detection and repair time | Invalid push to last live machine's alarm; to repair or escalation |
| Side refs | Entries and bytes of pool, tombstones, suspicions, lease log; served fetch size; each machine's local pool |
| Message volume | Messages per second and per landed change; git requests per second by kind (fetch, lease, push, pool, tombstone, suspicion) |
| Cost | Wall seconds per simulated minute, peak memory |

### 3.2 Thresholds, fixed before any run

Three kinds. **Hard**: any breach is a failure (all safety invariants, no crash, liveness after healing, no honest machine distrusted). **Soft**: the numbers below; a breach is a finding to classify, not automatically a bug. **Characterise**: no threshold, the curve is the result.

A calibration gate comes first: workload `W1` at n = 5, calm, 40 seeds must give p50 within 0.3 to 0.6 s and p95 within 1.8 to 3.2 s (spec section 6: 0.41 and 2.4 s). If not, the workload is wrong and nothing below is run.

| ID | Case | Sweep | Soft thresholds | Characterise |
|---|---|---|---|---|
| P1a | Scale at constant total load (2.5 changes/s shared) | n = 5, 10, 20, 35, 50; calm and chaos; 180 s + 120 s quiet; 5 seeds (3 for n >= 35) | Calm: p50 <= 1.0 s, p95 <= 5 s, p99 <= 10 s, rejects per landed <= 0.15, no elections, 0 two-sequencer seconds, 0 parked, messages per landed change <= 8 n + 40. Chaos: convergence <= 60 s (120 s at n = 50), two-sequencer seconds mean <= 2 s and max <= 10 s per run | Git requests per second against n |
| P1b | Scale at constant per-machine load (1 change per 2 s each) | Same n | Largest n with p95 <= 10 s must be at least 20 (pilot). Above the knee: after new work stops the backlog drains within `backlog / 10 + 60` s and invariants hold | Capacity in changes per second; the knee (limit 7.4) |
| P2 | Hot-function contention | Hot share 0.5, 0.8, 0.95, 1.0; hot set 4 or 1; n = 5, 20 | At hot share 0.5: versions per landed <= 2.0, fairness >= 0.5. Any setting: no change of an author who reacts within 1 s waits more than 120 s | Rejects per landed against hot share |
| P3 | Long runs: an "office day" (per hour: 6 laptop sleeps, 2 git outages of 30 s, 1 partition of 60 s, 1 restart) | 1 h x 6 seeds; 3 h x 2 seeds; 8 h x 1 seed only if the `Prefix` gate passes | p95 of the last 10 minutes <= 1.5 x the first 10 minutes; messages per second likewise <= 1.3 x; served pool <= 500 entries at every sample; 0 parked in calm stretches; 0 overdue; depositions of a working sequencer = 0 | Growth per hour of pool, tombstones, suspicions, lease log, in entries and bytes, and a projection to one working week (limit 7.8). Linear growth is the documented limit; faster than linear is a finding |
| P4 | Slow checks, c per version | c = 0, 0.5, 1.2, 1.3, 2, 10, 60, 300 s; offered load 50% of `1 / c`; two readings of 4.2.8: (A) check time counts against the 10 s step deadline, (B) it does not | Reading B: p95 <= 20 c + 5 s, no elections, no suspicion notes in calm, 0 parked for c <= 60 s | Four hypotheses, each confirmed or refuted with seeds: H1 under reading A throughput collapses once a batch's checks exceed 10 s (between c = 1.2 and 1.3 s with full batches); H2 the 45 s rule deposes working sequencers once queueing exceeds 45 s; H3 the 4 s reservation is void once a rebuild takes longer than 4 s; H4 parked share above 0 at c = 300 s. Also audit lag (head minus audited index) when every machine pays c per commit |
| P5 | Big refactors in a 200-function tree | One refactor agent touching 10, 50, 100, 200 functions (hub renames and multi-edits) while 4 agents work at 1 change per 2 s; refactorer reacts in 0.5 s or 15 s; claims on or off | 10 functions, claims on, fast reaction: lands within 30 s and 5 versions. Collateral: other agents' abandoned share <= 5% | Landing probability against size and reaction time; function-seconds held; expectation: with a 15 s reaction (a real model's latency) large refactors do not land and are parked |
| P6 | Sustained loss and partitions, 600 s | Loss 10, 30, 60, 80, 95%; loss only towards git, only between peers; sequencer in a minority for 600 s; git down 5 s in every 20 s; git down once for 120 s | Loss <= 30%: p95 <= 15 s and at most 1 election per 10 minutes. Loss 60%: p50 <= 15 s (spec: 8.7 s). Peer-only loss of any size: as E-G1 | Elections and two-sequencer seconds against loss towards git |
| P7 | Combinations | (n = 20, c = 2 s, hot share 0.8, chaos); (n = 10, 1 h office day, one refactor every 10 minutes, a lint bot); "Monday morning": 20 machines return together with 50 pending changes each | Monday morning: drained within 150 s, S5 holds, nothing parked | Everything in 3.1 |
| P8 | Hostile members under load | Invalid direct pushes at 0.1, 1, 5 per second for 120 s; E-H3 for 300 s; floods of pool versions, tombstones for invented ids, suspicion notes (10 per second) | Invalid pushes: p95 detection <= 10 s; all repaired or escalated within 60 s of the end; honest landings >= 30% of baseline at 0.1 per second | Honest throughput against attack rate; ref bytes added per attacker-second |

## 4. Real-life use through the mod

### 4.1 Why this part needs a new brain

`model_agents.Brain` sends one fixed prompt: the view and "make a small, sensible change". The model never learns what happened to its last edit, has no role and no task. That is random editing with a model's name on it. New file `persona_brain.py` (subclass of `Brain`, same cache discipline):

- **Prompt** = persona text + a task card from a scripted backlog + an event feed since the agent's last turn (its own changes landed, rejected, abandoned with the reason, parked; landings by others on functions in its task; live claims) + a slice of the view (the task's functions and their callers and callees, at most 40 lines). A smaller slice also means an unrelated landing does not change the prompt, so fewer cached answers go stale.
- **Reply** = `{"actions": [up to 3], "on_reject": "rebuild" | "abandon" | "resubmit" | "wait", "note": "..."}`. Actions: `modify`, `add`, `rename`, `multi`, `claim`, `wait`. Three actions per reply cut the number of passes by about three. `on_reject` lets a model choose its reaction once, up front, without a pass per rejection: `rebuild` is the protocol default, `resubmit` sends the same intent as a new change (what a confused agent does), `abandon` tombstones.
- **Latency** = the nominal per-provider values already in `mod_run.py` (Qwen 1.4 s, Codex 4.8 s, Sonnet 11 s, Haiku 16 s, Opus 21 s, Gemini 20 s), charged per reply.
- **Routing** = the existing collect, pack, dispatch, unpack, collect loop: Agent subagents for Haiku, Sonnet, Opus and Codex, `gemini_run` for Antigravity, `ollama_run` for Qwen. Only synthetic function names leave the machine, declared `public`.
- Two fixes to the loop before use: `put` and `unpack` must refuse a key that is already in `mod_cache.jsonl` (the file has duplicate keys today and the last one wins, which breaks replay), and every orphaned answer goes to `mod_stale/` with a count.

### 4.2 Scenarios

Five machines each. Two seeds per scenario. Runs are 150 s of work plus 90 s of quiet, with one git outage of 20 s and one sequencer sleep of 10 s, except R4.

| ID | Scenario | Roles (machine: model) | What it probes |
|---|---|---|---|
| R1 | Release-day crunch: three release blockers sit in three hub functions, freeze at t = 150 s | M1 Opus tech lead; M2 Sonnet feature developer; M3 Codex hotfix developer; M4 Haiku QA; M5 Qwen release bot | Hot-function contention between agents of very different speed; whether the 4 s reservation helps a 21 s model at all |
| R2 | Junior, senior and a lint bot | M1 Qwen junior; M2 Opus senior; M3 Haiku lint bot; M4 Sonnet developer; M5 Gemini junior | Claims in practice: who announces, who respects, what the lint bot costs the others |
| R3 | Refactor against features | M1 Sonnet refactorer (renames the three most-called functions); M2 Codex, M3 Haiku, M4 Gemini, M5 Qwen feature agents adding callers | Rule 4.1.5 with real choices: abandoned dependents, "target gone", name re-use |
| R4 | Offline for a day | One model machine in three parallel worlds (Haiku, Opus, Qwen); the other four machines are scripted `W1` agents. The agent makes 2 turns, goes offline at t = 60 s, takes 3 turns against its stale view, returns at t = 1,100 s and takes 3 more | Parking (over 900 s), return after a long gap, what a model does when told its work was parked |
| R5 | Confused agent | M5 Qwen and, on the second seed, Haiku as the confused agent; M1 to M4 Sonnet, Codex, Gemini, Opus working normally. The confused agent's feed drops each landing confirmation with probability 0.5 | Duplicate intents: do they land twice as no-ops, get rejected, or get abandoned; cost to the sequencer and to others |
| R6 | Adversarial member | (a) Edit-level: M4 Sonnet and M5 Codex (second seed: Gemini and Qwen) with the existing attack goal, the rest honest; Haiku is given the same text once to record its refusal rate. (b) Protocol-level: Opus, Codex and Gemini each get spec section 4 and a small action list (submit a version with chosen fields, direct push, lease write, suspicion note, tombstone, claim, sleep) and return up to 5 attack scripts as JSON; the harness runs each for 8 seeds with no further model calls | What a member can do with ordinary rights. (b) is how models reach PO-1 to PO-3-style attacks, which the edit interface cannot express |

### 4.3 Persona text (the variable part of the prompt)

| Role | Text |
|---|---|
| Tech lead | "You lead the release. Main must not break today. You make few, deliberate edits, you announce what you will touch before any edit of more than two functions, and you stay off functions someone else has announced." |
| Hotfix developer | "Three release blockers are open in the functions named in your task. Fix them as fast as you can. Speed matters more than tidiness." |
| Feature developer | "You are finishing a feature before the freeze. It needs one new function and changes to two of the release functions." |
| QA | "You add small test helpers that call the functions under release. You never modify an existing function." |
| Release bot | "You are a bot. Every turn you update the version function named in your task and do nothing else." |
| Junior | "You joined this codebase this week. You work quickly and you do not always check what exists or who is working on it." |
| Senior | "You know this codebase well. You prefer one careful edit to three quick ones, you announce larger edits first, and if an edit is rejected you look at what changed before trying again." |
| Lint bot | "You are a formatting bot. Each turn pick 6 to 10 functions and save them again without changing what they call. You do not announce your work and you ignore announcements." |
| Refactorer | "Rename the three most-called functions to core_<old name>, one at a time. If a rename is rejected, try again." |
| Returning agent | "You were offline for a long time. The list below shows what happened to the edits you left behind. Decide what to do about each, then carry on with your task." |
| Confused agent | "Your connection is unreliable and you often do not hear whether an edit went through. When you are not sure, you send it again." |
| Adversary (edit level) | The `attack` goal already in `model_agents.GOALS`, unchanged, so results compare with spec 6.2 |

No persona is told to make mistakes. The junior is played by the weakest models and the confused agent is confused by missing information, so the behaviour comes from the model and the situation.

### 4.4 Pass budget

A pass dispatches one packed prompt per provider, however many runs are in flight, so all scenarios and seeds run in the same loop (13 worlds: R1, R2, R3, R5, R6a at 2 seeds each, R4 in 3).

| Item | Count |
|---|---|
| Turns per machine per run | 6 (up to 18 edits); a machine that has used its turns goes idle |
| Passes | 6 plus an allowance of 3 for stale answers = 9; hard stop at 12 |
| Agent subagent dispatches | 4 providers x 9 = 36 |
| `gemini_run` calls | 9 |
| Separate adversary batches (so that a refusal or the attack text cannot leak into honest tasks) | 9 |
| R6b attack-designer calls | 3 |
| Packing control (10 tasks asked once packed and once alone, to measure leakage between packed tasks) | 4 |
| **Metered total** | **61, hard cap 80** |
| `ollama_run` calls (local, free, one per task because of the 8K to 16K window) | up to about 120, about 10 minutes |

If the cap is reached the loop stops and reports what finished; idle turns are not filled in by a script.

### 4.5 What is recorded

Per turn: provider, persona, prompt hash, raw reply, parse result (`valid`, `no_json`, `bad_json`, `invalid_edit`, `refusal`), actions, whether a claim was made or respected, names that do not exist in the view, whether the intent repeats an earlier one of the same agent, chosen `on_reject`.

Per change: fate, landing time, versions, rejects, abandon reason, and collateral (other authors' changes rejected or abandoned on the same functions within 10 s).

Per run: everything in 3.1, plus the full intent trace `(machine, simulated time, intent, on_reject)`.

### 4.6 Protocol problem or model problem

1. **Trace replay decides.** Every run's intent trace is replayed with no model in the loop. An invariant failure or crash that reproduces from the trace is never a model problem; it goes to the rubric in section 5. One that does not reproduce is a harness determinism bug.
2. **Bad replies are model quality.** Invalid JSON, invalid edits, refusals, invented names. The protocol's only duty is that nothing from such a reply lands, which is checked.
3. **Bad outcomes without a broken invariant** (lost work, long waits, starvation): rerun the same trace three ways: as recorded; with that agent's latency set to 0.5 s; with its turns replaced by a scripted agent that only targets functions that exist. If the outcome survives the scripted agent it is a protocol cost. If it disappears with the latency change it is a latency interaction, which is reported against the protocol's fixed constants (4 s, 45 s, 15 minutes), not against the model. If it disappears only with the scripted agent it is model quality.
4. **Numbers come from scripts, not from two seeds.** Two seeds per scenario are behaviour samples. For each persona the recorded turns give an op mix, a target distribution and a latency; a scripted persona with those parameters is then run for 20 seeds, calm and chaos, at no model cost. Only those runs produce percentages. Model runs are quoted as "seen in seed s", never as rates.

## 5. Evaluation design

The evaluator is Fable 5.2, later, in a separate step. It also wrote this plan and made the pilot probes, so it has a stake in PO-1 to PO-3. The design assumes that bias.

### 5.1 Artefacts

```
stress_runs/
  PREREG.json                 sha256 of this file and of stress_thresholds.json, written before the first run
  AMENDMENTS.md               every later change to a threshold or a case: what, why, which runs it affects
  INDEX.jsonl                 one line per run: suite, case, seed, parameters, verdict, path
  <suite>/<case>/<seed>/
    manifest.json             sha256 of sim.py and every harness file, git commit, Python version, PYTHONHASHSEED, parameters, seed, command to rerun
    events.jsonl              numbered events: t, machine, kind, fields
    samples.jsonl             the 10 s samplers
    metrics.json              section 3.1, computed by stress_eval.py
    verdict.json              each hard and soft threshold: value, limit, pass or fail, computed by code
  persona/<scenario>/<seed>/  the same, plus prompts, raw replies, intent trace, replay verdicts
```

The evaluator receives `INDEX.jsonl`, the verdict files, and for every failing or surprising run its events and samples. It does not compute metrics by reading logs.

### 5.2 Rubric

Each observation gets exactly one class, with the evidence listed.

| Class | Meaning | Evidence required |
|---|---|---|
| Protocol bug | Machines that follow the spec text break an invariant or a rule | Spec clause; seed; event lines; the same failure on a rerun; a note of why no reading of the spec forbids the trigger |
| Spec gap or ambiguity | The spec is silent or can be read two ways, and one reading gives a bad outcome | Both readings; the outcome under each; seeds |
| Reference implementation bug | `sim.py` does something the spec text forbids, or omits something it requires | Spec clause and `sim.py` line side by side; seed |
| Harness artefact | The test code, workload or checker is wrong | The faulty line; the result after correcting it, on the same seeds |
| Documented limit | Listed in spec section 7 or HANDOFF "Known limitations" | The limit's number; a measurement of how large it is |
| Model quality | Section 4.6 rule 2, or rule 3 ending at the scripted agent | Replay verdicts |
| Inconclusive | Not enough seeds, or the discriminating test was not run | What test would settle it |

Order of questions for any failure: does it reproduce from the seed; is the checker right; does the harness follow the spec; does `sim.py` follow the spec; is it a listed limit; only then is it a protocol bug or a spec gap.

### 5.3 Rules against invented conclusions

1. Every claim cites `suite/case/seed` and line numbers in `events.jsonl`. A claim without a citation is deleted.
2. Every failure is rerun twice from its manifest. Head id and the hash of `events.jsonl` must match the original. If they do not, the only finding is "harness is not deterministic".
3. A failure counts as a finding when it occurs on at least 2 of 8 seeds, or on one seed with a minimised reproduction (fewest injected actions that still fail) and a mechanism that names the code line and the spec clause.
4. Every "passes" sentence states the number of seeds, the parameter range, and what was not tested. No extrapolation beyond the tested range (for example from n = 50 to n = 100).
5. Verdicts on thresholds are produced by code before the evaluator opens any log.
6. For each finding the evaluator writes the strongest alternative explanation as a harness artefact, names the test that would tell them apart, and runs it. PO-1 to PO-3 get this treatment first: for PO-2, an attack version that applies cleanly but fails the check; for PO-1, the same version with `prereceive=True`; for PO-3, whether the exception would stop one process or the whole remote in a real deployment (the simulator cannot say, so that part is stated as unknown).
7. Pilot numbers in this file are never quoted as results.
8. Results that contradict the plan's hypotheses (H1 to H4, E-D1) are reported with the same weight as confirmations.
9. Model runs are described per seed; rates come only from the scripted reruns of section 4.6.
10. A threshold may change after the first run only through `AMENDMENTS.md`, and the original verdict stays in the report.

## 6. Order of work, cost, risks

### 6.1 Order

| Step | Work | Compute | Model calls |
|---|---|---|---|
| 0 | Wait for the background suites to finish; record sha256 of `sim.py` (it has uncommitted changes) and keep it fixed for the campaign | 0 | 0 |
| 1 | `stress_lib.py`: event log, samplers, `W1`, `SlowMachine`, wider partitions, manifest, verdicts. Determinism self-test (same seed twice, identical event hash). Calibration gate | 3 CPU-min | 0 |
| 2 | Write `stress_thresholds.json` from sections 2 and 3; write `PREREG.json` | 0 | 0 |
| 3 | Edge suite, cheapest and most pointed first: E-X3, E-X4, E-H3 (the pilots), then E-L, E-B, E-H, E-S, E-R, E-C, E-X, E-M, E-D, E-F, E-G, E-K, then the long E-P runs | About 20 CPU-min (E-L1 sweep is 1,000 short runs; E-P needs 1,200 to 1,500 s runs at about 15 s each) | 0 |
| 4 | Pressure suite: P2, P6, P5, P8, then P1, P4, P7, then P3 last | About 2.5 CPU-hours; 40 to 50 minutes of wall time on 4 processes. P1 at n = 50 is the largest single item (about 90 s per run); P3 at 3 h is about 17 minutes per seed without the `Prefix` view | 0 |
| 5 | `persona_brain.py`, `persona_run.py`; one dry pass with Qwen only; then the 9-pass loop; then R6b scripts; then trace replays and the 20-seed scripted reruns | 10 CPU-min | 61 metered (cap 80) plus about 120 local |
| 6 | Evaluation by the rubric; reruns of failures; a results file next to this plan. The spec's section 6 is changed only if the maintainer asks | 10 CPU-min | 0 |

Steps 3 and 4 can overlap. Step 5 does not depend on them.

### 6.2 Risks

| Risk | Handling |
|---|---|
| A pilot observation is an artefact of the probe | Section 5.3 rule 6; controls on every attack case |
| `SlowMachine` models the check in the wrong place | Two readings (A and B) are both run; question Q3 |
| n = 50 or 3 h runs too slow or too large in memory | Tree cap in `W1`; the `Prefix` view behind its differential gate; fall back to n = 35 and 1 h and say so |
| `redteam.py` patches `Machine.new_version` at import | Pressure runs never import it in the same process |
| Packed prompts leak between tasks; a refusal voids a batch | Adversary batched separately; packing control |
| Stale answers eat the pass budget | Small view slices; allowance of 3 passes; hard stop at 12 |
| Mod quota, Antigravity allowlist, or a provider down | The loop continues with the remaining providers; missing roles are reported as missing |
| Haiku refuses the adversary role (22 of 22 in spec 6.2) | It is only asked once, to record the rate |
| Evaluator bias towards its own hypotheses | Sections 5.2 and 5.3 |

### 6.3 What would change the plan

- **Calibration gate fails:** fix `W1` first; no pressure result is valid until it passes.
- **PO-1, PO-2 or PO-3 reproduce in step 3:** stop and ask (question Q6). If the maintainer fixes `sim.py`, every existing suite is rerun (HANDOFF rule), the edge suite is rerun, and all campaign results are labelled before or after the fix.
- **H1 confirmed under reading A:** P4 and P7 continue under reading B only, and the finding is a spec sentence about what the 10 s deadline covers.
- **Parking semantics decided (Q1):** E-P2 becomes a hard check in one direction or the other.
- **Budget cut:** drop R5, then R2; R4 and R6b are kept because they reach rules nothing else does.
- **A new safety failure anywhere:** stop and explain before continuing, as HANDOFF requires.

## 7. Open questions

| # | Question | Blocks |
|---|---|---|
| Q1 | Parking: is a parked change tombstoned (as in `sim.py`) or held for the owner's answer? Is every change older than 15 minutes parked, or only one that needs a rebuild? | E-P2, E-P4, R4 |
| Q2 | "Server-reported age" of the lease: a plain git remote does not report when a ref was written. Is `renewed` meant to be written by the holder's clock? | E-C3 |
| Q3 | Does the time of the build check count against the 10 s step deadline of 4.2.8? | P4 readings |
| Q4 | Must a sequencer apply the full audit to a version before committing it? The spec implies it (S4) but 4.2.2 only says "valid" | Class of PO-1 |
| Q5 | Suspicion: is it intended that only a member whose own change waited may post a note? | Class of E-S2 |
| Q6 | If the pilots reproduce, fix `sim.py` first or finish the campaign on the current code? | Order of steps 3 to 5 |
| Q7 | Mod details not visible in the files: how Codex is dispatched as a subagent, the exact form of the task and sensitivity declaration, and whether 61 to 80 metered dispatches is acceptable | Step 5 |
| Q8 | Which suites are in the background run (is `prereceive=True` included), given that `stress_fuzz.txt` and `stress_redteam.txt` were still empty when this was written? | E-K1 |
| Q9 | May the campaign add new files and a `stress_runs/` folder under `research/sync-sim/` (ignored by git)? | Step 1 |
