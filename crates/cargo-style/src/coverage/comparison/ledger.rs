//! Ask the host for Git facts in the order that a judgment needs them.
use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::WriteError;

type Entry = (String, String, String);
type Row = (String, String);

pub(super) fn decide(action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-rule-pin" => {
            let (pin, other, current, identities): (
                String,
                String,
                String,
                HashMap<String, String>,
            ) = serde_json::from_str(request)?;
            let target = if other.is_empty() { current } else { other };
            Ok(json!(identities.get(&pin).is_some_and(
                |id| !id.is_empty() && Some(id) == identities.get(&target)
            )))
        },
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
        "decide-rule-changes" => {
            let (before, after): (Vec<(String, Entry)>, HashMap<String, Entry>) =
                serde_json::from_str(request)?;
            if before.len() != after.len()
                || before.iter().any(|(name, _)| !after.contains_key(name))
            {
                return Ok(json!([]));
            }
            let mut pairs = Vec::new();
            for (path, old) in before {
                let new = &after[&path];
                if &old == new {
                    continue;
                }
                if !path.ends_with(".rs")
                    || old.0 != new.0
                    || !matches!(old.0.as_str(), "100644" | "100755")
                {
                    pairs.push(json!(["", ""]));
                    break;
                }
                pairs.push(json!([old.2, new.2]));
            }
            Ok(json!(pairs))
        },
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
        "decide-rule-removals" => {
            let [rows]: [Vec<Row>; 1] = serde_json::from_str(request)?;
            Ok(json!(
                rows.iter()
                    .filter(|row| row.1 == "removed")
                    .map(|row| &row.0)
                    .collect::<Vec<_>>()
            ))
        },
        "decide-rule-survivors" => {
            let (rows, checks, known): (
                Vec<Row>,
                Vec<(String, bool)>,
                HashMap<String, HashMap<String, bool>>,
            ) = serde_json::from_str(request)?;
            let mut retained = Vec::new();
            for (i, (commit, verdict)) in rows.iter().enumerate() {
                if verdict == "removed"
                    && checks.iter().any(|(id, present)| *present && id == commit)
                {
                    continue;
                }
                let mut keep = true;
                for (id, present) in &checks {
                    if !present {
                        continue;
                    }
                    match known.get(commit).and_then(|map| map.get(id)) {
                        Some(true) => (),
                        Some(false) => {
                            keep = false;
                            break;
                        },
                        None => return Ok(json!({"ancestor":[id,commit]})),
                    }
                }
                if keep {
                    retained.push(i)
                }
            }
            Ok(json!({"retained":retained}))
        },
        "decide-rule-state" => {
            let [state]: [State; 1] = serde_json::from_str(request)?;
            Ok(state.evaluate())
        },
        _ => Err(WriteError::Refused("unknown rule operation".into())),
    }
}

#[derive(Deserialize)]
struct State {
    rows:      Vec<Row>,
    inactive:  bool,
    path:      String,
    directory: String,
    tier:      String,
    scope:     String,
    facts:     Vec<HashMap<String, Value>>,
}

impl State {
    fn evaluate(&self) -> Value {
        let scope = if self.tier == "D"
            && self.path.ends_with(".rs")
            && self.path != self.directory
            && self.scope != "manifest"
        {
            "module"
        } else if self.tier == "D" && self.scope == "file" && self.path == self.directory {
            "crate"
        } else {
            &self.scope
        };
        let declared = self
            .rows
            .iter()
            .find(|row| row.0 != "removed")
            .map(|row| &row.1);
        let mut pending = "";
        for (index, (verdict, policy)) in self.rows.iter().enumerate() {
            let Some(facts) = self.facts.get(index) else {
                return json!(["done", "open", ""]);
            };
            let ask = |kind: &str| json!([kind, index, scope]);
            if verdict == "removed" {
                if pending.is_empty() {
                    let Some(found) = facts.get("removed") else {
                        return ask("removed");
                    };
                    if found == true {
                        let Some(absent) = facts.get("absent") else {
                            return ask("absent");
                        };
                        if absent != true {
                            continue;
                        }
                        pending = verdict;
                    }
                }
                continue;
            }
            if Some(policy) != declared {
                continue;
            }
            let Some(pin) = facts.get("pin") else {
                return ask("pin");
            };
            if pin != true {
                continue;
            }
            let Some(ancestor) = facts.get("ancestor") else {
                return ask("ancestor");
            };
            if ancestor == true {
                let Some(current) = facts.get("inputs") else {
                    return ask("inputs");
                };
                if current == true {
                    return json!(["done", "current", verdict]);
                }
            } else if ancestor == false {
                let Some(found) = facts.get("branch") else {
                    return ask("branch");
                };
                if found == true {
                    let Some(matched) = facts.get("branch_inputs") else {
                        return ask("branch_inputs");
                    };
                    if matched != true || !pending.is_empty() {
                        continue;
                    }
                    pending = verdict;
                }
            }
        }
        let state = if !pending.is_empty() {
            "awaiting merge"
        } else if declared.is_some() || self.inactive {
            "stale"
        } else {
            "open"
        };
        json!(["done", state, pending])
    }
}
