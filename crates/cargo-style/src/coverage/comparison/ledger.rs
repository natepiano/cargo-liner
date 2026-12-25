//! Ask the host for Git facts in the order that a judgment needs them.
use std::collections::HashMap;

use serde_json::Value;
use serde_json::json;

use super::WriteError;

type Entry = (String, String, String);

pub(crate) fn pin_matches(pin: &str, target: &str, identities: &HashMap<String, String>) -> bool {
    identities
        .get(pin)
        .is_some_and(|id| !id.is_empty() && Some(id) == identities.get(target))
}

pub(super) fn decide(action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-rule-missing" => {
            let [status]: [i32; 1] = serde_json::from_str(request)?;
            Ok(json!(status == 1))
        },
        "decide-rule-scope" => {
            let (declared, scope, saved, files): (String, String, String, bool) =
                serde_json::from_str(request)?;
            let effective = if declared == "file" { declared } else { scope };
            let read = if files {
                "files"
            } else if saved == effective {
                "stored"
            } else {
                "historical"
            };
            Ok(json!([effective, read]))
        },
        "decide-rule-inputs" => {
            let (before, after, family): (String, String, Value) = serde_json::from_str(request)?;
            Ok(if before == after {
                json!(true)
            } else if family == "modules" {
                json!("comments")
            } else {
                json!(false)
            })
        },
        "decide-rule-changes" => changes(request),
        "decide-rule-code" => {
            let (old, new): (String, Value) = serde_json::from_str(request)?;
            Ok(if old.is_empty() {
                json!(false)
            } else if new.is_null() {
                json!("read")
            } else {
                json!(new == old)
            })
        },
        _ => Err(WriteError::Refused("unknown rule operation".into())),
    }
}

pub(crate) fn cell_scope<'a>(tier: &str, scope: &'a str, path: &str, member: &str) -> &'a str {
    match tier {
        "D" if path.as_bytes().ends_with(b".rs") && path != member && scope != "manifest" => {
            "module"
        },
        "D" if scope == "file" && path == member => "crate",
        _ => scope,
    }
}

fn changes(request: &str) -> Result<Value, WriteError> {
    let (before, after): (Vec<(String, Entry)>, HashMap<String, Entry>) =
        serde_json::from_str(request)?;
    if before.len() != after.len() || before.iter().any(|(name, _)| !after.contains_key(name)) {
        return Ok(json!([]));
    }
    let mut pairs = Vec::new();
    for (path, old) in before {
        let new = &after[&path];
        if &old == new {
            continue;
        }
        if !path.as_bytes().ends_with(b".rs")
            || old.0 != new.0
            || !matches!(old.0.as_str(), "100644" | "100755")
        {
            pairs.push(json!(["", ""]));
            break;
        }
        pairs.push(json!([old.2, new.2]));
    }
    Ok(json!(pairs))
}
