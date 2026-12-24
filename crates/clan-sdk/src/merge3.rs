// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Three-way merge of two concurrent edits of one file (spec §24.5).
//!
//! `clan fork` / `clan merge` keep parallel agents apart by giving each its
//! own branch file. Version control needs the other case: two writers changed
//! the *same* file, and git hands over the common ancestor, our version and
//! theirs. [`merge3`] folds both edits together, member by member, so nothing
//! either side wrote is lost:
//!
//! - YAML/JSON members merge key by key, recursively;
//! - decision logs, and the conflicts in `merge-report.yaml`, are unioned;
//! - any other member merges only if one side left it untouched.
//!
//! A key both sides changed to different values keeps ours and is recorded in
//! `merge-report.yaml` with theirs as the loser, as `clan merge` does
//! (spec §24.4); it is settled the same way (spec §25).
//!
//! The merge reads raw YAML values, never this SDK's typed models, so fields
//! written by newer CLAN versions pass through untouched. A clean merge is
//! deterministic and symmetric: swapping ours and theirs gives the same bytes,
//! so every machine that performs it ends up with the same file.

use std::collections::BTreeSet;
use std::io::{Cursor, Write};

use serde_yaml::{Mapping, Value};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::container::{ClanFile, MANIFEST_PATH};
use crate::error::{Error, Result};
use crate::hash::sha256_prefixed;
use crate::merge::{ConflictValue, MergeConflict, MERGE_REPORT_PATH};

const CHAIN_PATH: &str = "agent/decision-chain.yaml";
const DATA_PATH: &str = "shared/data.yaml";

/// The result of a [`merge3`].
#[derive(Debug)]
pub struct Merge3Outcome {
    pub bytes: Vec<u8>,
    /// Values both sides changed differently. Ours was kept; each is also
    /// recorded in the output's `merge-report.yaml`. Empty for a clean merge.
    pub conflicts: Vec<MergeConflict>,
}

type Entries = Vec<(String, Vec<u8>)>;

struct Ctx {
    ours: String,
    theirs: String,
    appended: BTreeSet<String>,
    conflicts: Vec<MergeConflict>,
}

impl Ctx {
    fn contest(&mut self, key: String, ours: Option<&Value>, theirs: Option<&Value>) {
        let json = |v: Option<&Value>| {
            v.and_then(|v| serde_json::to_value(v).ok())
                .unwrap_or(serde_json::Value::Null)
        };
        self.conflicts.push(MergeConflict {
            suggestion: Some(format!(
                "both edits changed '{key}' at the same time; ours was kept — settle it with clan patch-data"
            )),
            key,
            winner: ConflictValue {
                value: json(ours),
                agent: self.ours.clone(),
                policy: Some("three-way".into()),
            },
            losers: vec![ConflictValue {
                value: json(theirs),
                agent: self.theirs.clone(),
                policy: None,
            }],
        });
    }
}

