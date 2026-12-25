// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `clan` — task files and live repo sync for AI agents and people.
//!
//! `clan` with no arguments says where you stand and what to run next;
//! `clan help <topic>` teaches one subject (see `guide.rs`). The work loop
//! (`clan next`, `clan task ...`, `clan msg`) is in `work.rs`, live repo sync
//! (`clan sync ...`) in `sync/`, and the .clan file commands below.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clan_sdk::{
    assemble, create, export_static, fork_with_contexts, inbox, merge, merge3, pack, pack_html,
    patch_context, patch_data_namespaced, patch_decision, patch_requirements, patch_state, render,
    validate, AgentOutput, ClanFile, CreateOptions, DecisionEntry, InboxOptions, InjectOptions,
    MergeOptions, MergePolicies, PackOptions, MERGE_REPORT_PATH,
};
use clap::{Parser, Subcommand};

mod guide;
#[cfg(feature = "sync")]
mod sync;
#[cfg(feature = "sync")]
mod up;
mod work;

#[derive(Parser)]
#[command(
    name = "clan",
    about = "CLAN: task files and live repo sync for AI agents and people.\n\n\
        Start here: run `clan` with no arguments. It says where you stand and the \
        one command to run next. `clan help <topic>` teaches one subject: start, \
        loop, task, sync, files, parallel, view, human, rules.",
    version = env!("CARGO_PKG_VERSION"),
    after_help = "More, for one .clan file (clan help files): read, info, patch-data, \
        patch-decision, patch-html, patch-context, patch-state, patch-schema, patch-asset, \
        patch-requirements, pack, pack-html, export-static, edit.\n\
        Parallel branches of one file (clan help parallel): fork, merge, merge3.",
)]
struct Cli {
    /// Suppress `next:` hints (spec §27); CLAN_NO_HINTS=1 does the same.
    #[arg(long, global = true)]
    quiet: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start working live with others in this repo: one command does it all.
    ///
    /// Starts the session (if there is none), runs the sync in the
    /// background, sets up git, makes a folder per worker agent, tells
    /// agents about clan in CLAUDE.md, and prints the line to send to the
    /// other person. Run it again any time: it starts only what is missing,
    /// and prints a fresh invite.
    #[cfg(feature = "sync")]
    Start {
        /// Your member name (default: your login name).
        #[arg(long)]
        name: Option<String>,
        /// Worker agents on this laptop (default 2; 0: none). Kept for next time.
        #[arg(long, value_name = "N")]
        agents: Option<u32>,
    },
    /// Join a live session with the line clan start printed.
    ///
    /// Clones the repo if you are not in a clone of it, joins, and starts
    /// the sync and the worker folders on this laptop.
    #[cfg(feature = "sync")]
    Join {
        /// The ticket from clan start.
        ticket: String,
        /// Your member name (default: your login name).
        #[arg(long)]
        name: Option<String>,
        /// Worker agents on this laptop (default 2; 0: none). Kept for next time.
        #[arg(long, value_name = "N")]
        agents: Option<u32>,
        /// Where to clone the repo (default: ./<repo name>).
        #[arg(long, value_name = "DIR")]
        into: Option<PathBuf>,
    },
    /// Stop the sync, the invite and the worker agents on this laptop.
    #[cfg(feature = "sync")]
    Stop,
    /// Checks Claude Code runs (clan start adds them): `clan hook stop`.
    #[cfg(feature = "sync")]
    #[command(hide = true)]
    Hook {
        /// The event: stop.
        event: String,
    },
    /// The one thing to do now. Exit 1: nothing; wait for news.
    ///
    /// Reads this folder's state (session, agent id, tasks, unread messages)
    /// and prints one `next:` line. Exit 0 when there is a step to take, 1
    /// when there is nothing to do but wait (`clan inbox <you> --wait`).
    Next {
        #[command(flatten)]
        who: work::Who,
    },
    /// The work loop: new, list, show, claim, beat, done, release, takeover.
    ///
    /// One command per step. In a clan sync session the clan log decides who
    /// holds a task, the task file mirrors it, and each step is submitted and
    /// waited for: the answer ends with "landed" or "NOT landed". Outside a
    /// session only the file is written.
    ///
    /// Exit: 0 yes/done, 1 no (take another), 2 usage or setup (the message
    /// ends with try:), 3 unknown (repeat the same command).
    Task {
        #[command(subcommand)]
        cmd: work::TaskCmd,
    },
    /// Message an agent, several (a,b) or all, on a task or in your plan file.
    ///
    /// Writes a key msg_<you>_<NNN> = "<HH:MM>Z to:<who> | <text>" in the
    /// task's file (--task), or in plan/agents/<you>.clan, and submits it in
    /// a session. The recipients see it in `clan next` and `clan inbox`.
    Msg {
        /// Agent id, several comma-separated, or `all`.
        to: String,
        /// The message (one line).
        text: String,
        /// The task it is about.
        #[arg(long)]
        task: Option<String>,
        /// Write it but don't submit it.
        #[arg(long)]
        no_submit: bool,
        #[command(flatten)]
        who: work::Who,
    },
    /// Live repo sync for several people and their agents (protocol v0.5).
    ///
    /// Every clone runs `clan sync run`; submits from every person and agent
    /// become one linear history on origin in about a second. Python
    /// clansync (protocol v0.3) is not compatible. See docs/clan-sync.md.
    #[cfg(feature = "sync")]
    Sync {
        #[command(subcommand)]
        cmd: sync::SyncCmd,
    },
    /// Create a new .clan file from a title and brief.
    Create {
        /// Document title.
        #[arg(long)]
        title: String,
        /// Initial brief / task description for the first agent.
        #[arg(long)]
        brief: String,
        /// Optional document type tag (e.g. invoice, report).
        #[arg(long = "doc-type")]
        doc_type: Option<String>,
        /// Output path for the new .clan file.
        #[arg(long, value_name = "PATH")]
        output: Option<PathBuf>,
        /// Agent-only file: skip the human view (spec §23). Any later hop can
        /// materialise it with `clan render`.
        #[arg(long, conflicts_with = "template")]
        no_render: bool,
        /// Start with a live template view (see `clan render --template`).
        #[arg(long, value_name = "NAME")]
        template: Option<String>,
        /// Seed `agent/output-schema.json` with this JSON Schema instead of the
        /// permissive `{type:object}` stub — gives the first agent real field
        /// guidance (F9).
        #[arg(long, value_name = "PATH")]
        schema: Option<PathBuf>,
        /// Seed `agent/requirements.yaml` with declared tool/capability needs.
        #[arg(long, value_name = "PATH")]
        requirements: Option<PathBuf>,
        /// Deprecated: positional output path. Use --output instead.
        #[arg(value_name = "OUTPUT", conflicts_with = "output", hide = true)]
        positional_output: Option<PathBuf>,
    },
    /// Fork a file into one branch per agent, for parallel work.
    ///
    /// Spec §24.1: each agent writes only inside its own `agents/<id>/`
    /// namespace; `clan merge` joins the branches.
    #[command(hide = true)]
    Fork {
        /// Parent .clan file.
        parent: PathBuf,
        /// Comma-separated agent ids (e.g. researcher,analyst,critic).
        #[arg(long, value_delimiter = ',', required = true)]
        agents: Vec<String>,
        /// Directory to write `<agent>.clan` branch files into.
        #[arg(long, value_name = "DIR")]
        output_dir: PathBuf,
        /// Optional directory of per-branch tasks: a file `<agent>.md` becomes
        /// that branch's agent/context.md, so branches get role-specific tasks
        /// instead of inheriting the parent's (F7).
        #[arg(long, value_name = "DIR")]
        context_dir: Option<PathBuf>,
    },
    /// Join fork branches into one file, deterministically.
    ///
    /// Spec §24.3: a per-key fold; conflicts land in merge-report.yaml, not
    /// failures (`clan read report`).
    #[command(hide = true)]
    Merge {
        /// Branch .clan files (2 or more), folded in argument order.
        #[arg(required = true, num_args = 2..)]
        branches: Vec<PathBuf>,
        /// Output path for the merged .clan file.
        #[arg(long)]
        output: PathBuf,
        /// Per-key policy overrides, e.g. --policy findings=append --policy score=max.
        /// Policies: last-write (default), append, max, min, agent-priority.
        #[arg(long = "policy", value_name = "KEY=POLICY")]
        policies: Vec<String>,
        /// Drop the agents/<id>/ namespaces instead of keeping them as provenance.
        #[arg(long)]
        prune_namespaces: bool,
        /// Human-readable description of the merge.
        #[arg(long)]
        delta: Option<String>,
    },
    /// Three-way merge two concurrent edits of one file (a git merge driver).
    ///
    /// Spec §24.5: every member merges key by key; decision logs are unioned;
    /// a value both sides changed keeps OURS and is recorded in
    /// merge-report.yaml. `clan git-setup` makes git use it.
    #[command(hide = true)]
    Merge3 {
        /// The common ancestor. An empty file means both sides created it.
        base: PathBuf,
        /// Our version. Overwritten with the result unless --output is given.
        ours: PathBuf,
        /// Their version.
        theirs: PathBuf,
        /// Write the result here instead of over OURS.
        #[arg(long)]
        output: Option<PathBuf>,
        /// Exit 1 when any value was contested, so git (and tools built on it)
        /// treat the file as conflicted. The result is still written.
        #[arg(long)]
        fail_on_conflict: bool,
    },
    /// Make git merge .clan files with clan merge3 in this repo.
    ///
    /// Adds `*.clan merge=clan` to .gitattributes and the driver to
    /// .git/config. Run it once per clone.
    GitSetup,
    /// What is new for an agent: ready tasks, messages, lost or stale claims.
    ///
    /// Spec §24.6: tasks ready to claim, tasks others finished, a claim it
    /// lost, stale claims (unchanged here for longer than their lease) to
    /// take over or to keep alive, `msg_*` keys addressed `to:<agent>` or
    /// `to:all` by someone else, and decisions others recorded in threads the
    /// agent owns or has a branch in. What is shown is recorded as seen,
    /// outside the repository. When idle, keep `clan inbox <agent> --wait`
    /// running in the background to be woken by news.
    Inbox {
        /// Your agent id (default: this seat's name, else $CLAN_AGENT).
        agent: Option<String>,
        /// Files or folders to scan, recursively (default: the current folder).
        paths: Vec<PathBuf>,
        /// Show seen items too.
        #[arg(long)]
        all: bool,
        /// Show without recording anything as seen.
        #[arg(long)]
        peek: bool,
        /// Keep seen items in this file instead of
        /// $XDG_STATE_HOME/clan/inbox/ (default ~/.local/state/clan/inbox/).
        #[arg(long)]
        state: Option<PathBuf>,
        /// Print every task as a table (status, owner, whether you can take
        /// it), seen or not; records nothing.
        #[arg(long, conflicts_with_all = ["all", "wait"])]
        board: bool,
        /// Block until something new arrives, print it as usual and exit 0.
        /// Run it in the background while idle.
        #[arg(long, conflicts_with = "all")]
        wait: bool,
        /// With --wait: seconds between checks (only changed files are read).
        #[arg(long, value_name = "SECS", default_value_t = 3.0)]
        interval: f64,
        /// With --wait: give up after this many seconds and exit 0 (0 = never).
        #[arg(long, value_name = "SECS", default_value_t = 1800)]
        timeout: u64,
        /// A claimed task whose file has not changed in this folder for this
        /// many seconds is stale and may be taken over (a task's own `lease`
        /// key wins). Measured with this machine's clock only.
        #[arg(long, value_name = "SECS", default_value_t = 600)]
        lease: u64,
        /// Print the items as one JSON object.
        #[arg(long, conflicts_with = "board")]
        json: bool,
    },
    /// Write the human view of files (--template task: a live task page).
    ///
    /// Spec §23. With --template, writes a live template view once:
    /// re-running on an up-to-date file changes nothing. A file already
    /// rendered from a template is re-rendered from the same template.
    Render {
        /// The .clan files to render in place.
        #[arg(required = true, num_args = 1..)]
        files: Vec<PathBuf>,
        /// Template to render: `task` is built in; a repository adds or
        /// replaces templates with .clan/templates/<name>.html, looked up
        /// from each file's folder up to the repository root.
        #[arg(long, value_name = "NAME")]
        template: Option<String>,
    },
    /// One page over every task file, for people (a snapshot).
    ///
    /// Status, owner, who built and finished each task, wait and work times,
    /// what each person's clan agents did, and what needs a look (released,
    /// taken over, flagged, quiet). Deterministic from the files: re-run to
    /// refresh. It changes whenever a task does, so keep it out of version
    /// control: the default output is inside .git/.
    Board {
        /// Folder of task files, scanned recursively.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Output: FILE.clan (open it in the viewer) or FILE.html (a browser).
        /// Default: .git/clan/board.clan in DIR's repository.
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// A claimed task with no step for this many seconds before the
        /// newest step anywhere is shown as quiet (a task's `lease` key wins).
        #[arg(long, value_name = "SECS", default_value_t = 600)]
        lease: i64,
        /// Template for the page (built in: `board`; or .clan/templates/<name>.html).
        #[arg(long, value_name = "NAME", default_value = "board")]
        template: String,
    },
    /// Validate a .clan file and print a report.
    Validate {
        /// Path to the .clan file.
        file: PathBuf,
        /// Exit with non-zero status if content checks also fail.
        #[arg(long)]
        strict: bool,
    },
    /// Read a section of a .clan file.
    #[command(hide = true)]
    Read {
        #[command(subcommand)]
        section: ReadSection,
    },
    /// Show manifest metadata: title, id, lineage.
    #[command(hide = true)]
    Info { file: PathBuf },
    /// Pack a new .clan from a parent file and an agent's JSON output.
    #[command(hide = true)]
    Pack {
        /// Parent .clan file.
        parent: PathBuf,
        /// Agent output JSON file (or `-` for stdin).
        output_json: String,
        /// Output path for the new .clan file.
        #[arg(long)]
        output: PathBuf,
        /// Optional new JSON schema to override the parent's schema.
        #[arg(long)]
        schema: Option<PathBuf>,
        /// Human-readable description of what changed.
        #[arg(long)]
        delta: Option<String>,
        /// Model the agent ran on, recorded as `model:` on the JSON's decision
        /// when it names none. Defaults to $CLAN_MODEL.
        #[arg(long, env = "CLAN_MODEL", value_name = "NAME")]
        model: Option<String>,
    },
    /// Edit a .clan file's data and view in $EDITOR (for people).
    #[command(hide = true)]
    Edit {
        /// The .clan file to edit in-place.
        file: PathBuf,
    },
    /// Patch one element of the human view in place.
    ///
    /// The fragment lands in the element matched by --selector (or at the end
    /// of <body>); YAML frontmatter with `mode: patch-html` may carry the
    /// selector, action and decision instead of flags.
    #[command(hide = true)]
    PatchHtml {
        /// The .clan file to edit in-place.
        file: PathBuf,
        /// HTML patch file (or `-` for stdin).
        html_file: String,
        /// Human-readable description of what changed.
        #[arg(long)]
        delta: Option<String>,
        /// Agent recording this change (required unless the HTML frontmatter
        /// already carries a decision, or `--no-decision` is set).
        #[arg(long)]
        agent: Option<String>,
        /// Model the agent ran on, recorded as `model:` on the decision.
        /// Defaults to $CLAN_MODEL; omitted when neither is set.
        #[arg(long, env = "CLAN_MODEL", value_name = "NAME")]
        model: Option<String>,
        /// Short description of the change (see `--agent`).
        #[arg(long)]
        action: Option<String>,
        /// Detailed rationale for the change (optional).
        #[arg(long)]
        rationale: Option<String>,
        /// Pin the recorded decision so it stays highly visible.
        #[arg(long)]
        pinned: bool,
        /// Skip recording a decision for this view change.
        #[arg(long = "no-decision")]
        no_decision: bool,
        /// CSS selector for the element to patch (e.g. `#risk-rows`, `body`).
        /// Overrides any `patch_selector` in frontmatter and forces patch-html
        /// (DOM patch) mode. Without it, the fragment lands at the end of <body>.
        #[arg(long)]
        selector: Option<String>,
        /// How to apply the fragment to the matched element: `append` (default),
        /// `prepend`, `replace`, `before`, or `after`. Overrides frontmatter
        /// `patch_action`. (Distinct from `--action`, which is the attribution.)
        #[arg(long = "patch-action")]
        patch_action: Option<String>,
    },
    /// Set data keys in place: a JSON merge patch, attributed.
    ///
    /// Patches `shared/data.yaml` with RFC 7396: keys you omit are kept;
    /// arrays are replaced unless --append. Needs --agent and --action.
    #[command(hide = true)]
    PatchData {
        /// The .clan file to edit in-place.
        file: PathBuf,
        /// JSON patch: a file path, `-` for stdin, or an inline JSON string
        /// (anything starting with `{` or `[`). Optional when `--set` is given.
        json_file: Option<String>,
        /// On a forked branch file: write into your `agents/<id>/` namespace
        /// instead of the (locked) shared data (spec §24.1).
        #[arg(long)]
        namespace: bool,
        /// Set a single scalar key inline: `--set key=value` (repeatable).
        /// Values parse as JSON when possible (numbers/bools/null), else as a
        /// string. Merged on top of any JSON patch.
        #[arg(long = "set", value_name = "KEY=VALUE")]
        set: Vec<String>,
        /// Append to an array key instead of replacing it (repeatable). RFC 7396
        /// replaces arrays wholesale; this concatenates the patch's array onto
        /// the existing one for the named key (spec §24.3 `append`).
        #[arg(long = "append", value_name = "KEY")]
        append: Vec<String>,
        /// Agent recording this change (required unless `--no-decision`).
        #[arg(long)]
        agent: Option<String>,
        /// Model the agent ran on, recorded as `model:` on the decision.
        /// Defaults to $CLAN_MODEL; omitted when neither is set.
        #[arg(long, env = "CLAN_MODEL", value_name = "NAME")]
        model: Option<String>,
        /// Short description of the change (required unless `--no-decision`).
        #[arg(long)]
        action: Option<String>,
        /// Detailed rationale for the change (optional).
        #[arg(long)]
        rationale: Option<String>,
        /// Pin the recorded decision so it stays highly visible.
        #[arg(long)]
        pinned: bool,
        /// Skip recording a decision entry for this change (opts out of the
        /// default attribution requirement).
        #[arg(long = "no-decision")]
        no_decision: bool,
    },
    /// Replace the output schema (agent/output-schema.json) in place.
    #[command(hide = true)]
    PatchSchema {
        /// The .clan file to edit in-place.
        file: PathBuf,
        /// JSON Schema file (or `-` for stdin).
        schema_file: String,
    },
    /// Record a decision in place: who did what, and why.
    #[command(hide = true)]
    PatchDecision {
        /// The .clan file to edit in-place.
        file: PathBuf,
        /// Name of the agent making the decision.
        #[arg(long)]
        agent: String,
        /// Model the agent ran on, recorded as `model:` on the decision.
        /// Defaults to $CLAN_MODEL; omitted when neither is set.
        #[arg(long, env = "CLAN_MODEL", value_name = "NAME")]
        model: Option<String>,
        /// Short description of the action taken.
        #[arg(long)]
        action: String,
        /// Detailed rationale for the decision.
        #[arg(long)]
        rationale: String,
        /// Pin this decision to ensure it remains highly visible.
        #[arg(long)]
        pinned: bool,
    },
    /// Patch the private agent state (agent/state.yaml) in place.
    #[command(hide = true)]
    PatchState {
        /// The .clan file to edit in-place.
        file: PathBuf,
        /// JSON patch: a file path, `-` for stdin, or an inline JSON string
        /// (anything starting with `{` or `[`). Optional when `--set` is given.
        json_file: Option<String>,
        /// Set a single scalar key inline: `--set key=value` (repeatable).
        #[arg(long = "set", value_name = "KEY=VALUE")]
        set: Vec<String>,
    },
    /// Overwrite or append to the agent context (agent/context.md).
    #[command(hide = true)]
    PatchContext {
        /// The .clan file to edit in-place.
        file: PathBuf,
        /// Markdown file containing the context (or `-` for stdin).
        markdown_file: String,
        /// Append rather than overwrite.
        #[arg(long)]
        append: bool,
    },
    /// Add or replace an asset (an image, say) of the human view.
    #[command(hide = true)]
    PatchAsset {
        /// The .clan file to edit in-place.
        file: PathBuf,
        /// Internal path within `human/assets/` (e.g. `logo.png`).
        internal_path: String,
        /// Local file containing the asset.
        local_file: PathBuf,
        /// Agent recording this asset change (required unless `--no-decision`).
        #[arg(long)]
        agent: Option<String>,
        /// Model the agent ran on, recorded as `model:` on the decision.
        /// Defaults to $CLAN_MODEL; omitted when neither is set.
        #[arg(long, env = "CLAN_MODEL", value_name = "NAME")]
        model: Option<String>,
        /// Short description of the change (required unless `--no-decision`).
        #[arg(long)]
        action: Option<String>,
        /// Detailed rationale for the change (optional).
        #[arg(long)]
        rationale: Option<String>,
        /// Pin the recorded decision so it stays highly visible.
        #[arg(long)]
        pinned: bool,
        /// Skip recording a decision for this asset change.
        #[arg(long = "no-decision")]
        no_decision: bool,
    },
    /// Declare the tools or capabilities a file needs.
    ///
    /// Writes agent/requirements.yaml (spec §22 layer 5): surfaced in agent
    /// context, and warned (not failed) on by receiving orchestrators.
    #[command(hide = true)]
    PatchRequirements {
        /// The .clan file to edit in-place.
        file: PathBuf,
        /// YAML requirements file (or `-` for stdin).
        requirements_file: String,
    },

