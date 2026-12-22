//! Check supplied readings and select the effects of stored follow proofs.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

use self::follow_effects::Change;
use super::WriteError;
use super::WriteError::Refused;

#[path = "../../next/follow_effects.rs"]
mod follow_effects;

pub(super) fn decide(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-follow-current" => {
            let [observed, live]: [Value; 2] = serde_json::from_str(request)?;
            for field in [
                "main tip",
                "synced tip",
                "unit tip",
                "rule pins",
                "ledger revision",
            ] {
                if observed[field] != live[field] {
                    return Ok(
                        json!({"stale":format!("the {field} changed after cargo style read it")}),
                    );
                }
            }
            Ok(json!({}))
        },
        "decide-follow-proof" => {
            let (tip, claims, proof, anchors): (String, Vec<Value>, String, Value) =
                serde_json::from_str(request)?;
            let reading: Value = serde_json::from_str(&proof)?;
            let outcomes = reading["fields"]["outcomes"]["tuple"]
                .as_array()
                .ok_or_else(|| Refused("missing follow outcomes".into()))?;
            if reading["fields"]["tip"] != tip
                || claims.iter().map(|c| &c["finding_id"]).ne(outcomes
                    .iter()
                    .map(|o| &o["fields"]["finding"]["fields"]["finding_id"]))
            {
                return Ok(
                    json!({"stale":"the ledger read different follow candidates or a different tip"}),
                );
            }
            let mut issues = Vec::new();
            for (claim, outcome) in claims.iter().zip(outcomes) {
                let id = claim["finding_id"]
                    .as_str()
                    .ok_or_else(|| Refused("missing finding id".into()))?;
                let fields = &outcome["fields"];
                let removed_file = fields["declaration"].is_string();
                let stale = || json!({"stale":format!("the follow proof for {id} changed")});
                if !matches_claim(claim, outcome)? {
                    return Ok(stale());
                }
                if !removed_file {
                    if claim["anchor"]["status"] != "anchored" {
                        return Ok(
                            json!({"stale":"the follow outcome has no proved source anchor"}),
                        );
                    }
                    if !same_anchor(&claim["anchor"], &anchors[id]) {
                        return Ok(stale());
                    }
                }
                let state = &fields["finding"]["fields"]["state"];
                if state["type"] == "scripts.style.style_ledger.Filed"
                    && outcome["type"] != "scripts.style.style_ledger.DeclarationRenamed"
                {
                    issues.push(&state["fields"]["proposal"]["path"]);
                }
            }
            Ok(json!({"issues":issues}))
        },
        "decide-follow-reading" => {
            let (tip, ids, observed, findings): (String, Vec<String>, String, Vec<String>) =
                serde_json::from_str(request)?;
            if tip != observed || ids != findings {
                return Err(Refused(
                    "the follow reading does not match the requested findings and tip".into(),
                ));
            }
            Ok(Value::Null)
        },
        "decide-follow-effects" => {
            let (proof, anchors): (String, BTreeMap<String, String>) =
                serde_json::from_str(request)?;
            let reading: Value = serde_json::from_str(&proof)?;
            let outcomes = reading["tuple"]
                .as_array()
                .ok_or_else(|| Refused("missing follow outcomes".into()))?;
            let mut changes = Vec::new();
            for (index, outcome) in outcomes.iter().enumerate() {
                let fields = &outcome["fields"];
                let finding = &fields["finding"]["fields"];
                let id = finding["finding_id"]
                    .as_str()
                    .ok_or_else(|| Refused("missing finding id".into()))?;
                let relocation = |target: &Value| {
                    json!({"identity":id,"path":target["path"],"line":target["line"],
                           "from_path":finding["path"],"from_line":finding["line"],
                           "from_commit":anchors.get(id).map_or("", String::as_str)})
                };
                let change = match outcome["type"].as_str() {
                    Some("scripts.style.style_ledger.DeclarationMoved") => {
                        Change::Move(relocation(fields))
                    },
                    Some("scripts.style.style_ledger.DeclarationRenamed") => {
                        Change::Rename(relocation(fields))
                    },
                    Some("scripts.style.style_ledger.DeclarationRemoved") => {
                        Change::Remove(id.to_owned())
                    },
                    Some("scripts.style.style_ledger.FindingSite")
                        if fields["evidence"]["type"]
                            == "scripts.style.finding_sites.UnchangedSite" =>
                    {
                        Change::Follow(relocation(&fields["evidence"]["fields"]))
                    },
                    _ => continue,
                };
                changes.push((index, change));
            }
            Ok(follow_effects::effects(db, changes)?)
        },
        "decide-follow-candidates" => {
            let (ids, tip, current, claims): (Vec<String>, String, String, Vec<Value>) =
                serde_json::from_str(request)?;
            if ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
                || claims
                    .iter()
                    .map(|row| row["finding_id"].as_str())
                    .ne(ids.iter().map(|id| Some(id.as_str())))
            {
                return Ok(json!({"stale":"the follow outcomes do not match the candidate IDs"}));
            }
            if tip != current {
                return Ok(
                    json!({"stale":format!("the synced tip moved from {tip} before follow")}),
                );
            }
            let mut mutations = Vec::new();
            for (index, claim) in claims.iter().enumerate() {
                match claim["declaration"]["status"].as_str() {
                    Some("declaration_moved" | "declaration_removed" | "declaration_renamed") => {
                        mutations.push(index)
                    },
                    Some("finding_site") => {
                        if claim["site_evidence"]["status"] == "unchanged" {
                            mutations.push(index);
                        }
                    },
                    Some(
                        "declaration_not_read"
                        | "declaration_in_place"
                        | "declared_in_several_files"
                        | "declared_in_another_crate"
                        | "rename_awaiting_approval"
                        | "declaration_gone_from_file"
                        | "kept_for_open_build"
                        | "trait_identity_uncertain"
                        | "outside_rename_unresolved"
                        | "statement_not_followed"
                        | "approval_unobserved",
                    ) => {},
                    status => {
                        return Err(Refused(format!(
                            "cargo style next replied with an unknown follow outcome '{}'",
                            status.unwrap_or_default()
                        )));
                    },
                }
            }
            Ok(json!({"mutations":mutations}))
        },
        _ => Err(Refused("unknown follow decision".into())),
    }
}

