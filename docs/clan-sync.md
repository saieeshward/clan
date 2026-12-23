# clan sync

`clan sync` lets several people and their agents, on different laptops, edit one git repo at the same time. Submitted changes show up in the teammates' folders within a second and land on the branch without pull requests or manual pulls. It is a port of Python clansync (CLAN sync protocol v0.3, `clansync.py` in the clan-sync repo) into the `clan` binary. It speaks the same protocol, so one session can mix members who run `clan sync` with members who run Python clansync.

This is a test version. Use a throwaway repo.

## Install

One binary, nothing else to install besides git:

```bash
cargo install --git https://github.com/saieeshward/clan --branch feat/clan-sync clan-cli
# or, from a clone of this repo:
cargo install --path crates/clan-cli
```

- You need Rust 1.91 or newer (iroh needs it) and git 2.38 or newer.
- `clan sync` is behind the `sync` cargo feature, which is on by default. `--no-default-features` builds `clan` without it and without iroh.
- Unlike Python clansync, it needs no uv and no Python. It builds wherever iroh builds, including Intel Macs, where Python clansync has no iroh wheel (not tested there yet).

## Connect

Everybody clones the same repo. It needs at least one commit, and everybody must be able to push to it without typing a password.

| First person | Second person |
|---|---|
| `clan sync create --name sai` | |
| `clan sync invite`, then send the ticket privately | |
| | `clan sync join <ticket> --name shrey` |
| Compare the 6-digit code by voice, type `y` | |
| `clan sync run` | `clan sync run` |

Each window should say `connected to ...` and then `direct` or `relayed` with the round-trip time. Leave it running and work in a second terminal. A ticket made by `clan sync invite` works for a Python clansync joiner, and a Python `clansync invite` ticket works for `clan sync join`.

## Commands

| Command | What it does |
|---|---|
| `clan sync create --name NAME [--budget N]` | Start a session in this clone. `--budget` is git pushes per minute (default 6, `0` = no limit). |
| `clan sync invite` | Let one more person in. Keep it open until they have joined. Stop `run` first. |
| `clan sync join TICKET --name NAME` | Join, inside your own clone of the same repo. |
| `clan sync run [--auto SEC] [--check CMD] [--git-only]` | Stay connected and in sync; Ctrl-C hands over and stops. `--auto` submits by itself after SEC quiet seconds. `--check` runs CMD on each change before landing it, which means it runs your teammates' code. `--git-only` makes no peer connections. |
| `clan sync submit -m MSG [--agent NAME] [--force]` | Send the whole folder's edits as one change. `--force` sends files that look like secrets. |
| `clan sync status` | Show the session, peers, open changes and pauses. |
| `clan sync resolve` | Bring a paused folder's conflicts into its files. |
| `clan sync leave [--force]` | Leave the session; your files are unchanged. `--force` also removes the seats. |
| `clan sync seat add NAME [--path DIR]` | One more folder (a git worktree) for a local agent, in the same membership and daemon. The default is `<folder>.seats/NAME`. |
| `clan sync seat list` | List the seats. |
| `clan sync seat remove NAME [--force]` | Remove a seat. Without `--force` it refuses while the seat has open changes or unsubmitted edits. |

The output matches Python clansync's, apart from the command name in hints (`clan sync resolve` instead of `clansync resolve`). Agents can rely on these lines:

- `submit` prints `submitted <member>:<id> (<files>)`.
- `status` prints `  open: <id> v<n> <msg>`, `  PAUSED on conflicts in ...`, and per seat `    [<seat>] open: ...` and `    [<seat>] PAUSED ...`.
- The `run` window prints `TAKEN BACK <id> ...` when a change of yours lost a clash, `PAUSED ...` when a teammate's change touches lines you are still editing, and `landed <sha> by <member>/<agent>: <msg>` when a change lands.

How it behaves is unchanged: a leased sequencer lands changes in order within the push budget, a change that no longer fits is taken back (its edits stay in your folder), and a folder whose unsubmitted edits clash is paused until `resolve`. For `.clan` files, run `clan git-setup` once per clone. Then edits to different keys of one `.clan` merge by themselves, and on a same-key clash `resolve` keeps what already landed and records your value in the file's merge report (`clan read report FILE`).

## Compatibility with Python clansync

Python clansync uses `iroh==2.0.0` (iroh-ffi), which is iroh 1.7.0 with iroh-tickets 1.0.0 inside. `clan sync` uses the same iroh 1.7.x and iroh-tickets 1.x crates.

What is the same:

- **Transport.** The ALPNs are `clan-sync/1` and `clan-sync-join/1`. There is one bidirectional QUIC stream per link, carrying frames of a 4-byte big-endian length and zlib-compressed JSON (16 MiB maximum). The lower key dials.
- **Messages.** `SUBMIT`, `TOMB`, `HB`, `HEAD`, `NOTE`, `DRAFT`, `REJECT` and `HELLO`, plus the join exchange (`name`/`proof`, `nonce`, `rev`/`s`, `ok`), all with the same fields.
- **Signatures.** Ed25519 over `sha256(json.dumps(args, sort_keys=True))`, byte for byte, including Python's `ensure_ascii` escaping. This covers changes, tombs, leases, member lists, sequencer commit trailers and "unreachable" notes. The join proof and the 6-digit code use the same formulas.
- **Invite tickets.** urlsafe base64 (padded) of zlib of `{"ep": <iroh endpoint ticket>, "k": <secret>, "id": <session id>}`.
- **Git.** `refs/clan/session`, `refs/clan/lease` and `refs/clan/box/<member>` notes, the `Clan-Sync:` trailer on landed commits, and the local `refs/clan-sync/*` refs.
- **Files.** `<git common dir>/clan-sync/` with `key.json`, `session.json`, `state.json` (seats included), `status.json`, the `inbox/` request/answer files, and the snapshot indexes.