    /// Export a .clan as one JSON blob, for agents without the SDK.
    #[command(hide = true)]
    ExportStatic {
        file: PathBuf,
        /// Output JSON file (defaults to stdout).
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Pack a new .clan from an HTML file (frontmatter carries data).
    ///
    /// The HTML file may start with a YAML frontmatter block (between ---
    /// markers) with `structured:` data and a `decision:` entry.
    #[command(hide = true)]
    PackHtml {
        /// Parent .clan file.
        parent: PathBuf,
        /// HTML file to pack (or `-` for stdin).
        html_file: String,
        /// Output path for the new .clan file.
        #[arg(long)]
        output: PathBuf,
        /// Optional directory containing binary/text assets to mount.
        #[arg(long)]
        assets: Option<PathBuf>,
        /// Optional new JSON schema to override the parent's schema.
        #[arg(long)]
        schema: Option<PathBuf>,
        /// Human-readable description of what changed.
        #[arg(long)]
        delta: Option<String>,
        /// Agent recording this view change; enables inline attribution without
        /// a separate `clan patch-decision` call (F17). Must be paired with --action.
        #[arg(long)]
        agent: Option<String>,
        /// Model the agent ran on, recorded as `model:` on the decision.
        /// Defaults to $CLAN_MODEL; omitted when neither is set.
        #[arg(long, env = "CLAN_MODEL", value_name = "NAME")]
        model: Option<String>,
        /// Short description of the view change (F17). Must be paired with --agent.
        #[arg(long)]
        action: Option<String>,
        /// Detailed rationale for the change (optional).
        #[arg(long)]
        rationale: Option<String>,
        /// Pin the recorded decision so it stays highly visible.
        #[arg(long)]
        pinned: bool,
        /// Proceed even when `structured:` data is present but the HTML view is
        /// unchanged — overrides the data-only-write guard (F18).
        #[arg(long)]
        force: bool,
    },
    /// Old entry point for agents: now prints what `clan` prints.
    #[command(hide = true)]
    AgentHelp,
}

#[derive(Subcommand)]
enum ReadSection {
    /// Print the assembled agent context (TOON-encoded).
    Agent {
        file: PathBuf,
        #[arg(long)]
        no_patches: bool,
        /// Skip the agent guide body (for agents that already read it);
        /// prints a one-line note with the guide digest instead.
        #[arg(long)]
        skip_guide: bool,
    },
    /// Print human/index.html.
    Human { file: PathBuf },
    /// Print shared/data.yaml.
    Data { file: PathBuf },
    /// Print agent/decision-chain.yaml. (Alias: `decisions`.)
    #[command(alias = "decisions")]
    Chain { file: PathBuf },
    /// Print merge-report.yaml (contested keys from the last merge), TOON-encoded.
    Report { file: PathBuf },
}

/// ASCII banner shown once, on the first ever run of the CLI (#31).
const WELCOME_BANNER: &str = r#"
   _____ _        _    _   _
  / ____| |      / \  | \ | |
 | |    | |     / _ \ |  \| |
 | |____| |___ / ___ \| |\  |
  \_____|_____/_/   \_\_| \_|
"#;

/// Resolve the directory holding the first-run marker:
/// $CLAN_CONFIG_DIR, then $XDG_CONFIG_HOME/clan, then ~/.config/clan.
fn banner_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAN_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg).join("clan"));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(".config").join("clan"))
}

