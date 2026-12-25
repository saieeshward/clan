// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end CLI tests, run against the built `clan` binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn clan(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_clan"))
        .args(args)
        // Keep unrelated tests hermetic: never write the first-run marker
        // into the developer's real config dir (see banner tests below).
        .env("CLAN_NO_BANNER", "1")
        // A developer's own default model must not leak into decisions.
        .env_remove("CLAN_MODEL")
        .output()
        .expect("failed to run clan binary")
}

/// Run the binary with banner control left to the caller.
fn clan_banner(args: &[&str], config_dir: &Path, no_banner: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clan"));
    cmd.args(args)
        .env_remove("CLAN_NO_BANNER")
        .env("CLAN_CONFIG_DIR", config_dir);
    if no_banner {
        cmd.env("CLAN_NO_BANNER", "1");
    }
    cmd.output().expect("failed to run clan binary")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn create_parent(dir: &Path) -> PathBuf {
    let parent = dir.join("parent.clan");
    let out = clan(&[
        "create",
        "--title",
        "CLI Test",
        "--brief",
        "test brief",
        "--output",
        parent.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "create failed: {}", stderr(&out));
    parent
}

// --- #22: clan create accepts --output like the other write commands ---

#[test]
fn create_with_output_flag() {
    let dir = tempfile::tempdir().unwrap();
    let path = create_parent(dir.path());
    assert!(path.exists());

    let info = clan(&["info", path.to_str().unwrap()]);
    assert!(info.status.success());
    assert!(String::from_utf8_lossy(&info.stdout).contains("CLI Test"));
}

#[test]
fn create_with_positional_output_still_works_but_warns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.clan");
    let out = clan(&[
        "create",
        "--title",
        "Legacy",
        "--brief",
        "b",
        path.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "positional form must keep working: {}",
        stderr(&out)
    );
    assert!(path.exists());
    assert!(
        stderr(&out).contains("deprecated"),
        "positional form should warn: {}",
        stderr(&out)
    );
}

#[test]
fn create_without_output_fails() {
    let out = clan(&["create", "--title", "T", "--brief", "b"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--output"), "{}", stderr(&out));
}

#[test]
fn create_rejects_both_output_forms() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.clan");
    let b = dir.path().join("b.clan");
    let out = clan(&[
        "create",
        "--title",
        "T",
        "--brief",
        "b",
        "--output",
        a.to_str().unwrap(),
        b.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "conflicting output paths must be rejected"
    );
}

#[test]
fn pack_html_uses_output_flag() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let html = dir.path().join("doc.html");
    std::fs::write(
        &html,
        "<!DOCTYPE html><html><body><p>packed</p></body></html>",
    )
    .unwrap();
    let next = dir.path().join("next.clan");

    let out = clan(&[
        "pack-html",
        parent.to_str().unwrap(),
        html.to_str().unwrap(),
        "--output",
        next.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "pack-html failed: {}", stderr(&out));
    assert!(next.exists());
}

#[test]
fn patch_asset_requires_attribution_and_records_it() {
    // F15: an asset write is a document mutation — attribute it (--no-decision opts out).
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let asset = dir.path().join("logo.svg");
    std::fs::write(&asset, "<svg/>").unwrap();
    let before = std::fs::read(&parent).unwrap();

    // No attribution → teaching error, file untouched.
    let out = clan(&[
        "patch-asset",
        parent.to_str().unwrap(),
        "logo.svg",
        asset.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "asset write without attribution must fail"
    );
    assert!(
        stderr(&out).contains("--agent") && stderr(&out).contains("--no-decision"),
        "{}",
        stderr(&out)
    );
    assert_eq!(
        before,
        std::fs::read(&parent).unwrap(),
        "rejected write must not touch the file"
    );

    // With attribution → succeeds and records the decision in the chain.
    let out = clan(&[
        "patch-asset",
        parent.to_str().unwrap(),
        "logo.svg",
        asset.to_str().unwrap(),
        "--agent",
        "designer",
        "--action",
        "added logo",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let chain = stdout(&clan(&["read", "chain", parent.to_str().unwrap()]));
    assert!(
        chain.contains("designer") && chain.contains("added logo"),
        "{chain}"
    );

    // --no-decision succeeds without recording.
    let asset2 = dir.path().join("icon.svg");
    std::fs::write(&asset2, "<svg/>").unwrap();
    let out = clan(&[
        "patch-asset",
        parent.to_str().unwrap(),
        "icon.svg",
        asset2.to_str().unwrap(),
        "--no-decision",
    ]);
    assert!(
        out.status.success(),
        "--no-decision must work: {}",
        stderr(&out)
    );
}

// --- #21: patch-html must fail loudly when the selector matches nothing ---

#[test]
fn patch_html_nonmatching_selector_exits_nonzero() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let before = std::fs::read(&parent).unwrap();

    let patch = dir.path().join("patch.html");
    std::fs::write(
        &patch,
        "---\nmode: patch-html\npatch_selector: \"#does-not-exist\"\npatch_action: \"append\"\n---\n<div>new</div>",
    )
    .unwrap();

    let out = clan(&[
        "patch-html",
        parent.to_str().unwrap(),
        patch.to_str().unwrap(),
        "--no-decision",
    ]);
    assert!(
        !out.status.success(),
        "zero-match selector must exit non-zero (stderr: {})",
        stderr(&out)
    );
    assert!(
        stderr(&out).contains("matched no elements"),
        "stderr should explain the failure: {}",
        stderr(&out)
    );
    assert_eq!(
        before,
        std::fs::read(&parent).unwrap(),
        "file must be untouched after a failed patch"
    );
}

// --- #31: ASCII art on first installation ---

const BANNER_TAGLINE: &str = "Context and Live Agent Notation";

#[test]
fn banner_shows_on_first_run_only() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg");

    let first = clan_banner(&["agent-help"], &cfg, false);
    assert!(first.status.success());
    assert!(
        stderr(&first).contains(BANNER_TAGLINE),
        "first run must greet on stderr: {}",
        stderr(&first)
    );
    assert!(
        stderr(&first).contains("_____"),
        "banner should contain the ASCII art: {}",
        stderr(&first)
    );

    // Marker recorded, carrying the version.
    let marker = cfg.join("welcomed");
    assert!(marker.exists());
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        env!("CARGO_PKG_VERSION")
    );

    let second = clan_banner(&["agent-help"], &cfg, false);
    assert!(second.status.success());
    assert!(
        !stderr(&second).contains(BANNER_TAGLINE),
        "second run must be silent: {}",
        stderr(&second)
    );
}

#[test]
fn banner_never_pollutes_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg");

    let first = clan_banner(&["agent-help"], &cfg, false);
    let second = clan_banner(&["agent-help"], &cfg, false);
    assert_eq!(
        first.stdout, second.stdout,
        "stdout must be byte-identical whether or not the banner fires"
    );
    assert!(!String::from_utf8_lossy(&first.stdout).contains(BANNER_TAGLINE));
}

#[test]
fn no_banner_env_suppresses_without_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg");

    let out = clan_banner(&["agent-help"], &cfg, true);
    assert!(out.status.success());
    assert!(!stderr(&out).contains(BANNER_TAGLINE));
    assert!(
        !cfg.join("welcomed").exists(),
        "CLAN_NO_BANNER must not write the marker"
    );

    // Opt back in afterwards: greeting still happens once.
    let later = clan_banner(&["agent-help"], &cfg, false);
    assert!(stderr(&later).contains(BANNER_TAGLINE));
}

#[test]
fn unwritable_config_dir_degrades_silently() {
    let dir = tempfile::tempdir().unwrap();
    // Point the config dir inside an existing FILE so create_dir_all fails.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"file").unwrap();
    let cfg = blocker.join("cfg");

    let out = clan_banner(&["agent-help"], &cfg, false);
    assert!(
        out.status.success(),
        "command must still work: {}",
        stderr(&out)
    );
    assert!(
        !stderr(&out).contains(BANNER_TAGLINE),
        "banner must not fire when the marker cannot be recorded (else it \
         would greet on every run): {}",
        stderr(&out)
    );
}

#[test]
fn banner_does_not_break_piped_workflows() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg");
    let parent = dir.path().join("p.clan");

    // First-ever invocation is a real command; banner goes to stderr, the
    // command's own output and exit code are unaffected.
    let create = clan_banner(
        &[
            "create",
            "--title",
            "Banner",
            "--brief",
            "b",
            "--output",
            parent.to_str().unwrap(),
        ],
        &cfg,
        false,
    );
    assert!(create.status.success(), "{}", stderr(&create));
    assert!(stderr(&create).contains(BANNER_TAGLINE));
    assert!(parent.exists());

    let read = clan_banner(&["read", "data", parent.to_str().unwrap()], &cfg, false);
    assert!(read.status.success());
    let data = String::from_utf8_lossy(&read.stdout);
    assert!(data.contains("$schema"), "stdout must be pure data: {data}");
    assert!(!data.contains(BANNER_TAGLINE));
}

// --- #24: clan read agent --skip-guide ---

#[test]
fn read_agent_skip_guide_omits_guide_body() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());

    let full = clan(&["read", "agent", parent.to_str().unwrap()]);
    assert!(full.status.success(), "{}", stderr(&full));
    let skipped = clan(&["read", "agent", parent.to_str().unwrap(), "--skip-guide"]);
    assert!(skipped.status.success(), "{}", stderr(&skipped));

    let full_text = String::from_utf8_lossy(&full.stdout).into_owned();
    let skipped_text = String::from_utf8_lossy(&skipped.stdout).into_owned();

    assert!(
        skipped_text.contains("guide body skipped"),
        "{skipped_text}"
    );
    assert!(
        skipped_text.contains("sha256:"),
        "skip note must carry the guide digest"
    );
    assert!(
        skipped_text.len() < full_text.len() / 2,
        "skipping the guide should cut the context substantially \
         (full: {}, skipped: {})",
        full_text.len(),
        skipped_text.len()
    );
    // The rest of the context is unchanged.
    let tail = |s: &str| s.split("# Your Task").nth(1).map(str::to_owned);
    assert_eq!(tail(&skipped_text), tail(&full_text));
}

