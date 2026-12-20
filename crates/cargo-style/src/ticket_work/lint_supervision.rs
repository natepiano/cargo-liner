//! Read the lint owner, verifier group and keeper reply.
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use crate::outside_reads;

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum Supervision {
    Owner {
        path: PathBuf,
    },
    Group {
        path: PathBuf,
    },
    Reply {
        line:    String,
        started: bool,
    },
}

impl Supervision {
    pub(super) fn decide(self) -> Result<Value, String> {
        match self {
            Self::Owner { path } => owner(&path),
            Self::Group { path } => group(&path),
            Self::Reply { line, started } => {
                if !started && line == "ready\n" {
                    return Ok(json!({"start":true}));
                }
                if line.is_empty() {
                    return Err("lint keeper exited before it returned a result".to_owned());
                }
                let Ok(result) = serde_json::from_str::<Value>(&line) else {
                    return Ok(json!({"malformed":true}));
                };
                if let Some(error) = result.get("error").and_then(Value::as_str) {
                    return Err(error.to_owned());
                }
                Ok(json!({"result":result}))
            },
        }
    }
}

fn owner(path: &Path) -> Result<Value, String> {
    let text = outside_reads::read_to_string(path).map_err(|e| e.to_string())?;
    let record: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let fields = record.as_object().ok_or("owner record is not an object")?;
    let id = fields.get("owner");
    let valid = id.is_some_and(|v| v.as_u64().is_some_and(|n| n > 0) || v.as_bool() == Some(true));
    if !valid || !fields.get("repo").is_some_and(Value::is_string) {
        return Err("owner record fields are invalid".to_owned());
    }
    Ok(json!({"owner":record["owner"],"repo":record["repo"]}))
}

fn group(path: &Path) -> Result<Value, String> {
    let text = match outside_reads::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(json!({"missing":true})),
        Err(e) => return Err(e.to_string()),
    };
    let Ok(group) = text.trim().parse::<i64>() else {
        return Ok(json!({"invalid":text}));
    };
    if group <= 0 {
        return Err("verifier.pgid names no process group".to_owned());
    }
    Ok(json!({"group":group}))
}