/// Print the welcome banner on the very first run, then never again.
/// stderr only — stdout belongs to command output and is often piped.
/// CLAN_NO_BANNER=1 disables it entirely (no marker is written either);
/// an unwritable config dir silently skips the banner.
fn maybe_show_welcome_banner() {
    if std::env::var_os("CLAN_NO_BANNER").is_some() {
        return;
    }
    let Some(dir) = banner_config_dir() else {
        return;
    };
    let marker = dir.join("welcomed");
    if marker.exists() {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    // Only greet if the marker sticks, so a read-only config dir doesn't
    // produce the banner on every run.
    if std::fs::write(&marker, env!("CARGO_PKG_VERSION")).is_err() {
        return;
    }
    eprintln!(
        "{WELCOME_BANNER}\n  CLAN v{} — Context and Live Agent Notation\n  Task files and live repo sync for AI agents. Run `clan` to see where you stand.\n",
        env!("CARGO_PKG_VERSION")
    );
}

/// `clan ... | head`: the reader went away. End quietly the way a program
/// killed by SIGPIPE does (exit 141), not with a panic message. SIGPIPE
/// itself stays ignored: the sync daemon writes to sockets that may close.
fn quiet_broken_pipe() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("");
        if msg.starts_with("failed printing to std") && msg.contains("Broken pipe") {
            std::process::exit(141);
        }
        default(info);
    }));
}

fn main() {
    quiet_broken_pipe();
    maybe_show_welcome_banner();
    let args: Vec<String> = std::env::args().collect();
    // `clan help [topic]`: topics first; `clan help <command>` stays clap's.
    if args.get(1).map(String::as_str) == Some("help") {
        match args.get(2).map(String::as_str) {
            None => {
                print!("{}", guide::index());
                return;
            }
            Some(t) => {
                if let Some(text) = guide::topic(t) {
                    print!("{text}");
                    return;
                }
            }
        }
    }
    let cli = Cli::parse();
    let hints = Hints::new(cli.quiet);
    let Some(command) = cli.command else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut h = guide::here(&cwd, None);
        guide::fill_unsent(&mut h);
        print!("{}", guide::render(&h));
        return;
    };
    let what = command_name(&command);
    let code = match run(command, &hints) {
        Ok(code) => code,
        Err(e) => {
            let msg = format!("{e:#}");
            eprintln!("error: {msg}");
            if !msg.contains("try: ") {
                eprintln!("try: clan {what} --help");
            }
            if what.starts_with("task") || matches!(what, "msg" | "next" | "inbox") {
                work::USAGE
            } else {
                1
            }
        }
    };
    if code != 0 {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        std::process::exit(code);
    }
}

/// The command's name, for `try: clan <name> --help`.
fn command_name(c: &Commands) -> &'static str {
    match c {
        Commands::Next { .. } => "next",
        Commands::Task { .. } => "task",
        Commands::Msg { .. } => "msg",
        #[cfg(feature = "sync")]
        Commands::Sync { .. } => "sync",
        #[cfg(feature = "sync")]
        Commands::Start { .. } => "start",
        #[cfg(feature = "sync")]
        Commands::Join { .. } => "join",
        #[cfg(feature = "sync")]
        Commands::Stop => "stop",
        #[cfg(feature = "sync")]
        Commands::Hook { .. } => "hook",
        Commands::Create { .. } => "create",
        Commands::Fork { .. } => "fork",
        Commands::Merge { .. } => "merge",
        Commands::Merge3 { .. } => "merge3",
        Commands::GitSetup => "git-setup",
        Commands::Inbox { .. } => "inbox",
        Commands::Render { .. } => "render",
        Commands::Board { .. } => "board",
        Commands::Validate { .. } => "validate",
        Commands::Read { .. } => "read",
        Commands::Info { .. } => "info",
        Commands::Pack { .. } => "pack",
        Commands::Edit { .. } => "edit",
        Commands::PatchHtml { .. } => "patch-html",
        Commands::PatchData { .. } => "patch-data",
        Commands::PatchSchema { .. } => "patch-schema",
        Commands::PatchDecision { .. } => "patch-decision",
        Commands::PatchState { .. } => "patch-state",
        Commands::PatchContext { .. } => "patch-context",
        Commands::PatchAsset { .. } => "patch-asset",
        Commands::PatchRequirements { .. } => "patch-requirements",
        Commands::ExportStatic { .. } => "export-static",
        Commands::PackHtml { .. } => "pack-html",
        Commands::AgentHelp => "agent-help",
    }
}

/// Run one command; its exit code.
fn run(command: Commands, hints: &Hints) -> Result<i32> {
    match command {
        Commands::Next { who } => return work::next(who),
        #[cfg(feature = "sync")]
        Commands::Start { name, agents } => return up::start(name, agents),
        #[cfg(feature = "sync")]
        Commands::Join {
            ticket,
            name,
            agents,
            into,
        } => return up::join(&ticket, name, agents, into),
        #[cfg(feature = "sync")]
        Commands::Stop => return up::stop(),
        #[cfg(feature = "sync")]
        Commands::Hook { event } => {
            return match event.as_str() {
                "stop" => up::hook_stop(),
                _ => {
                    // never block an agent on clan's own mistake
                    eprintln!("clan hook: unknown event {event:?} (known: stop)");
                    Ok(0)
                }
            };
        }
        Commands::Task { cmd } => return work::task(cmd, hints),
        Commands::Msg {
            to,
            text,
            task,
            no_submit,
            who,
        } => return work::msg(to, text, task, no_submit, who, hints),
        _ => {}
    }
    run_file(command, hints).map(|()| 0)
}

