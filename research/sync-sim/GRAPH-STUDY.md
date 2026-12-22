# Work-graph study: can graphs reduce conflicts, where, and how much?

Written before any of the new numbers existed. The results section at the bottom is filled in only from runs that were
actually made; null and negative results stay in.

## Why the first experiment (`graph_exp.py`) could not show a benefit

Gaps in the experiment or in the graph policy I implemented, found by reading it again:

| # | Gap | Effect |
|---|---|---|
| G1 | **No locality.** Agents picked targets independently, weighted only by how often a function is called. Five agents over 150 functions rarely meet. Real agents work on features: connected neighbourhoods, often overlapping. | Contention was too low for any policy to matter. Plain claims already left about 0.01 rejects per landed change, so there was almost nothing to improve. |
| G2 | **Claims announced only what an agent edits, not what it depends on.** An agent adding a call to `v` does not claim `v`, so another agent renaming `v` sees nothing. The call edge does not exist yet, so a 1-hop neighbour check cannot see it either. | The most direct ripple conflict (new call versus rename of the callee) was invisible to the graph policy. |
| G3 | **The graph policy only refused.** It retried 12 random candidates and took the first that was allowed. It never chose the least conflicting task, never ordered a callee's change before its callers' changes. | It could remove conflicts only by luck of the draw, not by planning. |
| G4 | **Only the call graph, from a stale local view.** Nothing used history: which functions were edited together, or recently, by other agents. | The "understand the previous work" part of the idea was not implemented. |
| G5 | **Chaos confounds the metric.** The chaos agent injects same-function edits on purpose, bypassing claims, plus partitions and sequencer kills. | Under chaos, most rejects are fault-induced and no claim policy can touch them. Graph versus plain differences there say little about graphs. |
| G6 | **Claims lived 10 s after the edit was finished,** and were never released on landing. | Over-blocking: harmless pairs were refused. |
| G7 | **The simulator's "check" only tests that called names exist.** A real build or test would also catch changed behaviour or signatures. | Semantic ripple, where graphs would help most, is not representable. The study can only speak to name-resolution ripple and same-function conflicts. |
| G8 | **Statistics.** 20 seeds, a ratio of totals, no confidence intervals, no control for "any extra blocking helps". | A modest effect could not be told apart from noise. |

## Questions, in order

1. **Can graphs help at all (IFF)?** Take concurrent edits and ask an exact oracle which pairs really interfere (applying them in
   either order fails the patch or the check). Then ask which of those pairs a policy could have predicted from what an agent
   knows when it starts: plain overlap, 1-hop and 2-hop call-graph neighbours, announced read dependencies, co-edit history.
   Graphs can only help where (a) interfering pairs exist that plain overlap misses, and (b) a graph rule catches them at an
   acceptable false-alarm rate. If not, there is nothing to implement.
2. **Which gaps matter?** Each gap becomes a policy variant, and stage 1 says which are worth building.
3. **Does it work end to end?** Paired runs in the simulator, with the policies that stage 1 supports, a clustered workload with real contention,
   and a negative control (the same graph policy over a randomly relabelled graph, blocking about as many pairs).

## Decision rules (fixed in advance)

- A policy "helps" over plain claims only if the paired bootstrap 95% interval for the difference in rejects per landed
  change excludes 0 **and** landed changes per run are not worse by more than 3%.
- A gain only counts as coming from the graph if the shuffled-graph control does not show the same gain.
- Calm runs decide the question. Chaos runs are reported as a robustness check, and only the claim-avoidable categories
  (same-function and ripple rejects) are compared.
- If stage 1 shows plain overlap already catches nearly all interfering pairs, I stop and report that the graph has nothing to add on this simulator.

## Results

### Stage 1: can a rule predict interference? (`python3 graph_study.py pairs 300`, 12,000 pairs)

Exact oracle on pairs of edits drawn from one snapshot. 8 to 19% of concurrent pairs interfere (workload-dependent).

| Rule | Flags (share of all pairs) | Recall | Precision |
|---|---|---|---|
| Plain overlap of edit sets | 7 to 17% | 86 to 90% | 100% |
| Reads (also announce dependencies) | 14 to 28% | 100% | 58 to 69% |
| 1-hop neighbours (first experiment) | 30 to 47% | 100% | 26 to 41% |
| 2-hop neighbours | 56 to 68% | 100% | 15 to 28% |
| Reads + co-edit history | 58 to 84% | 100% | 13 to 23% |

Plain overlap misses 10 to 14% of interfering pairs, every one of them a ripple conflict (an added call against a renamed callee). Only
dependency information can catch those. Wider neighbourhoods and history added no recall on top of announced dependencies and
mostly block harmless pairs. In this simulator the check only tests that called names exist, so co-edit history has nothing to add;
that says nothing about real semantic coupling (gap G7).

### Stage 3: end to end, paired seeds (`python3 graph_study.py e2e N <workload> calm|chaos [heavy]`)

Rejects per landed change (conflicts plus ripple). No invariant failed in any run.