// --- v1.1: fork / merge / render / teachable hints (spec §23, §24, §27) ---

fn clan_env(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clan"));
    cmd.args(args)
        .env("CLAN_NO_BANNER", "1")
        .env_remove("CLAN_MODEL");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to run clan binary")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// create --no-render → fork → namespace writes → merge. Returns the merged
/// path; `status` is contested (last-write), `findings` folds via append.
fn forked_merged(dir: &Path) -> PathBuf {
    let root = dir.join("root.clan");
    let out = clan(&[
        "create",
        "--title",
        "Fork",
        "--brief",
        "b",
        "--no-render",
        "--output",
        root.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));

    let branches = dir.join("branches");
    let out = clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "researcher,analyst",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "fork failed: {}", stderr(&out));

    let writes = [
        (
            "researcher",
            r#"{"findings": ["r1"], "status": "approved"}"#,
        ),
        (
            "analyst",
            r#"{"findings": ["a1"], "status": "needs-review"}"#,
        ),
    ];
    for (agent, json) in writes {
        let patch = dir.join(format!("{agent}.json"));
        std::fs::write(&patch, json).unwrap();
        let branch = branches.join(format!("{agent}.clan"));
        let out = clan(&[
            "patch-data",
            branch.to_str().unwrap(),
            patch.to_str().unwrap(),
            "--namespace",
        ]);
        assert!(
            out.status.success(),
            "namespace write failed: {}",
            stderr(&out)
        );
    }

    let merged = dir.join("merged.clan");
    let out = clan(&[
        "merge",
        branches.join("researcher.clan").to_str().unwrap(),
        branches.join("analyst.clan").to_str().unwrap(),
        "--output",
        merged.to_str().unwrap(),
        "--policy",
        "findings=append",
    ]);
    assert!(out.status.success(), "merge failed: {}", stderr(&out));
    merged
}

#[test]
fn fork_merge_folds_namespaces_and_reports_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let merged = forked_merged(dir.path());

    // append policy kept both findings; last-write picked analyst's status.
    let data = stdout(&clan(&["read", "data", merged.to_str().unwrap()]));
    assert!(data.contains("r1") && data.contains("a1"), "{data}");
    assert!(data.contains("needs-review"), "{data}");

    // The contested key is in the report with full provenance.
    let report = stdout(&clan(&["read", "report", merged.to_str().unwrap()]));
    assert!(report.contains("status"), "{report}");
    assert!(
        report.contains("researcher"),
        "loser provenance missing: {report}"
    );
    assert!(report.contains("unresolved: 1"), "{report}");

    // Merged file validates and is a real multi-parent merge.
    let out = clan(&["validate", merged.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn forked_write_guard_is_a_teaching_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "T",
        "--brief",
        "b",
        "--output",
        root.to_str().unwrap(),
    ]);
    let branches = dir.path().join("branches");
    clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "a,b",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);

    let patch = dir.path().join("p.json");
    std::fs::write(&patch, r#"{"x": 1}"#).unwrap();
    let branch = branches.join("a.clan");
    let before = std::fs::read(&branch).unwrap();

    // Without --namespace: rejected, and the error names the fix.
    let out = clan(&[
        "patch-data",
        branch.to_str().unwrap(),
        patch.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "shared write on a forked file must fail"
    );
    let err = stderr(&out);
    assert!(
        err.contains("--namespace"),
        "error must teach the alternative: {err}"
    );
    assert!(
        err.contains("clan merge"),
        "error must teach the join step: {err}"
    );
    assert_eq!(
        before,
        std::fs::read(&branch).unwrap(),
        "file must be untouched"
    );
}

#[test]
fn adjudication_settles_contested_keys() {
    let dir = tempfile::tempdir().unwrap();
    let merged = forked_merged(dir.path());

    let adj = dir.path().join("adj.json");
    std::fs::write(&adj, r#"{"status": "approved"}"#).unwrap();
    // F15: settle WITH attribution — the adjudication is recorded in one step.
    let out = clan(&[
        "patch-data",
        merged.to_str().unwrap(),
        adj.to_str().unwrap(),
        "--agent",
        "synthesizer",
        "--action",
        "adjudicated status",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("recorded under your attribution"),
        "an attributed settle is self-recording: {}",
        stderr(&out)
    );

    let report = stdout(&clan(&["read", "report", merged.to_str().unwrap()]));
    assert!(report.contains("unresolved: 0"), "{report}");
    let data = stdout(&clan(&["read", "data", merged.to_str().unwrap()]));
    assert!(data.contains("approved"), "{data}");
    // The adjudication landed in the chain with exact fields_changed.
    let chain = stdout(&clan(&["read", "chain", merged.to_str().unwrap()]));
    assert!(
        chain.contains("synthesizer") && chain.contains("adjudicated status"),
        "{chain}"
    );
}

#[test]
fn no_render_then_render_materialises_view() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("agentic.clan");
    let out = clan(&[
        "create",
        "--title",
        "A2A",
        "--brief",
        "b",
        "--no-render",
        "--output",
        root.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));

    // No view yet; the file still validates (view is optional, spec §23).
    let human = clan(&["read", "human", root.to_str().unwrap()]);
    assert!(!human.status.success(), "agent-only file has no human view");
    assert!(clan(&["validate", root.to_str().unwrap()]).status.success());

    let out = clan(&["render", root.to_str().unwrap()]);
    assert!(out.status.success(), "render failed: {}", stderr(&out));
    let html = stdout(&clan(&["read", "human", root.to_str().unwrap()]));
    assert!(html.contains("A2A"), "{html}");
    assert!(clan(&["validate", root.to_str().unwrap()]).status.success());
}

#[test]
fn read_agent_on_forked_file_injects_branch_mode_block() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "T",
        "--brief",
        "b",
        "--output",
        root.to_str().unwrap(),
    ]);
    let branches = dir.path().join("branches");
    clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "alpha,beta",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);

    let ctx = stdout(&clan(&[
        "read",
        "agent",
        branches.join("alpha.clan").to_str().unwrap(),
    ]));
    assert!(ctx.contains("# Branch Mode"), "{ctx}");
    assert!(ctx.contains("agents/alpha/"), "{ctx}");

    // Sequential (unforked) files get exactly the v1.0 injection: no block.
    let plain = stdout(&clan(&["read", "agent", root.to_str().unwrap()]));
    assert!(!plain.contains("# Branch Mode"), "{plain}");
    assert!(!plain.contains("# Contested Keys"), "{plain}");
}