fn run_file(command: Commands, hints: &Hints) -> Result<()> {
    match command {
        Commands::Next { .. } | Commands::Task { .. } | Commands::Msg { .. } => unreachable!(),
        #[cfg(feature = "sync")]
        Commands::Start { .. } | Commands::Join { .. } | Commands::Stop | Commands::Hook { .. } => {
            unreachable!()
        }
        Commands::Create {
            title,
            brief,
            doc_type,
            output,
            no_render,
            template,
            schema,
            requirements,
            positional_output,
        } => {
            let output = match (output, positional_output) {
                (Some(path), _) => path,
                (None, Some(path)) => {
                    eprintln!(
                        "warning: the positional output path is deprecated; use --output <PATH>"
                    );
                    path
                }
                (None, None) => anyhow::bail!("missing output path: pass --output <PATH>"),
            };
            cmd_create(
                title,
                brief,
                doc_type,
                output,
                no_render,
                template,
                schema,
                requirements,
                hints,
            )
        }
        Commands::Fork {
            parent,
            agents,
            output_dir,
            context_dir,
        } => cmd_fork(parent, agents, output_dir, context_dir, hints),
        Commands::Merge {
            branches,
            output,
            policies,
            prune_namespaces,
            delta,
        } => cmd_merge(branches, output, policies, prune_namespaces, delta, hints),
        Commands::Merge3 {
            base,
            ours,
            theirs,
            output,
            fail_on_conflict,
        } => cmd_merge3(base, ours, theirs, output, fail_on_conflict, hints),
        Commands::GitSetup => cmd_git_setup(hints),
        Commands::Inbox {
            agent,
            paths,
            all,
            peek,
            state,
            board,
            wait,
            interval,
            timeout,
            lease,
            json,
        } => {
            anyhow::ensure!(
                lease > 0,
                "--lease must be at least 1 second. try: --lease 600"
            );
            let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
            // `clan inbox tasks/`: a path, not an agent id (ids have no /)
            let mut paths = paths;
            let agent = match agent {
                Some(a) if a.contains('/') || a.ends_with(".clan") || a == "." || a == ".." => {
                    paths.insert(0, PathBuf::from(a));
                    None
                }
                a => a,
            };
            let agent = match agent.or_else(|| guide::agent_here(&cwd).map(|a| a.0)) {
                Some(a) => a,
                None => anyhow::bail!(
                    "who are you? give your agent id. try: clan inbox clan-<person>-a, \
                     or export CLAN_AGENT"
                ),
            };
            let overlay = guide::log_overlay(paths.first().unwrap_or(&cwd));
            let opts = InboxOptions {
                agent,
                paths,
                state,
                all,
                peek,
                lease: Some(std::time::Duration::from_secs(lease)),
                overlay,
            };
            if board {
                cmd_inbox_board(opts, hints)
            } else {
                let wait = wait.then_some((interval, timeout));
                cmd_inbox(opts, wait, json, hints)
            }
        }
        Commands::Render { files, template } => cmd_render(files, template, hints),
        Commands::Board {
            dir,
            output,
            lease,
            template,
        } => cmd_board(dir, output, lease, template, hints),
        Commands::Validate { file, strict } => cmd_validate(file, strict, hints),
        Commands::Read { section } => cmd_read(section),
        Commands::Info { file } => cmd_info(file),
        Commands::Pack {
            parent,
            output_json,
            output,
            schema,
            delta,
            model,
        } => cmd_pack(parent, output_json, output, schema, delta, model, hints),
        Commands::Edit { file } => cmd_edit(file),
        Commands::PatchHtml {
            file,
            html_file,
            delta,
            agent,
            model,
            action,
            rationale,
            pinned,
            no_decision,
            selector,
            patch_action,
        } => cmd_patch_html(
            file,
            html_file,
            delta,
            agent,
            model,
            action,
            rationale,
            pinned,
            no_decision,
            selector,
            patch_action,
        ),
        Commands::PatchData {
            file,
            json_file,
            namespace,
            set,
            append,
            agent,
            model,
            action,
            rationale,
            pinned,
            no_decision,
        } => cmd_patch_data(
            file,
            json_file,
            namespace,
            set,
            append,
            agent,
            model,
            action,
            rationale,
            pinned,
            no_decision,
            hints,
        ),
        Commands::PatchSchema { file, schema_file } => cmd_patch_schema(file, schema_file),
        Commands::PatchDecision {
            file,
            agent,
            model,
            action,
            rationale,
            pinned,
        } => cmd_patch_decision(file, agent, model, action, rationale, pinned, hints),
        Commands::PatchState {
            file,
            json_file,
            set,
        } => cmd_patch_state(file, json_file, set),
        Commands::PatchContext {
            file,
            markdown_file,
            append,
        } => cmd_patch_context(file, markdown_file, append),
        Commands::PatchAsset {
            file,
            internal_path,
            local_file,
            agent,
            model,
            action,
            rationale,
            pinned,
            no_decision,
        } => cmd_patch_asset(
            file,
            internal_path,
            local_file,
            agent,
            model,
            action,
            rationale,
            pinned,
            no_decision,
        ),
        Commands::PatchRequirements {
            file,
            requirements_file,
        } => cmd_patch_requirements(file, requirements_file),
        Commands::ExportStatic { file, output } => cmd_export_static(file, output),
        Commands::PackHtml {
            parent,
            html_file,
            output,
            assets,
            schema,
            delta,
            agent,
            model,
            action,
            rationale,
            pinned,
            force,
        } => cmd_pack_html(
            parent, html_file, output, assets, schema, delta, agent, model, action, rationale,
            pinned, force, hints,
        ),
        Commands::AgentHelp => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            print!("{}", guide::agent_help(&guide::here(&cwd, None)));
            Ok(())
        }
        #[cfg(feature = "sync")]
        Commands::Sync { cmd } => sync::main(cmd),
    }
}

/// Teaching hints (spec §27): deterministic, bounded (≤3 lines), and
/// precondition-gated — a hint never mentions a capability whose
/// preconditions are absent from the file's state. Emitted on the diagnostic
/// stream (stderr) so stdout stays pure data; suppressed by --quiet or
/// CLAN_NO_HINTS=1.
struct Hints {
    enabled: bool,
}

impl Hints {
    fn new(quiet: bool) -> Self {
        Self {
            enabled: !quiet && std::env::var("CLAN_NO_HINTS").map_or(true, |v| v.is_empty()),
        }
    }

    fn emit<S: AsRef<str>>(&self, lines: &[S]) {
        if !self.enabled {
            return;
        }
        for line in lines.iter().take(3) {
            eprintln!("next: {}", line.as_ref());
        }
    }
}

/// Hints derived purely from a written file's state (spec §27.1): each line's
/// precondition is the manifest/member state that makes it actionable.
///
/// `patch_keys`: when `Some`, the stale-view hint is filtered by F2b binding
/// coverage — keys that are `{{bound}}` in the HTML auto-render, so no hint.
fn file_state_hints(
    clan: &ClanFile,
    path: &std::path::Path,
    patch_keys: Option<&[String]>,
) -> Vec<String> {
    let mut hints = Vec::new();
    let m = clan.manifest();
    let p = path.display();

    if let Some(fork) = &m.fork {
        hints.push(format!(
            "you are branch agent '{}'; write only inside {} (patch-data --namespace, patch-decision auto-routes)",
            fork.agent_id, fork.namespace
        ));
    }
    if clan.has_entry(MERGE_REPORT_PATH) {
        if let Ok(report) = clan.read_entry(MERGE_REPORT_PATH) {
            if let Ok(report) = clan_sdk::MergeReport::from_yaml(&report) {
                if report.unresolved > 0 {
                    hints.push(format!(
                        "{} contested key(s) in merge-report.yaml — `clan read report {p}`, then adjudicate with patch-data + patch-decision",
                        report.unresolved
                    ));
                }
            }
        }
    }
    if let Some(view) = &m.view {
        if !view.present && view.renderable {
            hints.push(format!(
                "file is agent-only; `clan render {p}` materialises the human view when needed"
            ));
        } else if view.present && view.stale && view.template().is_none() {
            // (A template view is filled live by the viewer: never stale.)
            // F2b: when we know which keys changed, suppress the hint if every
            // changed key has a {{key}} binding in the HTML view (it auto-renders).
            let suppress = if let Some(keys) = patch_keys {
                if keys.is_empty() {
                    false
                } else {
                    let html = clan
                        .read_entry_string("human/index.html")
                        .unwrap_or_default();
                    let bound = extract_binding_keys(&html);
                    keys.iter().all(|k| bound.contains(k.as_str()))
                }
            } else {
                false
            };

            if suppress {
                // All changed keys are bound — view will auto-render, no hint needed.
            } else if let Some(keys) = patch_keys {
                // Some keys are unbound — name them specifically (F2b).
                let html = clan
                    .read_entry_string("human/index.html")
                    .unwrap_or_default();
                let bound = extract_binding_keys(&html);
                let unbound: Vec<&str> = keys
                    .iter()
                    .filter(|k| !bound.contains(k.as_str()))
                    .map(String::as_str)
                    .collect();
                if !unbound.is_empty() {
                    let names = unbound.join(", ");
                    hints.push(format!(
                        "data key(s) not reflected in view ({names}) — use pack-html or patch-html to show them"
                    ));
                }
            } else {
                // No key context — generic stale hint (F2, hand-authored aware).
                if view.source.as_deref() == Some("agent") {
                    hints.push(format!(
                        "human view is stale and hand-authored — re-run `clan pack-html` to refresh it (or `clan render {p}` to REPLACE it with the default theme, discarding the custom design)"
                    ));
                } else {
                    hints.push(format!(
                        "human view is stale — `clan render {p}` to refresh"
                    ));
                }
            }
        }
    }
    hints
}

/// Extract top-level key names referenced by `{{key}}` or `{{key.path}}` in HTML.
fn extract_binding_keys(html: &str) -> std::collections::HashSet<String> {
    let mut keys = std::collections::HashSet::new();
    let mut rest = html;
    while let Some(start) = rest.find("{{") {
        rest = &rest[start + 2..];
        if let Some(end) = rest.find("}}") {
            let binding = &rest[..end];
            let key = binding.split('.').next().unwrap_or("").trim();
            if !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
            {
                keys.insert(key.to_string());
            }
            rest = &rest[end + 2..];
        } else {
            break;
        }
    }
    keys
}