| Setting (seeds) | none | plain | graph1 | graph1 shuffled | typed |
|---|---|---|---|---|---|
| Clustered, calm (40) | 0.408 | 0.0193 | 0.0053 | 0.0034 | 0.0019 |
| Clustered, rename-heavy, calm (40) | 0.602 | 0.0323 | 0.0087 | 0.0095 | 0.0017 |
| Tightly clustered, calm (40) | 0.447 | 0.0173 | 0.0054 | 0.0053 | 0.0036 |
| Clustered, rename-heavy, long edits, calm (40) | 0.425 | 0.0380 | 0.0119 | 0.0082 | 0.0007 |
| Clustered, rename-heavy, chaos (20) | 0.889 | 0.381 | 0.309 | 0.323 | 0.365 |

Paired difference against plain, rejects per landed change, 95% bootstrap interval, and the change in landed changes per run:

| Setting | graph1 | graph1 shuffled | typed | typed: landed per run |
|---|---|---|---|---|
| Clustered, calm | -0.0142 [-0.0205, -0.0080] | -0.0161 [-0.0218, -0.0106] | **-0.0175 [-0.0238, -0.0114]** | +0.2% [-0.6, +1.0] |
| Rename-heavy, calm | -0.0237 [-0.0331, -0.0144] | -0.0228 [-0.0321, -0.0138] | **-0.0305 [-0.0392, -0.0225]** | -0.7% [-1.7, +0.4] |
| Tightly clustered, calm | -0.0117 [-0.0175, -0.0063] | -0.0118 [-0.0173, -0.0066] | **-0.0136 [-0.0187, -0.0088]** | -0.3% [-1.1, +0.4] |
| Rename-heavy, long edits, calm | -0.0254 [-0.0410, -0.0106] | -0.0294 [-0.0425, -0.0177] | **-0.0368 [-0.0500, -0.0250]** | +0.0% [-1.4, +1.4] |
| Rename-heavy, chaos | -0.088 [-0.218, +0.030] | -0.072 [-0.163, +0.013] | -0.019 [-0.104, +0.086] | +1.1% [-2.9, +4.6] |

Ripple rejects per landed change, calm: plain 0.0128 to 0.0373; typed 0.0000 in all four settings.
Idle turns spent waiting per run: typed about 0.1, graph1 1.1 to 2.1.

## Verdict against the decision rules

1. **Typed claims help in calm runs.** In all four calm settings the interval for rejects per landed change excludes 0, and landed
   changes per run stay within about 1% of plain (worst interval lower bound -1.7%). They remove the entire ripple component that
   plain claims leave, with almost no waiting.
2. **The first graph rule's gain is not a graph effect.** In all four calm settings the shuffled-graph control (a randomly relabelled
   graph that blocks about as many edits) gains as much as the real graph rule: the differences between them are within noise. The
   first experiment's modest "graph beats plain" result came from extra blocking. Typed claims beat both, because they are precise
   (stage 1: precision close to 100% against 26 to 41% for 1-hop), not because they look at a wider neighbourhood.
3. **Under chaos nothing is shown.** Every interval includes 0 (20 seeds, large spread). Chaos injects conflicting edits that bypass
   claims, so most rejects are not avoidable by any claim policy.
4. A shorter claim lifetime (2 s instead of 10 s after the edit) gave no clear difference from typed.

## What this does and does not say

- Graph-derived dependency information is useful, in one specific form: claims that declare what an edit writes, what it newly
  depends on and what it removes. That is the kind of information a call graph provides.
- The absolute gain is small because plain claims already remove most conflicts: about 1 to 4 fewer rejects per hundred landed
  changes at this contention.
- Typed claims were not run against a control that corrupts the dependency information, so I can show the gain is
  targeted (it removes ripple rejects exactly) but not that wrong graph data would lose it.
- Not tested: steering agents towards non-conflicting work or ordering a callee's change before its callers' (gap G3), co-edit or
  recency history in a simulator with semantic coupling (gap G7), two or more hops of dependency, and real codebases and real agents.
  The call graph here is synthetic and the edits are scripted. These are the places where more benefit might exist; the data
  collected so far does not show it.



---

## Steering test (written before it was run)

Question: can agents use the graph to choose *which of their own pending tasks to do next*, so that conflicts are deferred
instead of refused or re-rolled?

**Why the earlier setup could not test this.** In stage 3, a blocked agent threw its proposal away and drew a fresh random one, which is
free steering by rejection sampling and not how real work behaves. Here each agent has a fixed backlog of 12 tasks from its focus
area (generated up front, all of them must be done), blocked tasks are deferred, never discarded, and the measure that matters is how
long the whole batch takes (makespan), not how many random edits land.

**Variants** (all use the same typed-claim gate on work in flight, so only the choice of the next task differs):

