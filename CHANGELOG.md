# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Template views** — `clan render --template <name> FILE...` writes a live
  view into each file once (spec §23): `{{clan.title}}`/`{{clan.brief}}` are
  filled at render time, other `{{key}}` bindings and the page's script are
  filled by the viewer from the current data and decision chain. Re-running
  on an up-to-date file writes nothing. Built-in `task` template; a repository
  adds or replaces templates in `.clan/templates/<name>.html`.
  `clan create --template <name>` starts a file with one.
- **`clan board [DIR]`** — one page over every task file: status, owner, who
  built and finished each task, wait and work times, per-person counts, and
  what needs a look (spec §24.7). A deterministic snapshot, written to
  `.git/clan/board.clan` by default so it is never committed.
- **`--model NAME`** (default `$CLAN_MODEL`) on every command that records a
  decision with `--agent`; recorded as the decision's optional `model`.
- **Clan agents** naming: `clan-<person>` (lead), `clan-<person>-<letter>`
  (workers), `<person>` (the person); older `claude-<person>` and
  `<person>-<letter>` ids map to the same person.
- **`clan merge3`** — three-way merge of two concurrent edits of the same
  `.clan` file (spec §24.5). Data merges key by key, decision logs are unioned,
  and a value both sides changed keeps ours and is recorded in
  `merge-report.yaml`, settled as in §25. Fields from newer CLAN versions
  survive, and a clean merge gives the same bytes whichever side is ours.
- **`clan git-setup`** — makes git merge `*.clan` files with `clan merge3` in a
  repository, so tools that sync a repo between machines (such as clansync) can
  let several writers edit one `.clan` at once.
- **`clan inbox <agent-id> [PATH...]`** — shows an agent everything new that
  concerns it across a tree of `.clan` files (spec §24.6): `msg_*` messages
  addressed `to:<agent-id>` or `to:all` by someone else, wherever they were
  written, and decisions other agents recorded in threads it owns or has a
  branch in. What is shown is recorded as seen in a state file outside the
  repository; `--peek` and `--all` skip or ignore that.
  It also reads the **task board**: threads whose shared data has a `task` key
  (`status`, `owner`, `needs`, `not_by`, `files`, `symbols`). It announces each
  task that is open, has its needs done and may be taken by the agent
  (`ready to claim`), tasks others finished (`done by`), and a claim the agent
  lost (`claimed by <other> (not you)`); a reopened task is announced again.
  Tasks are claimed by writing `owner`/`status` into the task's shared data,
  so two simultaneous claims collide and the second is refused; task keys in
  older per-agent branches are laid over the shared data.
  `--board` prints every task as a table with whether the agent can take it.
  `--wait [--interval SECS] [--timeout SECS]` blocks until something new
  arrives, prints it and exits, so an idle agent running it in the background
  is woken by new work; it rereads only files whose size or mtime changed.
  **Claim leases**, so an agent that dies holding a task cannot stall the
  tasks that need it: a claimed task whose file has not changed in this
  folder for its lease (the task's `lease` key in seconds, else
  `--lease SECS`, default 600) is stale. Each machine measures this from the
  file's mtime with its own clock; times from other machines are never
  compared. Other agents that may take it are told once per stale episode
  (`stale: claimed by <owner>, no change here for 11 min (lease 10 min);
  take over: tasks/claim.sh --takeover T49 <id>`), and `--board` shows
  `stale (owner <owner>, N min)` as takeable; the owner is told instead
  that its claim is stale and to land progress or run `tasks/beat.sh`.
  `--wait` also wakes when a claim's lease runs out, without any file
  changing.

### Changed

- The viewer injects `window.__CLAN__ = {data, decisions}` (was `{data}`), and
  never writes a rendered snapshot over a template view.
- Manifests and decision entries keep fields this version does not know (for
  example `document_id` and decision `id` from newer writers) when rewritten.

## [1.1.5] - 2026-06-13

### Added

- **Combined Windows installer** — the `.msi` now installs both the CLAN Viewer
  and the `clan` CLI, with the CLI added to the system `PATH` so it works from
  any terminal after install.
- **CLI in Linux packages** — the `.deb` and `.rpm` install the `clan` CLI to
  `/usr/bin` alongside the viewer. (The `.AppImage` stays viewer-only; standalone
  CLI tarballs remain for macOS and AppImage users.)

### Changed

- **One Windows artifact** — Windows ships a single combined `.msi` instead of a
  separate viewer installer plus CLI `.zip`.
- **Tag-driven versioning** — the release version is taken from the pushed git
  tag and stamped into the `clan` binary, the CLI archive names, and every
  desktop bundle, so all artifacts in a release share one version.

### Fixed

- **Reproducible release builds** — `Cargo.lock` is now committed, pinning
  dependencies so a floating upstream release can no longer break the release
  pipeline.
- **Installer version mismatch** — desktop bundles no longer lag the release tag
  (a `v1.1.4` tag previously produced `1.1.2`-stamped installers).

## [1.1.2] - 2026-06-12

### Added

- **`.clan` file associations** — double-clicking a `.clan` file (or "Open with")
  now launches the CLAN Viewer with the file loaded, on macOS, Windows, and Linux.

### Fixed

- **Viewer file opening** — files passed via OS launch events open correctly.

## [1.1.1] - 2026-06-12

### Added

- **CI/CD release pipeline** — tagged releases build CLI binaries for Linux, macOS
  (Apple Silicon + Intel), and Windows, plus viewer bundles (universal `.dmg`,
  `.AppImage`, `.deb`, `.rpm`, `.msi`, NSIS `.exe`) automatically.

### Changed

- **App icon** — viewer now ships the designed CLAN constellation mark
  (was a placeholder solid square).
- **Toolbar branding** — viewer toolbar renders the canonical `ClanMark`
  component, animated while a file loads.
- **README** — results updated to the 2026-06-12 scorecard run, including
  long-chain wall times and documented EXPECT-RED gaps.

## [1.1.0] - 2026-06-12

### Added

- **Fork/join concurrency** — per-agent namespaces, deterministic `merge`,
  contested-key reporting with provenance (spec §22–§27).
- **Deferred human-view rendering** (`clan render`) and conflict adjudication.
- **Teachable CLI interface** — `agent-help`, `next:` hints, F-series guard rails.

## [1.0.0] - 2026-06-08

First public release of CLAN — Context and Live Agent Notation.

### Added

- **CLAN specification** (`spec/CLAN-SPEC.md`) defining the `.clan` container format.
- **`clan-sdk`** — reference Rust SDK to read, write, validate, and pipeline `.clan` files,
  including decision chains, TOON serialization, and token-optimized agent prompt assembly.
- **`clan-cli`** — the `clan` command-line tool to create, validate, read, pack, and export `.clan` files.
- **CLAN Viewer** — Tauri desktop app for rendering the human view of a `.clan` file.

[Unreleased]: https://github.com/saieeshward/clan/compare/v1.1.5...HEAD
[1.1.5]: https://github.com/saieeshward/clan/releases/tag/v1.1.5
[1.1.2]: https://github.com/saieeshward/clan/releases/tag/v1.1.2
[1.1.1]: https://github.com/saieeshward/clan/releases/tag/v1.1.1
[1.1.0]: https://github.com/saieeshward/clan/releases/tag/v1.1.0
[1.0.0]: https://github.com/saieeshward/clan/releases/tag/v1.0.0