#[allow(clippy::too_many_arguments)]
fn cmd_create(
    title: String,
    brief: String,
    doc_type: Option<String>,
    output: PathBuf,
    no_render: bool,
    template: Option<String>,
    schema_path: Option<PathBuf>,
    requirements_path: Option<PathBuf>,
    hints: &Hints,
) -> Result<()> {
    // Find the template before writing anything.
    let template = template
        .map(|name| clan_sdk::template::find(&name, &output))
        .transpose()
        .context("could not load the template")?;
    let schema = match schema_path {
        Some(p) => Some(
            std::fs::read_to_string(&p)
                .with_context(|| format!("could not read schema {}", p.display()))?,
        ),
        None => None,
    };
    let bytes = create(CreateOptions {
        title: title.clone(),
        brief,
        document_type: doc_type,
        // A template view replaces the placeholder.
        no_render: no_render || template.is_some(),
        schema,
    })
    .context("failed to create .clan file")?;
    let bytes = match &template {
        Some(t) => {
            let clan = ClanFile::from_bytes(bytes.clone())?;
            clan_sdk::template::apply_in_place(&clan, t)?.unwrap_or(bytes)
        }
        None => bytes,
    };

    // Seed requirements.yaml if supplied (F8) — one extra generation.
    let bytes = if let Some(p) = requirements_path {
        let req = std::fs::read_to_string(&p)
            .with_context(|| format!("could not read {}", p.display()))?;
        let clan = ClanFile::from_bytes(bytes)?;
        patch_requirements(&clan, &req).context("failed to seed requirements.yaml")?
    } else {
        bytes
    };

    std::fs::write(&output, &bytes)
        .with_context(|| format!("could not write {}", output.display()))?;
    let clan = ClanFile::from_bytes(bytes.clone())?;
    eprintln!(
        "created {} ({} bytes)  id={}",
        output.display(),
        bytes.len(),
        clan.manifest().id
    );
    let mut lines = vec![format!("clan read agent {}", output.display())];
    lines.extend(file_state_hints(&clan, &output, None));
    hints.emit(&lines);
    Ok(())
}

fn cmd_fork(
    parent_path: PathBuf,
    agents: Vec<String>,
    output_dir: PathBuf,
    context_dir: Option<PathBuf>,
    hints: &Hints,
) -> Result<()> {
    let parent = open(&parent_path)?;
    // Per-branch task overrides: <agent>.md in --context-dir (F7).
    let contexts = match &context_dir {
        Some(dir) => {
            let mut map = std::collections::BTreeMap::new();
            for agent in &agents {
                let p = dir.join(format!("{}.md", agent.trim()));
                if p.is_file() {
                    map.insert(
                        agent.trim().to_string(),
                        std::fs::read_to_string(&p)
                            .with_context(|| format!("could not read {}", p.display()))?,
                    );
                }
            }
            Some(map)
        }
        None => None,
    };
    let branches =
        fork_with_contexts(&parent, &agents, contexts.as_ref()).context("fork failed")?;
    std::fs::create_dir_all(&output_dir)
        .with_context(|| format!("could not create {}", output_dir.display()))?;
    for (agent_id, bytes) in &branches {
        let path = output_dir.join(format!("{agent_id}.clan"));
        std::fs::write(&path, bytes)
            .with_context(|| format!("could not write {}", path.display()))?;
        eprintln!("forked {} for agent '{agent_id}'", path.display());
    }
    hints.emit(&[
        format!(
            "each agent writes only inside its own agents/<id>/ namespace ({} branches, conflicts impossible by construction)",
            branches.len()
        ),
        format!(
            "when all branches are done: clan merge {}\\*.clan --output <merged.clan>",
            output_dir.display()
        ),
    ]);
    Ok(())
}

fn cmd_merge(
    branch_paths: Vec<PathBuf>,
    output: PathBuf,
    policy_args: Vec<String>,
    prune_namespaces: bool,
    delta: Option<String>,
    hints: &Hints,
) -> Result<()> {
    let mut branches = Vec::with_capacity(branch_paths.len());
    for path in &branch_paths {
        branches.push(open(path)?);
    }

    let policies = if policy_args.is_empty() {
        None
    } else {
        let mut keys = std::collections::BTreeMap::new();
        for arg in &policy_args {
            let (key, policy) = arg
                .split_once('=')
                .with_context(|| format!("invalid --policy {arg:?}: expected KEY=POLICY"))?;
            keys.insert(key.to_string(), policy.to_string());
        }
        Some(MergePolicies {
            default: None,
            keys,
        })
    };

    let outcome = merge(
        &branches,
        MergeOptions {
            policies,
            prune_namespaces,
            delta,
        },
    )
    .context("merge failed")?;
    std::fs::write(&output, &outcome.bytes)
        .with_context(|| format!("could not write {}", output.display()))?;
    eprintln!(
        "merged {} branches into {} ({} contested key(s))",
        branches.len(),
        output.display(),
        outcome.report.unresolved
    );
    if outcome.report.unresolved > 0 {
        hints.emit(&[
            format!(
                "{} contested key(s) recorded in merge-report.yaml — `clan read report {}`",
                outcome.report.unresolved,
                output.display()
            ),
            "adjudicate each in one step: clan patch-data <file> <json> --agent <you> --action \"adjudicated <key>\" (settles the key AND records the decision)".to_string(),
        ]);
    } else {
        hints.emit(&[format!(
            "clean merge — clan read agent {} to continue",
            output.display()
        )]);
    }
    Ok(())
}

fn cmd_merge3(
    base: PathBuf,
    ours: PathBuf,
    theirs: PathBuf,
    output: Option<PathBuf>,
    fail_on_conflict: bool,
    hints: &Hints,
) -> Result<()> {
    let base_raw =
        std::fs::read(&base).with_context(|| format!("could not read {}", base.display()))?;
    let base_file = if base_raw.is_empty() {
        None
    } else {
        Some(
            ClanFile::from_bytes(base_raw)
                .with_context(|| format!("could not open {}", base.display()))?,
        )
    };
    let (ours_file, theirs_file) = (open(&ours)?, open(&theirs)?);
    let outcome =
        merge3(base_file.as_ref(), &ours_file, &theirs_file).context("three-way merge failed")?;
    let output = output.unwrap_or(ours);
    std::fs::write(&output, &outcome.bytes)
        .with_context(|| format!("could not write {}", output.display()))?;
    let n = outcome.conflicts.len();
    eprintln!(
        "three-way merged into {} ({n} contested value(s))",
        output.display()
    );
    if n == 0 {
        return Ok(());
    }
    for c in &outcome.conflicts {
        eprintln!(
            "  contested {}: kept {} from {}, theirs {} from {}",
            c.key,
            c.winner.value,
            c.winner.agent,
            c.losers
                .first()
                .map(|l| l.value.to_string())
                .unwrap_or_default(),
            c.losers.first().map(|l| l.agent.as_str()).unwrap_or("?"),
        );
    }
    hints.emit(&[
        format!("both sides are kept in merge-report.yaml — `clan read report {}`", output.display()),
        "settle each: clan patch-data <file> --set key=<value> --agent <you> --action \"adjudicated <key>\"".to_string(),
    ]);
    if fail_on_conflict {
        std::process::exit(1);
    }
    Ok(())
}