#[test]
fn read_agent_on_conflicted_merge_injects_contested_keys() {
    let dir = tempfile::tempdir().unwrap();
    let merged = forked_merged(dir.path());

    let ctx = stdout(&clan(&["read", "agent", merged.to_str().unwrap()]));
    assert!(ctx.contains("# Contested Keys"), "{ctx}");
    assert!(ctx.contains("status"), "{ctx}");

    // After adjudication the block disappears — injection is state-gated.
    let adj = dir.path().join("adj.json");
    std::fs::write(&adj, r#"{"status": "approved"}"#).unwrap();
    clan(&[
        "patch-data",
        merged.to_str().unwrap(),
        adj.to_str().unwrap(),
        "--agent",
        "synthesizer",
        "--action",
        "adjudicated status",
    ]);
    let ctx = stdout(&clan(&["read", "agent", merged.to_str().unwrap()]));
    assert!(!ctx.contains("# Contested Keys"), "{ctx}");
}

#[test]
fn hints_are_emitted_and_suppressible() {
    let dir = tempfile::tempdir().unwrap();
    let mk = |name: &str, extra_args: &[&str], envs: &[(&str, &str)]| {
        let path = dir.path().join(name);
        let mut args = vec![
            "create",
            "--title",
            "H",
            "--brief",
            "b",
            "--output",
            path.to_str().unwrap(),
        ];
        args.extend_from_slice(extra_args);
        clan_env(&args, envs)
    };

    let with_hints = mk("a.clan", &[], &[]);
    assert!(
        stderr(&with_hints).contains("next:"),
        "{}",
        stderr(&with_hints)
    );
    // Hints never pollute stdout.
    assert!(!stdout(&with_hints).contains("next:"));

    let quiet = mk("b.clan", &["--quiet"], &[]);
    assert!(!stderr(&quiet).contains("next:"), "{}", stderr(&quiet));

    let env_off = mk("c.clan", &[], &[("CLAN_NO_HINTS", "1")]);
    assert!(!stderr(&env_off).contains("next:"), "{}", stderr(&env_off));
}

#[test]
fn hints_are_precondition_gated() {
    let dir = tempfile::tempdir().unwrap();

    // A rendered (default) file: no agent-only render hint, no merge talk.
    let rendered = dir.path().join("r.clan");
    let out = clan(&[
        "create",
        "--title",
        "R",
        "--brief",
        "b",
        "--output",
        rendered.to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(!err.contains("agent-only"), "{err}");
    assert!(
        !err.contains("merge"),
        "unforked file must never hear about merging: {err}"
    );

    // An agent-only file mentions render; still no merge talk.
    let bare = dir.path().join("n.clan");
    let out = clan(&[
        "create",
        "--title",
        "N",
        "--brief",
        "b",
        "--no-render",
        "--output",
        bare.to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(err.contains("clan render"), "{err}");
    assert!(!err.contains("merge"), "{err}");
}

// --- v1.1 finding fixes (F3, F7, F8, F9, F12) ---

#[test]
fn patch_data_tolerates_utf8_bom() {
    // PowerShell 5.1 Out-File writes a UTF-8 BOM by default (F3).
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let patch = dir.path().join("bom.json");
    let mut bytes = vec![0xEF, 0xBB, 0xBF]; // UTF-8 BOM
    bytes.extend_from_slice(br#"{"vendor": "Acme"}"#);
    std::fs::write(&patch, bytes).unwrap();

    let out = clan(&[
        "patch-data",
        parent.to_str().unwrap(),
        patch.to_str().unwrap(),
        "--no-decision",
    ]);
    assert!(
        out.status.success(),
        "BOM JSON must parse: {}",
        stderr(&out)
    );
    let data = stdout(&clan(&["read", "data", parent.to_str().unwrap()]));
    assert!(data.contains("Acme"), "{data}");
}

#[test]
fn read_decisions_aliases_read_chain() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let chain = clan(&["read", "chain", parent.to_str().unwrap()]);
    let decisions = clan(&["read", "decisions", parent.to_str().unwrap()]);
    assert!(
        decisions.status.success(),
        "alias must work: {}",
        stderr(&decisions)
    );
    assert_eq!(stdout(&chain), stdout(&decisions));
}

#[test]
fn create_seeds_schema_and_requirements() {
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("s.json");
    std::fs::write(
        &schema,
        r#"{"type":"object","required":["verdict"],"properties":{"verdict":{"type":"string"}}}"#,
    )
    .unwrap();
    let reqs = dir.path().join("r.yaml");
    std::fs::write(&reqs, "requires:\n  tools:\n    - name: web_search\n").unwrap();
    let path = dir.path().join("seeded.clan");

    let out = clan(&[
        "create",
        "--title",
        "T",
        "--brief",
        "b",
        "--schema",
        schema.to_str().unwrap(),
        "--requirements",
        reqs.to_str().unwrap(),
        "--output",
        path.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));

    // Schema seeded: a non-conforming pack is rejected by validation.
    let ctx = stdout(&clan(&["read", "agent", path.to_str().unwrap()]));
    assert!(
        ctx.contains("verdict"),
        "seeded schema fields must appear in context: {ctx}"
    );
    assert!(
        ctx.contains("# Capability Requirements"),
        "requirements block must inject: {ctx}"
    );
    assert!(ctx.contains("web_search"), "{ctx}");

    // A bad seed schema is rejected up front.
    let bad = dir.path().join("bad.clan");
    let badschema = dir.path().join("bad.json");
    std::fs::write(&badschema, "{not json").unwrap();
    let out = clan(&[
        "create",
        "--title",
        "T",
        "--brief",
        "b",
        "--schema",
        badschema.to_str().unwrap(),
        "--output",
        bad.to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "invalid seed schema must fail");
}

#[test]
fn fork_context_dir_overrides_branch_task() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "T",
        "--brief",
        "parent brief",
        "--output",
        root.to_str().unwrap(),
    ]);

    let ctxdir = dir.path().join("ctx");
    std::fs::create_dir_all(&ctxdir).unwrap();
    std::fs::write(ctxdir.join("alpha.md"), "ALPHA TASK ONLY").unwrap();

    let branches = dir.path().join("br");
    let out = clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "alpha,beta",
        "--output-dir",
        branches.to_str().unwrap(),
        "--context-dir",
        ctxdir.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));

    let alpha_ctx = stdout(&clan(&[
        "read",
        "agent",
        branches.join("alpha.clan").to_str().unwrap(),
    ]));
    assert!(
        alpha_ctx.contains("ALPHA TASK ONLY"),
        "override applied: {alpha_ctx}"
    );
    let beta_ctx = stdout(&clan(&[
        "read",
        "agent",
        branches.join("beta.clan").to_str().unwrap(),
    ]));
    assert!(beta_ctx.contains("parent brief"), "beta keeps parent task");
    assert!(beta_ctx.contains("# Branch Mode"), "branch banner present");
}

#[test]
fn patch_data_no_decision_leaves_chain_empty() {
    // F1 + F15 at the CLI: an explicit --no-decision write adds NO chain entry
    // (and certainly no unknown-agent placeholder).
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let patch = dir.path().join("p.json");
    std::fs::write(&patch, r#"{"x": 1}"#).unwrap();
    let before = stdout(&clan(&["read", "chain", parent.to_str().unwrap()]));
    let out = clan(&[
        "patch-data",
        parent.to_str().unwrap(),
        patch.to_str().unwrap(),
        "--no-decision",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let chain = stdout(&clan(&["read", "chain", parent.to_str().unwrap()]));
    assert!(
        !chain.contains("unknown-agent"),
        "F1: no placeholder decision: {chain}"
    );
    assert_eq!(before, chain, "F15: --no-decision must not touch the chain");
}

#[test]
fn patch_data_requires_attribution_by_default() {
    // F15: a shared patch-data without --agent/--action (and without
    // --no-decision) is a teaching error that names the flags.
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let before = std::fs::read(&parent).unwrap();
    let out = clan(&["patch-data", parent.to_str().unwrap(), r#"{"x":1}"#]);
    assert!(!out.status.success(), "missing attribution must fail");
    let err = stderr(&out);
    assert!(
        err.contains("--agent") && err.contains("--action"),
        "error must teach the flags: {err}"
    );
    assert!(
        err.contains("--no-decision"),
        "error must name the opt-out: {err}"
    );
    assert_eq!(
        before,
        std::fs::read(&parent).unwrap(),
        "rejected write must not touch the file"
    );

    // With attribution: succeeds and records the decision with exact fields_changed.
    let out = clan(&[
        "patch-data",
        parent.to_str().unwrap(),
        r#"{"vendor":"Acme","total":5}"#,
        "--agent",
        "pricing",
        "--action",
        "set vendor and total",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let chain = stdout(&clan(&["read", "chain", parent.to_str().unwrap()]));
    assert!(
        chain.contains("pricing") && chain.contains("set vendor and total"),
        "{chain}"
    );
    // fields_changed lists exactly the patched keys, not the whole document.
    assert!(
        chain.contains("total") && chain.contains("vendor"),
        "{chain}"
    );
    assert!(
        !chain.contains("client_name"),
        "fields_changed must be only the patched keys: {chain}"
    );
}

#[test]
fn patch_data_inline_json_and_set() {
    // F13: inline JSON string (no temp file) and --set scalars.
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());

    // Inline JSON.
    let out = clan(&[
        "patch-data",
        parent.to_str().unwrap(),
        r#"{"vendor":"Acme"}"#,
        "--no-decision",
    ]);
    assert!(
        out.status.success(),
        "inline JSON must work: {}",
        stderr(&out)
    );
    // --set scalars (typed: number stays a number, bare word a string).
    let out = clan(&[
        "patch-data",
        parent.to_str().unwrap(),
        "--set",
        "seats=40",
        "--set",
        "tier=pro",
        "--no-decision",
    ]);
    assert!(out.status.success(), "--set must work: {}", stderr(&out));
    let data = stdout(&clan(&["read", "data", parent.to_str().unwrap()]));
    assert!(data.contains("Acme"), "{data}");
    assert!(
        data.contains("seats: 40"),
        "numeric --set must stay numeric: {data}"
    );
    assert!(data.contains("pro"), "{data}");

    // Neither a patch nor --set → teaching error.
    let out = clan(&["patch-data", parent.to_str().unwrap(), "--no-decision"]);
    assert!(!out.status.success(), "no patch source must fail");
    assert!(
        stderr(&out).contains("--set") || stderr(&out).contains("inline"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn patch_data_append_concatenates_array() {
    // F14: --append <key> concatenates instead of RFC-7396 replace.
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    // Seed an array.
    clan(&[
        "patch-data",
        parent.to_str().unwrap(),
        r#"{"tags":["a","b"]}"#,
        "--no-decision",
    ]);
    // Append (would replace without --append).
    let out = clan(&[
        "patch-data",
        parent.to_str().unwrap(),
        r#"{"tags":["c"]}"#,
        "--append",
        "tags",
        "--no-decision",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let data = stdout(&clan(&["read", "data", parent.to_str().unwrap()]));
    assert!(
        data.contains('a') && data.contains('b') && data.contains('c'),
        "all three kept: {data}"
    );

    // Control: without --append the array is replaced.
    clan(&[
        "patch-data",
        parent.to_str().unwrap(),
        r#"{"tags":["only"]}"#,
        "--no-decision",
    ]);
    let data = stdout(&clan(&["read", "data", parent.to_str().unwrap()]));
    assert!(
        data.contains("only") && !data.contains("\"c\""),
        "replace is still the default: {data}"
    );
}

#[test]
fn patch_html_matching_selector_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());

    let patch = dir.path().join("patch.html");
    std::fs::write(
        &patch,
        "---\nmode: patch-html\npatch_selector: \"section\"\npatch_action: \"append\"\n---\n<div id=\"added\">new</div>",
    )
    .unwrap();

    let out = clan(&[
        "patch-html",
        parent.to_str().unwrap(),
        patch.to_str().unwrap(),
        "--agent",
        "designer",
        "--action",
        "added a section",
    ]);
    assert!(out.status.success(), "patch-html failed: {}", stderr(&out));

    let read = clan(&["read", "human", parent.to_str().unwrap()]);
    assert!(String::from_utf8_lossy(&read.stdout).contains("id=\"added\""));
    // F15: the view change is attributed in the chain.
    let chain = stdout(&clan(&["read", "chain", parent.to_str().unwrap()]));
    assert!(
        chain.contains("designer") && chain.contains("added a section"),
        "{chain}"
    );
}

#[test]
fn patch_html_requires_attribution_by_default() {
    // F15: a view change without --agent/--action and without a frontmatter
    // decision is a teaching error.
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let patch = dir.path().join("p.html");
    std::fs::write(&patch,
        "---\nmode: patch-html\npatch_selector: \"section\"\npatch_action: \"append\"\n---\n<div id=\"x\">y</div>").unwrap();
    let before = std::fs::read(&parent).unwrap();

    let out = clan(&[
        "patch-html",
        parent.to_str().unwrap(),
        patch.to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "missing attribution must fail");
    let err = stderr(&out);
    assert!(
        err.contains("--agent") && err.contains("--no-decision"),
        "error must teach the options: {err}"
    );
    assert_eq!(
        before,
        std::fs::read(&parent).unwrap(),
        "rejected patch must not touch the file"
    );

    // A frontmatter decision satisfies the requirement without flags.
    let patch2 = dir.path().join("p2.html");
    std::fs::write(&patch2,
        "---\nmode: patch-html\npatch_selector: \"section\"\npatch_action: \"append\"\ndecision:\n  agent: designer\n  action: added via frontmatter\n---\n<div id=\"z\">y</div>").unwrap();
    let out = clan(&[
        "patch-html",
        parent.to_str().unwrap(),
        patch2.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "frontmatter decision must satisfy attribution: {}",
        stderr(&out)
    );
    let chain = stdout(&clan(&["read", "chain", parent.to_str().unwrap()]));
    assert!(chain.contains("added via frontmatter"), "{chain}");
}

// --- Multi-agent edge-case CLI tests ---

/// Three agents fork from same parent, each write unique keys, merge → 0 conflicts.
#[test]
fn three_agents_fork_merge_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "3-Agent",
        "--brief",
        "b",
        "--no-render",
        "--output",
        root.to_str().unwrap(),
    ]);
    let branches = dir.path().join("branches");
    let out = clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "alpha,beta,gamma",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "fork 3 agents: {}", stderr(&out));

    for (agent, key, val) in [
        ("alpha", "a_key", "a_val"),
        ("beta", "b_key", "b_val"),
        ("gamma", "c_key", "c_val"),
    ] {
        let patch = dir.path().join(format!("{agent}.json"));
        std::fs::write(&patch, format!(r#"{{"{key}": "{val}"}}"#)).unwrap();
        let branch = branches.join(format!("{agent}.clan"));
        let out = clan(&[
            "patch-data",
            branch.to_str().unwrap(),
            patch.to_str().unwrap(),
            "--namespace",
        ]);
        assert!(out.status.success(), "{agent} write: {}", stderr(&out));
    }

    let merged = dir.path().join("merged.clan");
    let out = clan(&[
        "merge",
        branches.join("alpha.clan").to_str().unwrap(),
        branches.join("beta.clan").to_str().unwrap(),
        branches.join("gamma.clan").to_str().unwrap(),
        "--output",
        merged.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "3-agent merge: {}", stderr(&out));

    let report = stdout(&clan(&["read", "report", merged.to_str().unwrap()]));
    assert!(
        report.contains("unresolved: 0"),
        "no conflicts expected: {report}"
    );

    let data = stdout(&clan(&["read", "data", merged.to_str().unwrap()]));
    assert!(
        data.contains("a_val") && data.contains("b_val") && data.contains("c_val"),
        "{data}"
    );

    assert!(clan(&["validate", merged.to_str().unwrap()])
        .status
        .success());
}

/// Fork 3 branches, merge only 2: the third is left unmerged.
#[test]
fn partial_merge_two_of_three_branches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "Partial",
        "--brief",
        "b",
        "--no-render",
        "--output",
        root.to_str().unwrap(),
    ]);
    let branches = dir.path().join("branches");
    clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "r1,r2,r3",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);

    for (agent, val) in [("r1", "rv1"), ("r2", "rv2")] {
        let patch = dir.path().join(format!("{agent}.json"));
        std::fs::write(&patch, format!(r#"{{"{agent}_key": "{val}"}}"#)).unwrap();
        clan(&[
            "patch-data",
            branches.join(format!("{agent}.clan")).to_str().unwrap(),
            patch.to_str().unwrap(),
            "--namespace",
        ]);
    }

    // Merge only r1 + r2, intentionally omitting r3.
    let merged = dir.path().join("partial.clan");
    let out = clan(&[
        "merge",
        branches.join("r1.clan").to_str().unwrap(),
        branches.join("r2.clan").to_str().unwrap(),
        "--output",
        merged.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "partial merge: {}", stderr(&out));
    let data = stdout(&clan(&["read", "data", merged.to_str().unwrap()]));
    assert!(data.contains("rv1") && data.contains("rv2"), "{data}");
    assert!(!data.contains("r3_key"), "r3 not merged: {data}");
}

/// All agents write the same value for the same key: no conflict produced.
#[test]
fn all_agents_agree_produces_no_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "Agree",
        "--brief",
        "b",
        "--no-render",
        "--output",
        root.to_str().unwrap(),
    ]);
    let branches = dir.path().join("branches");
    clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "a,b,c",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);

    for agent in ["a", "b", "c"] {
        let patch = dir.path().join(format!("{agent}.json"));
        std::fs::write(&patch, r#"{"verdict": "approved"}"#).unwrap();
        clan(&[
            "patch-data",
            branches.join(format!("{agent}.clan")).to_str().unwrap(),
            patch.to_str().unwrap(),
            "--namespace",
        ]);
    }

    let merged = dir.path().join("agreed.clan");
    clan(&[
        "merge",
        branches.join("a.clan").to_str().unwrap(),
        branches.join("b.clan").to_str().unwrap(),
        branches.join("c.clan").to_str().unwrap(),
        "--output",
        merged.to_str().unwrap(),
    ]);

    let report = stdout(&clan(&["read", "report", merged.to_str().unwrap()]));
    assert!(
        report.contains("unresolved: 0"),
        "all-agree must yield 0 conflicts: {report}"
    );
}

/// Settle two contested keys one at a time; unresolved decrements correctly.
#[test]
fn multi_key_adjudication_decrements_incrementally() {
    let dir = tempfile::tempdir().unwrap();
    let _merged = forked_merged(dir.path()); // findings=append, status=last-write → 1 conflict

    // Add a second contested key via a fresh fork/merge with two keys conflicting.
    // Instead, create a separate merge with 2 contested keys.
    let root = dir.path().join("root2.clan");
    clan(&[
        "create",
        "--title",
        "Multi",
        "--brief",
        "b",
        "--no-render",
        "--output",
        root.to_str().unwrap(),
    ]);
    let br = dir.path().join("br");
    clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "p,q",
        "--output-dir",
        br.to_str().unwrap(),
    ]);

    let p_patch = dir.path().join("p.json");
    std::fs::write(&p_patch, r#"{"k1": "p1", "k2": "p2"}"#).unwrap();
    clan(&[
        "patch-data",
        br.join("p.clan").to_str().unwrap(),
        p_patch.to_str().unwrap(),
        "--namespace",
    ]);

    let q_patch = dir.path().join("q.json");
    std::fs::write(&q_patch, r#"{"k1": "q1", "k2": "q2"}"#).unwrap();
    clan(&[
        "patch-data",
        br.join("q.clan").to_str().unwrap(),
        q_patch.to_str().unwrap(),
        "--namespace",
    ]);

    let m = dir.path().join("m2.clan");
    clan(&[
        "merge",
        br.join("p.clan").to_str().unwrap(),
        br.join("q.clan").to_str().unwrap(),
        "--output",
        m.to_str().unwrap(),
    ]);

    let report = stdout(&clan(&["read", "report", m.to_str().unwrap()]));
    assert!(
        report.contains("unresolved: 2"),
        "expect 2 conflicts: {report}"
    );

    // Settle k1 (with attribution — F15).
    clan(&[
        "patch-data",
        m.to_str().unwrap(),
        r#"{"k1": "settled"}"#,
        "--agent",
        "synth",
        "--action",
        "adjudicated k1",
    ]);
    let report = stdout(&clan(&["read", "report", m.to_str().unwrap()]));
    assert!(
        report.contains("unresolved: 1"),
        "after 1st settle: {report}"
    );

    // Settle k2.
    clan(&[
        "patch-data",
        m.to_str().unwrap(),
        r#"{"k2": "done"}"#,
        "--agent",
        "synth",
        "--action",
        "adjudicated k2",
    ]);
    let report = stdout(&clan(&["read", "report", m.to_str().unwrap()]));
    assert!(report.contains("unresolved: 0"), "all settled: {report}");
}

/// pack-html on a forked branch file is rejected with a teaching error.
#[test]
fn pack_html_on_forked_branch_is_teaching_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "T",
        "--brief",
        "b",
        "--output",
        root.to_str().unwrap(),
    ]);
    let branches = dir.path().join("branches");
    clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "a,b",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);

    let html = dir.path().join("view.html");
    std::fs::write(&html, "<!DOCTYPE html><html><body><p>hi</p></body></html>").unwrap();
    let branch = branches.join("a.clan");
    let before = std::fs::read(&branch).unwrap();

    let out = clan(&[
        "pack-html",
        branch.to_str().unwrap(),
        html.to_str().unwrap(),
        "--output",
        dir.path().join("out.clan").to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "pack-html on branch must fail");
    let err = stderr(&out);
    assert!(
        err.contains("--namespace") || err.contains("forked") || err.contains("merge"),
        "error must teach the correct path: {err}"
    );
    assert_eq!(
        before,
        std::fs::read(&branch).unwrap(),
        "branch file must be untouched"
    );
}

/// F17: pack-html --agent/--action records an inline attribution entry.
#[test]
fn pack_html_attribution_records_decision() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let html = dir.path().join("view.html");
    std::fs::write(&html, "<!DOCTYPE html><html><body><p>v2</p></body></html>").unwrap();
    let next = dir.path().join("next.clan");

    let out = clan(&[
        "pack-html",
        parent.to_str().unwrap(),
        html.to_str().unwrap(),
        "--output",
        next.to_str().unwrap(),
        "--agent",
        "design-bot",
        "--action",
        "refresh layout",
    ]);
    assert!(
        out.status.success(),
        "pack-html with attribution failed: {}",
        stderr(&out)
    );

    let chain = clan(&["read", "chain", next.to_str().unwrap()]);
    let chain_out = String::from_utf8_lossy(&chain.stdout).into_owned();
    assert!(
        chain_out.contains("design-bot"),
        "agent not in chain: {chain_out}"
    );
    assert!(
        chain_out.contains("refresh layout"),
        "action not in chain: {chain_out}"
    );
    assert!(
        chain_out.contains("human/index.html"),
        "fields_changed missing: {chain_out}"
    );
}

/// F17: --agent without --action (or vice versa) is an error.
#[test]
fn pack_html_partial_attribution_is_error() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());
    let html = dir.path().join("view.html");
    std::fs::write(&html, "<!DOCTYPE html><html><body><p>x</p></body></html>").unwrap();
    let next = dir.path().join("next.clan");

    let out = clan(&[
        "pack-html",
        parent.to_str().unwrap(),
        html.to_str().unwrap(),
        "--output",
        next.to_str().unwrap(),
        "--agent",
        "bot",
        // --action intentionally omitted
    ]);
    assert!(!out.status.success(), "partial attribution must fail");
    assert!(
        stderr(&out).contains("--action"),
        "error must name the missing flag: {}",
        stderr(&out)
    );
}

/// F18: pack-html with structured: data + unchanged view is blocked without --force.
#[test]
fn pack_html_data_only_write_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());

    // Seed a view so the parent has human/index.html.
    let seed_html = dir.path().join("seed.html");
    std::fs::write(
        &seed_html,
        "<!DOCTYPE html><html><body><p>seed</p></body></html>",
    )
    .unwrap();
    let seeded = dir.path().join("seeded.clan");
    clan(&[
        "pack-html",
        parent.to_str().unwrap(),
        seed_html.to_str().unwrap(),
        "--output",
        seeded.to_str().unwrap(),
    ]);

    // Now try to write structured data without changing the view.
    let data_patch = dir.path().join("patch.html");
    std::fs::write(
        &data_patch,
        "---\nstructured:\n  price: 99\n---\n<!DOCTYPE html><html><body><p>seed</p></body></html>",
    )
    .unwrap();
    let next = dir.path().join("next.clan");
    let out = clan(&[
        "pack-html",
        seeded.to_str().unwrap(),
        data_patch.to_str().unwrap(),
        "--output",
        next.to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "data-only write must be blocked");
    let err = stderr(&out);
    assert!(
        err.contains("patch-data") && err.contains("--force"),
        "error must teach patch-data and --force: {err}"
    );
}