What was tested, on one machine over 127.0.0.1 (`crates/clan-cli/tests/sync_e2e.py`):

- **Joins.** Rust invites Rust, Rust invites Python, and Python invites Rust, with the codes matching on both sides.
- **Daemons.** Two `clan sync run` daemons and one Python daemon link up directly in every direction.
- **Landing both ways.** The Python daemon held the lease and landed concurrent changes from both Rust members. After it handed over, a Rust daemon landed changes from the Python member.
- **Clashes and merges.** A same-line clash was taken back or paused and resolved across implementations. Concurrent `.clan` edits to different keys merged with nobody paused. Same-key `.clan` claims paused one side, and `resolve` kept the landed value in both a Python loser and a Rust loser.
- **Seats** worked alongside both implementations.
- **Clean history.** Every folder ended equal to `main`, `main` stayed linear, and no log had an `ALARM`.

Differences:

- **Messages and hints** say `clan sync ...` where Python says `clansync ...`.
- **`.clan` conflicts.** `resolve` calls clan's merge3 directly, so it needs no `merge.clan.driver` setting. Automatic merges of different keys still go through git and need `clan git-setup`, as with Python.
- **Member-list changes.** Python clansync checks only the newest member list in git against the members it already knows. Say a member is offline while someone joins (list n), and then that newcomer invites someone else (list n+1, signed by the newcomer). On restart, Python rejects n+1 as signed by a non-member, raises an `ALARM`, and from then on ignores that member's leases. The e2e test hit this. `clan sync` instead walks the chain of notes from the list it knows and accepts a list when each step was signed by a member of the one before. It still refuses anything a non-member signed. Python peers are unaffected, but a Python member can still hit the bug. The same walk in `clansync.py`'s `ingest` would fix it there.
- **Test-only switches** (Rust only): `CLANSYNC_LOCAL`, `CLANSYNC_BIND` and `CLANSYNC_PEERS_FILE`, described below. `CLANSYNC_RELAY_URL` works as in Python.

## Tests

```bash
cargo test -p clan-cli                      # unit tests, including the sync ones below
cargo build -p clan-cli && python3 crates/clan-cli/tests/sync_e2e.py   # about 3 minutes
E2E_STRACE=1 python3 crates/clan-cli/tests/sync_e2e.py                  # also audit every network call
```

- **Unit tests.** These cover the Python-identical JSON hashing, signatures checked against vectors made with Python iroh, tickets, member lists and the chain walk, join proofs and codes, change validation, the frame codec over a real QUIC stream, lease takeover rules, the push budget, and sequencer ordering. They also cover landing on a bare remote and auditing it back, the take-back-and-pause decision against real git, seat paths, and the `state.json` layout.
- **End-to-end test.** It needs `uv` with `iroh==2.0.0` already cached; it runs `uv run --script clansync.py` with `UV_OFFLINE=1`. Set `CLANSYNC_PY` to point at another `clansync.py`.

No test needs the internet. The Rust processes run with `CLANSYNC_LOCAL=1`: no relays, no DNS or pkarr lookup, no port mapping. They find peers through `CLANSYNC_PEERS_FILE`, with lines of `<endpoint id hex> <ip:port>`, and bind with `CLANSYNC_BIND`.

Python clansync runs unmodified. It gets a relay URL and HTTP proxies on a closed localhost port, plus a test-only `sitecustomize` that swaps iroh's n0 preset for its minimal one, so it never looks peers up in DNS. Because it can't look anyone up, the test gives it the highest key so it never dials.

With `E2E_STRACE=1`, the run checks every `connect`/`send` of every process. The Rust processes send nothing beyond this machine. The Python daemon's iroh still probes the LAN router for port mapping (UPnP/NAT-PMP), which can't be turned off from outside `clansync.py`.

## Not done

- **Untested paths.** The test runs every member on one machine. It doesn't cover two networks, a relayed link, GitHub itself, macOS or Windows. The Windows build compiles only in principle: it uses `cmd /C` for `--check` and skips the PID check.
- **Swapping implementations in one clone is untested.** For example, stopping `clansync run` and starting `clan sync run` in the same clone, or a Python `clansync submit` talking to a `clan sync run` daemon. The files and inbox protocol are the same, so it should work.
- **Same protocol gaps as Python clansync.** There are no votes against a sequencer that is alive but ignoring somebody, no removing a member, and no automatic repair of bad commits (it raises an `ALARM` instead). A crashed sequencer is replaced only when its 90-second lease runs out, unless a majority reports it unreachable.
- **Claims of a dead agent** (claim leases in `clan inbox`) are separate from this port and unchanged.
