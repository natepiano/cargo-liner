//! Check ticket pins against the caller's current rule observation.

use std::collections::BTreeMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::write_error::WriteError;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-texts" => {
            let [ticket]: [String; 1] = serde_json::from_str(request)?;
            let (names, encoded) = db
                .query_row(
                    "SELECT rules,rule_blobs FROM tickets WHERE id=?",
                    [&ticket],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?
                .ok_or_else(|| WriteError::Refused(format!("unknown ticket {ticket}")))?;
            let rules: Vec<String> = serde_json::from_str(&names)?;
            let pins: BTreeMap<String, String> = serde_json::from_str(&encoded)?;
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
                let content = String::from_utf8(text)
                    .map_or_else(|error| json!(error.into_bytes()), Value::String);
                texts.push((rule, blob, content));
            }
            Ok(json!(texts))
        },
        "decide-pin" => {
            let [input]: [PinCheck; 1] = serde_json::from_str(request)?;
            let ticket = &input.ticket;
            let rule = &input.rule;
            let row = db
                .query_row(
                    "SELECT rule_blobs,state FROM tickets WHERE id=?",
                    [ticket],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let Some((encoded, state)) = row else {
                if input.supplied.is_empty() {
                    return Err(WriteError::Refused(format!(
                        "{rule}: --rule-blob is required without a ledger ticket"
                    )));
                }
                return input.check(None);
            };
            let pins: BTreeMap<String, String> = serde_json::from_str(&encoded)?;
            if matches!(state.as_str(), "merged" | "dropped") {
                return Err(WriteError::Refused(format!(
                    "{ticket}: cannot judge from {state}"
                )));
            }
            let pin = pins.get(rule).ok_or_else(|| {
                WriteError::Refused(format!("{ticket}: rule {rule} is outside the ticket"))
            })?;
            input.check(Some(pin))
        },

        _ => Err(WriteError::Refused("unknown pin operation".into())),
    }
}

#[derive(serde::Deserialize)]
struct PinCheck {
    ticket:   String,
    rule:     String,
    supplied: String,
    current:  String,
    identity: String,
    history:  BTreeMap<String, String>,
}

impl PinCheck {
    fn check(&self, pin: Option<&String>) -> Result<Value, WriteError> {
        let blob = if self.supplied.is_empty() {
            pin.unwrap_or(&self.supplied)
        } else {
            &self.supplied
        };
        let pinned = pin.unwrap_or(blob);
        let missing: Vec<_> = [blob, pinned]
            .into_iter()
            .filter(|key| *key != &self.current && !self.history.contains_key(*key))
            .collect();
        if !missing.is_empty() {
            return Ok(json!({"missing": missing}));
        }
        let identity = |key: &String| self.history.get(key).unwrap_or(&self.identity);
        let ticket = &self.ticket;
        let rule = &self.rule;
        if blob != pinned && (identity(blob).is_empty() || identity(blob) != identity(pinned)) {
            return Err(WriteError::Refused(format!(
                "{ticket}: rule blob for {rule} differs from ticket pin {pinned}"
            )));
        }
        if self.identity.is_empty() || identity(blob) != &self.identity {
            return Err(WriteError::Refused(format!(
                "{ticket}: rule body changed for {rule}; ordinary refill must judge it again"
            )));
        }
        Ok(json!({"blob":blob}))
    }
}