/// F18: --force bypasses the guard and emits a tiny note.
#[test]
fn pack_html_data_only_write_with_force_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());

    let seed_html = dir.path().join("seed.html");
    std::fs::write(
        &seed_html,
        "<!DOCTYPE html><html><body><p>seed</p></body></html>",
    )
    .unwrap();
    let seeded = dir.path().join("seeded.clan");
    clan(&[
        "pack-html",
        parent.to_str().unwrap(),
        seed_html.to_str().unwrap(),
        "--output",
        seeded.to_str().unwrap(),
    ]);

    let data_patch = dir.path().join("patch.html");
    std::fs::write(
        &data_patch,
        "---\nstructured:\n  price: 99\n---\n<!DOCTYPE html><html><body><p>seed</p></body></html>",
    )
    .unwrap();
    let next = dir.path().join("next.clan");
    let out = clan(&[
        "pack-html",
        seeded.to_str().unwrap(),
        data_patch.to_str().unwrap(),
        "--output",
        next.to_str().unwrap(),
        "--force",
    ]);
    assert!(
        out.status.success(),
        "--force must allow the write: {}",
        stderr(&out)
    );
    let err = stderr(&out);
    assert!(
        err.contains("note:"),
        "must emit a tiny note even with --force: {err}"
    );
    assert!(next.exists());
}

