# clan sync

`clan sync` lets several people and their agents, on different laptops, edit one git repo at the same time. A submitted change is answered "committed" in about one network round trip when every member is up, and lands on the branch without pull requests or manual pulls. It implements protocol v0.5 (`design/fast-path-v0.5.md` in the clan-sync repo).

This is a test version. Use a throwaway repo.

## Install

One binary, nothing else to install besides git:

```bash
cargo install --git https://github.com/saieeshward/clan --branch feat/clan-sync-v05 clan-cli
# or, from a clone of this repo:
cargo install --path crates/clan-cli
```

- You need Rust 1.91 or newer (iroh needs it) and git 2.38 or newer.
- `clan sync` is behind the `sync` cargo feature, which is on by default. `--no-default-features` builds `clan` without it and without iroh.

## Connect

Everybody clones the same repo. It needs at least one commit on the branch on origin, and everybody must be able to push to it without typing a password.

| First person | Second person |
|---|---|
| `clan sync create --name sai` | |
| `clan sync run` (leave it running) | |
| `clan sync invite` in a second terminal, then send the ticket privately | |
| | `clan sync join <ticket> --name shrey` |
| Compare the 6-digit code by voice, type `y` | |
| | `clan sync run` |

`invite` needs the daemon running: the leader adds the new member by writing a new member list to GitHub, and the joiner gets that signed state. Each `run` window should say `connected to ...` and then `direct` or `relayed` with the round-trip time.

Name the agents that work for you as **clan agents**: `clan-<you>` for your lead agent, `clan-<you>-a`, `clan-<you>-b`, ... for its workers, and your plain name when you act yourself (`--agent sai`, `--agent clan-sai`, `--agent clan-sai-a`). Views group and colour them by person; older ids (`claude-sai`, `sai-a`) still count as `sai`.

## Commands