fn cmd_git_setup(hints: &Hints) -> Result<()> {
    let git = |args: &[&str]| -> Result<String> {
        let out = std::process::Command::new("git")
            .args(args)
            .output()
            .context("could not run git")?;
        anyhow::ensure!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let top = PathBuf::from(
        git(&["rev-parse", "--show-toplevel"]).context("run this inside a git repository")?,
    );
    let exe = std::env::current_exe().context("could not find this clan binary")?;
    let exe = exe.to_string_lossy().replace('\\', "/");
    git(&["config", "merge.clan.name", "CLAN three-way merge"])?;
    git(&[
        "config",
        "merge.clan.driver",
        &format!("'{exe}' merge3 %O %A %B --fail-on-conflict"),
    ])?;

    let attrs = top.join(".gitattributes");
    let current = std::fs::read_to_string(&attrs).unwrap_or_default();
    let line = "*.clan merge=clan";
    if current.lines().any(|l| l.trim() == line) {
        eprintln!(
            "git now merges .clan files with {exe} merge3 (.gitattributes already had the rule)"
        );
    } else {
        let mut next = current;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(line);
        next.push('\n');
        std::fs::write(&attrs, next)
            .with_context(|| format!("could not write {}", attrs.display()))?;
        eprintln!("git now merges .clan files with {exe} merge3; added `{line}` to .gitattributes");
        hints.emit(&["commit .gitattributes so every clone uses the rule; each clone still runs `clan git-setup` once"]);
    }
    Ok(())
}

/// The hint for claiming a task (spec §24.6).
fn claim_hint(task: &str, me: &str) -> String {
    format!("claim: clan task claim {task} --agent {me} (exit 1: taken, take another)")
}

/// The hint for taking over a stale claim (spec §24.6).
fn takeover_hint(task: &clan_sdk::inbox::Task, me: &str) -> String {
    format!(
        "take over stale {} from {}: {}",
        task.id,
        task.owner.as_deref().unwrap_or("?"),
        task.takeover_command(me),
    )
}

fn cmd_inbox_board(opts: InboxOptions, hints: &Hints) -> Result<()> {
    anyhow::ensure!(
        !opts.agent.trim().is_empty(),
        "give your agent id. try: clan inbox <agent-id> --board [PATH...]"
    );
    let board = clan_sdk::inbox::board(&opts.agent, &opts.paths, opts.lease);
    for warning in &board.warnings {
        eprintln!("warning: {warning}");
    }
    for line in board.lines() {
        println!("{line}");
    }
    let mut next = Vec::new();
    if let Some(task) = board.first_ready() {
        next.push(claim_hint(&task.id, &board.agent));
    }
    if let Some(task) = board.first_stale() {
        next.push(takeover_hint(task, &board.agent));
    }
    hints.emit(&next);
    Ok(())
}

fn cmd_inbox(
    opts: InboxOptions,
    wait: Option<(f64, u64)>,
    json: bool,
    hints: &Hints,
) -> Result<()> {
    anyhow::ensure!(
        !opts.agent.trim().is_empty(),
        "give your agent id. try: clan inbox <agent-id> [PATH...]"
    );
    let started = std::time::Instant::now();
    let report = match wait {
        Some((interval, timeout)) => {
            anyhow::ensure!(
                interval.is_finite() && interval > 0.0,
                "--interval must be a positive number of seconds"
            );
            clan_sdk::inbox::wait(
                &opts,
                std::time::Duration::from_secs_f64(interval),
                (timeout > 0).then(|| std::time::Duration::from_secs(timeout)),
            )
        }
        None => inbox(&opts),
    };
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    // Why a wait returned, first: an agent woken in the background reads this.
    // (a time-out already says so in its summary line)
    let woke = wait.filter(|_| report.timed_out.is_none()).map(|_| {
        format!(
            "woke after {} s, on this news for {}:",
            started.elapsed().as_secs(),
            report.agent
        )
    });
    if json {
        let kind = |k: clan_sdk::ItemKind| format!("{k:?}").to_lowercase();
        let items: Vec<serde_json::Value> = report
            .items
            .iter()
            .map(|i| {
                serde_json::json!({"thread": i.thread, "kind": kind(i.kind), "from": i.from,
                    "key": i.key, "text": i.text, "detail": i.detail, "file": i.file,
                    "line": i.describe()})
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({"agent": report.agent, "items": items, "summary": report.summary(),
                "woke": woke})
        );
    } else {
        if let Some(w) = &woke {
            println!("{w}");
        }
        for line in report.lines() {
            println!("{line}");
        }
        println!("{}", report.summary());
    }
    let me = &report.agent;
    let mut next = Vec::new();
    let item = |kind| report.items.iter().find(|i| i.kind == kind);
    if let Some(item) = item(clan_sdk::ItemKind::OwnStale) {
        next.push(format!(
            "others may take {} over now: keep it with {}",
            item.key, item.detail,
        ));
    }
    if let Some(item) = report
        .items
        .iter()
        .find(|i| i.kind == clan_sdk::ItemKind::Ready)
    {
        next.push(claim_hint(&item.key, me));
    }
    if let Some(item) = item(clan_sdk::ItemKind::Stale) {
        next.push(format!(
            "take over {} from {}: {} (only while it is still stale)",
            item.key, item.from, item.detail,
        ));
    }
    if let Some(item) = item(clan_sdk::ItemKind::Message) {
        // On a task: reply there; otherwise from your plan file.
        let task_id = ClanFile::open(report.root.join(format!("{}.clan", item.thread)))
            .ok()
            .and_then(|c| c.read_entry("shared/data.yaml").ok())
            .and_then(|b| serde_yaml::from_slice::<serde_yaml::Value>(&b).ok())
            .and_then(|d| d.get("task").and_then(|t| t.as_str().map(String::from)));
        let on = task_id.map(|t| format!(" --task {t}")).unwrap_or_default();
        next.push(format!(
            "reply: clan msg {} \"<text>\"{on} --agent {me}",
            item.from
        ));
    }
    if report.recorded && !report.items.is_empty() {
        next.push(format!(
            "these are now marked seen; `clan inbox {me} --all` shows them again"
        ));
    }
    if report.items.is_empty() {
        next.push(format!(
            "idle? keep `clan inbox {me} --wait` running in the background: it exits, \
             printing the news, as soon as work or a message arrives"
        ));
    }
    hints.emit(&next);
    Ok(())
}

fn cmd_render(files: Vec<PathBuf>, template: Option<String>, hints: &Hints) -> Result<()> {
    let mut failed = 0;
    let mut written = None;
    for file in &files {
        match render_one(file, template.as_deref()) {
            Ok(true) => written = Some(file.clone()),
            Ok(false) => {}
            Err(e) => {
                eprintln!("error: {}: {e:#}", file.display());
                failed += 1;
            }
        }
    }
    if let Some(file) = written {
        hints.emit(&[format!(
            "open in the viewer, or `clan read human {}` to print the HTML",
            file.display()
        )]);
    }
    anyhow::ensure!(
        failed == 0,
        "{failed} of {} file(s) not rendered",
        files.len()
    );
    Ok(())
}

/// Render one file; true when it was rewritten.
fn render_one(file: &Path, template: Option<&str>) -> Result<bool> {
    let clan =
        ClanFile::open(file).with_context(|| format!("could not open {}", file.display()))?;
    // A file rendered from a template keeps its template unless told otherwise.
    let name = template.map(str::to_string).or_else(|| {
        clan.manifest()
            .view
            .as_ref()
            .and_then(|v| v.template())
            .map(str::to_string)
    });
    let Some(name) = name else {
        let bytes = render(&clan).context("render failed")?;
        write_atomic(file, &bytes)?;
        eprintln!("materialised human view in {}", file.display());
        return Ok(true);
    };
    let tpl = clan_sdk::template::find(&name, file)?;
    match clan_sdk::template::apply(&clan, &tpl)? {
        Some(bytes) => {
            write_atomic(file, &bytes)?;
            let from = tpl
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "built in".into());
            eprintln!("rendered {} with template {name} ({from})", file.display());
            Ok(true)
        }
        None => {
            eprintln!("{} is up to date (template {name})", file.display());
            Ok(false)
        }
    }
}

/// Replace `path` with `bytes` in one step (write a sibling, then rename), so
/// a watcher or a sync tool never reads a half-written file.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let name = path
        .file_name()
        .with_context(|| format!("not a file path: {}", path.display()))?;
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&tmp, bytes).with_context(|| format!("could not write {}", tmp.display()))?;
    // Keep the mode of the file being replaced; a new file gets the default.
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::anyhow!("could not write {}: {e}", path.display())
    })
}

fn cmd_board(
    dir: PathBuf,
    output: Option<PathBuf>,
    lease: i64,
    template: String,
    hints: &Hints,
) -> Result<()> {
    anyhow::ensure!(dir.is_dir(), "{} is not a folder", dir.display());
    anyhow::ensure!(lease > 0, "--lease must be at least 1 second");
    let repo = repo_root(&dir);
    let output = match output {
        Some(o) => o,
        None => {
            let git = repo
                .as_deref()
                .and_then(git_dir)
                .context("DIR is not in a git repository: pass -o FILE")?;
            git.join("clan").join("board.clan")
        }
    };
    let tpl = clan_sdk::template::find(&template, &dir)?;
    // in a clan sync session, who holds what comes from the clan log
    #[cfg(feature = "sync")]
    let log: Option<std::collections::BTreeMap<String, (String, String)>> =
        guide::find_repo(&std::path::absolute(&dir).unwrap_or(dir.clone()))
            .and_then(|r| crate::sync::client::probe(&r.common, &r.top).log_tasks())
            .map(|l| {
                l.iter()
                    .map(|(k, t)| {
                        let (s, o) = t.mirror();
                        (
                            k.clone(),
                            (s.to_string(), o.unwrap_or_else(|| "none".into())),
                        )
                    })
                    .collect()
            });
    #[cfg(not(feature = "sync"))]
    let log: Option<std::collections::BTreeMap<String, (String, String)>> = None;
    let board = clan_sdk::board::collect_with_log(
        &dir,
        &dir.display().to_string(),
        Some(lease),
        log.as_ref(),
    );
    for u in &board.unreadable {
        eprintln!("warning: skipped {u}");
    }
    let html = output
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    let bytes = if html {
        clan_sdk::board::to_html(&board, &tpl)?.into_bytes()
    } else {
        clan_sdk::board::to_clan(&board, &tpl)?
    };
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let summary = format!(
        "{} tasks ({} open, {} in progress, {} done), {} people",
        board.tasks.len(),
        board.counts.get("open").unwrap_or(&0),
        board.counts.get("claimed").unwrap_or(&0),
        board.counts.get("done").unwrap_or(&0),
        board.people.len()
    );
    if std::fs::read(&output).ok().as_deref() == Some(bytes.as_slice()) {
        eprintln!("{} is up to date: {summary}", output.display());
    } else {
        write_atomic(&output, &bytes)?;
        eprintln!("wrote {}: {summary}", output.display());
    }
    // A board inside the work tree churns on every run: say so.
    if let (Some(repo), Ok(out)) = (repo, std::path::absolute(&output)) {
        let in_git = repo.join(".git");
        if out.starts_with(&repo) && !out.starts_with(&in_git) {
            eprintln!(
                "note: the board changes whenever a task does; don't commit it (add it to .gitignore)"
            );
        }
    }
    hints.emit(&[if html {
        format!("open {} in a browser", output.display())
    } else {
        format!("open {} in the CLAN viewer", output.display())
    }]);
    Ok(())
}

/// The folder holding `.git` at or above `dir`.
fn repo_root(dir: &Path) -> Option<PathBuf> {
    let mut d = dir.canonicalize().ok()?;
    loop {
        if d.join(".git").exists() {
            return Some(d);
        }
        d = d.parent()?.to_path_buf();
    }
}

/// A repository's git folder: `.git`, or where a worktree's `.git` file
/// points.
fn git_dir(repo: &Path) -> Option<PathBuf> {
    let dot = repo.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let target = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
    Some(if target.is_absolute() {
        target
    } else {
        repo.join(target)
    })
}

fn cmd_validate(file: PathBuf, strict: bool, hints: &Hints) -> Result<()> {
    let clan =
        ClanFile::open(&file).with_context(|| format!("could not open {}", file.display()))?;
    let report = validate(&clan);
    println!("{}", report.display());
    if !report.is_valid() {
        std::process::exit(1);
    }
    if strict && !report.is_content_valid() {
        std::process::exit(2);
    }
    hints.emit(&file_state_hints(&clan, &file, None));
    Ok(())
}

