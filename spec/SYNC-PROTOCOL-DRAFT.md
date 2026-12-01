# CLAN Code Sync Protocol — DRAFT v0.2

> Status: proposal, not normative. Target: CLAN v1.2, alongside the deferred "event-log / append-only delta state" item (V1.1-DRAFT, "Deferred to v1.2").
> Evidence: a discrete-event simulator, a chaos agent and an independent red-team suite in `research/sync-sim/`. Every number below comes from simulation, not from real deployments.

## 1. Problem

Agents belonging to different users, on different machines and models, work on one codebase at the same time. They need to:

- see each other's finished work within seconds;
- never land a change twice, never lose one, and never rewrite shared history;
- keep working through crashes, sleeping laptops, partitions, lost messages, git outages and a misbehaving member.

## 2. Fit with CLAN's concurrency rule

CLAN §24: *isolate writes, then deterministically fold. No locks, no CRDTs, no merge servers.*

- **Isolate:** each agent edits its own working copy and submits small signed changes.
- **Deterministic fold:** one member at a time holds the *sequencer role*. It is plain deterministic code with no model, and it is a role any member can hold, not a server.
- **No locks:** claims and per-function holds are advisory and expire. Ignoring them can slow others down but cannot break safety.
- **Git is the only shared authority.** Main, the sequencer lease and three side refs live on the git remote, and every update is a compare-and-swap. The peer network only makes things faster: everything it carries also travels through git.

## 3. Data