| Variant | How the next task is chosen |
|---|---|
| none / plain-fifo / typed-fifo | first allowed task in backlog order (reference points) |
| typed + steer-planned | the allowed task that clashes with the fewest *planned* tasks of the other agents, using the typed rule. Needs agents to publish their backlog (stated, no graph inference) |
| typed + steer-graph1 | the allowed task with the fewest planned tasks of others within one call-graph hop of what it edits or depends on |
| typed + steer-graph1-shuffled | as steer-graph1 over a randomly relabelled graph (control) |

**Metrics, per seed, paired:** rejects per landed change, makespan (simulated seconds until the last task is issued), idle waits,
tasks abandoned, tasks dropped because their target vanished.

**Decision rules.**
1. A steering variant "helps" over typed-fifo only if the paired 95% bootstrap interval for rejects per landed change **or** for
   makespan excludes 0 in the good direction, and the other is not worse beyond its own interval (no trade of one for the other).
2. Steering counts as a *graph* effect only if steer-graph1 beats steer-graph1-shuffled the same way, and as better than stated
   planning only if it beats steer-planned.
3. Calm runs decide. Chaos is not run: stage 3 showed it drowns out claim effects.
4. If nothing clears rule 1, the report says steering does not help in this simulator.


### Steering results (`python3 graph_study.py steer 40 <workload> [first seed]`)

Two workloads (clustered rename-heavy; tightly clustered), 40 paired seeds each, calm, 12-task backlog per agent. No invariant failed.
All differences are against typed-fifo (typed-claim gate, first allowed task), 95% bootstrap intervals.

**Pre-registered variants (do the least contended task first), seeds 0 to 39.** They fail decision rule 1. Rejects do not improve
(typed claims already leave almost none: 0.0016 and 0.0072 per landed change). Makespan gets worse in both workloads:

| Variant | Makespan, rename-heavy | Makespan, tightly clustered |
|---|---|---|
| steer-planned (stated planned work, typed rule) | +29.4 s [+22.7, +36.3] | +28.9 s [+22.6, +34.9] |
| steer-graph1 (1-hop graph) | +26.3 s [+19.5, +33.3] | +17.6 s [+8.2, +27.0] |
| steer-graph1-shuffled (control) | +24.3 s [+16.9, +32.1] | +20.0 s [+12.8, +27.0] |

Deferring the contended tasks leaves them for the end, where all agents' remaining tasks clash and serialise. The 1-hop graph variant is no
different from its shuffled control.

**Exploratory variants (do the most contended task first).** Added after a 3-seed smoke test, so they were confirmed on fresh seeds
100 to 139 before being believed. The confirmation agrees with the first pass:

| Variant (fresh seeds) | Makespan | Landed per 100 s | Rejects per landed change | Tasks lost per run (typed-fifo) |
|---|---|---|---|---|
| Rename-heavy: steer-planned-hi | -33.5 s [-39.9, -26.9] | +3.81 [+2.91, +4.67] | +0.0054 [-0.0033, +0.0150] | 7.10 (5.53) |
| Rename-heavy: steer-graph1-hi | -23.8 s [-29.9, -17.9] | +3.26 [+2.48, +4.01] | +0.0090 [-0.0021, +0.0223] | 5.42 (5.53) |
| Tightly clustered: steer-planned-hi | -29.8 s [-38.0, -21.5] | +3.55 [+2.43, +4.65] | +0.0072 [+0.0002, +0.0147] | 5.90 (3.40) |
| Tightly clustered: steer-graph1-hi | -23.7 s [-32.7, -15.0] | +2.43 [+1.29, +3.61] | +0.0099 [+0.0023, +0.0181] | 5.83 (3.40) |

Most contended first raises throughput by about 10 to 16% (landed changes per 100 s), at the price of a slightly higher reject rate
(small; not clearly different from zero in one workload) and, in three of four cells, 1.6 to 2.5 more tasks per run lost because an
early rename removed another agent's target. Landed per 100 s already counts those lost tasks against it, but I cannot rule out that part of the
speed-up is work that simply did not happen.

**What this does and does not show.**
- Steering by the graph is not what helped. In both workloads the stated version (steer-planned-hi, which uses other agents' published
  plans and the typed rule, no graph inference) did better than the 1-hop graph version (makespan -33.5 s vs -23.8 s, -29.8 s vs -23.7 s).
- I did not run a shuffled-graph control for the "-hi" variants, so I cannot say whether graph-hi's gain is a graph effect at all.
- It is a scheduling effect (order the contended work early), and it needs agents to publish their backlog, which has costs (see below).
- In this fixed-backlog model, no claims at all has the best makespan (about 140 s against 168 to 202 s), because the simulator charges
  nothing for a rebuild after a reject. With an assumed cost of c seconds of agent time per rebuild (makespan + c x rejects / 5),
  claims win once a rebuild costs roughly 8 s (with most-contended-first) to 18 s (typed, first allowed): at c = 20, none is 211 s
  against 170 s and 203 s. This is an approximation, and the right c for real agents is unknown.

## Downsides of graph-derived coordination versus stated claims

"Stated" means an agent says what it will change, read and remove. "Graph-derived" means the system infers conflicts from the code's
structure. Each point is marked by how I know it.