/// Merge `ours` and `theirs`, two edits of the same file made from `base`.
/// `base` is `None` when both sides created the file independently.
pub fn merge3(
    base: Option<&ClanFile>,
    ours: &ClanFile,
    theirs: &ClanFile,
) -> Result<Merge3Outcome> {
    let clean = |bytes: &[u8]| {
        Ok(Merge3Outcome {
            bytes: bytes.to_vec(),
            conflicts: Vec::new(),
        })
    };
    if ours.raw_bytes() == theirs.raw_bytes() {
        return clean(ours.raw_bytes());
    }
    if let Some(b) = base {
        if b.raw_bytes() == ours.raw_bytes() {
            return clean(theirs.raw_bytes());
        }
        if b.raw_bytes() == theirs.raw_bytes() {
            return clean(ours.raw_bytes());
        }
    }

    let b_entries = match base {
        Some(b) => b.read_all_entries()?,
        None => Vec::new(),
    };
    let o_entries = ours.read_all_entries()?;
    let t_entries = theirs.read_all_entries()?;
    let b_chain = parse(get(&b_entries, CHAIN_PATH));

    let mut ctx = Ctx {
        ours: author(&b_chain, &parse(get(&o_entries, CHAIN_PATH)))
            .unwrap_or_else(|| "ours".into()),
        theirs: author(&b_chain, &parse(get(&t_entries, CHAIN_PATH)))
            .unwrap_or_else(|| "theirs".into()),
        appended: appended_keys(&parse(get(&o_entries, MANIFEST_PATH)))
            .union(&appended_keys(&parse(get(&t_entries, MANIFEST_PATH))))
            .cloned()
            .collect(),
        conflicts: Vec::new(),
    };

    // Canonical member order: the base's, then any new paths sorted.
    let mut order: Vec<String> = b_entries
        .iter()
        .map(|(p, _)| p.clone())
        .filter(|p| p != MANIFEST_PATH)
        .collect();
    let new: BTreeSet<String> = o_entries
        .iter()
        .chain(&t_entries)
        .map(|(p, _)| p.clone())
        .filter(|p| p != MANIFEST_PATH && !order.contains(p))
        .collect();
    order.extend(new);

    let mut out: Entries = Vec::new();
    for path in order.iter().filter(|p| *p != MERGE_REPORT_PATH) {
        let (b, o, t) = (
            get(&b_entries, path),
            get(&o_entries, path),
            get(&t_entries, path),
        );
        if let Some(bytes) = merge_member(path, b, o, t, &mut ctx)? {
            out.push((path.clone(), bytes));
        }
    }

    // The report goes last: it holds both sides' open conflicts plus ours.
    let report = merge_report(
        &parse(get(&b_entries, MERGE_REPORT_PATH)),
        &parse(get(&o_entries, MERGE_REPORT_PATH)),
        &parse(get(&t_entries, MERGE_REPORT_PATH)),
        &ctx.conflicts,
    )?;
    if let Some(bytes) = report {
        let at = order.iter().position(|p| p == MERGE_REPORT_PATH);
        match at {
            Some(i) if i <= out.len() => {
                out.insert(i.min(out.len()), (MERGE_REPORT_PATH.into(), bytes))
            }
            _ => out.push((MERGE_REPORT_PATH.into(), bytes)),
        }
    }

    let manifest = merge_manifest(
        &parse(get(&b_entries, MANIFEST_PATH)),
        &parse(get(&o_entries, MANIFEST_PATH)),
        &parse(get(&t_entries, MANIFEST_PATH)),
        ours,
        theirs,
        &out,
    )?;

    Ok(Merge3Outcome {
        bytes: write_zip(&manifest, &out)?,
        conflicts: ctx.conflicts,
    })
}

fn get<'a>(entries: &'a Entries, path: &str) -> Option<&'a [u8]> {
    entries
        .iter()
        .find(|(p, _)| p == path)
        .map(|(_, b)| b.as_slice())
}

fn parse(bytes: Option<&[u8]>) -> Option<Value> {
    bytes.and_then(|b| serde_yaml::from_slice(b).ok())
}

fn text(v: &Value) -> String {
    serde_yaml::to_string(v).unwrap_or_default()
}

/// The agent of the newest decision a side added since the base.
fn author(base: &Option<Value>, side: &Option<Value>) -> Option<String> {
    let seen: BTreeSet<String> = decisions(base).iter().map(identity).collect();
    decisions(side)
        .iter()
        .filter(|d| !seen.contains(&identity(d)))
        .max_by_key(|d| d.get("timestamp").and_then(Value::as_str).unwrap_or(""))
        .and_then(|d| d.get("agent").and_then(Value::as_str))
        .map(str::to_string)
}

fn decisions(chain: &Option<Value>) -> Vec<Value> {
    chain
        .as_ref()
        .and_then(|c| c.get("decisions"))
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
}

