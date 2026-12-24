// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Clan agents: which person an agent id acts for (spec §24.6).
//!
//! The convention for the agents working in a shared repository:
//!
//! - `clan-<person>` is a person's **lead** clan agent;
//! - `clan-<person>-<letter>` are that person's **worker** clan agents;
//! - plain `<person>` is the person acting directly.
//!
//! Older ids map to the same person: `claude-<person>` (an old lead) and
//! `<person>-<letter>` (an old worker). The `task` template's `person()`
//! applies the same rule, so its colours agree with `clan board`.

/// What an agent id is, by the naming convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `clan-<person>` (or the older `claude-<person>`).
    Lead,
    /// `clan-<person>-<letter>` (or the older `<person>-<letter>`).
    Worker,
    /// `<person>`: the human acting directly.
    Person,
}

/// Tools that record decisions under their own id; they act for no person.
pub const TOOLS: &[&str] = &["clan-merge"];

fn lead_prefix(agent: &str) -> Option<&str> {
    agent
        .strip_prefix("clan-")
        .or_else(|| agent.strip_prefix("claude-"))
}

/// `<rest>` of `<rest>-<x>` when `<x>` is one lower-case letter or digit.
fn worker_base(id: &str) -> Option<&str> {
    let (base, tail) = id.rsplit_once('-')?;
    let mut chars = tail.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_lowercase() || c.is_ascii_digit() => Some(base),
        _ => None,
    }
}

/// The person an agent id acts for: `clan-shrey`, `clan-shrey-a`,
/// `claude-shrey`, `shrey-a` and `shrey` all give `shrey`.
pub fn person(agent: &str) -> &str {
    let id = lead_prefix(agent).unwrap_or(agent);
    worker_base(id).unwrap_or(id)
}

/// The role an agent id has by the naming convention.
pub fn role(agent: &str) -> Role {
    match lead_prefix(agent) {
        Some(rest) if worker_base(rest).is_some() => Role::Worker,
        Some(_) => Role::Lead,
        None if worker_base(agent).is_some() => Role::Worker,
        None => Role::Person,
    }
}

/// True for an id a tool records under (e.g. `clan-merge`), not an agent.
pub fn is_tool(agent: &str) -> bool {
    TOOLS.contains(&agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_and_old_ids_map_to_the_same_person() {
        for id in [
            "clan-shrey",
            "clan-shrey-a",
            "clan-shrey-3",
            "claude-shrey",
            "shrey-c",
            "shrey",
        ] {
            assert_eq!(person(id), "shrey", "{id}");
        }
        assert_eq!(person("clan-sai-b"), "sai");
        assert_eq!(person("sai-b"), "sai");
        // Hyphenated names keep their hyphen; only one trailing letter goes.
        assert_eq!(person("clan-mary-jane"), "mary-jane");
        assert_eq!(person("clan-mary-jane-b"), "mary-jane");
        assert_eq!(person("bob-AB"), "bob-AB");
    }

    #[test]
    fn roles() {
        assert_eq!(role("clan-shrey"), Role::Lead);
        assert_eq!(role("claude-shrey"), Role::Lead);
        assert_eq!(role("clan-shrey-a"), Role::Worker);
        assert_eq!(role("shrey-a"), Role::Worker);
        assert_eq!(role("shrey"), Role::Person);
        assert!(is_tool("clan-merge") && !is_tool("clan-shrey"));
    }
}