/// F18: pack-html with structured: + genuinely changed view emits a hint but succeeds.
#[test]
fn pack_html_structured_with_changed_view_hints_but_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());

    let seed_html = dir.path().join("seed.html");
    std::fs::write(
        &seed_html,
        "<!DOCTYPE html><html><body><p>old</p></body></html>",
    )
    .unwrap();
    let seeded = dir.path().join("seeded.clan");
    clan(&[
        "pack-html",
        parent.to_str().unwrap(),
        seed_html.to_str().unwrap(),
        "--output",
        seeded.to_str().unwrap(),
    ]);

    // View is genuinely different — should succeed with a hint on stderr.
    let combo = dir.path().join("combo.html");
    std::fs::write(
        &combo,
        "---\nstructured:\n  price: 99\n---\n<!DOCTYPE html><html><body><p>new</p></body></html>",
    )
    .unwrap();
    let next = dir.path().join("next.clan");
    let out = clan(&[
        "pack-html",
        seeded.to_str().unwrap(),
        combo.to_str().unwrap(),
        "--output",
        next.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "combined view+data write must succeed: {}",
        stderr(&out)
    );
    assert!(
        stderr(&out).contains("patch-data"),
        "must emit the hint: {}",
        stderr(&out)
    );
    assert!(next.exists());
}

/// Run the binary with hints explicitly enabled (CLAN_NO_HINTS="").
fn clan_hints(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_clan"))
        .args(args)
        .env("CLAN_NO_BANNER", "1")
        .env("CLAN_NO_HINTS", "")
        .output()
        .expect("failed to run clan binary")
}

/// F2b: patching a key that is {{bound}} in the HTML view suppresses the stale hint.
#[test]
fn patch_data_bound_key_suppresses_stale_hint() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());

    // Seed a view that binds {{price}}.
    let html = dir.path().join("bound.html");
    std::fs::write(
        &html,
        "<!DOCTYPE html><html><body><p>Price: {{price}}</p></body></html>",
    )
    .unwrap();
    let seeded = dir.path().join("seeded.clan");
    clan(&[
        "pack-html",
        parent.to_str().unwrap(),
        html.to_str().unwrap(),
        "--output",
        seeded.to_str().unwrap(),
    ]);

    // Patch only the bound key — view will auto-render, no stale hint.
    let out = clan_hints(&[
        "patch-data",
        seeded.to_str().unwrap(),
        r#"{"price":99}"#,
        "--agent",
        "test-bot",
        "--action",
        "update price",
    ]);
    assert!(out.status.success());
    assert!(
        !stderr(&out).contains("stale"),
        "stale hint must be suppressed for bound key: {}",
        stderr(&out)
    );
}

/// F2b: patching an unbound key names it in the hint rather than emitting a generic stale message.
#[test]
fn patch_data_unbound_key_names_orphan_in_hint() {
    let dir = tempfile::tempdir().unwrap();
    let parent = create_parent(dir.path());

    // Seed a view that binds {{price}} but NOT {{discount}}.
    let html = dir.path().join("bound.html");
    std::fs::write(
        &html,
        "<!DOCTYPE html><html><body><p>Price: {{price}}</p></body></html>",
    )
    .unwrap();
    let seeded = dir.path().join("seeded.clan");
    clan(&[
        "pack-html",
        parent.to_str().unwrap(),
        html.to_str().unwrap(),
        "--output",
        seeded.to_str().unwrap(),
    ]);

    // Patch an unbound key — hint must name it, not give a generic stale message.
    let out = clan_hints(&[
        "patch-data",
        seeded.to_str().unwrap(),
        r#"{"discount":5}"#,
        "--agent",
        "test-bot",
        "--action",
        "add discount",
    ]);
    assert!(out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("discount"),
        "hint must name the unbound key: {err}"
    );
    assert!(
        !err.contains("stale — `clan render"),
        "must not emit generic stale hint: {err}"
    );
}