/// Data keys whose manifest policy is `append` (spec §24.3).
fn appended_keys(manifest: &Option<Value>) -> BTreeSet<String> {
    manifest
        .as_ref()
        .and_then(|m| m.get("merge_policies"))
        .and_then(|p| p.get("keys"))
        .and_then(Value::as_mapping)
        .map(|keys| {
            keys.iter()
                .filter(|(_, p)| p.as_str() == Some("append"))
                .filter_map(|(k, _)| k.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// An entry's identity in a list: its `id` when it has one (1.2+ decisions),
/// else its full content.
fn identity(v: &Value) -> String {
    match v.get("id").and_then(Value::as_str) {
        Some(id) => format!("id:{id}"),
        None => format!("content:{}", text(v)),
    }
}

fn merge_member(
    path: &str,
    b: Option<&[u8]>,
    o: Option<&[u8]>,
    t: Option<&[u8]>,
    ctx: &mut Ctx,
) -> Result<Option<Vec<u8>>> {
    if o == t {
        return Ok(o.map(<[u8]>::to_vec));
    }
    if o == b {
        return Ok(t.map(<[u8]>::to_vec));
    }
    if t == b {
        return Ok(o.map(<[u8]>::to_vec));
    }
    let is_chain =
        path == CHAIN_PATH || (path.starts_with("agents/") && path.ends_with("/decisions.yaml"));
    let is_json = path.ends_with(".json");
    let structured = is_json || path.ends_with(".yaml") || path.ends_with(".yml");
    if structured {
        if let (Some(ov), Some(tv)) = (parse(o), parse(t)) {
            let bv = parse(b);
            if b.is_none() || bv.is_some() {
                let merged = if is_chain {
                    merge_chain(bv.as_ref(), &ov, &tv)
                } else {
                    merge_doc(path, bv.as_ref(), &ov, &tv, ctx)
                };
                let bytes = if is_json {
                    let mut s = serde_json::to_string_pretty(&serde_json::to_value(&merged)?)?;
                    s.push('\n');
                    s.into_bytes()
                } else {
                    serde_yaml::to_string(&merged)?.into_bytes()
                };
                return Ok(Some(bytes));
            }
        }
    }
    // Both sides rewrote an opaque member (or one deleted what the other
    // changed): keep whichever exists, ours first, and record it.
    let describe = |x: Option<&[u8]>| {
        x.map(|x| Value::String(format!("{} bytes, {}", x.len(), sha256_prefixed(x))))
    };
    ctx.contest(path.to_string(), describe(o).as_ref(), describe(t).as_ref());
    Ok(o.or(t).map(<[u8]>::to_vec))
}

/// Merge a YAML/JSON document. Contested top-level keys are recorded under
/// their own name in `shared/data.yaml` (so `patch-data` settles them), and
/// as `<path>#<key>` elsewhere.
fn merge_doc(path: &str, b: Option<&Value>, o: &Value, t: &Value, ctx: &mut Ctx) -> Value {
    let label = |key: &str| {
        if path == DATA_PATH {
            key.to_string()
        } else {
            format!("{path}#{key}")
        }
    };
    match (o.as_mapping(), t.as_mapping()) {
        (Some(om), Some(tm)) => {
            let empty = Mapping::new();
            let bm = b.and_then(Value::as_mapping).unwrap_or(&empty);
            let mut out = Mapping::new();
            for key in key_order(bm, om, tm) {
                let name = key
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| text(&key));
                let append = path == DATA_PATH && ctx.appended.contains(&name);
                let (v, contested) = merge_value(bm.get(&key), om.get(&key), tm.get(&key), append);
                if contested {
                    ctx.contest(label(&name), om.get(&key), tm.get(&key));
                }
                if let Some(v) = v {
                    out.insert(key, v);
                }
            }
            Value::Mapping(out)
        }
        _ => {
            let (v, contested) = merge_value(b, Some(o), Some(t), false);
            if contested {
                ctx.contest(path.to_string(), Some(o), Some(t));
            }
            v.unwrap_or(Value::Null)
        }
    }
}

/// Base keys in base order, then new keys sorted: the same whichever side is ours.
fn key_order(b: &Mapping, o: &Mapping, t: &Mapping) -> Vec<Value> {
    let mut keys: Vec<Value> = b.keys().cloned().collect();
    let mut new: Vec<Value> = o
        .keys()
        .chain(t.keys())
        .filter(|k| !b.contains_key(*k))
        .cloned()
        .collect();
    new.sort_by_key(text);
    new.dedup();
    keys.extend(new);
    keys
}

/// Three-way merge of one value. Returns the merged value (`None` = absent)
/// and whether both sides changed it differently (ours is then kept).
fn merge_value(
    b: Option<&Value>,
    o: Option<&Value>,
    t: Option<&Value>,
    append: bool,
) -> (Option<Value>, bool) {
    if o == t {
        return (o.cloned(), false);
    }
    if o == b {
        return (t.cloned(), false);
    }
    if t == b {
        return (o.cloned(), false);
    }
    match (o, t) {
        (Some(Value::Mapping(om)), Some(Value::Mapping(tm))) => {
            let empty = Mapping::new();
            let bm = b.and_then(Value::as_mapping).unwrap_or(&empty);
            let mut out = Mapping::new();
            let mut contested = false;
            for key in key_order(bm, om, tm) {
                let (v, c) = merge_value(bm.get(&key), om.get(&key), tm.get(&key), false);
                contested |= c;
                if let Some(v) = v {
                    out.insert(key, v);
                }
            }
            (Some(Value::Mapping(out)), contested)
        }
        (Some(Value::Sequence(os)), Some(Value::Sequence(ts))) if append => {
            let empty = Vec::new();
            let bs = b.and_then(Value::as_sequence).unwrap_or(&empty);
            (Some(Value::Sequence(union(bs, os, ts))), false)
        }
        _ => (o.or(t).cloned(), true),
    }
}

/// Everything either side has, minus what either side removed from the base.
/// Ours' entries first, then theirs' new ones. Entries both sides changed are
/// merged in turn.
fn union(b: &[Value], o: &[Value], t: &[Value]) -> Vec<Value> {
    let ids = |s: &[Value]| s.iter().map(identity).collect::<BTreeSet<_>>();
    let (bi, oi, ti) = (ids(b), ids(o), ids(t));
    let find = |s: &[Value], id: &str| s.iter().find(|v| identity(v) == id).cloned();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for v in o.iter().chain(t) {
        let id = identity(v);
        if (bi.contains(&id) && !(oi.contains(&id) && ti.contains(&id))) || !seen.insert(id.clone())
        {
            continue;
        }
        let (bv, ov, tv) = (find(b, &id), find(o, &id), find(t, &id));
        let (merged, _) = merge_value(bv.as_ref(), ov.as_ref(), tv.as_ref(), false);
        out.extend(merged);
    }
    out
}

/// Decision logs: union of entries, newest first (spec §7).
fn merge_chain(b: Option<&Value>, o: &Value, t: &Value) -> Value {
    let seq = |v: Option<&Value>| {
        v.and_then(|v| v.get("decisions"))
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default()
    };
    let mut all = union(&seq(b), &seq(Some(o)), &seq(Some(t)));
    let stamp = |v: &Value| {
        v.get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    all.sort_by(|x, y| {
        stamp(y)
            .cmp(&stamp(x))
            .then_with(|| identity(x).cmp(&identity(y)))
    });

    // Any other top-level keys of the log merge like data.
    let mut out = match (o.as_mapping(), t.as_mapping()) {
        (Some(om), Some(tm)) => {
            let empty = Mapping::new();
            let bm = b.and_then(Value::as_mapping).unwrap_or(&empty);
            let mut out = Mapping::new();
            for key in key_order(bm, om, tm) {
                if key.as_str() == Some("decisions") {
                    out.insert(key, Value::Null);
                    continue;
                }
                if let (Some(v), _) = merge_value(bm.get(&key), om.get(&key), tm.get(&key), false) {
                    out.insert(key, v);
                }
            }
            out
        }
        _ => Mapping::new(),
    };
    out.insert("decisions".into(), Value::Sequence(all));
    Value::Mapping(out)
}

/// The merged `merge-report.yaml`: open conflicts from both sides (settled
/// ones stay settled) plus this merge's. `None` when there is nothing to report
/// and neither side had a report.
fn merge_report(
    b: &Option<Value>,
    o: &Option<Value>,
    t: &Option<Value>,
    new: &[MergeConflict],
) -> Result<Option<Vec<u8>>> {
    if o.is_none() && t.is_none() && new.is_empty() {
        return Ok(None);
    }
    let seq = |v: &Option<Value>| {
        v.as_ref()
            .and_then(|v| v.get("conflicts"))
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default()
    };
    let mut conflicts = union(&seq(b), &seq(o), &seq(t));
    conflicts.sort_by_key(text);
    for c in new {
        let v = serde_yaml::to_value(c)?;
        if !conflicts.contains(&v) {
            conflicts.push(v);
        }
    }
    let mut out = o
        .as_ref()
        .or(t.as_ref())
        .and_then(Value::as_mapping)
        .cloned()
        .unwrap_or_default();
    let generated = |v: &Option<Value>| v.as_ref().and_then(|v| v.get("generated_by")).cloned();
    out.insert(
        "generated_by".into(),
        generated(o)
            .or_else(|| generated(t))
            .unwrap_or_else(|| format!("clan merge3 v{}", env!("CARGO_PKG_VERSION")).into()),
    );
    out.insert("unresolved".into(), Value::from(conflicts.len() as u64));
    out.insert("conflicts".into(), Value::Sequence(conflicts));
    Ok(Some(
        serde_yaml::to_string(&Value::Mapping(out))?.into_bytes(),
    ))
}

fn merge_manifest(
    b: &Option<Value>,
    o: &Option<Value>,
    t: &Option<Value>,
    ours: &ClanFile,
    theirs: &ClanFile,
    out: &Entries,
) -> Result<Value> {
    let bad = |side: &str| Error::Merge(format!("{side} has no readable manifest.yaml"));
    let om = o
        .as_ref()
        .and_then(Value::as_mapping)
        .ok_or_else(|| bad("ours"))?;
    let tm = t
        .as_ref()
        .and_then(Value::as_mapping)
        .ok_or_else(|| bad("theirs"))?;
    let empty = Mapping::new();
    let bm = b.as_ref().and_then(Value::as_mapping).unwrap_or(&empty);

    // Fields this function rebuilds; everything else merges like data.
    const REBUILT: [&str; 5] = ["id", "updated_at", "lineage", "files", "signature"];
    let mut m = Mapping::new();
    for key in key_order(bm, om, tm) {
        let name = key.as_str().unwrap_or("");
        if REBUILT.contains(&name) {
            m.insert(key, Value::Null);
            continue;
        }
        let (v, contested) = merge_value(bm.get(&key), om.get(&key), tm.get(&key), false);
        let v = if contested && name == "view" {
            merge_view(om.get(&key), tm.get(&key))
        } else {
            v
        };
        match v {
            Some(v) => {
                m.insert(key, v);
            }
            None => {
                m.remove(&key);
            }
        }
    }

    // Parents in a fixed order, so the result doesn't depend on who is "ours".
    let mut parents = [ours, theirs].map(|f| (f.sha256(), f.manifest().id.clone()));
    parents.sort();
    let mut seed = Sha256::new();
    for (sha, _) in &parents {
        seed.update(sha.as_bytes());
    }
    let digest = seed.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    let id = uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string();

    let stamp = |m: &Mapping| {
        m.get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let updated = std::cmp::max(stamp(om), stamp(tm));

    let mut lineage = Mapping::new();
    lineage.insert("parent_id".into(), parents[0].1.clone().into());
    lineage.insert(
        "parent_uri".into(),
        format!("file:///unknown/{}.clan", parents[0].1).into(),
    );
    lineage.insert("parent_sha256".into(), parents[0].0.clone().into());
    lineage.insert("delta".into(), "three-way merge of concurrent edits".into());
    lineage.insert(
        "parents".into(),
        Value::Sequence(
            parents
                .iter()
                .map(|(sha, id)| {
                    let mut p = Mapping::new();
                    p.insert("id".into(), id.clone().into());
                    p.insert("sha256".into(), sha.clone().into());
                    Value::Mapping(p)
                })
                .collect(),
        ),
    );
    lineage.insert("merge".into(), true.into());

    // File registry: one entry per member actually written, with fresh digests.
    let reg = |m: &Mapping| {
        m.get("files")
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default()
    };
    let (bf, of, tf) = (reg(bm), reg(om), reg(tm));
    let path_of = |e: &Value| {
        e.get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let entry_for = |s: &[Value], p: &str| {
        s.iter().find(|e| path_of(e) == p).map(|e| {
            let mut e = e.clone();
            if let Some(map) = e.as_mapping_mut() {
                map.remove("sha256");
            }
            e
        })
    };
    let mut paths: Vec<String> = bf.iter().map(path_of).collect();
    let mut new: Vec<String> = of
        .iter()
        .chain(&tf)
        .map(path_of)
        .filter(|p| !paths.contains(p))
        .collect();
    new.sort();
    new.dedup();
    paths.extend(new);
    let mut files = Vec::new();
    for p in paths {
        let Some((_, bytes)) = out.iter().find(|(q, _)| *q == p) else {
            continue;
        };
        let (bv, ov, tv) = (entry_for(&bf, &p), entry_for(&of, &p), entry_for(&tf, &p));
        let Some(Value::Mapping(mut e)) =
            merge_value(bv.as_ref(), ov.as_ref(), tv.as_ref(), false).0
        else {
            continue;
        };
        e.insert("sha256".into(), sha256_prefixed(bytes).into());
        files.push(Value::Mapping(e));
    }
    // Members written but never registered (e.g. a new merge report).
    if out.iter().any(|(p, _)| p == MERGE_REPORT_PATH)
        && !files.iter().any(|e| path_of(e) == MERGE_REPORT_PATH)
    {
        let bytes = &out
            .iter()
            .find(|(p, _)| p == MERGE_REPORT_PATH)
            .expect("checked")
            .1;
        let mut e = Mapping::new();
        e.insert("id".into(), "merge-report".into());
        e.insert("path".into(), MERGE_REPORT_PATH.into());
        e.insert("role".into(), "merge-report".into());
        e.insert("type".into(), "application/yaml".into());
        e.insert("sha256".into(), sha256_prefixed(bytes).into());
        files.push(Value::Mapping(e));
    }

    m.insert("id".into(), id.into());
    m.insert("updated_at".into(), updated.into());
    m.insert("lineage".into(), Value::Mapping(lineage));
    m.insert("files".into(), Value::Sequence(files));
    // A merged file is signed by nobody: neither side's signature covers it.
    m.remove("signature");
    Ok(Value::Mapping(m))
}

/// Both sides changed the view state: a flag set on either side stays set.
fn merge_view(o: Option<&Value>, t: Option<&Value>) -> Option<Value> {
    let (Some(Value::Mapping(om)), Some(Value::Mapping(tm))) = (o, t) else {
        return o.or(t).cloned();
    };
    let mut out = om.clone();
    for (k, tv) in tm {
        match (out.get(k), tv) {
            (Some(Value::Bool(a)), Value::Bool(b)) => {
                let v = *a || *b;
                out.insert(k.clone(), v.into());
            }
            (None, _) => {
                out.insert(k.clone(), tv.clone());
            }
            _ => {}
        }
    }
    Some(Value::Mapping(out))
}

/// Same layout as [`crate::container::ClanBuilder`]: manifest first, deflated.
fn write_zip(manifest: &Value, entries: &Entries) -> Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file(MANIFEST_PATH, options)?;
        zip.write_all(serde_yaml::to_string(manifest)?.as_bytes())?;
        for (path, bytes) in entries {
            zip.start_file(path.as_str(), options)?;
            zip.write_all(bytes)?;
        }
        zip.finish()?;
    }
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::create::{create, CreateOptions};
    use crate::pack::{patch_context, patch_data, patch_decision, DecisionEntry};
    use serde_json::json;

    fn root() -> ClanFile {
        let bytes = create(CreateOptions {
            title: "Three-way".into(),
            brief: "test brief".into(),
            document_type: None,
            no_render: false,
            schema: None,
        })
        .unwrap();
        let base = ClanFile::from_bytes(bytes).unwrap();
        data(
            &base,
            json!({"status": "open", "owner": "none", "config": {"a": 1, "b": 1}}),
        )
    }

    fn data(f: &ClanFile, patch: serde_json::Value) -> ClanFile {
        ClanFile::from_bytes(patch_data(f, &patch, None).unwrap()).unwrap()
    }

    fn decide(f: &ClanFile, agent: &str, action: &str) -> ClanFile {
        let entry = DecisionEntry {
            agent_name: agent.into(),
            model: None,
            action: action.into(),
            rationale: "because".into(),
            pinned: false,
            fields_changed: None,
        };
        ClanFile::from_bytes(patch_decision(f, entry, None).unwrap()).unwrap()
    }

    fn data_of(f: &[u8]) -> Value {
        let f = ClanFile::from_bytes(f.to_vec()).unwrap();
        serde_yaml::from_slice(&f.read_entry(DATA_PATH).unwrap()).unwrap()
    }

    fn actions(f: &[u8]) -> Vec<String> {
        let f = ClanFile::from_bytes(f.to_vec()).unwrap();
        let chain: Value = serde_yaml::from_slice(&f.read_entry(CHAIN_PATH).unwrap()).unwrap();
        decisions(&Some(chain))
            .iter()
            .map(|d| d["action"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn disjoint_edits_both_land_and_nothing_is_contested() {
        let base = root();
        let ours = decide(
            &data(&base, json!({"status": "claimed", "owner": "shrey-a"})),
            "shrey-a",
            "claimed",
        );
        let theirs = decide(
            &data(&base, json!({"question": "does .5 count?"})),
            "sai-b",
            "asked",
        );
        let out = merge3(Some(&base), &ours, &theirs).unwrap();
        assert!(out.conflicts.is_empty());
        let d = data_of(&out.bytes);
        assert_eq!(d["owner"], Value::from("shrey-a"));
        assert_eq!(d["question"], Value::from("does .5 count?"));
        let a = actions(&out.bytes);
        assert!(
            a.contains(&"claimed".to_string()) && a.contains(&"asked".to_string()),
            "{a:?}"
        );
        let merged = ClanFile::from_bytes(out.bytes).unwrap();
        assert!(
            crate::validate::validate(&merged).is_valid(),
            "merged file must validate"
        );
        assert!(!merged.has_entry(MERGE_REPORT_PATH));
    }

    #[test]
    fn decision_models_survive_and_one_decision_stays_one() {
        let base = root();
        let with_model = |f: &ClanFile, model: &str| {
            let entry = DecisionEntry {
                agent_name: "clan-shrey-a".into(),
                model: Some(model.into()),
                action: "built T20".into(),
                rationale: "because".into(),
                pinned: false,
                fields_changed: None,
            };
            ClanFile::from_bytes(patch_decision(f, entry, None).unwrap()).unwrap()
        };
        // One side records a decision with a model; the other writes data.
        let ours = with_model(&base, "claude-opus-4-1");
        let theirs = decide(&base, "sai-b", "asked");
        let out = merge3(Some(&base), &ours, &theirs).unwrap();
        let merged = ClanFile::from_bytes(out.bytes).unwrap();
        let chain: Value = serde_yaml::from_slice(&merged.read_entry(CHAIN_PATH).unwrap()).unwrap();
        let built: Vec<_> = decisions(&Some(chain))
            .into_iter()
            .filter(|d| d["action"].as_str() == Some("built T20"))
            .collect();
        assert_eq!(built.len(), 1);
        assert_eq!(built[0]["model"], Value::from("claude-opus-4-1"));

        // The same decision on both sides (one copy synced to the other) is
        // one entry: the model is part of its content, identical in both.
        let later = data(&ours, json!({"q": 1}));
        let both = merge3(Some(&base), &ours, &later).unwrap();
        let a = actions(&both.bytes);
        assert_eq!(a.iter().filter(|x| *x == "built T20").count(), 1, "{a:?}");
    }

    #[test]
    fn clean_merge_is_symmetric() {
        let base = root();
        let ours = decide(
            &data(&base, json!({"x": 1, "config": {"a": 2}})),
            "a",
            "did x",
        );
        let theirs = decide(
            &data(&base, json!({"y": 2, "config": {"b": 3}})),
            "b",
            "did y",
        );
        let one = merge3(Some(&base), &ours, &theirs).unwrap();
        let two = merge3(Some(&base), &theirs, &ours).unwrap();
        assert_eq!(
            one.bytes, two.bytes,
            "swapping sides must give identical bytes"
        );
        let d = data_of(&one.bytes);
        assert_eq!(d["config"]["a"], Value::from(2));
        assert_eq!(d["config"]["b"], Value::from(3));
    }

    #[test]
    fn same_key_changed_differently_keeps_ours_and_records_theirs() {
        let base = root();
        let ours = decide(
            &data(&base, json!({"owner": "shrey-a"})),
            "shrey-a",
            "claimed",
        );
        let theirs = decide(&data(&base, json!({"owner": "sai-b"})), "sai-b", "claimed");
        let out = merge3(Some(&base), &ours, &theirs).unwrap();
        assert_eq!(out.conflicts.len(), 1);
        let c = &out.conflicts[0];
        assert_eq!(c.key, "owner");
        assert_eq!(
            (c.winner.agent.as_str(), c.losers[0].agent.as_str()),
            ("shrey-a", "sai-b")
        );
        assert_eq!(data_of(&out.bytes)["owner"], Value::from("shrey-a"));
        let merged = ClanFile::from_bytes(out.bytes).unwrap();
        let report: Value =
            serde_yaml::from_slice(&merged.read_entry(MERGE_REPORT_PATH).unwrap()).unwrap();
        assert_eq!(report["unresolved"], Value::from(1));

        // Settling it the usual way (spec §25) clears the report.
        let settled = data(&merged, json!({"owner": "sai-b"}));
        let report: Value =
            serde_yaml::from_slice(&settled.read_entry(MERGE_REPORT_PATH).unwrap()).unwrap();
        assert_eq!(report["unresolved"], Value::from(0));
    }

    #[test]
    fn same_change_on_both_sides_is_not_a_conflict() {
        let base = root();
        let ours = data(&base, json!({"status": "done"}));
        let theirs = data(&base, json!({"status": "done", "extra": true}));
        let out = merge3(Some(&base), &ours, &theirs).unwrap();
        assert!(out.conflicts.is_empty());
        assert_eq!(data_of(&out.bytes)["extra"], Value::Bool(true));
    }

    #[test]
    fn deletion_on_one_side_wins_over_no_change() {
        let base = root();
        let ours = data(&base, json!({"owner": null}));
        let theirs = data(&base, json!({"note": "hi"}));
        let out = merge3(Some(&base), &ours, &theirs).unwrap();
        let d = data_of(&out.bytes);
        assert!(d.get("owner").is_none(), "{d:?}");
        assert_eq!(d["note"], Value::from("hi"));
    }

    #[test]
    fn opaque_member_rewritten_by_both_is_contested() {
        let base = root();
        let ours = ClanFile::from_bytes(patch_context(&base, "ours", false).unwrap()).unwrap();
        let theirs = ClanFile::from_bytes(patch_context(&base, "theirs", false).unwrap()).unwrap();
        let out = merge3(Some(&base), &ours, &theirs).unwrap();
        assert_eq!(out.conflicts.len(), 1);
        assert_eq!(out.conflicts[0].key, "agent/context.md");
        let merged = ClanFile::from_bytes(out.bytes).unwrap();
        assert_eq!(
            merged.read_entry_string("agent/context.md").unwrap(),
            ours.read_entry_string("agent/context.md").unwrap()
        );
    }

    #[test]
    fn identical_or_one_sided_inputs_pass_through_byte_for_byte() {
        let base = root();
        let ours = data(&base, json!({"x": 1}));
        assert_eq!(
            merge3(Some(&base), &ours, &base).unwrap().bytes,
            ours.raw_bytes()
        );
        assert_eq!(
            merge3(Some(&base), &base, &ours).unwrap().bytes,
            ours.raw_bytes()
        );
        assert_eq!(
            merge3(Some(&base), &ours, &ours).unwrap().bytes,
            ours.raw_bytes()
        );
    }

    #[test]
    fn merged_file_has_two_parent_lineage_and_fresh_digests() {
        let base = root();
        let ours = data(&base, json!({"x": 1}));
        let theirs = data(&base, json!({"y": 1}));
        let merged =
            ClanFile::from_bytes(merge3(Some(&base), &ours, &theirs).unwrap().bytes).unwrap();
        let lineage = merged.manifest().lineage.as_ref().unwrap();
        assert!(lineage.merge);
        let ids: BTreeSet<_> = lineage.parents.iter().map(|p| p.id.clone()).collect();
        assert_eq!(
            ids,
            [ours.manifest().id.clone(), theirs.manifest().id.clone()].into()
        );
        for e in &merged.manifest().files {
            if merged.has_entry(&e.path) {
                assert_eq!(
                    e.sha256.as_deref(),
                    Some(sha256_prefixed(&merged.read_entry(&e.path).unwrap()).as_str()),
                    "{}",
                    e.path
                );
            }
        }
    }

    #[test]
    fn unknown_fields_from_newer_versions_survive() {
        let base = root();
        // Simulate a newer writer: extra manifest and decision fields.
        let bump = |f: &ClanFile, tag: &str| {
            let mut entries = f.read_all_entries().unwrap();
            let mut manifest: Value =
                serde_yaml::from_slice(&f.read_entry(MANIFEST_PATH).unwrap()).unwrap();
            manifest
                .as_mapping_mut()
                .unwrap()
                .insert("document_id".into(), "doc-1".into());
            let mut chain: Value =
                serde_yaml::from_slice(&f.read_entry(CHAIN_PATH).unwrap()).unwrap();
            let mut d = Mapping::new();
            for (k, v) in [
                ("id", format!("d_{tag}")),
                ("agent", tag.into()),
                ("action", tag.into()),
                ("rationale", "r".into()),
                ("timestamp", format!("2030-01-01T00:00:0{}Z", tag.len())),
                ("kind", "verdict".into()),
            ] {
                d.insert(k.into(), v.into());
            }
            chain["decisions"]
                .as_sequence_mut()
                .unwrap()
                .insert(0, Value::Mapping(d));
            entries.retain(|(p, _)| p != MANIFEST_PATH);
            for (p, b) in entries.iter_mut() {
                if p == CHAIN_PATH {
                    *b = serde_yaml::to_string(&chain).unwrap().into_bytes();
                }
            }
            ClanFile::from_bytes(write_zip(&manifest, &entries).unwrap()).unwrap()
        };
        let (ours, theirs) = (bump(&base, "ours"), bump(&base, "theirs!"));
        let out = merge3(Some(&base), &ours, &theirs).unwrap();
        let merged = ClanFile::from_bytes(out.bytes).unwrap();
        let manifest: Value =
            serde_yaml::from_slice(&merged.read_entry(MANIFEST_PATH).unwrap()).unwrap();
        assert_eq!(manifest["document_id"], Value::from("doc-1"));
        let chain: Value = serde_yaml::from_slice(&merged.read_entry(CHAIN_PATH).unwrap()).unwrap();
        let kinds: Vec<_> = decisions(&Some(chain))
            .iter()
            .filter_map(|d| d.get("kind").cloned())
            .collect();
        assert_eq!(kinds.len(), 2, "both sides' extra decision fields survive");
    }

    #[test]
    fn append_policy_unions_lists() {
        let mut base_manifest: Value =
            serde_yaml::from_slice(&root().read_entry(MANIFEST_PATH).unwrap()).unwrap();
        let mut keys = Mapping::new();
        keys.insert("findings".into(), "append".into());
        let mut policies = Mapping::new();
        policies.insert("keys".into(), Value::Mapping(keys));
        base_manifest
            .as_mapping_mut()
            .unwrap()
            .insert("merge_policies".into(), Value::Mapping(policies));
        let r = root();
        let mut entries = r.read_all_entries().unwrap();
        entries.retain(|(p, _)| p != MANIFEST_PATH);
        let base = data(
            &ClanFile::from_bytes(write_zip(&base_manifest, &entries).unwrap()).unwrap(),
            json!({"findings": ["f0"]}),
        );
        let ours = data(&base, json!({"findings": ["f0", "f1"]}));
        let theirs = data(&base, json!({"findings": ["f0", "f2"]}));
        let out = merge3(Some(&base), &ours, &theirs).unwrap();
        assert!(out.conflicts.is_empty());
        assert_eq!(
            data_of(&out.bytes)["findings"],
            serde_yaml::from_str::<Value>("[f0, f1, f2]").unwrap()
        );
    }

    #[test]
    fn both_created_without_base_merges_disjoint_data() {
        let base = root();
        let ours = data(&base, json!({"x": 1}));
        let theirs = data(&base, json!({"y": 2}));
        let out = merge3(None, &ours, &theirs).unwrap();
        let d = data_of(&out.bytes);
        assert_eq!(
            (d["x"].clone(), d["y"].clone()),
            (Value::from(1), Value::from(2))
        );
    }
}