| Thing | Definition |
|---|---|
| Machine | One CLAN daemon, its agents, a working copy and a durable local store |
| Session config | In the `.clan`: member keys, member order list, lease length, check command |
| Change | One logical piece of work. `change_id = <author>:<hash of the author's secret, a 128-bit random nonce and the change's own intent>`. The id is bound to its author, and to its content so that a replayed nonce (restored snapshot) cannot reuse a landed id for different work |
| Version | One attempt to land a change (`v1`, `v2`, …), signed by the author over `(change_id, v, edits, after)` |
| Patch | Function-level edits `(unit, base_state, new_state)` |
| `after` | The author's previous change; this one may not land before it |
| Tombstone | Author-signed "this change is abandoned". Tombstones from one rebuild travel as a single bundle, never one by one |
| Commit trailers | `change, v, author, edits, after, sig`, plus `after_tomb` when `after` was abandoned, `term`, `seq`, and `seq_sig` (the sequencer's signature over parent, tree and trailers) |

Refs on the git remote:

| Ref | Contents | Update rule |
|---|---|---|
| `main` | Landed commits | Fast-forward only, force-push disabled |
| `refs/clan/lease` | `{term, leader, renewed}` | CAS on `(term, renewed)`. Renewal: same term and leader. Takeover: `term + 1` |
| `refs/clan/pool` | Signed versions | Add only |
| `refs/clan/tombs` | Signed tombstones | Add only |
| `refs/clan/suspect` | Signed "suspect term T" notes | Add only |

## 4. Rules

### 4.1 Worker (every machine)

1. Edit locally. Before an edit touching 3 or more functions, broadcast an advisory `CLAIM` with an expiry.
2. Store a finished change durably, sign it, send it to every peer **and** add it to `refs/clan/pool`. Run the check before submitting.
3. Keep the change pending until a **valid** commit on main carries its `change_id` with one of this author's own signatures.
4. Fetch main, the lease and the side refs on every `HEAD` hint and every few seconds. Never push to main.
5. **Self-check:** on every fetch, apply the first pending change to main and run the check. On failure, rebuild it as `v+1`; if the target unit is gone, abandon it with a signed tombstone, sent to peers and to `refs/clan/tombs`. `REJECT` is only a hint.
   - **Dependents of an abandoned change go with it.** A later change of the same author that mentions a function created by one of its abandoned changes is abandoned too, never rebuilt: if another author created a function of that name meanwhile, a rebuild would silently bind to it.
   - All tombstones produced by one rebuild are sent as **one message**, to peers and to `refs/clan/tombs`. Sent separately, the root's tombstone can arrive first, make its dependent ready, and let the dependent land before its own tombstone arrives.
6. **No irreversible decisions on top of an unrepaired invalid commit.** While one is open, don't rebuild or abandon.
7. Resend pending versions and own tombstones periodically.
8. **Audit every commit on main, in order.** A commit is valid only if all of these hold:
   - the sequencer signature is valid;
   - the author is a member, owns the change id, and signed the version;
   - the change has not already landed validly;
   - `after` landed earlier or has a valid tombstone;
   - the tree equals the parent with the patch applied;
   - the build check passes;
   - the trailers parse. A malformed commit is invalid, never a crash.
9. An invalid commit raises an alarm. Blame goes to the signing sequencer, or to the authenticated git pusher if the sequencer signature is missing or wrong, never to an unsigned name. Invalid commits are ignored when deciding what has landed.
10. If an author's abandoned change lands anyway, the author treats it as landed and tells its owner.

### 4.2 Sequencer (the lease holder)

1. Renew the lease every 0.5 s. Stop sequencing if the last successful renewal is older than 2× the lease. Safety does not depend on this: main's compare-and-swap does. If the lease turns out to still be its own, resume.
2. Ready versions: newest per change, valid, not landed, no tombstone, `after` landed or tombstoned.
3. **Fairness:**
   - order by when *this sequencer* first saw the change, never by an author-supplied time;
   - take turns across authors;
   - when the oldest change on a function is rejected, newer changes to that function wait up to 4 s while its author rebuilds. Each version gets this reservation once, and it is renewed only by a newer version.
4. Fetch main and the side refs. Skip anything already landed.
5. Apply up to 8 ready versions in order, checking after each. On conflict or a failed check, send `REJECT`; repeat the `REJECT` if the same version is resubmitted.
6. Commit with trailers and `seq_sig`, then push the batch as one fast-forward.
7. If the push is refused, refetch. If it times out, refetch and treat changes found in valid trailers as landed.
8. Every step has a deadline of `max(10 s, 6 × measured RTT)`. Timeouts are `max(2 s, 3 × RTT)`. RTT is learned from successful and late replies, never inflated by packet loss.
9. **Forward-fix, never rewrite.** For each invalid commit, push a repair commit. If the change itself was legitimate, the repair restores its signed patch; otherwise it reverts the commit. Only if the affected functions are unchanged since and the check passes. Otherwise escalate to a human. Escalated items never block other repairs.

### 4.3 Lease (who is sequencer)

- **Take over** when the lease's server-reported age exceeds `lease × (1 + 0.5 × (distance after the current holder in the order list − 1))`, judged on a fresh fetch: write `term + 1`, expecting the current `(term, renewed)`. A missing heartbeat triggers that fresh fetch immediately.
- **Depose a live but useless sequencer** by presenting signed suspicions from a majority of members for its term. A member posts a suspicion when:
  - its oldest ready change has waited 45 s under that sequencer; or
  - the sequencer is distrusted; or
  - the sequencer took the lease illegitimately.
- **Legitimacy:** every member checks each takeover in the lease log. A takeover is legitimate only if the previous lease had expired or a majority-suspicion proof is attached. An illegitimate taker is distrusted and suspected.
- Heartbeats are signed hints only. Authority comes from the lease ref.

### 4.4 Restart

Only the local store and git survive a restart. Pending work, rebuilds, timers and the view of the lease are re-derived from them.

### 4.5 Parking

A change older than 15 minutes is parked and its owner is asked.

## 5. Invariants

| ID | Invariant | Kind |
|---|---|---|
| S1 | Main is linear and never rewritten | Safety |
| S2 | At most one valid landing per change | Safety |
| S3 | Main's head passes the check | Safety |
| S4 | Honest sequencers never produce invalid commits | Safety |
| S5 | An author's changes land in the author's order | Safety |
| S6 | Every invalid commit is detected by every live machine, then forward-fixed or escalated | Safety |
| L1 | Every change from an author whose disk survives lands, or is abandoned or parked | Liveness |
| L2 | All live machines converge on main's head with nothing pending | Liveness |
| L3 | Exactly one sequencer after healing | Liveness |

S2 and S3 only hold for *valid* commits when a member with git push rights is malicious. A member can push garbage to main directly. The protocol guarantees detection, blame and repair. To prevent invalid commits ever landing, run the same audit as a server-side pre-receive hook (`World(prereceive=True)` in the simulator).

## 6. Results

Setup: 5 machines, 30–150 ms one-way latency, 1% background loss. Workload: a change about every 2 s per machine, half aimed at 4 hot functions. Chaos runs: 240 s of a new fault every 2–6 s, then everything healed and 150 s of quiet.

| Test | v0.1 | v0.2 |
|---|---|---|
| Random chaos, 600 seeds (100–399, 1000–1299) | 600 / 600 | 600 / 600 |
| Scripted scenarios | 20 / 20 | 20 / 20 |
| Mixed agent types (5 profiles, 4 configurations × 30 runs) | 120 / 120 | 120 / 120 |
| Red-team attacks (30 attacks × 8 seeds) | 8 / 30 fully pass | 26 / 30 fully pass; 29 / 30 after the fixes in §6.2 |
| Model-inspired attacks (4 attacks × 8 seeds, `redteam_models.py`) | not run | 4 / 4 after the fixes in §6.2 (the five-way `helper` collision failed 0 / 8 before) |
| Time with two machines acting as sequencer (300 chaos runs) | 20,516 s | 210 s |
| Landing time, no faults: median / 95th percentile | 0.41 / 2.5 s | 0.41 / 2.4 s |
| Landing time, chaos: median / 95th percentile | 12.5 / 120 s | 17.4 / 135 s (seeds 100–399); 13.9 / 125 s (1000–1299) |

Landing time per fault type, v0.2 (v0.1 in brackets), median:

| Fault | Median wait |
|---|---|
| Sequencer killed | 0.5 s (0.5 s) |
| Sequencer frozen | 0.6 s (0.5 s) |
| Partition | 0.5 s (0.5 s) |
| 60% packet loss | 8.7 s (8.6 s) |
| Git down 10 s | 7.4 s (11.2 s) |

Mixed agents with claims (calm, 95th-percentile wait):

| Agent | Wait |
|---|---|
| Fast agent | 3.3 s |
| Slow big-edit agent | 17.6 s |
| Careless agent | 17.3 s |
| Lint bot | 4.6 s |
| Slow reactor | 33 s |

Nothing was parked. Without claims, every agent waited longer (fast agent 8.5 s, slow reactor 61 s).

### Red-team findings against v0.1, and their v0.2 status

| Attack | v0.1 | v0.2 |
|---|---|---|
| Outsider spoofs heartbeats | Stalled or hijacked | Fixed: signed messages, lease in git |
| Forged abandon breaks author order | S5 broken | Fixed: signed tombstones |
| Member hijacks another's change id | Lost change | Fixed: ids bound to author |
| Wiped author re-mints a change id | Lost change | Fixed: 128-bit ids, and ids bound to the change's intent. Tested with a forced nonce replay, which did lose a change until the intent was added to the id (§6.2) |
| Malicious member reorders or replays commits | S5 / S2 broken, no alarm | Fixed: protocol-level audit, blame, forward-fix |
| Framing honest sequencers | All honest distrusted | Fixed: signed `seq`, blame the pusher |
| Deaf node or deaf sequencer | Stall | Fixed: lease in git, pool in git |
| Sequencer loses git, keeps heartbeating | Total stall | Fixed: lease expiry |
| Malicious member seizes the role and censors | Total stall | Fixed: legitimacy check plus majority suspicion |
| Slow author vs. fast author on one function | Starved | Fixed: first-seen order, turn-taking, function hold, adaptive timeouts |
| Tamper deletes functions others are editing | Honest work abandoned | Fixed: no decisions while an invalid commit is open |
| Poison commit (malformed trailers) | Every verifier crashed | Fixed: malformed is invalid |
| Restarted machine steals leadership | Election churn | Fixed |
| Abandoned change comes back as a zombie | Landed silently | Fixed: tombstones via git, plus a reconcile rule |
| Machine permanently cut off from git | Stalls own work | Limitation: a member that never reaches git can't confirm or rebuild its work; the others are unaffected |
| Two authors add a function with the same name | Dependent binds to the other's | Fixed: dependents of an abandoned add are abandoned, and the cascade's tombstones travel together (§6.2) |

### 6.2 Stress test with real models, and what it found

Real models drive the simulated agents (`research/sync-sim/model_agents.py`, `run_models.py`): Qwen 2.5 Coder 3B (local), Haiku, Sonnet and Opus through `claude -p`, and Codex through `codex exec`. Each decision gets the agent's local view, the reply is parsed into an intent, the measured model latency is charged as work time, and replies are cached per seed, machine and step. Only synthetic function names reach the models.

| Model | Valid edits | Median latency | Invalid replies |
|---|---|---|---|
| Qwen | 26 | 1.4 s | 0 |
| Codex | 12 | 4.8 s | 0 |
| Sonnet | 11 | 11 s | 0 |
| Haiku | 15 | 16 s | 0 |
| Opus | 9 | 21 s | 0 |

(Five machines, two seeds, chaos on, working normally.) Every invariant held in all 10 model runs (three-model lineups, normal and attacking, 3 seeds each; five-model lineups, normal and attacking, 2 seeds each). When told to cause conflicts, Haiku refused every time (22 of 22 replies had no valid edit), Qwen produced 16 invalid edits out of 43, and Sonnet complied with mostly `add` edits. Runs are short, so this shows no safety failure rather than proving there cannot be one.

Attacks written after watching what the models did (`redteam_models.py`) found one flaw in v0.2, and fixing it exposed a second:

| Finding | Cause | Fix |
|---|---|---|
| Five agents add `helper` at once: the losers' dependent changes landed calling the winner's `helper` (0 / 8 seeds passed) | A dependent change was rebuilt against the new tree, where the name now resolved to someone else's function. Its tombstone could also arrive after the root's, so the dependent landed first | §4.1 rule 5: abandon dependents of an abandoned add; send a cascade's tombstones in one message. Also fixes the old `same_new_name_binding` attack (2 / 8 before, 8 / 8 after) |
| A wiped machine whose randomness is rolled back reuses a nonce; the second change got the landed change's id and was silently lost | The change id did not depend on the change's content | §3: the id includes a hash of the change's intent. The rewritten `wiped_author_cid_collision` attack passes 8 / 8 |

Two harness artefacts were also corrected: the id-collision attack for 128-bit ids, and the starvation check, which counted a change abandoned because its target function was renamed as "starved". Red-team result after all fixes: 29 / 30; the remaining failure is a machine permanently cut off from git (a stated limit).

### 6.3 Work graph: does a graph make claims better?

Short answer: dependency information helps in one specific, small way; a graph neighbourhood does not. Full method, decision rules and numbers are in `research/sync-sim/GRAPH-STUDY.md`.

A first experiment (`graph_exp.py`: 150 functions, 5 scripted agents, no claims versus plain claims versus a 1-hop graph rule) showed a modest graph gain. A second, controlled study found that gain was not caused by the graph:

- **Which pairs can a graph predict?** Of 12,000 concurrent edit pairs, 8 to 19% interfere. Plain overlap of edit sets catches 86 to 90% of them with no false alarms; what it misses is always ripple (a new call against a rename of the callee). Announcing dependencies catches all of it. A 1-hop neighbourhood also catches all of it but flags 30 to 47% of all pairs, at 26 to 41% precision.
- **End to end** (4 calm settings, 40 paired seeds each): claims of any kind cut rejects per landed change from about 0.4 to 0.02 to 0.04. A **typed claim** (an edit announces the functions it writes, the callees it newly depends on, and the functions it removes or renames; two edits clash if they write the same function or one removes what the other depends on) cut it by a further 0.014 to 0.037 per landed change (every interval excludes 0), to ripple rejects of exactly 0, with landed changes per run within about 1% of plain claims and almost no waiting. The 1-hop graph rule did no better than a control that used a randomly relabelled graph.
- **Under chaos** no policy showed a measurable benefit (20 seeds, every interval includes 0): chaos injects conflicting edits that bypass claims.

- **Steering** (agents choosing which pending task to do next, fixed backlog, 40 paired seeds, two workloads, calm): doing the *least* contended task first made makespan 17 to 29 s *worse*. Doing the *most* contended first (exploratory, confirmed on fresh seeds) raised throughput by about 10 to 16%, with a small rise in rejects and 1.6 to 2.5 more tasks lost per run in three of four cells. Using other agents' published plans beat using the call graph. No shuffled-graph control was run for that variant, so it is not shown to be a graph effect. The simulator charges nothing for a rebuild; with an assumed rebuild cost, claims beat no claims once a rebuild costs roughly 8 to 18 s of agent time.

- **Hidden semantic coupling, other graph kinds, hybrids** (`research/sync-sim/graph_semantic.py`, Part 2 of `GRAPH-STUDY.md`): with shared resources the call graph and function-level claims cannot see, claims that declare resources, and a function-to-resource knowledge graph, each cut semantic conflicts and, together, gave the lowest total cost of any non-oracle policy when a semantic conflict costs 10 s or more of agent time (stated + knowledge graph: -30 to -73 s at 60 s per conflict, 20 to 40 paired seeds per setting, replicated on fresh seeds). Either alone matches the oracle when it is nearly complete; the hybrid is safest when both are partial. A knowledge graph with shuffled edges had no effect. Co-change history gated work too bluntly (net cost at 60 s per conflict); as a soft signal for ordering (most-linked task first) it beat the best gate by 15 to 25 s, but most of that gain survived shuffling the history, and 2 to 3 more tasks per run were lost. Allocating tasks by graph community without claims saved about 20 s but only while a rebuild costs under about 10 s. All of this is simulated against a generated ground truth and depends on its assumptions (regimes and sensitivity are in the study file); it should be re-run on real repositories' histories before it drives the format.

Proposal for v1.2 (non-normative, claims stay advisory): extend `CLAIM` with `reads` and `removes` lists. Not tested: steering and ordering work from the graph, history-based signals (the simulator's check cannot express semantic coupling), and real codebases. The gain is small because plain claims already remove most conflicts.

## 7. Limits and open questions

1. **Simulation only.** Function-level edits stand in for real diffs, and the check stands in for a real build and test run. Real test times will dominate latency.
2. **Push credentials are the trust boundary.** Without a pre-receive hook, a member with push rights can put invalid commits on main; they are detected, blamed and forward-fixed, not prevented. Revoking credentials is a human step.
3. **Git is a hard dependency.** A member that cannot reach git can't land work. A git-free mode would need real consensus (Raft or similar) among members.
4. **Throughput:** one sequencer, one batch of up to 8 changes per two round trips. Slow test suites will need parallel checking.
5. **Membership changes**, such as adding a member or rotating keys, are not specified.
6. **Name collisions:** when two authors add the same new function name, one add is abandoned and its author's dependents are abandoned with it (§4.1). Work is lost, never silently rebound. Two authors choosing one name is still a semantic conflict a human has to resolve.
7. **Suspicion tuning:** the 45 s progress threshold produced about 2,000 suspicion notes across 300 chaos runs. They are harmless but noisy.
8. **Side-ref growth:** pool, tombstone and suspicion refs need a garbage-collection rule.