| # | Downside of graph-derived | Basis |
|---|---|---|
| 1 | **It cannot see work in progress.** A graph is built from landed code, or at best an agent's snapshot. Only a claim says what another agent is changing now. Every graph rule here still needed claims and only widened them. | By construction; every policy here used claims |
| 2 | **It over-blocks.** 1-hop flagged 30 to 47% of concurrent pairs at 26 to 41% precision; 2-hop 56 to 68% at 15 to 28%; history 58 to 84% at 13 to 23%. Typed claims were close to 100% precise. The cost showed as waiting (1.1 to 2.1 idle turns per run against about 0.1). | Measured (stage 1, stage 3) |
| 3 | **The gain was not from structure.** A randomly relabelled graph gained as much as the real 1-hop graph in all four calm settings. | Measured |
| 4 | **Stated planning beat graph steering.** Using other agents' published plans did better than using the call graph (see above). | Measured |
| 5 | **Incomplete edges.** Static graphs miss dynamic dispatch, reflection, callbacks, config, database schema, generated code and cross-service links. The simulator's check cannot express any of it, so this false-negative risk is not measured here. | Reasoned, untested |
| 6 | **Stale or divergent graphs.** Every machine must derive the same graph from the same log, or machines disagree about who conflicts. That needs a pinned, deterministic extractor, and CLAN's rule is a deterministic fold of the log. | Reasoned, untested |
| 7 | **Cost and upkeep.** A parser per language, incremental updates on every landed commit, and each machine holds its own index (no server). | Reasoned |
| 8 | **Attack surface.** A graph built from member-written code can be gamed: a member can add calls to a hub function so that neighbourhood rules block many honest edits. A stated claim is bounded by what it names and by expiry; a neighbourhood rule multiplies one edit into many blocked functions. Claims stay advisory, so safety is untouched, but availability and fairness suffer. | Reasoned, untested |
| 9 | **More information leaks.** Sharing graphs or backlogs reveals code structure and plans to every peer. Stated claims reveal only the names claimed. This matters most when members belong to different organisations. | Reasoned |
| 10 | **Harder to explain.** "That function is near something agent M3 is editing" is harder for a person or agent to act on than "M3 claimed it". | Reasoned |

Where the graph does earn its place: it can *derive* the typed claim. A rename's claim includes the function's callers, and a new call
records its callee. Those come from the call graph, and the agent should not have to list them. The result that worked was stated intent
plus graph-derived exact dependencies, not graph neighbourhoods.


---

# Part 2: the graph kinds Part 1 did not test

Part 1 left a list of "might help" items. Part 2 tests them, after a look at existing research. Written before any Part 2 number existed.

## Prior art (what I could read; abstracts and snippets, not full papers)

| Work | What it is | Relevance |
|---|---|---|
| Palantir (Sarma, Redmiles, van der Hoek, IEEE TSE 38(4), 2012) | Workspace awareness: tells developers about concurrent changes to the same file and dependency violations in ongoing parallel work, so conflicts are found early. Evaluated in two lab experiments. | The closest ancestor of "claims plus derived dependencies" (stated work plus inferred dependency violations). |
| Crystal (Brun et al., ESEC/FSE 2011) and "Early Detection of Collaboration Conflicts and Risks" (TSE 2013) | Titles found; I could not retrieve their content. From memory only: run the merge, build and tests speculatively in the background to warn early. | The "executable checker as guarantee" idea. Not verified here. |
| "Passes Alone, Fails Together" / `stale` benchmark (Xia, Wu, Park, arXiv 2609.25396, EXPRESS 2026) | Parallel coding agents' patches that pass alone but fail merged, typically when one agent changes an interface or rule another still relies on. Counts only failures introduced by combining. Three tiers: synthetic, merged PR pairs, constructed Django tasks. | Semantic coupling is real and measured. My simulator cannot express it (gap G7). |
| MergeGym (arXiv 2610.04779) | On 715 PR pairs (167 textual conflicts), 47.3% of conflicts occur although the two PRs touch disjoint authored files. A standalone "lineage-union" rule reaches held-out AUROC 0.877. Separates cheap prediction signals (prioritise work) from an executable checker (establishes the property). Scheduling: first-in-first-out serialisation removes all observed scope collisions at 167.3% median makespan inflation; an oracle gate with perfect knowledge of future overlap removes them at 33.4%. | History/lineage graphs predict conflicts on real repositories; file-level claims miss about half of them; blocking has a large time cost even with perfect foresight. |
| Co-Coder, "When Parallelism Pays Off" (Yang et al., arXiv 2606.00953) | Models multi-agent coding as graph partitioning: build a dependency graph by static analysis, isolate hub files, partition by community detection, schedule dependency-aware. Reported to improve the cost/speed trade-off most on dependency-dense projects. | A use of the graph I never tested: assign work so agents live in different communities instead of making them wait on claims. |
| CodeCRDT (arXiv 2510.18893) and AgentRoom (arXiv 2608.23740) | CRDT-backed shared workspaces for concurrent coding agents. CodeCRDT reports up to 21.1% speed-up on some tasks and up to 39.4% slowdown on others. AgentRoom reports that uncoordinated parallel agents underperformed a single agent because one overwrote the other's file. | Coordination is needed; shared-state alone has mixed speed results. |
| Zep / Graphiti (arXiv 2501.13956) | Temporal knowledge graph for agent memory: bi-temporal (valid time versus ingestion time), facts are invalidated, never deleted. | A format candidate for a work graph: CLAN's signed log already has the two times (author's creation versus landing). |
| RepoGraph, CodexGraph, code knowledge graphs for agents | Repository graphs (functions, calls, types) mostly used to retrieve context for one agent. Some blog benchmark numbers are unverified and not used here. | Existing graph formats exist, but for context, not for coordinating several agents. |
| Co-change / evolutionary coupling (several papers), semantic-conflict detectors (unit tests, static analysis, symbolic execution, LLM-based) | History-derived coupling graphs; detectors that find conflicts after the fact. One paper warns that tangled commits make co-commit a noisy signal. | The two dynamic graph signals I test: co-change history and recency. |

