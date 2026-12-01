# CLAN Routing Record — DRAFT

> Status: proposal, not normative. Prepared as input to Innovation Voucher WP4 (routing-record design review).
> Target: CLAN v1.2. Field names below should be aligned with the existing `decision-chain.yaml` entry shape before merging into `spec/`.

## 1. Purpose

When an orchestrator gives a subagent a skill (an Anthropic-style `SKILL.md`), that choice shapes everything the subagent writes. Today the decision chain records *what the agent did*, but not *which instructions it was given, or what else was considered*.

A routing record closes that gap. It lets a CLAN file answer three questions:

1. **Audit:** which exact skill version shaped this hop, and why was it chosen?
2. **Utility:** did the chosen skill (or "no skill") actually help, judged by what happened later in the chain?
3. **Offline evaluation:** given enough logged records, would a different router have done better — without re-running anything?

Question 3 is the reason for the extra fields (candidates, propensity). Without them, logged data can show what happened but cannot fairly score an alternative router.

## 2. Design rules

- **Two entries, not one.** A `route_skill` entry is written at decision time. A `route_outcome` entry is written later, when the evidence exists, and points back to it. The decision is never edited after the fact.
- **"No skill" is a real option.** It appears in the candidate list with its own score and propensity, so abstention can be evaluated like any other choice.
- **Pin by hash, not name.** Skills change; names don't tell you which version ran.
- **Never store skill bodies.** Only identifiers and hashes. Bodies stay in the skill registry (see §7, leakage).
- **Bounded size.** Candidate lists are capped so the decision chain's ~15 KB budget holds on long pipelines.
- **Same protocol as every other write.** Entries are written through the CLI with `--agent` and `--action`; unattributed writes are rejected as usual.

## 3. `route_skill` entry

```yaml
- id: rt-0007
  agent: router@napkin-os            # the routing component, not the subagent
  action: route_skill
  timestamp: 2026-10-14T10:42:07Z
  hop: 4
  subtask:
    id: brief.audience-insights
    for_agent: insights-writer        # the subagent that will receive the skill
    query_sha256: 9c1e…               # hash of the routing query text (text itself optional)
    state_keys: [brand, category, audience.draft]   # document state used as routing input, if any
  library:
    id: napkin-creative-skills
    version: 2026.10.2
    index_sha256: 41ab…               # hash of the retrieval index used
    size: 64                          # number of skills searchable at decision time
  policy:
    router: hybrid-bm25-dense+rerank+judge
    version: 0.3.1
    mode: epsilon-greedy              # deterministic | epsilon-greedy | softmax
    epsilon: 0.05
    seed: 177342                      # makes the random draw reproducible
  candidates:                         # top-k after rerank, plus none; k ≤ 5
    - skill: audience-persona-builder
      version: 1.4.0
      sha256: e3b0…
      source: registry://napkin/audience-persona-builder
      scores: { retrieval: 0.71, rerank: 0.88, judge: 0.92 }
      propensity: 0.95
    - skill: focus-group-synthesis
      version: 0.9.2
      sha256: 7d1f…
      source: registry://napkin/focus-group-synthesis
      scores: { retrieval: 0.66, rerank: 0.61, judge: 0.34 }
      propensity: 0.0125
    - skill: none
      scores: { judge: 0.08 }
      propensity: 0.0125
    # … remaining candidates share the residual probability
  chosen: audience-persona-builder
  propensity: 0.95                    # probability the policy assigned to the chosen option
  explored: false                     # true if the choice came from the random branch
  rationale: "Judge: subtask asks for persona profiles from category research; skill covers exactly this."
```

### Field notes

| Field | Required | Why |
|---|---|---|
| `subtask.for_agent` | yes | Links the decision to the hop it shaped |
| `library.index_sha256` | yes | Reproducibility: the same query against a different index can return different candidates |
| `policy.mode`, `epsilon`, `seed` | yes | Needed to recompute propensities and to verify the draw |
| `candidates[].sha256` | yes | Version pinning, audit, poisoning checks |
| `candidates[].propensity` | yes | Required for off-policy evaluation |
| `candidates[none]` | yes | Abstention is evaluated like any other choice |
| `subtask.query_sha256` | yes | Lets records be grouped without storing possibly sensitive text |
| `state_keys` | no | Only when routing reads document state |
| `rationale` | no | Subject to the existing deterministic compression |

## 4. `route_outcome` entry

Written once the evidence is in — typically at the end of the subagent's hop, and again (optionally) when later hops or humans react.

