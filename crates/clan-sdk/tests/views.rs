// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A real task file (`fixtures/T20.clan`, from a multi-agent run) rendered
//! with the built-in `task` template, then shown the way the viewer shows it.
//!
//! Set CLAN_VIEW_OUT=<dir> to also write the page there (`T20.html`), e.g. to
//! screenshot it with a headless browser.

use clan_sdk::{template, view, ClanFile};

const T20: &[u8] = include_bytes!("fixtures/T20.clan");

fn rendered() -> ClanFile {
    let clan = ClanFile::from_bytes(T20.to_vec()).unwrap();
    let tpl = template::builtin("task").unwrap();
    ClanFile::from_bytes(
        template::apply(&clan, &tpl)
            .unwrap()
            .expect("first render writes"),
    )
    .unwrap()
}

/// The object injected as `window.__CLAN__`.
fn injected(page: &str) -> serde_json::Value {
    let marker = "<script>window.__CLAN__ = ";
    let start = page.find(marker).expect("injected") + marker.len();
    let end = start + page[start..].find(";</script>").unwrap();
    serde_json::from_str(&page[start..end]).unwrap()
}

#[test]
fn t20_renders_with_the_task_template_and_shows_as_the_viewer_does() {
    let original = ClanFile::from_bytes(T20.to_vec()).unwrap();
    let out = rendered();

    // Render-time fields are filled, live bindings are kept in the file.
    let html = out.read_entry_string("human/index.html").unwrap();
    assert!(
        html.contains(r#"<span id="title">format_vars</span>"#),
        "{html}"
    );
    assert!(html.contains("Per SPEC.md Round 2: variables, then user functions as name(a, b)."));
    assert!(html.contains("{{status}}") && html.contains("{{owner}}"));

    // Shown as the viewer shows it: bindings resolved from shared/data.yaml...
    let page = view::page(&out).unwrap();
    assert!(!page.contains("{{"), "every binding resolves");
    assert!(page.contains(r#"<span class="id">T20</span>"#));
    assert!(page.contains(r#"<span class="status" id="status">done</span>"#));
    assert!(page.contains(r#"<span id="owner">shrey-c</span>"#));
    assert!(page.contains("<code>calc/format.py</code>"));
    // ... and the data and the whole decision chain injected for the script.
    let clan = injected(&page);
    assert_eq!(clan["data"]["owner"], "shrey-c");
    assert!(clan["data"]["msg_shrey-b_001"]
        .as_str()
        .unwrap()
        .contains("to:claude-shrey"));
    let decisions = clan["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 8);
    assert_eq!(
        decisions[0]["action"],
        "re-marked T20 done after claim race"
    );
    assert_eq!(decisions[7]["agent"], "claude-shrey");
    assert_eq!(decisions[0]["id"], "d_01MAFBMNDQM2NYBK13AXR1XGJE");

    // Nothing else in the file changed: the chain and data are byte-identical,
    // and the newer writer's manifest fields survive.
    for member in [
        "agent/decision-chain.yaml",
        "shared/data.yaml",
        "agent/context.md",
    ] {
        assert_eq!(
            out.read_entry(member).unwrap(),
            original.read_entry(member).unwrap()
        );
    }
    let manifest = out.read_entry_string("manifest.yaml").unwrap();
    assert!(
        manifest.contains("document_id: 4fe20a58-59b8-429f-bbb4-73ccf6013cfc"),
        "{manifest}"
    );
    assert!(manifest.contains("clan_version_minor: 2"));
    assert!(manifest.contains("source: template:task"));
    assert!(clan_sdk::validate(&out).is_valid());

    if let Some(dir) = std::env::var_os("CLAN_VIEW_OUT") {
        std::fs::write(std::path::Path::new(&dir).join("T20.html"), &page).unwrap();
    }
}

#[test]
fn t20_rerender_is_byte_identical() {
    let out = rendered();
    let tpl = template::builtin("task").unwrap();
    assert!(template::apply(&out, &tpl).unwrap().is_none());
    // And the render-time output itself is deterministic.
    assert_eq!(
        rendered().read_entry("human/index.html").unwrap(),
        out.read_entry("human/index.html").unwrap()
    );
}