I found no ready-made graph format for coordinating several coding agents. The closest are the history/lineage idea, graph partitioning for task assignment, and the predictor-versus-checker split.

## Plan

**World.** Add what Part 1 could not express: *hidden semantic coupling*. 25 shared resources (tables, config keys, interface contracts). Each
function uses 0 to 2 of them, as a reader or a writer; some resources are shared along call edges and some are not. A behaviour-changing edit to
a function that writes a resource clashes with any concurrent edit of a function that uses it. This is ground truth that the call graph and
function-level claims cannot see. Feature tasks edit several functions that share a resource, so history carries a signal.
No change to the protocol or `sim.py`: semantic conflicts are counted outside it, among changes whose [start, land] windows overlap.

**What each policy can see at the moment it decides.**

| Policy | Information | Kind |
|---|---|---|
| typed | functions written, newly called, removed | stated, function level (Part 1's best) |
| typed + stated resources | the agent also declares the resources it will change or use, each correct with probability 0.8 | stated |
| typed + call 1-hop | structural neighbours of what it edits | static graph |
| typed + knowledge graph | resources of the edited functions from a function-to-resource graph that knows each true edge with probability 0.7 and adds false ones | knowledge graph |
| typed + lineage | functions co-edited in the last 40 landed commits plus 100 commits of prior history | dynamic (co-change) graph |
| hybrids | stated resources + knowledge graph, + lineage | hybrid |
| controls | knowledge graph and lineage with their edges randomly relabelled | shuffled-graph controls |

**Experiments.**
1. *Prediction* (as stage 1): on concurrent pairs, which signal predicts the hidden semantic conflicts, at what recall and precision?
2. *Gating end to end* (fixed 12-task backlogs, 40 paired seeds): semantic conflicts per landed change, protocol rejects, waiting, makespan, and a composite cost
   `makespan + c * semantic conflicts / 5` for c = 20 and 60 seconds of agent time per conflict (a semantic conflict that has to be found and fixed later).
3. *Allocation* (new): the same pool of tasks handed out to agents (a) at random, (b) by call-graph communities, (c) by knowledge-graph communities (functions
   plus resources), with typed claims on top. Does partitioning by design beat waiting?
4. *Sensitivity*: the answer depends on assumptions I chose, so each is varied: how much coupling is visible in the call graph (0.1, 0.5, 0.9), knowledge-graph recall
   (0.3, 0.7, 1.0), probability an agent states its resources correctly (0.4, 0.8, 1.0). The deliverable is a map of which signal wins under which conditions, not one winner.

**Decision rules (fixed in advance).**
1. A policy "helps" over typed only if the paired 95% bootstrap interval for semantic conflicts per landed change excludes 0, **and** the composite cost at
   c = 60 is lower with an interval excluding 0 (a policy that removes conflicts by waiting forever does not count), **and** landed per 100 s is not worse by more than 5%.
2. A gain counts as coming from the graph only if the shuffled-graph control does not show the same gain.
3. A hybrid counts as better than its parts only if it beats the best single part by the same standard.
4. Everything in this part depends on the ground truth I generate. If a result flips across the sensitivity settings, I report the regimes, not a winner.
5. Anything added after seeing results is labelled exploratory and confirmed on fresh seeds.


## Part 2 results

All in the semantic world: 150 functions, 25 hidden shared resources, 5 scripted agents, fixed 12-task backlogs, calm, paired seeds,
95% bootstrap intervals. No invariant failed in any run. Everything below depends on the ground truth I generate (see "What this does
not show").

### Prediction (`graph_semantic.py pairs 400`): 4,000 concurrent pairs, 7.0% clash on a hidden resource

Precision is understated for every row: each policy includes the typed rule, whose flags are real protocol conflicts but not semantic ones.

| Signal | Flags (share of pairs) | Recall | Precision |
|---|---|---|---|
| typed (function level only) | 8.0% | 0.32 | 0.28 |
| + stated resources (each correct with p = 0.8) | 10.9% | 0.75 | 0.48 |
| + call graph 1-hop | 31.9% | 0.55 | 0.12 |
| + knowledge graph (recall 0.7, 10% false edges) | 10.9% | 0.67 | 0.43 |
| + co-change history (lineage) | 17.3% | 0.63 | 0.25 |
| + stated + knowledge graph | 12.2% | 0.85 | 0.49 |
| + stated + knowledge graph + lineage | 20.0% | 0.94 | 0.33 |
| + knowledge graph, edges shuffled (control) | 9.2% | 0.34 | 0.25 |
| + lineage, edges shuffled (control) | 14.0% | 0.38 | 0.19 |

The shuffled controls drop most of the recall, so the signal comes from structure, not from flagging more pairs. With 30% of couplings undocumented
(invisible to both stating and the knowledge graph), recall is: stated 0.59, knowledge graph 0.55, lineage 0.63 (unchanged, because history sees behaviour),
stated + knowledge graph 0.66, with lineage 0.83. Recall of stated and knowledge-graph rows moves one-for-one with the accuracy I assume for them (stated at p = 1.0 reaches the oracle's recall of 1.0).

### End to end, gating: cost versus typed claims

Cost = makespan + 60 s per semantic conflict / 5 agents. Negative is better. Mean difference with 95% interval, seconds.

| Setting (seeds) | stated | knowledge graph | stated + KG | + lineage | lineage alone | call graph | oracle |
|---|---|---|---|---|---|---|---|
| default (0-39) | -37.6 [-47.5, -28.0] | -34.0 [-45.5, -23.3] | **-53.9 [-66.0, -42.5]** | -7.3 [-21.4, +6.5] | +20.8 [+9.0, +32.4] | +59.9 [+45.7, +74.1] | -71.7 |
| default, replication (200-239) | -37.4 [-48.4, -26.9] | -39.4 [-52.1, -27.3] | **-61.1 [-73.1, -49.0]** | -4.5 [-19.4, +11.0] | +22.1 [+7.1, +38.7] | not run | -66.8 |
| call-graph-visible coupling 0.1 (30) | -32.7 | -23.7 | -41.2 | +6.1 | +22.2 | +82.2 | -54.1 |
| call-graph-visible coupling 0.9 (30) | -42.3 | -45.8 | -68.7 | -5.5 | +19.2 | +62.2 | -79.1 |
| knowledge-graph recall 0.3 (30) | -38.8 | -1.1 (not clear) | -42.4 | +6.5 | +21.1 | +62.3 | -74.3 |
| knowledge-graph recall 1.0 (30) | -38.8 | -72.7 (= oracle) | -72.7 | -16.1 | +21.1 | +62.3 | -74.3 |
| agents state 40% of resources (30) | -8.1 (not clear) | -38.0 | -43.2 | -4.5 | +21.1 | +62.3 | -74.3 |
| agents state 100% (30) | -74.3 (= oracle) | -38.0 | -72.4 | -16.9 | +21.1 | +62.3 | -74.3 |
| 30% undocumented (30) | -22.6 | -29.0 | -34.9 | +9.0 | +21.1 | +62.3 | -74.3 |
| 30% undocumented, replication (200-239) | -25.0 | -23.5 | -30.1 | +5.6 | +22.1 | not run | -66.8 |

Controls (default setting, 0-39): knowledge graph with shuffled edges +4.0 [-3.8, +12.1] (no effect, so the knowledge graph's gain is structural);
history with shuffled edges +39.4 [+28.1, +51.6] with almost no drop in semantic conflicts.

**Break-even** (seeds 200-239): how many agent-seconds one semantic conflict must cost before a policy pays for its extra waiting.

| Policy | Default | 30% undocumented |
|---|---|---|
| stated | 8 s | 7 s |
| knowledge graph | 11 s | 12 s |
| stated + knowledge graph | 10 s | 13 s |
| oracle | 13 s | 13 s |
| lineage as a hard gate | 91 s | 91 s |
| stated + knowledge graph + lineage | 56 s | 66 s |
| lineage with shuffled edges | | 363 s |

**Hybrid against its parts** (seeds 200-239, cost at 60 s, paired): stated + knowledge graph beats stated alone by -23.7 s [-31.3, -16.2] and the
knowledge graph alone by -21.7 s [-30.3, -14.0], when couplings are documented. With 30% undocumented the advantage is not shown (-5.1 s [-13.6, +2.7] and
-6.7 s [-13.6, +0.3]). Adding lineage as a gate makes it worse: +56.6 s [+47.1, +66.5] and +35.8 s [+20.1, +51.9].

### Allocation by graph partitioning (cost versus random allocation with typed claims)

Seeds 0-39, then confirmed on 100-139. Cost at 60 s per semantic conflict.

| Allocation / gate | Seeds 0-39 | Seeds 100-139 (confirmation) |
|---|---|---|
| call-graph communities + typed | +4.4 [-13.3, +22.5] | -13.2 [-26.2, +0.2] |
| knowledge-graph communities + typed | -9.5 [-21.5, +3.1] | -12.3 [-26.1, +1.3] |
| true-resource communities (oracle) + typed | -7.6 [-19.9, +6.0] | -18.3 [-31.5, -5.1] |
| knowledge-graph communities, no claims | -20.1 [-35.5, -4.3] | -20.4 [-32.6, -7.7] |
| true-resource communities, no claims | not run | -23.5 [-38.8, -7.7] |

Without claims, graph-community allocation gives about the same semantic-conflict rate as random allocation with claims (+0.014 [-0.004, +0.031]) and finishes
about 25 s sooner, but it causes about 12 protocol rejects per run against 0.2. Each reject is a rebuild. Adding a rebuild cost c to the comparison, the saving disappears: with c = 5 s
it is -8.5 [-20.6, +4.3]; c = 10 s, +3.4 [-8.9, +16.2]; c = 20 s, +27.1 [+14.2, +40.6]. With claims on top the gain is steady at about -12 s (rebuild cost does not matter, 0.1 rejects per run) but its interval touches 0.

## Verdict against the decision rules

1. **Helps over typed** (semantic conflicts down, cost at 60 s down, landed per 100 s within 5%):
   - *Stated resource claims:* yes whenever agents state at least about 80% of what they touch (cost -22.6 to -42.3 s); not shown at 40% (-8.1, interval includes 0). Throughput change -1.0 (-3%).
   - *Knowledge graph:* yes at recall 0.7 or 1.0 (-23.5 to -72.7 s); not shown at recall 0.3. Throughput -1.5 to -2.1 (5 to 6%, borderline on the 5% bound).
   - *Stated + knowledge graph:* the lowest cost of any non-oracle policy in every setting (-30.1 to -72.7 s), but **it fails the throughput bound as I wrote it**: landed per 100 s is 6.9 to 9.2% lower. The oracle fails the same bound (9.4 to 10.7% lower), which tells me the bound was too tight for a policy that trades time for correctness. I am reporting it as written, not changing it after the fact. At 10 s or more per semantic conflict these policies win on total cost.
   - *History as a hard gate, call graph:* no. Both cost more time than they save at 60 s per conflict (lineage +19 to +22 s, call graph +60 to +82 s).
2. **Gain from the graph, not from blocking more:** yes for the knowledge graph (shuffled control +4.0 s, no effect). Real history is about four times more efficient per conflict avoided than shuffled history (break-even 91 s against 363 s) but still not worth gating on.
3. **Hybrid beats its parts:** stated + knowledge graph does when couplings are documented; not shown when 30% are undocumented; adding history as a gate does not.
4. **Regimes, not a winner:**
   - agents state accurately -> stated claims are enough, graphs add nothing;
   - knowledge graph complete -> it alone matches the oracle;
   - one source mediocre -> the other carries, and the hybrid is the safest choice;
   - both mediocre or couplings undocumented -> history sees what neither does (recall 0.63 against 0.55 to 0.59) but is too blunt as a gate.


### History as a soft signal: order the work, never block on it (exploratory, confirmed on fresh seeds)

Idea: gate only on stated + knowledge-graph claims (the policy that won above) and use co-change history only to choose which pending task to do next, using other agents' published backlogs.
Added after seeing that history over-blocks as a gate, so it is exploratory. Discovery seeds 300-339; confirmation seeds 400-439; plus the 30%-undocumented setting. Four variants: *soft* (do the least history-linked task first), *soft-hi*
(the most linked first), and each with history edges shuffled.

Paired differences, cost at 60 s per semantic conflict (negative is better), landed changes per 100 s, and tasks lost because their target vanished:

| Comparison | Default 300-339 | Default 400-439 (confirmation) | 30% undocumented 300-339 |
|---|---|---|---|
| soft-hi vs stated + KG gate alone: cost | -21.9 [-30.8, -13.1] | -24.7 [-34.3, -15.5] | -15.3 [-27.6, -2.0] |
| soft-hi vs stated + KG gate alone: landed/100 s | +3.20 [+2.14, +4.27] | +2.59 [+1.77, +3.38] | +2.58 [+1.42, +3.75] |
| soft-hi vs stated + KG gate alone: tasks lost per run | +1.77 [+1.10, +2.50] | +2.70 [+1.85, +3.60] | +1.55 [+0.93, +2.25] |
| soft-hi vs the same with shuffled history: cost | -2.9 [-11.6, +6.3] | -5.6 [-13.9, +2.7] | -3.0 [-13.7, +7.9] |
| soft-hi vs the same with shuffled history: landed/100 s | +1.98 [+0.96, +3.04] | +1.56 [+0.60, +2.53] | +1.87 [+0.74, +3.06] |
| soft (least linked first) vs gate alone: cost | +18.7 [+10.1, +27.5] | +21.0 [+9.6, +33.1] | +22.2 [+9.6, +35.3] |
| soft-hi vs typed claims: cost | -78.1 [-92.5, -64.4] | -74.7 [-86.9, -61.8] | -44.6 [-59.8, -28.9] |

What it says:
- **Most-linked-first beats the best gate, and the result replicates.** It finishes sooner (makespan 170 to 173 s against 193 to 198 s) with the same semantic-conflict count as the stated + KG gate (about 2 per run), with no loss in throughput against typed claims.
- **Least-linked-first is worse**, as in Part 1's steering test: deferring the contended tasks leaves them for the end.
- **Most of the gain is not history.** With shuffled history edges the same ordering recovers most of it (cost -19.0 and -19.1 against the gate alone, against -21.9 and -24.7). The difference between real and shuffled history is not clear on cost (intervals include 0) and about +1.6 to +2.0 landed per 100 s (intervals exclude 0). So the generic "do the contended work early" effect explains most of this; history-specific signal adds a small throughput gain.
- **It loses work.** 1.6 to 2.7 more tasks per run have their target removed before they start (about 3 to 5% of the batch), because an early rename takes the function from under another agent's plan. That cost is not in the 60 s figure.

## What this does not show

- Every number depends on a world I generated: how many couplings exist, how they correlate with the call graph, how often agents state them, how noisy the knowledge graph is. Different assumptions can flip the order of the policies, which is why the sensitivity sweeps are part of the result.
- Stated claims and the knowledge graph miss *independent* random edges in most settings, which flatters hybrids. The 30%-undocumented setting is the correlated case, and there the hybrid's advantage over its parts disappears.
- Agents are scripted. Real agents may state resources badly, or too broadly, and may ignore published backlogs.
- The knowledge graph's edges are given, not extracted. Building and keeping it current (with an LLM or a parser) has a cost and an error rate this study does not measure.
- Rebuilds are free in the simulator and a semantic conflict has an assumed cost. Break-even figures show where the answer changes; they do not say where real agents sit.
- Not tested: recency-decayed or bi-temporal graphs, a speculative-merge verifier as the final check (Crystal / MergeGym style), semantic conflicts that the build and tests do catch and repair automatically, and any real repository.
  The most direct next step is to replay real repositories' histories (as MergeGym does) so the ground truth is not mine.

## Part 3: real repository histories, and models as predictors

**What was tested.** Part 2's ground truth was generated by me. Here the pairs are real: two commits by different authors, a few commits apart, in a real repository (depthai, 413 usable pairs; flutter, 2000 pairs), each treated as if written against the same base. Truth comes from git, not from me: a textual conflict from a real 3-way merge (`replay_real.py`), plus a noisy proxy, a later fix/revert commit touching files of both. Predictors see only what an agent could state beforehand (subjects, files, function contexts from hunk headers) or history before the pair. Metrics: recall and precision of a block rule, because a miss and a false block cost different things, and AUROC, because it ranks pairs without a threshold. Intervals are 95% bootstrap.

**Statistical predictors (full depthai set).** Textual conflicts: 6 of 413, every one sharing a file; file overlap caught all 6 (AUROC 0.955); co-change AUROC 0.784 (shuffled 0.593). Fix-up proxy: co-change 0.785 vs file overlap 0.78 (shuffled 0.515). Among 370 pairs with no shared file, strong co-change had a fix-up rate of 9.7% (n=93) against 3.5% overall, from 13 events. flutter had 0 textual conflicts and 6 fix-ups, so it says nothing.

**Models as predictors (`replay_models.py`).** Sixty depthai pairs, half positive (stratified, so base rate is not real), in 5 batches of 12. Each model gave a 0-100 interference probability per pair from the same text; routed through the mod's providers: Antigravity (agy), Codex, Claude Haiku/Sonnet/Opus, local Qwen 2.5 Coder 3B.

| Predictor | AUROC (95% CI) | AUROC, 38 pairs with no shared file |
|---|---|---|
| file overlap | 0.833 (0.74-0.91) | 0.50 |
| history co-change | 0.714 (0.59-0.84) | 0.68 |
| gemini (agy) | 0.903 (0.82-0.96) | 0.73 |
| opus | 0.892 (0.80-0.96) | 0.67 |
| sonnet | 0.881 (0.79-0.96) | 0.76 |
| haiku | 0.879 (0.79-0.96) | 0.68 |
| codex | 0.871 (0.77-0.95) | 0.71 |
| qwen 3B | 0.531 (0.40-0.65) | 0.56 |

Reading: the five strong models are indistinguishable from each other and slightly above file overlap (gemini minus file overlap: 0.01 to 0.13). The 3B model answered about 9 distinct values, flagged 56 of 60 pairs and had no signal. Only 9 positives lie outside shared-file pairs, so the "models beat file overlap on semantic pairs" reading rests on very few events. Latency per 12-pair batch: codex 5-14 s, gemini 15-39 s, haiku/sonnet/opus 14-66 s, qwen 5-14 s.

**Not shown.** Real semantic breakage (no test run; third-party test suites were not executed), whether models help an actual sequencer, and whether the models learned file overlap from the paths they were given.