```yaml
- id: ro-0007a
  agent: evaluator@napkin-os
  action: route_outcome
  timestamp: 2026-10-14T10:58:31Z
  routes: rt-0007                     # the route_skill entry this scores
  observed_at_hop: 6
  signals:
    subagent_fit: fit                 # fit | misfit | not-reported  (the subagent's escape hatch)
    schema_valid: true                # output passed agent/output-schema.json
    contested_keys: 0                 # keys from this hop that later appeared in merge-report.yaml
    human_edits:                      # edited_by: human patches on keys this hop wrote, within the window
      count: 2
      keys: [audience.primary, audience.tension]
    verifier: { score: 0.8, by: verifier@napkin-os }   # optional verifier hop
  reward:
    value: 0.62
    formula: napkin-reward-v1         # named and versioned; see §5
```

Rules:

- A route may have several outcome entries (immediate, then later). Evaluators use the latest one inside an agreed window.
- `reward.formula` must be named and versioned so rewards computed under different definitions are never mixed.
- Human edits only count if they touch keys the routed hop wrote. This is where CLAN's attribution does work no tracing tool can: it knows which human edits land on which agent's output.

## 5. Reward (starting definition)

`napkin-reward-v1`, all inputs from the outcome entry:

```
reward = 0.4 · schema_valid
       + 0.3 · (1 − min(human_edit_count, 5) / 5)
       + 0.2 · (subagent_fit == fit)
       + 0.1 · (contested_keys == 0)
```

This is a placeholder for testing the plumbing. Choosing and validating the reward (especially how to weigh human edits, which can mean "wrong" or just "refined") is an open research question for V3.

## 6. Offline evaluation (why propensity is logged)

With routing records and outcomes, a candidate new router π′ can be scored on old logs using inverse propensity scoring:

```
V̂(π′) = (1/n) · Σᵢ  reward_i · π′(chosen_i | context_i) / propensity_i
```

and the lower-variance doubly-robust version once a reward model exists. Two practical consequences:

- **A fully deterministic router (propensity = 1 always) cannot be evaluated this way.** Some exploration is needed: `epsilon: 0.05` over the top candidates and `none` is a reasonable start.
- **Exploration has a cost.** Keep it off for client-critical hops (e.g. final pitch) by setting `mode: deterministic` there; those records still serve audit, just not evaluation.

## 7. Integrity, privacy and size

**Integrity.** Before loading a skill, the runtime checks `sha256` against the registry. A mismatch is logged as a `route_skill` entry with `chosen: none` and `rationale: integrity-mismatch`. Marketplace skill poisoning is documented (e.g. CORSA, Snyk ToxicSkills), and the Agent Skills spec itself has no hash or version field — so the pin lives here.

**Leakage.** Execution traces can be used to reconstruct proprietary skills (SigLeak, 2026). A CLAN file shared outside the company should be exported with routing records reduced:

```bash
clan export brief.clan --redact routing --output brief-client.clan
# keeps: chosen skill id + sha256 + reward
# drops: other candidates, scores, rationale, source URIs
```

**Size.** With k ≤ 5 candidates, a `route_skill` entry is roughly 1–1.5 KB uncompressed. Under the existing compression pipeline, older entries keep `chosen`, `propensity`, `sha256` and numeric scores (numeric lock); rationale text is compressed first.

## 8. Mappings

**W3C PROV-O** (for WP2 review):

| CLAN | PROV-O |
|---|---|
| `route_skill` entry | `prov:Activity` |
| `agent` (router) | `prov:SoftwareAgent`, `prov:wasAssociatedWith` |
| chosen skill version | `prov:Entity`, `prov:used` by the routed hop's activity |
| `candidates` | `clan:considered` (extension) |
| `propensity`, `scores` | `clan:propensity`, `clan:score` (extension) |
| `route_outcome` | `prov:Activity`, `clan:evaluates` → route activity |
| human edits used as signal | `prov:Person`, `prov:wasAttributedTo` on the edit entities |

**OpenTelemetry GenAI** (draft conventions): `chosen` → `gen_ai.skill.name`, `source` → `gen_ai.skill.source.uri`. OTel currently has no fields for candidates, hash or propensity; this record could be proposed upstream as an extension.

## 9. Proposed CLI

```bash
clan route-log doc.clan --agent router@napkin-os --action route_skill --from route.yaml
clan route-outcome doc.clan --agent evaluator@napkin-os --routes rt-0007 --from outcome.yaml
clan read routes doc.clan            # all routing records with linked outcomes
clan export doc.clan --redact routing --output shared.clan
```

## 10. Open questions for TCD (WP4)

1. Is a separate outcome entry sound provenance, or should outcomes be modelled as derived entities?
2. What's the right extension vocabulary for "considered but not chosen" alternatives in PROV-O?
3. Does logging propensity and exploration create any issue for AI Act Art. 12/14 evidence (a deliberately random choice in a record meant to show oversight)?
4. Which human edits should count against a routing decision, and over what window?
5. Is hashing the query text enough to protect client confidentiality in shared files?
