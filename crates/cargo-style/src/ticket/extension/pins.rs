//! Check ticket pins against the caller's current rule observation.

use std::collections::BTreeMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::store::WriteError;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-rule" => {
            let (rule, tier, partial, component): (String, String, bool, bool) =
                serde_json::from_str(request)?;
            let base = if component {
                rule.strip_suffix("#uncovered").unwrap_or(&rule)
            } else {
                &rule
            };
            if tier.is_empty() {
                return Err(WriteError::Refused(format!("unknown rule {base}")));
            }
            if tier == "unclassified" {
                return Err(WriteError::Refused(format!("unclassified rule {base}")));
            }
            if base != rule && (tier != "B" || !partial) {
                return Err(WriteError::Refused(format!("unknown rule {rule}")));
            }
            Ok(json!(base != rule))
        },
        "decide-texts" => {
            let (ticket, rules, pins): (String, Vec<String>, BTreeMap<String, String>) =
                serde_json::from_str(request)?;
            let mut statement = db.prepare("SELECT text FROM rule_texts WHERE blob=?")?;
            let mut texts = Vec::new();
            for rule in rules {
                let blob = pins.get(&rule).ok_or_else(|| {
                    WriteError::Refused(format!("{ticket}: rule {rule} is outside the ticket"))
                })?;
                let text = statement
                    .query_row([blob], |row| row.get::<_, Vec<u8>>(0))
                    .optional()?
                    .ok_or_else(|| {
                        WriteError::Refused(format!("{ticket}: no pinned text for {blob}"))
                    })?;
                texts.push((rule, blob, text));
            }
            Ok(json!(texts))
        },
        "decide-pin" => {
            let [ticket, rule, supplied]: [String; 3] = serde_json::from_str(request)?;
            let row = db
                .query_row(
                    "SELECT rule_blobs,state FROM tickets WHERE id=?",
                    [&ticket],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let Some((encoded, state)) = row else {
                if supplied.is_empty() {
                    return Err(WriteError::Refused(format!(
                        "{rule}: --rule-blob is required without a ledger ticket"
                    )));
                }
                return Ok(json!([supplied, "", false]));
            };
            let pins: BTreeMap<String, String> = serde_json::from_str(&encoded)?;
            if matches!(state.as_str(), "merged" | "dropped") {
                return Err(WriteError::Refused(format!(
                    "{ticket}: cannot judge from {state}"
                )));
            }
            let pin = pins.get(&rule).ok_or_else(|| {
                WriteError::Refused(format!("{ticket}: rule {rule} is outside the ticket"))
            })?;
            let blob = if supplied.is_empty() { pin } else { &supplied };
            Ok(json!([blob, pin, blob != pin]))
        },
        "decide-body" => {
            let (ticket, rule, pin, same, current): (String, String, String, bool, bool) =
                serde_json::from_str(request)?;
            if !same {
                return Err(WriteError::Refused(format!(
                    "{ticket}: rule blob for {rule} differs from ticket pin {pin}"
                )));
            }
            if !current {
                return Err(WriteError::Refused(format!(
                    "{ticket}: rule body changed for {rule}; ordinary refill must judge it again"
                )));
            }
            Ok(Value::Null)
        },
        _ => Err(WriteError::Refused("unknown pin operation".into())),
    }
}