fn cmd_read(section: ReadSection) -> Result<()> {
    match section {
        ReadSection::Agent {
            file,
            no_patches,
            skip_guide,
        } => {
            let clan = open(&file)?;
            let ctx = assemble(
                &clan,
                &InjectOptions {
                    include_patches: !no_patches,
                    skip_guide,
                },
            )
            .context("failed to assemble agent context")?;
            print!("{}", ctx.text);
        }
        ReadSection::Human { file } => {
            let clan = open(&file)?;
            print!("{}", clan.read_entry_string("human/index.html")?);
        }
        ReadSection::Data { file } => {
            let clan = open(&file)?;
            print!("{}", clan.read_entry_string("shared/data.yaml")?);
        }
        ReadSection::Chain { file } => {
            let clan = open(&file)?;
            print!("{}", clan.read_entry_string("agent/decision-chain.yaml")?);
        }
        ReadSection::Report { file } => {
            let clan = open(&file)?;
            if !clan.has_entry(MERGE_REPORT_PATH) {
                anyhow::bail!(
                    "no merge report: {} was not produced by `clan merge` (or its report was pruned)",
                    file.display()
                );
            }
            let yaml = clan.read_entry(MERGE_REPORT_PATH)?;
            print!("{}", clan_sdk::yaml_to_toon(&yaml)?);
        }
    }
    Ok(())
}

fn cmd_info(file: PathBuf) -> Result<()> {
    let clan = open(&file)?;
    let m = clan.manifest();
    println!("title:    {}", m.title);
    println!("id:       {}", m.id);
    println!("version:  {}.{}", m.clan_version, m.clan_version_minor);
    println!("created:  {}", m.created_at);
    println!("updated:  {}", m.updated_at);
    if let Some(doc_type) = &m.document_type {
        println!("type:     {doc_type}");
    }
    if let Some(lin) = &m.lineage {
        println!("parent:   {}", lin.parent_id);
        println!("delta:    {}", lin.delta);
    } else {
        println!("parent:   (root — no lineage)");
    }
    println!("sha256:   {}", clan.sha256());
    println!("files:    {}", m.files.len());
    Ok(())
}

fn cmd_pack(
    parent_path: PathBuf,
    output_json: String,
    output: PathBuf,
    schema_path: Option<PathBuf>,
    delta: Option<String>,
    model: Option<String>,
    hints: &Hints,
) -> Result<()> {
    let parent = open(&parent_path)?;

    let json = read_source(&output_json)?;

    let mut agent_output = AgentOutput::from_json(&json).context("failed to parse agent output")?;
    if let Some(d) = agent_output.decision.as_mut() {
        if d.model.is_none() {
            d.model = model_name(model);
        }
    }
    let schema_override = if let Some(sp) = schema_path {
        Some(
            std::fs::read_to_string(&sp)
                .with_context(|| format!("could not read schema {}", sp.display()))?,
        )
    } else {
        None
    };

    let opts = PackOptions {
        delta,
        output_path: Some(parent_path.display().to_string()),
        schema_override,
        ..Default::default()
    };
    let bytes = pack(&parent, agent_output, opts, None).context("pack failed")?;
    std::fs::write(&output, &bytes)
        .with_context(|| format!("could not write {}", output.display()))?;
    eprintln!("packed {} ({} bytes)", output.display(), bytes.len());
    hints.emit(&file_state_hints(
        &ClanFile::from_bytes(bytes)?,
        &output,
        None,
    ));
    Ok(())
}

fn cmd_export_static(file: PathBuf, output: Option<PathBuf>) -> Result<()> {
    let clan = open(&file)?;
    let json = export_static(&clan).context("export failed")?;
    let pretty = serde_json::to_string_pretty(&json)?;
    match output {
        Some(path) => {
            std::fs::write(&path, &pretty)
                .with_context(|| format!("could not write {}", path.display()))?;
            eprintln!("wrote {}", path.display());
        }
        None => println!("{pretty}"),
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_pack_html(
    parent_path: PathBuf,
    html_file: String,
    output: PathBuf,
    assets_dir: Option<PathBuf>,
    schema_path: Option<PathBuf>,
    delta: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    action: Option<String>,
    rationale: Option<String>,
    pinned: bool,
    force: bool,
    hints: &Hints,
) -> Result<()> {
    let parent = open(&parent_path)?;
    let raw_html = read_source(&html_file)?;

    // F18: guard against pack-html being used as a data-only write path.
    let structured_hint = check_pack_html_write_path(&raw_html, &parent, force)?;

    // F17: inline attribution — both flags required together, or neither.
    let decision = match (agent, action) {
        (Some(agent_name), Some(act)) => Some(DecisionEntry {
            agent_name,
            model: model_name(model),
            action: act,
            rationale: rationale.unwrap_or_default(),
            pinned,
            fields_changed: Some(vec!["human/index.html".to_string()]),
        }),
        (Some(_), None) | (None, Some(_)) => {
            anyhow::bail!("--agent and --action must be provided together");
        }
        (None, None) => None,
    };

    let mut assets_map = std::collections::HashMap::new();
    if let Some(dir) = assets_dir {
        if dir.is_dir() {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        let bytes = std::fs::read(&path)?;
                        assets_map.insert(name.to_string(), bytes);
                    }
                }
            }
        }
    }

    let schema_override = if let Some(sp) = schema_path {
        Some(
            std::fs::read_to_string(&sp)
                .with_context(|| format!("could not read schema {}", sp.display()))?,
        )
    } else {
        None
    };

    let bytes = clan_sdk::pack::pack_html_with(
        &parent,
        &raw_html,
        Some(assets_map),
        schema_override,
        delta,
        decision,
        None,
    )
    .context("pack-html failed")?;
    std::fs::write(&output, &bytes)
        .with_context(|| format!("could not write {}", output.display()))?;
    eprintln!("packed {} ({} bytes)", output.display(), bytes.len());

    let mut hint_lines: Vec<String> = Vec::new();
    if let Some(h) = structured_hint {
        hint_lines.push(h);
    }
    hint_lines.extend(file_state_hints(
        &ClanFile::from_bytes(bytes)?,
        &output,
        None,
    ));
    hints.emit(&hint_lines);
    Ok(())
}