/// After merging, the resulting file can be forked again for a second parallel pass.
#[test]
fn fork_merge_then_fork_again_works() {
    let dir = tempfile::tempdir().unwrap();
    let merged = forked_merged(dir.path());

    // Settle the conflict first so merged is clean.
    let adj = dir.path().join("adj.json");
    std::fs::write(&adj, r#"{"status": "final"}"#).unwrap();
    clan(&[
        "patch-data",
        merged.to_str().unwrap(),
        adj.to_str().unwrap(),
        "--agent",
        "synth",
        "--action",
        "finalised status",
    ]);

    // Fork the merged result for a second parallel pass.
    let round2 = dir.path().join("round2");
    let out = clan(&[
        "fork",
        merged.to_str().unwrap(),
        "--agents",
        "writer,reviewer",
        "--output-dir",
        round2.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "re-fork after merge must work: {}",
        stderr(&out)
    );
    assert!(round2.join("writer.clan").exists());
    assert!(round2.join("reviewer.clan").exists());

    // Both are valid forks.
    assert!(
        clan(&["validate", round2.join("writer.clan").to_str().unwrap()])
            .status
            .success()
    );
}

/// Merged file passes full validation.
#[test]
fn merged_file_validates_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let merged = forked_merged(dir.path());
    let out = clan(&["validate", merged.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "merged file must validate: {}",
        stderr(&out)
    );
}

/// --skip-guide on a forked branch: branch mode block still injected despite guide being omitted.
#[test]
fn skip_guide_on_forked_file_still_injects_branch_block() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "T",
        "--brief",
        "b",
        "--output",
        root.to_str().unwrap(),
    ]);
    let branches = dir.path().join("branches");
    clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "a,b",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);

    let out = clan(&[
        "read",
        "agent",
        branches.join("a.clan").to_str().unwrap(),
        "--skip-guide",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let ctx = stdout(&out);
    assert!(
        ctx.contains("guide body skipped"),
        "guide must be skipped: {ctx}"
    );
    assert!(
        ctx.contains("# Branch Mode"),
        "branch block must still inject: {ctx}"
    );
    assert!(ctx.contains("agents/a/"), "{ctx}");
}

/// Five-agent fork/merge stress: all 5 branches write to the same key, last-write wins.
#[test]
fn five_agent_last_write_stress() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.clan");
    clan(&[
        "create",
        "--title",
        "5Agent",
        "--brief",
        "b",
        "--no-render",
        "--output",
        root.to_str().unwrap(),
    ]);
    let branches = dir.path().join("branches");
    clan(&[
        "fork",
        root.to_str().unwrap(),
        "--agents",
        "a0,a1,a2,a3,a4",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);

    for i in 0..5usize {
        let patch = dir.path().join(format!("p{i}.json"));
        std::fs::write(&patch, format!(r#"{{"shared_key": "from_agent_{i}"}}"#)).unwrap();
        let b = branches.join(format!("a{i}.clan"));
        clan(&[
            "patch-data",
            b.to_str().unwrap(),
            patch.to_str().unwrap(),
            "--namespace",
        ]);
    }

    let merged = dir.path().join("merged5.clan");
    let out = clan(&[
        "merge",
        branches.join("a0.clan").to_str().unwrap(),
        branches.join("a1.clan").to_str().unwrap(),
        branches.join("a2.clan").to_str().unwrap(),
        branches.join("a3.clan").to_str().unwrap(),
        branches.join("a4.clan").to_str().unwrap(),
        "--output",
        merged.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "5-agent merge: {}", stderr(&out));

    // last-write: the last listed agent (a4) wins.
    let data = stdout(&clan(&["read", "data", merged.to_str().unwrap()]));
    assert!(
        data.contains("from_agent_4"),
        "last-write winner must be a4: {data}"
    );

    let report = stdout(&clan(&["read", "report", merged.to_str().unwrap()]));
    assert!(
        report.contains("unresolved: 1"),
        "one conflict (shared_key): {report}"
    );
    assert!(clan(&["validate", merged.to_str().unwrap()])
        .status
        .success());
}

// --- clan inbox (spec §24.6) ---

#[test]
fn inbox_reports_messages_and_activity_once() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let state = state.path().join("seen.json");
    let tasks = dir.path().join("tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    let task = tasks.join("T03.clan");
    let out = clan(&[
        "create",
        "--title",
        "T03",
        "--brief",
        "b",
        "--no-render",
        "--output",
        task.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let branches = tasks.join("T03");
    let out = clan(&[
        "fork",
        task.to_str().unwrap(),
        "--agents",
        "sai,shrey",
        "--output-dir",
        branches.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "fork failed: {}", stderr(&out));
    let sai = branches.join("sai.clan");
    let sai = sai.to_str().unwrap();
    let out = clan(&[
        "patch-data",
        sai,
        "--namespace",
        "--set",
        "msg_sai_001=16:23Z to:shrey | T03 bug",
        "--agent",
        "sai",
        "--action",
        "reported bug",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = clan(&[
        "patch-decision",
        sai,
        "--agent",
        "sai",
        "--action",
        "bug in T03",
        "--rationale",
        "Expected: CalcError",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));

    let inbox = |extra: &[&str]| {
        let mut args = vec![
            "inbox",
            "shrey",
            dir.path().to_str().unwrap(),
            "--state",
            state.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        let out = clan(&args);
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out)
    };
    let peek = inbox(&["--peek"]);
    assert!(
        peek.contains("tasks/T03  message from sai: 16:23Z to:shrey | T03 bug"),
        "{peek}"
    );
    assert!(
        peek.contains("sai decided \"bug in T03\": Expected: CalcError"),
        "{peek}"
    );
    assert!(!state.exists(), "--peek records nothing");
    assert_eq!(inbox(&[]), peek);
    assert_eq!(inbox(&[]), "inbox: nothing new for shrey\n");
    assert!(inbox(&["--all", "--peek"]).contains("message from sai"));
}

#[test]
fn inbox_board_ready_and_wait() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let state = state.path().join("seen.json");
    let state = state.to_str().unwrap();
    let root = dir.path().to_str().unwrap();
    let task = |id: &str, title: &str, sets: &[&str]| {
        let file = dir.path().join(format!("tasks/{id}.clan"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let file = file.to_str().unwrap().to_string();
        let out = clan(&[
            "create",
            "--title",
            title,
            "--brief",
            "b",
            "--no-render",
            "--output",
            &file,
        ]);
        assert!(out.status.success(), "{}", stderr(&out));
        let task = format!("task={id}");
        let mut args = vec!["patch-data", &file, "--set", &task];
        for set in sets {
            args.extend_from_slice(&["--set", set]);
        }
        args.extend_from_slice(&["--agent", "chair", "--action", "created"]);
        let out = clan(&args);
        assert!(out.status.success(), "{}", stderr(&out));
    };
    task(
        "T01",
        "Tokenizer",
        &["status=done", "owner=shrey", "needs=none"],
    );
    task(
        "T09",
        "Parse numbers",
        &[
            "status=open",
            "owner=none",
            "needs=T01",
            "not_by=none",
            "files=calc/parser.py",
        ],
    );

    let out = clan(&["inbox", "sai", root, "--board"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let board = stdout(&out);
    assert!(
        board.starts_with("TASK  STATUS  OWNER  READY (sai)  TITLE"),
        "{board}"
    );
    assert!(
        board.contains("T09   open    -      yes          Parse numbers  files: calc/parser.py"),
        "{board}"
    );
    assert!(
        stderr(&out).contains("next: claim: clan task claim T09 --agent sai"),
        "{}",
        stderr(&out)
    );

    let out = clan(&["inbox", "sai", root, "--state", state]);
    let text = stdout(&out);
    assert!(
        text.starts_with("tasks/T09  ready to claim: Parse numbers  [files: calc/parser.py]\n"),
        "{text}"
    );
    assert!(
        text.contains("tasks/T01  done by shrey: Tokenizer"),
        "{text}"
    );
    assert!(
        text.ends_with("(1 ready, 1 done, 0 messages, 0 decisions) in 2 threads\n"),
        "{text}"
    );
    assert!(
        stderr(&out).contains("next: claim: clan task claim T09 --agent sai"),
        "{}",
        stderr(&out)
    );

    let out = clan(&[
        "inbox",
        "sai",
        root,
        "--state",
        state,
        "--wait",
        "--timeout",
        "1",
        "--interval",
        "0.2",
    ]);
    assert!(out.status.success());
    assert_eq!(stdout(&out), "inbox: nothing new for sai after 1 s\n");

    // A waiting agent is woken by a new task.
    let waiter = Command::new(env!("CARGO_BIN_EXE_clan"))
        .args([
            "inbox",
            "sai",
            root,
            "--state",
            state,
            "--wait",
            "--timeout",
            "30",
            "--interval",
            "0.2",
        ])
        .env("CLAN_NO_BANNER", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    task(
        "T10",
        "Parse names",
        &["status=open", "owner=none", "needs=T01"],
    );
    let out = waiter.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "woke after 0 s, on this news for sai:\n\
         tasks/T10  ready to claim: Parse names\n\
         inbox: 1 new for sai (1 ready, 0 messages, 0 decisions) in 1 thread\n"
    );
}

#[test]
fn inbox_reports_a_stale_claim() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap();
    let file = dir.path().join("tasks/T49.clan");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let path = file.to_str().unwrap();
    let out = clan(&[
        "create",
        "--title",
        "Eval",
        "--brief",
        "b",
        "--no-render",
        "--output",
        path,
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = clan(&[
        "patch-data",
        path,
        "--set",
        "task=T49",
        "--set",
        "status=open",
        "--set",
        "owner=none",
        "--agent",
        "chair",
        "--action",
        "created",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = clan(&[
        "patch-data",
        path,
        "--set",
        "owner=shrey-b",
        "--set",
        "status=claimed",
        "--agent",
        "shrey-b",
        "--action",
        "claimed T49",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));

    let inbox = |agent: &str, extra: &[&str]| {
        let seen = state.path().join(format!("{agent}.json"));
        let mut args = vec!["inbox", agent, root, "--state", seen.to_str().unwrap()];
        args.extend_from_slice(extra);
        let out = clan(&args);
        assert!(out.status.success(), "{}", stderr(&out));
        (stdout(&out), stderr(&out))
    };
    // Fresh: nothing to say about the claim.
    let (text, _) = inbox("sai", &["--peek"]);
    assert_eq!(text, "inbox: nothing new for sai\n");

    // The owner went quiet 11 minutes ago, by this machine's clock.
    let at = std::time::SystemTime::now() - std::time::Duration::from_secs(11 * 60 + 5);
    std::fs::File::options()
        .append(true)
        .open(&file)
        .unwrap()
        .set_modified(at)
        .unwrap();

    let (text, hints) = inbox("sai", &[]);
    assert_eq!(
        text,
        "tasks/T49  stale: claimed by shrey-b, no change here for 11 min (lease 10 min); \
         take over: clan task takeover T49 --agent sai\n\
         inbox: 1 new for sai (1 stale, 0 messages, 0 decisions) in 1 thread\n"
    );
    assert!(
        hints.contains("next: take over T49 from shrey-b: "),
        "{hints}"
    );
    assert!(
        hints.contains("clan task takeover T49 --agent sai"),
        "{hints}"
    );
    assert_eq!(inbox("sai", &[]).0, "inbox: nothing new for sai\n", "once");

    let (text, hints) = inbox("shrey-b", &["--peek"]);
    assert!(
        text.starts_with(
            "tasks/T49  your claim is stale here (11 min): land progress or \
             clan task beat T49 --agent shrey-b\n"
        ),
        "{text}"
    );
    assert!(!text.contains("take over"), "{text}");
    assert!(hints.contains("others may take T49 over now"), "{hints}");

    // A longer --lease: not stale yet.
    assert_eq!(
        inbox("bob", &["--peek", "--lease", "3600"]).0,
        "inbox: nothing new for bob\n"
    );

    let (board, hints) = inbox("sai", &["--board"]);
    assert!(
        board.contains("T49   claimed  shrey-b  stale (owner shrey-b, 11 min)  Eval"),
        "{board}"
    );
    assert!(
        hints.contains("take over stale T49 from shrey-b:"),
        "{hints}"
    );
    let out = clan(&["inbox", "sai", root, "--lease", "0"]);
    assert!(!out.status.success());
}

// --- model field on decisions (spec §7) ---

/// The decisions of a file, newest first, as raw YAML.
fn chain_of(file: &Path) -> Vec<serde_yaml::Value> {
    let out = clan(&["read", "chain", file.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    let chain: serde_yaml::Value = serde_yaml::from_str(&stdout(&out)).unwrap();
    chain["decisions"]
        .as_sequence()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn model_is_recorded_from_flag_or_env_and_omitted_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let file = create_parent(dir.path());
    let f = file.to_str().unwrap();

    // Neither --model nor CLAN_MODEL: no model key at all.
    let out = clan(&[
        "patch-data",
        f,
        "--set",
        "a=1",
        "--agent",
        "shrey",
        "--action",
        "set a",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let plain = stdout(&clan(&["read", "chain", f]));
    assert!(
        !plain.contains("model"),
        "unset model must be omitted: {plain}"
    );

    // --model on patch-data.
    let out = clan(&[
        "patch-data",
        f,
        "--set",
        "b=2",
        "--agent",
        "clan-shrey-a",
        "--model",
        "claude-opus-4-1",
        "--action",
        "set b",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        chain_of(&file)[0]["model"].as_str(),
        Some("claude-opus-4-1")
    );

    // CLAN_MODEL is the default for patch-decision ...
    let out = clan_env(
        &[
            "patch-decision",
            f,
            "--agent",
            "clan-shrey",
            "--action",
            "planned",
            "--rationale",
            "r",
        ],
        &[("CLAN_MODEL", "claude-sonnet-4-5")],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        chain_of(&file)[0]["model"].as_str(),
        Some("claude-sonnet-4-5")
    );

    // ... and --model wins over it, on patch-asset too.
    let asset = dir.path().join("logo.svg");
    std::fs::write(&asset, "<svg/>").unwrap();
    let out = clan_env(
        &[
            "patch-asset",
            f,
            "logo.svg",
            asset.to_str().unwrap(),
            "--agent",
            "clan-sai-b",
            "--model",
            "gpt-5",
            "--action",
            "logo",
        ],
        &[("CLAN_MODEL", "claude-sonnet-4-5")],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let chain = chain_of(&file);
    assert_eq!(chain[0]["model"].as_str(), Some("gpt-5"));
    // Earlier entries keep what they had.
    assert_eq!(chain[1]["model"].as_str(), Some("claude-sonnet-4-5"));
    assert_eq!(chain[2]["model"].as_str(), Some("claude-opus-4-1"));
    assert!(chain[3].get("model").is_none());

    // pack-html --agent --model, and pack fills a JSON decision without one.
    let html = dir.path().join("v.html");
    std::fs::write(&html, "<!DOCTYPE html><html><body><p>v</p></body></html>").unwrap();
    let next = dir.path().join("next.clan");
    let out = clan(&[
        "pack-html",
        f,
        html.to_str().unwrap(),
        "--output",
        next.to_str().unwrap(),
        "--agent",
        "clan-sai",
        "--action",
        "view",
        "--model",
        "m-html",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(chain_of(&next)[0]["model"].as_str(), Some("m-html"));

    let json = dir.path().join("out.json");
    std::fs::write(
        &json,
        r#"{"mode":"data-update","structured":{"c":3},"decision":{"agent":"sai","action":"c"}}"#,
    )
    .unwrap();
    let packed = dir.path().join("packed.clan");
    let out = clan(&[
        "pack",
        next.to_str().unwrap(),
        json.to_str().unwrap(),
        "--output",
        packed.to_str().unwrap(),
        "--model",
        "m-pack",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(chain_of(&packed)[0]["model"].as_str(), Some("m-pack"));

    let out = clan(&["validate", packed.to_str().unwrap(), "--strict"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
}

// --- templates (spec §23) ---

fn mtime(p: &Path) -> std::time::SystemTime {
    std::fs::metadata(p).unwrap().modified().unwrap()
}

fn task(dir: &Path, id: &str, title: &str) -> PathBuf {
    let path = dir.join(format!("{id}.clan"));
    let out = clan(&[
        "create",
        "--title",
        &format!("{id} {title}"),
        "--brief",
        &format!("Build {title}."),
        "--no-render",
        "--output",
        path.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = clan(&[
        "patch-data",
        path.to_str().unwrap(),
        "--set",
        &format!("task={id}"),
        "--set",
        "status=open",
        "--set",
        "owner=none",
        "--agent",
        "clan-shrey",
        "--action",
        &format!("created {id}"),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    path
}

#[test]
fn render_template_writes_once_for_many_files() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    std::fs::create_dir(repo.join(".git")).unwrap();
    let tasks = repo.join("tasks");
    std::fs::create_dir(&tasks).unwrap();
    let a = task(&tasks, "T01", "Tokenizer");
    let b = task(&tasks, "T02", "Parser");
    let (fa, fb) = (a.to_str().unwrap(), b.to_str().unwrap());

    let out = clan(&["render", "--template", "task", fa, fb]);
    assert!(out.status.success(), "{}", stderr(&out));
    let html = stdout(&clan(&["read", "human", fa]));
    assert!(
        html.contains(r#"<span id="title">Tokenizer</span>"#),
        "{html}"
    );
    assert!(html.contains("<p class=\"brief\">Build Tokenizer.</p>"));
    assert!(
        html.contains("{{owner}}"),
        "live bindings stay for the viewer"
    );
    assert!(stdout(&clan(&["read", "human", fb])).contains("Parser"));

    // Re-running changes no bytes (not even the mtime: nothing is written).
    let (bytes, when) = (std::fs::read(&a).unwrap(), mtime(&a));
    std::thread::sleep(std::time::Duration::from_millis(20));
    let out = clan(&["render", "--template", "task", fa, fb]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("up to date"), "{}", stderr(&out));
    assert_eq!(std::fs::read(&a).unwrap(), bytes);
    assert_eq!(mtime(&a), when);

    // A data change keeps it up to date: the viewer fills it live, and a
    // plain `clan render` keeps the template instead of the default theme.
    let out = clan(&[
        "patch-data",
        fa,
        "--set",
        "status=claimed",
        "--set",
        "owner=clan-sai-a",
        "--agent",
        "clan-sai-a",
        "--action",
        "claimed T01",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stderr(&out).contains("stale"), "{}", stderr(&out));
    let bytes = std::fs::read(&a).unwrap();
    let out = clan(&["render", fa]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(std::fs::read(&a).unwrap(), bytes);

    // A repository template replaces the built-in one; the file re-renders.
    std::fs::create_dir_all(repo.join(".clan/templates")).unwrap();
    std::fs::write(
        repo.join(".clan/templates/task.html"),
        "<!DOCTYPE html><html><body><h1>{{clan.title}}</h1><p>{{status}}</p></body></html>",
    )
    .unwrap();
    let out = clan(&["render", fa]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).contains(".clan/templates/task.html"),
        "{}",
        stderr(&out)
    );
    assert_eq!(
        stdout(&clan(&["read", "human", fa])),
        "<!DOCTYPE html><html><body><h1>Tokenizer</h1><p>{{status}}</p></body></html>"
    );

    // An unknown template fails for that file only, naming the known ones.
    let out = clan(&["render", "--template", "nope", fb]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("known: board, task"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn create_with_template_starts_with_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("T05.clan");
    let p = path.to_str().unwrap();
    let out = clan(&[
        "create",
        "--title",
        "T05 Eval",
        "--brief",
        "Evaluate the tree.",
        "--template",
        "task",
        "--output",
        p,
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let html = stdout(&clan(&["read", "human", p]));
    assert!(
        html.contains("<title>T05 Eval</title>"),
        "no task key yet: whole title"
    );
    assert!(html.contains("Evaluate the tree."));
    assert!(stdout(&clan(&["info", p])).contains("T05 Eval"));
    let out = clan(&["validate", p]);
    assert!(out.status.success(), "{}", stdout(&out));
    // The view is not the placeholder and is current.
    let out = clan(&["render", "--template", "task", p]);
    assert!(stderr(&out).contains("up to date"), "{}", stderr(&out));

    let out = clan(&[
        "create",
        "--title",
        "x",
        "--brief",
        "b",
        "--template",
        "task",
        "--no-render",
        "--output",
        dir.path().join("x.clan").to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "--template and --no-render conflict");
}

// --- clan board ---

#[test]
fn board_is_a_deterministic_snapshot_kept_out_of_the_repo() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    std::fs::create_dir(repo.join(".git")).unwrap();
    let tasks = repo.join("tasks");
    std::fs::create_dir(&tasks).unwrap();
    let a = task(&tasks, "T01", "Tokenizer");
    task(&tasks, "T02", "Parser");
    let out = clan(&[
        "patch-data",
        a.to_str().unwrap(),
        "--set",
        "status=claimed",
        "--set",
        "owner=clan-sai-a",
        "--agent",
        "clan-sai-a",
        "--action",
        "claimed T01",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));

    // Default output: inside .git, out of the work tree.
    let out = clan(&["board", tasks.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    let board = repo.join(".git/clan/board.clan");
    assert!(
        stderr(&out).contains("2 tasks (1 open, 1 in progress, 0 done), 2 people"),
        "{}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains("don't commit"), "{}", stderr(&out));
    let first = std::fs::read(&board).unwrap();

    // Same tasks, same bytes; nothing written.
    let out = clan(&["board", tasks.to_str().unwrap()]);
    assert!(stderr(&out).contains("is up to date"), "{}", stderr(&out));
    assert_eq!(std::fs::read(&board).unwrap(), first);
    let out = clan(&["validate", board.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stdout(&out));
    let data = stdout(&clan(&["read", "data", board.to_str().unwrap()]));
    assert!(
        data.contains("board: tasks") && data.contains("person: sai"),
        "{data}"
    );

    // -o FILE.html: a standalone page; inside the work tree, with a warning.
    let html = repo.join("board.html");
    let out = clan(&[
        "board",
        tasks.to_str().unwrap(),
        "-o",
        html.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("don't commit it"), "{}", stderr(&out));
    let page = std::fs::read_to_string(&html).unwrap();
    assert!(
        page.contains("<script>window.__CLAN__ = {\"data\":{"),
        "{page}"
    );
    assert!(page.contains("Tokenizer") && page.contains("clan-sai-a"));

    // Outside a repository, -o is required.
    let lone = tempfile::tempdir().unwrap();
    let out = clan(&["board", lone.path().to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("pass -o FILE"), "{}", stderr(&out));
}

// --- The guide built into clan: token budgets (spec §27.4) ---

/// Run clan in `dir` with a clean agent environment.
fn clan_in(dir: &Path, args: &[&str], agent: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clan"));
    cmd.args(args)
        .current_dir(dir)
        .env("CLAN_NO_BANNER", "1")
        .env("XDG_STATE_HOME", dir.join(".state"))
        .env_remove("CLAN_MODEL")
        .env_remove("CLAN_AGENT");
    if let Some(a) = agent {
        cmd.env("CLAN_AGENT", a);
    }
    cmd.output().expect("failed to run clan binary")
}

fn words(s: &str) -> usize {
    s.split_whitespace().count()
}

/// `clan` with no arguments, in a state: exit 0, at most 120 words, a
/// next: line; returns the output.
fn no_args(dir: &Path, agent: Option<&str>) -> String {
    let out = clan_in(dir, &[], agent);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(words(&text) <= 120, "{} words:\n{text}", words(&text));
    assert!(text.contains("\nnext: "), "{text}");
    text
}

#[test]
fn no_args_says_where_you_stand_within_budget() {
    // Outside git.
    let lone = tempfile::tempdir().unwrap();
    let text = no_args(lone.path(), None);
    assert!(text.contains("not in a git repo"), "{text}");

    // A git repo with no session.
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("calc");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let text = no_args(&repo, None);
    assert!(text.contains("no clan sync session"), "{text}");
    assert!(text.contains("next: clan start"), "{text}");
    assert!(text.contains("clan join <ticket>"), "{text}");
    assert!(text.contains("clan help human"), "{text}");

    // Two tasks, one ready for clan-sai-a.
    for (id, needs) in [("T1", "none"), ("T2", "T1")] {
        let out = clan_in(
            &repo,
            &[
                "task",
                "new",
                id,
                "Parse",
                "--brief",
                "b",
                "--needs",
                needs,
                "--agent",
                "clan-shrey",
            ],
            None,
        );
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(stdout(&out).contains("local only"), "{}", stdout(&out));
    }

    // Joined on this laptop, not running.
    let home = repo.join(".git").join("clan-sync");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("session2.json"), r#"{"v":2,"me":"shrey"}"#).unwrap();
    let text = no_args(&repo, None);
    assert!(text.contains("joined as shrey, not running"), "{text}");
    assert!(text.contains("next: clan start"), "{text}");

    // Running (a live pid, a fresh status), no CLAN_AGENT: the main clone's
    // agent is the lead, clan-shrey.
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let status = serde_json::json!({"v": 2, "at": at, "pid": std::process::id(), "me": "shrey",
        "leader": "sai", "members": ["sai", "shrey"], "seats": {}});
    std::fs::write(home.join("status.json"), status.to_string()).unwrap();
    let text = no_args(&repo, None);
    assert!(text.contains("running (leader sai, 2 members)"), "{text}");
    assert!(
        text.contains("you: clan-shrey (from the lead of this clone)"),
        "{text}"
    );

    // Running, an agent id, a task ready for it.
    let text = no_args(&repo, Some("clan-shrey-a"));
    assert!(
        text.contains("you: clan-shrey-a (from CLAN_AGENT)"),
        "{text}"
    );
    assert!(text.contains("1 ready for you"), "{text}");
    assert!(text.contains("next: clan task claim T1"), "{text}");
    let out = clan_in(&repo, &["next"], Some("clan-shrey-a"));
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).starts_with("next: clan task claim T1"));
}

#[test]
fn every_help_topic_fits_its_budget() {
    let d = tempfile::tempdir().unwrap();
    let index = stdout(&clan_in(d.path(), &["help"], None));
    assert!(words(&index) <= 120, "{index}");
    let topics: Vec<&str> = index
        .lines()
        .skip(1)
        .filter_map(|l| l.strip_prefix("  "))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert_eq!(
        topics,
        ["start", "lead", "loop", "task", "sync", "files", "parallel", "view", "human", "rules"]
    );
    for t in topics {
        let out = clan_in(d.path(), &["help", t], None);
        assert!(out.status.success());
        let text = stdout(&out);
        assert!(words(&text) <= 200, "clan help {t}: {} words", words(&text));
        assert!(
            text.trim_end()
                .lines()
                .last()
                .unwrap()
                .starts_with("next: "),
            "{t}"
        );
    }
    // `clan help <command>` is still the command's help.
    let out = clan_in(d.path(), &["help", "create"], None);
    assert!(
        stdout(&out).contains("Usage: clan create"),
        "{}",
        stdout(&out)
    );
    // agent-help, for old prompts: short and pointing at the guide.
    let text = stdout(&clan_in(d.path(), &["agent-help"], None));
    assert!(words(&text) <= 150, "agent-help: {} words", words(&text));
    assert!(text.contains("clan help <topic>"), "{text}");
}

#[test]
fn task_commands_answer_with_exit_codes() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path();
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let run = |args: &[&str], agent: Option<&str>| clan_in(repo, args, agent);
    let out = run(
        &["task", "new", "T1", "One", "--brief", "b"],
        Some("clan-sai"),
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    // No agent id: a usage error that says what to try.
    let out = run(&["task", "claim", "T1"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("try: export CLAN_AGENT="),
        "{}",
        stderr(&out)
    );
    // Unknown task: usage, with try:.
    let out = run(&["task", "claim", "T9"], Some("clan-sai-a"));
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("try: clan task list"),
        "{}",
        stderr(&out)
    );
    // Claim: yours (0); again: still yours (0); someone else: no (1).
    let out = run(&["task", "claim", "T1", "--json"], Some("clan-sai-a"));
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["live"], false);
    assert!(v["text"].as_str().unwrap().contains("nothing was sent"));
    assert_eq!(
        run(&["task", "claim", "T1"], Some("clan-sai-a"))
            .status
            .code(),
        Some(0)
    );
    let out = run(&["task", "claim", "T1"], Some("clan-bob"));
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("take another"), "{}", stdout(&out));
    // Only the holder finishes; done twice is still done.
    assert_eq!(
        run(&["task", "done", "T1", "-m", "x"], Some("clan-bob"))
            .status
            .code(),
        Some(1)
    );
    let out = run(
        &["task", "done", "T1", "-m", "built it"],
        Some("clan-sai-a"),
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("T1 is done, by you."));
    assert_eq!(
        run(&["task", "done", "T1", "-m", "x"], Some("clan-sai-a"))
            .status
            .code(),
        Some(0)
    );
    // A message lands in the task file; the recipient's inbox shows it.
    let out = run(
        &["msg", "clan-bob", "thanks", "--task", "T1"],
        Some("clan-sai-a"),
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("msg_clan-sai-a_001"));
    let inbox = stdout(&run(&["inbox", "clan-bob", "--peek"], None));
    assert!(inbox.contains("message from clan-sai-a"), "{inbox}");
    let v: serde_json::Value = serde_json::from_str(&stdout(&run(
        &["inbox", "clan-bob", "--peek", "--json"],
        None,
    )))
    .unwrap();
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "message" && i["key"] == "msg_clan-sai-a_001"),
        "{v}"
    );
    let v: serde_json::Value =
        serde_json::from_str(&stdout(&run(&["task", "list", "--json"], Some("clan-bob")))).unwrap();
    assert_eq!(v[0]["task"], "T1");
    assert_eq!(v[0]["status"], "done");
    let show = stdout(&run(&["task", "show", "T1"], None));
    assert!(show.contains("clan-sai-a built T1: built it"), "{show}");
    // No session: start or join one.
    let out = run(&["next"], Some("clan-sai-a"));
    assert!(
        stdout(&out).contains("next: clan start"),
        "{}",
        stdout(&out)
    );
    // In a running session with nothing left: clan next exits 1, says how to wait.
    let home = repo.join(".git").join("clan-sync");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("session2.json"), r#"{"v":2,"me":"sai"}"#).unwrap();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let status = serde_json::json!({"v": 2, "at": at, "pid": std::process::id(), "seats": {}});
    std::fs::write(home.join("status.json"), status.to_string()).unwrap();
    let out = run(&["next"], Some("clan-sai-a"));
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(stdout(&out).contains("--wait"));
}

#[test]
fn inbox_defaults_to_clan_agent_and_takes_a_path_first() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let st = state.path().join("seen.json");
    let run = |args: &[&str], agent: Option<&str>| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_clan"));
        c.args(args)
            .current_dir(dir.path())
            .env("CLAN_NO_BANNER", "1")
            .env_remove("CLAN_AGENT");
        if let Some(a) = agent {
            c.env("CLAN_AGENT", a);
        }
        c.output().unwrap()
    };
    let st = st.to_str().unwrap();
    // no id anywhere: a usage error (2) that says how to give one
    let out = run(&["inbox", ".", "--state", st], None);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("try: clan inbox clan-"),
        "{}",
        stderr(&out)
    );
    // `.` is a path, not an agent id; the id comes from CLAN_AGENT
    let out = run(&["inbox", ".", "--state", st], Some("clan-sai-a"));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("for clan-sai-a"), "{}", stdout(&out));
}