fn same_anchor(claim: &Value, actual: &Value) -> bool {
    ["commit", "path", "line"]
        .iter()
        .all(|&key| claim[key] == actual[key])
}

fn same_declaration(claim: &Value, actual: &Value) -> Result<bool, WriteError> {
    if actual.is_string() {
        return Ok(claim == actual);
    }
    let fields = &actual["fields"];
    let owner = &fields["owner"];
    let matches = match claim["owner"]["kind"].as_str() {
        Some("module_item") => owner["type"] == "scripts.style.declarations.ModuleItem",
        Some("impl_or_trait_item") => {
            owner["type"] == "scripts.style.declarations.ImplOrTraitItem"
                && claim["owner"]["name"] == owner["fields"]["name"]
        },
        kind => {
            return Err(Refused(format!(
                "cargo style next replied with an unknown declaration owner '{}'",
                kind.unwrap_or_default()
            )));
        },
    };
    Ok(matches && claim["keyword"] == fields["keyword"] && claim["name"] == fields["name"])
}

fn matches_claim(claim: &Value, outcome: &Value) -> Result<bool, WriteError> {
    let expected = &claim["declaration"];
    let fields = &outcome["fields"];
    let target = |site: &Value, actual: &Value| {
        site["path"] == actual["path"] && site["line"] == actual["line"]
    };
    Ok(
        match (expected["status"].as_str(), outcome["type"].as_str()) {
            (Some("declaration_moved"), Some("scripts.style.style_ledger.DeclarationMoved")) => {
                same_declaration(&expected["declaration"], &fields["declaration"])?
                    && target(expected, fields)
            },
            (
                Some("declaration_renamed"),
                Some("scripts.style.style_ledger.DeclarationRenamed"),
            ) => {
                same_declaration(&expected["renamed"], &fields["renamed"])?
                    && same_declaration(&expected["declaration"], &fields["declaration"])?
                    && target(expected, fields)
            },
            (
                Some("declaration_removed"),
                Some("scripts.style.style_ledger.DeclarationRemoved"),
            ) => same_declaration(&expected["declaration"], &fields["declaration"])?,
            (Some("finding_site"), Some("scripts.style.style_ledger.FindingSite")) => {
                let site = &claim["site_evidence"];
                let actual = &fields["evidence"]["fields"];
                fields["evidence"]["type"] == "scripts.style.finding_sites.UnchangedSite"
                    && target(&site["site"], actual)
                    && same_anchor(&site["anchor"], &actual["anchor"]["fields"])
            },
            _ => false,
        },
    )
}
