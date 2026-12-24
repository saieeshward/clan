// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `agent/decision-chain.yaml` model (spec §7).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The ordered decision log. Newest entries first.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DecisionChain {
    #[serde(default)]
    pub decisions: Vec<Decision>,
}

/// A single agent decision entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Decision {
    pub agent: String,
    /// The model the agent ran on (e.g. `claude-opus-4-1`), when it is known.
    /// Optional and omitted when unset, so files written without it are
    /// unchanged (spec §7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub action: String,
    pub rationale: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields_changed: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    #[serde(rename = "trace-ref", default, skip_serializing_if = "Option::is_none")]
    pub trace_ref: Option<TraceRef>,
    /// Fields this SDK does not know, such as the `id` newer writers add.
    /// Kept as they are, so rewriting a chain never drops them.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_yaml::Value>,
}

/// Reference to full context held in an external store (spec §13).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceRef {
    pub store: String,
    pub entry: String,
    #[serde(rename = "content-hash")]
    pub content_hash: String,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl DecisionChain {
    pub fn from_yaml(bytes: &[u8]) -> crate::Result<Self> {
        Ok(serde_yaml::from_slice(bytes)?)
    }

    pub fn to_yaml(&self) -> crate::Result<Vec<u8>> {
        Ok(serde_yaml::to_string(self)?.into_bytes())
    }

    /// Prepend a new decision (newest-first ordering).
    pub fn prepend(&mut self, decision: Decision) {
        self.decisions.insert(0, decision);
    }
}

impl Decision {
    /// A minimal decision with required fields populated.
    pub fn new(
        agent: impl Into<String>,
        action: impl Into<String>,
        rationale: impl Into<String>,
        timestamp: impl Into<String>,
    ) -> Self {
        Self {
            agent: agent.into(),
            model: None,
            version: None,
            action: action.into(),
            rationale: rationale.into(),
            timestamp: timestamp.into(),
            fields_changed: Vec::new(),
            pinned: false,
            trace_ref: None,
            extra: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_round_trips_and_is_omitted_when_unset() {
        let mut d = Decision::new("clan-shrey-a", "claimed T20", "", "2026-12-22T17:07:22Z");
        let mut chain = DecisionChain::default();
        chain.prepend(d.clone());
        let plain = String::from_utf8(chain.to_yaml().unwrap()).unwrap();
        assert!(!plain.contains("model"), "unset model is omitted: {plain}");

        d.model = Some("claude-opus-4-1".into());
        chain.prepend(d);
        let yaml = chain.to_yaml().unwrap();
        let back = DecisionChain::from_yaml(&yaml).unwrap();
        assert_eq!(back.decisions[0].model.as_deref(), Some("claude-opus-4-1"));
        assert_eq!(back.decisions[1].model, None);
        assert_eq!(back.to_yaml().unwrap(), yaml, "re-serialising is lossless");
    }

    #[test]
    fn unknown_fields_survive_a_rewrite() {
        let src = b"decisions:\n- id: d_01\n  agent: shrey-c\n  action: built T20\n  rationale: ''\n  timestamp: '2026-12-22T17:07:39Z'\n  extra_list: [1, 2]\n";
        let chain = DecisionChain::from_yaml(src).unwrap();
        assert_eq!(
            chain.decisions[0].extra["id"],
            serde_yaml::Value::from("d_01")
        );
        let out = String::from_utf8(chain.to_yaml().unwrap()).unwrap();
        assert!(out.contains("id: d_01"), "{out}");
        assert!(out.contains("extra_list"), "{out}");
    }
}