| Command | What it does |
|---|---|
| `clan sync create --name NAME [--budget N]` | Start a session in this clone, from where the branch is on origin. `--budget` is git pushes per minute (default 6, `0` = no limit). |
| `clan sync invite` | Let one more person in. Needs `run`. Keep it open until they have joined. |
| `clan sync join TICKET --name NAME` | Join, inside your own clone of the same repo. |
| `clan sync run [--auto SEC] [--check CMD] [--git-only]` | Stay connected and in sync; Ctrl-C hands the lease back and stops. `--auto` submits by itself after SEC quiet seconds. `--check` runs CMD on each change before the leader accepts it, which means it runs your teammates' code. `--git-only` makes no peer connections (everything then commits through GitHub). |
| `clan sync submit -m MSG [--agent NAME] [--force] [--only PATH...] [--task T --epoch E [--done]] [--wait]` | Send the folder's edits as one change (`--only`: just those paths; the other edits stay unsubmitted). Without `--only`, generated files (`__pycache__/`, `*.pyc`, `node_modules/`, `target/`, `.DS_Store` ...) and new binary files are left out and listed; text with unresolved conflict markers is refused (`--force` sends it). A change that makes a task file's `status` or `owner` differ from the clan log is refused by the leader. `--wait` returns once it is committed, with the time it took. `--task`/`--epoch` make it work on a task you hold (a PATCH; with `--done`, a DONE); the edits land only if you still hold the task at that epoch. |
| `clan sync task claim T [--agent A] [--lease SEC] [--json]` | Claim a task in the log. Exit 0: yours, with its epoch. Exit 1: someone else holds it. Exit 3: no answer in time (retry with the same `--rid`). |
| `clan sync task takeover T --epoch E [--agent A]` | Take over a task whose holder has been quiet for its claim lease (default 600 s, measured by the log's timestamps), from epoch E. |
| `clan sync task beat\|done\|release T --epoch E [--agent A]` | Say you are still on it, that it is done, or give it back. |
| `clan sync task status [T] [--json]` | Who holds what, at which epoch, and for how long they have been quiet. |
| `clan sync status [--json]` | The leader, term, log and commit position, how far GitHub is behind, peers, open changes and pauses. |
| `clan sync resolve [--theirs PATH...]` | Bring a paused folder's conflicts into its files: markers in text files, a key-by-key merge for `.clan` files; a binary file keeps yours unless `--theirs` takes the team's. |
| `clan sync remove NAME` | Take a member off the member list (it cannot lead or vote any more). |
| `clan sync leave [--force]` | With `run` running: take yourself off the member list, stop, and clean up. `--force` without `run` only cleans up this clone (a member then runs `remove`); it also removes the seats. |
| `clan sync refound --name NAME` | If every member is gone for good: start the session again from GitHub's clan log, with you as its only member. Members then join again. |
| `clan sync seat add NAME [--path DIR]` / `seat list` / `seat remove NAME [--force]` | More folders (git worktrees) for local agents, in the same membership and daemon. |

These are the raw log operations. Agents use `clan task claim|beat|done|release|takeover` instead: each does the whole step (the log operation, the task file, and a submit it waits for) and ends with `landed` or `NOT landed` (spec §27.5).

Task requests carry a request id (`--rid`; printed by `--json`). A retry with the same id is answered from the log and never done twice. A request whose answer did not come in time says so ("may still be committed"); it is never reported as failed.

Agents can rely on these lines:

- `submit` prints `submitted <member>:<id> (<files>)`, and with `--wait` then `committed <sha> (<ms> ms)` or exits 1 with `refused: ...`.
- `clan task ...` prints its answer, then `landed: committed <sha> (<ms> ms)` or `NOT landed: <why>`.
- The `run` window prints `committed <sha> by <member>/<agent>: <msg>`, `TAKEN BACK <id> ...` when a change of yours no longer fits, `PAUSED ...` when a teammate's change touches lines you are still editing, and `ALARM: ...` for anything a human should look at.

## How it works

- **GitHub is the referee.** `refs/clan/state` is the only ref clan writes. Each push writes a new signed state commit: the lease (term, leader, process nonce), the member list, each member's restore counter, and the tip of the clan log. Every push is a compare-and-swap against the value actually there, even if that value is garbage.
- **The log** is a chain of commits on top of where the branch was when the session started. `main` (the session's branch) is a fast-forward mirror of it. A commit somebody pushes to `main` directly is imported as a log entry; nothing committed is ever dropped for it.
- **The leader** holds the lease, turns requests (changes, task operations, member changes) into log entries and sends them to every member. Members store an entry only if it chains onto their log, flush it to disk, and acknowledge with a hash of their log.
- **Commit.** An entry is committed when every member has acknowledged it (fast: about one round trip), or when GitHub holds it in a state pushed under the leader's lease (slow: one push, as v0.3). Only committed entries are answered. When a member is down, the leader pushes at once instead of waiting.
- **Safety rules.** A member writes its fence (highest term, and the attempt) to disk before it tries to take the lease; a push that timed out is "unknown", never "failed"; after a restart a member never resumes its lease, and reads GitHub before acknowledging anything; a removed member cannot lead; a clone restored from a backup or copied syncs from a member before taking part, and a copy that runs next to the original is found and stops. If GitHub refuses the clan's pushes or falls too far behind, fast commits stop and the window says `ALARM`.
- **Your folder.** clan keeps the branch on the log's last commit and brings teammates' changes into your files around your edits; `submit --wait` answers once your folder shows the commit. A git commit made by hand (stopped or running, in the main clone or a seat) is undone with its edits kept in the folder, not sent, and the window says so; the commit stays in git. Only a commit on a history the session does not share pauses the folder. Just after a restart, while this clone's view of the log is behind the commits it already has, clan waits instead.
- **Agents.** `clan start` and `clan join` add `clan hook stop` to the clone's `.claude/settings.local.json` (kept out of git), and workers get it through `--settings`: a Claude agent about to stop with edits not sent (the lead) or a task it still holds (a worker) is told so once, and goes on. `clan` and `clan next` name the unsent files too.
- **Durability.** Every git command that writes runs with `core.fsync=committed,reference`; clan's own files are written to a temporary file, flushed (`F_FULLFSYNC` on macOS), renamed, and the directory flushed. Keep `.git/clan-sync` out of backups.

## v0.3 (Python clansync) is not compatible

v0.5 is a new protocol. It refuses v0.3 by name instead of misbehaving:

- `clan sync run` in a clone that is in a v0.3 session, `clan sync join` with a v0.3 ticket, and `clan sync create` in a repo with a v0.3 session all stop with a message that says so.
- A v0.5 session leaves a marker in `refs/clan/session`, so Python `clansync create` refuses that repo ("already has a session").
- The links use new ALPNs (`clan-sync/2`, `clan-sync-join/2`). A v0.3 daemon or joiner that connects is refused with a reason, and the v0.5 window names the member that still runs v0.3.

What is reused from v0.3: identity keys (`key.json`), signatures, invite tickets (with `"v": 2` added), the join exchange and 6-digit code, iroh transport and framing, changes and their signatures, the take-back and pause handling, `.clan` merges, seats, and the inbox between the CLI and the daemon. Files live in `<git common dir>/clan-sync/` as before; the session is `session2.json` and the fence `fence.json`.

## Tests

```bash
cargo test -p clan-cli sync::                                          # unit tests
cargo build -p clan-cli && python3 crates/clan-cli/tests/sync_e2e.py   # about 4 minutes
python3 crates/clan-cli/tests/sync_e2e.py --keep "kill -9"            # one step (plus setup); keep the files
```

- **Unit tests** cover the protocol core as a deterministic state machine against an in-memory GitHub with compare-and-swap, stale reads and forged values (each checker trace that maps is a test that fails on the broken behaviour), the task state machine (including an exhaustive check of small task logs), the restore counter and copy detection, durable writes, the state and entry commit formats, and per-ref classification of push results.
- **The end-to-end test** runs three daemons on one machine, each in its own clone, with a local bare repo as GitHub, and injects: one member down, a 1 s push delay, a foreign push to `main`, a forged `refs/clan/state`, a `pre-receive` hook that refuses the clan's pushes, `kill -9` of the leader mid-flight, a copied folder started as a second process, a removed member coming back, `leave` through the leader, a re-founded session with an old member returning, and v0.3 sessions and tickets; it also runs the `clan task` work loop across members (a claim race, a beat that sends only the task file, done landing the work). It prints the measured latencies.

No test needs the internet. The daemons run with `CLANSYNC_LOCAL=1` (no relays, no address lookup, no port mapping), find peers through `CLANSYNC_PEERS_FILE` (lines of `<endpoint id hex> <ip:port>`) and bind with `CLANSYNC_BIND`. `CLANSYNC_LEASE`, `CLANSYNC_RENEW`, `CLANSYNC_MARGIN`, `CLANSYNC_HB`, `CLANSYNC_FAST_WAIT`, `CLANSYNC_LAG_MAX`, `CLANSYNC_LAG_SECS`, `CLANSYNC_PUSH_GAP` and `CLANSYNC_PUSH_EVERY` change the protocol timing (seconds; defaults 90, 20, 10, 2, 1, 500 entries, 300, 60/budget, 20).

## Not done

- **Untested paths.** The tests run every member on one machine. They don't cover two networks, a relayed link, GitHub itself, macOS or Windows.
- **Known limits of the protocol** (from the spec): if every member's disk is lost before the next push, fast-committed entries since that push are lost; a restore from a backup taken after GitHub's last record of that laptop's counter is not detected; nothing commits during a GitHub outage once the lease runs out; with one laptop down, everything runs at v0.3 speed.