/// F18 write-path guard. Returns:
/// - `Ok(None)`        — no structured data, proceed silently
/// - `Ok(Some(hint))`  — view changing + structured data; proceed with a hint
/// - `Err`             — structured data but view unchanged and --force not given; block
fn check_pack_html_write_path(
    raw_html: &str,
    parent: &ClanFile,
    force: bool,
) -> Result<Option<String>> {
    let (has_structured, html_body) = clan_sdk::pack::inspect_html_frontmatter(raw_html);
    if !has_structured {
        return Ok(None);
    }
    let existing_view = parent
        .read_entry_string("human/index.html")
        .unwrap_or_default();
    if html_body.trim() == existing_view.trim() {
        if !force {
            anyhow::bail!(
                "pack-html carries `structured:` data but the HTML view is unchanged — \
                 use `patch-data` for data-only writes (faster, safe on branches)\n\
                 pass --force to use pack-html anyway"
            );
        }
        eprintln!("note: pack-html used for data-only write; prefer `patch-data` next time");
        Ok(None)
    } else {
        Ok(Some(
            "structured: data in pack-html; for data-only fields `patch-data` is faster and branch-safe".to_string(),
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_patch_html(
    file: PathBuf,
    html_file: String,
    delta: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    action: Option<String>,
    rationale: Option<String>,
    pinned: bool,
    no_decision: bool,
    selector: Option<String>,
    patch_action: Option<String>,
) -> Result<()> {
    let clan = open(&file)?;
    let raw_html = read_source(&html_file)?;

    // Validate --patch-action up front so the error names the legal verbs
    // rather than silently falling through to `append` in the SDK.
    if let Some(pa) = patch_action.as_deref() {
        const ACTIONS: [&str; 5] = ["append", "prepend", "replace", "before", "after"];
        if !ACTIONS.contains(&pa) {
            anyhow::bail!(
                "unknown --patch-action {pa:?}; expected one of: {}",
                ACTIONS.join(", ")
            );
        }
    }

    // F15: a view change must be attributed unless the frontmatter already
    // carries a decision or `--no-decision` is set. fields_changed is left to
    // pack() to derive from any structured delta in the frontmatter.
    let decision_override = match (agent, action) {
        (Some(agent_name), Some(action)) => Some(DecisionEntry {
            agent_name,
            model: model_name(model),
            action,
            rationale: rationale.unwrap_or_default(),
            pinned,
            fields_changed: None,
        }),
        _ if no_decision || clan_sdk::pack::frontmatter_has_decision(&raw_html) => None,
        _ => anyhow::bail!(
            "this view change needs attribution: pass --agent <name> --action \"<what changed>\", \
             include a `decision:` block in the HTML frontmatter, or --no-decision to skip"
        ),
    };

    let targeting = clan_sdk::PatchTargeting {
        selector,
        action: patch_action,
        force_patch_mode: true,
    };
    let bytes = clan_sdk::pack::pack_html_targeted(
        &clan,
        &raw_html,
        None,
        None,
        delta,
        decision_override,
        targeting,
        None,
    )?;
    std::fs::write(&file, &bytes)?;
    eprintln!("Patched {} in-place", file.display());
    Ok(())
}

fn cmd_edit(file: PathBuf) -> Result<()> {
    let clan = open(&file)?;
    let temp_dir = tempfile::tempdir()?;
    let html_path = temp_dir.path().join("index.html");

    let existing_html = clan
        .read_entry_string("human/index.html")
        .unwrap_or_default();
    let existing_data = clan
        .read_entry_string("shared/data.yaml")
        .unwrap_or_default();

    let mut content = String::new();
    if !existing_data.is_empty() {
        content.push_str("---\nstructured:\n");
        for line in existing_data.lines() {
            content.push_str(&format!("  {}\n", line));
        }
        content.push_str("---\n");
    }
    content.push_str(&existing_html);
    std::fs::write(&html_path, &content)?;

    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nano".to_string());
    let status = std::process::Command::new(editor)
        .arg(&html_path)
        .status()?;

    if !status.success() {
        anyhow::bail!("Editor exited with non-zero status");
    }

    let new_content = std::fs::read_to_string(&html_path)?;
    if new_content == content {
        eprintln!("No changes made.");
        return Ok(());
    }

    let bytes = pack_html(
        &clan,
        &new_content,
        None,
        None,
        Some("interactive human edit".into()),
        None,
    )?;
    std::fs::write(&file, &bytes)?;
    eprintln!("Updated {}", file.display());
    Ok(())
}

fn open(path: &PathBuf) -> Result<ClanFile> {
    ClanFile::open(path).with_context(|| format!("could not open {}", path.display()))
}

/// Read a file argument, or stdin when it is `-`, stripping a leading UTF-8
/// BOM. PowerShell 5.1's `Out-File` writes a BOM by default, which otherwise
/// makes `serde_json` reject the very first byte with an opaque "expected
/// value at line 1 column 1" (F3).
fn read_source(arg: &str) -> Result<String> {
    let raw = if arg == "-" {
        use std::io::Read;
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        std::fs::read_to_string(arg).with_context(|| format!("could not read {arg}"))?
    };
    Ok(raw
        .strip_prefix('\u{feff}')
        .map(str::to_string)
        .unwrap_or(raw))
}

/// Read a JSON patch from an inline literal, a file path, or stdin (`-`).
/// Inline detection (F13): an argument whose first non-space byte is `{` or `[`
/// is treated as the JSON itself, not a path — removing the most common
/// first-try agent failure (passing JSON where a path was expected).
fn read_json_arg(arg: &str) -> Result<String> {
    let trimmed = arg.trim_start_matches('\u{feff}');
    let head = trimmed.trim_start();
    if head.starts_with('{') || head.starts_with('[') {
        return Ok(trimmed.to_string());
    }
    read_source(arg)
}

/// Build a JSON object from `--set key=value` pairs (F13). Each value parses as
/// JSON when it can (numbers, bools, null, quoted strings, arrays/objects),
/// otherwise it is taken as a bare string.
fn patch_from_set(pairs: &[String]) -> Result<serde_json::Value> {
    let mut map = serde_json::Map::new();
    for p in pairs {
        let (k, v) = p
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("--set expects key=value, got {p:?}"))?;
        let val =
            serde_json::from_str(v).unwrap_or_else(|_| serde_json::Value::String(v.to_string()));
        map.insert(k.to_string(), val);
    }
    Ok(serde_json::Value::Object(map))
}

/// Resolve a JSON patch from an optional positional arg (file/stdin/inline) and
/// any `--set` pairs, merging the latter on top. Errors if neither is given.
fn resolve_json_patch(json_file: &Option<String>, set: &[String]) -> Result<serde_json::Value> {
    let mut patch = match json_file {
        Some(arg) => {
            serde_json::from_str(&read_json_arg(arg)?).context("invalid JSON patch provided")?
        }
        None => serde_json::Value::Object(Default::default()),
    };
    if !set.is_empty() {
        let overlay = patch_from_set(set)?;
        match (patch.as_object_mut(), overlay.as_object()) {
            (Some(base), Some(extra)) => {
                for (k, v) in extra {
                    base.insert(k.clone(), v.clone());
                }
            }
            _ => patch = overlay,
        }
    }
    if json_file.is_none() && set.is_empty() {
        anyhow::bail!(
            "no patch given — pass a JSON file, `-` for stdin, an inline JSON string ({{…}}), or --set key=value"
        );
    }
    Ok(patch)
}

/// `--model` (or $CLAN_MODEL, filled in by clap): blank means not given.
fn model_name(model: Option<String>) -> Option<String> {
    model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
}

/// Build the optional decision for a mutating patch, enforcing the F15
/// attribution requirement unless `--no-decision` is set. `fields_changed` is
/// the exact set of merge-patch keys.
fn decision_for_patch(
    agent: Option<String>,
    model: Option<String>,
    action: Option<String>,
    rationale: Option<String>,
    pinned: bool,
    no_decision: bool,
    patch: &serde_json::Value,
) -> Result<Option<DecisionEntry>> {
    if no_decision {
        return Ok(None);
    }
    match (agent, action) {
        (Some(agent_name), Some(action)) => Ok(Some(DecisionEntry {
            agent_name,
            model: model_name(model),
            action,
            rationale: rationale.unwrap_or_default(),
            pinned,
            fields_changed: Some(
                patch
                    .as_object()
                    .map(|o| o.keys().cloned().collect())
                    .unwrap_or_default(),
            ),
        })),
        _ => anyhow::bail!(
            "this change needs attribution: pass --agent <name> --action \"<what changed>\" \
             (optional --rationale, --pinned), or --no-decision to skip recording it"
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_patch_data(
    file: PathBuf,
    json_file: Option<String>,
    namespace: bool,
    set: Vec<String>,
    append: Vec<String>,
    agent: Option<String>,
    model: Option<String>,
    action: Option<String>,
    rationale: Option<String>,
    pinned: bool,
    no_decision: bool,
    hints: &Hints,
) -> Result<()> {
    let clan = open(&file)?;
    let patch = resolve_json_patch(&json_file, &set)?;

    // Track which contested keys this write settles, for the adjudication hint.
    let contested_before: Vec<String> = clan
        .read_entry(MERGE_REPORT_PATH)
        .ok()
        .and_then(|b| clan_sdk::MergeReport::from_yaml(&b).ok())
        .map(|r| r.conflicts.iter().map(|c| c.key.clone()).collect())
        .unwrap_or_default();

    let mut decision_recorded = false;
    let bytes = if namespace {
        // Branch writes are provenance-tracked by the merge fold, not a shared
        // decision; attribution flags don't apply here.
        patch_data_namespaced(&clan, &patch)?
    } else {
        // A forked file rejects shared writes outright (teaching error). Don't
        // demand attribution for a write that can't land — let the SDK guard
        // speak first.
        let decision = if clan.manifest().fork.is_some() {
            None
        } else {
            decision_for_patch(agent, model, action, rationale, pinned, no_decision, &patch)?
        };
        decision_recorded = decision.is_some();
        let opts = clan_sdk::pack::PatchDataOptions {
            append_keys: append,
            decision,
        };
        clan_sdk::pack::patch_data_with(&clan, &patch, opts, None)?
    };
    std::fs::write(&file, &bytes)?;
    eprintln!("Patched data in-place: {}", file.display());

    let next = ClanFile::from_bytes(bytes)?;
    let mut lines: Vec<String> = Vec::new();
    if !namespace {
        let settled: Vec<&String> = contested_before
            .iter()
            .filter(|k| patch.get(k.as_str()).is_some())
            .collect();
        if !settled.is_empty() {
            let keys = settled
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            // With attribution given (F15), the adjudication is already in the
            // chain — confirm it. Without it (`--no-decision`), point to the
            // separate patch-decision step.
            if decision_recorded {
                lines.push(format!(
                    "{} contested key(s) settled and recorded under your attribution ({keys})",
                    settled.len()
                ));
            } else {
                lines.push(format!(
                    "{} contested key(s) settled — record the adjudication: clan patch-decision {} --agent <you> --action \"adjudicated {keys}\" --rationale \"...\"",
                    settled.len(),
                    file.display(),
                ));
            }
        }
    }
    // F2b: pass changed top-level keys so the stale hint can check {{binding}} coverage.
    let changed_keys: Vec<String> = patch
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    lines.extend(file_state_hints(&next, &file, Some(&changed_keys)));
    hints.emit(&lines);
    Ok(())
}

fn cmd_patch_schema(file: PathBuf, schema_file: String) -> Result<()> {
    let clan = open(&file)?;
    let raw_schema = read_source(&schema_file)?;

    let bytes = clan_sdk::pack::patch_schema(&clan, &raw_schema, None)?;
    std::fs::write(&file, &bytes)?;
    eprintln!("Patched schema in-place: {}", file.display());
    Ok(())
}

fn cmd_patch_decision(
    file: PathBuf,
    agent: String,
    model: Option<String>,
    action: String,
    rationale: String,
    pinned: bool,
    hints: &Hints,
) -> Result<()> {
    let clan = open(&file)?;
    let forked_ns = clan.manifest().fork_namespace().map(str::to_string);

    let entry = DecisionEntry {
        agent_name: agent,
        model: model_name(model),
        action,
        rationale,
        pinned,
        fields_changed: None,
    };

    let bytes = patch_decision(&clan, entry, None)?;
    std::fs::write(&file, &bytes)?;
    eprintln!("Appended decision in-place: {}", file.display());
    if let Some(ns) = forked_ns {
        hints.emit(&[format!(
            "decision recorded in your branch namespace ({ns}decisions.yaml); it folds into the shared chain at clan merge"
        )]);
    }
    Ok(())
}

fn cmd_patch_state(file: PathBuf, json_file: Option<String>, set: Vec<String>) -> Result<()> {
    let clan = open(&file)?;
    let patch = resolve_json_patch(&json_file, &set)?;

    let bytes = patch_state(&clan, &patch)?;
    std::fs::write(&file, &bytes)?;
    eprintln!("Patched state in-place: {}", file.display());
    Ok(())
}

fn cmd_patch_context(file: PathBuf, markdown_file: String, append: bool) -> Result<()> {
    let clan = open(&file)?;
    let text = read_source(&markdown_file)?;

    let bytes = patch_context(&clan, &text, append)?;
    std::fs::write(&file, &bytes)?;
    eprintln!("Patched context in-place: {}", file.display());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_patch_asset(
    file: PathBuf,
    internal_path: String,
    local_file: PathBuf,
    agent: Option<String>,
    model: Option<String>,
    action: Option<String>,
    rationale: Option<String>,
    pinned: bool,
    no_decision: bool,
) -> Result<()> {
    let clan = open(&file)?;
    let bytes = std::fs::read(&local_file)
        .with_context(|| format!("could not read {}", local_file.display()))?;

    // F15: an asset change is a document mutation — attribute it (no data
    // fields change, so fields_changed is empty). --no-decision opts out.
    let decision = decision_for_patch(
        agent,
        model,
        action,
        rationale,
        pinned,
        no_decision,
        &serde_json::Value::Object(Default::default()),
    )?;
    let out_bytes = clan_sdk::pack::patch_asset_with(&clan, &internal_path, bytes, decision)?;
    std::fs::write(&file, &out_bytes)?;
    eprintln!("Patched asset in-place: {}", file.display());
    Ok(())
}

fn cmd_patch_requirements(file: PathBuf, requirements_file: String) -> Result<()> {
    let clan = open(&file)?;
    let yaml = read_source(&requirements_file)?;
    let bytes = patch_requirements(&clan, &yaml)?;
    std::fs::write(&file, &bytes)?;
    eprintln!("Wrote requirements in-place: {}", file.display());
    Ok(())
}
