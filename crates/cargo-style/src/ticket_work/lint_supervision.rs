//! Decide how the keeper responds to observed events. Only the keeper sends signals.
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
    Probe {
        outcome: Probe,
    },
    Reply {
        line:    String,
        started: bool,
    },
    Target {
        path:      PathBuf,
        directory: bool,
    },
    Verified {
        dirty:  bool,
        before: (u64, u64),
        after:  Target,
    },
    Descendants {
        adopted:  bool,
        children: Vec<i64>,
        leader:   i64,
    },
    Deadline {
        ended: bool,
    },
    Grace {
        until: f64,
        now:   f64,
    },
    Caller {
        events: Vec<i32>,
        caller: i32,
    },
    Start {
        line: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Probe {
    Present,
    Missing,
    Denied,
    Overflow,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Target {
    Unavailable,
    Directory((u64, u64)),
}

impl Supervision {
    pub(super) fn decide(self) -> Result<Value, String> {
        match self {
            Self::Owner { path } => owner(&path),
            Self::Group { path } => group(&path),
            Self::Probe { outcome } => Ok(json!({"running":!matches!(outcome,Probe::Missing)})),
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
            Self::Target { path, directory } => {
                if !directory {
                    return Err(format!(
                        "{}: expected a real target directory",
                        path.display()
                    ));
                }
                Ok(json!({}))
            },
            Self::Verified {
                dirty,
                before,
                after,
            } => {
                let changed =
                    dirty || !matches!(after,Target::Directory(current) if current==before);
                Ok(json!({"rewritten":changed}))
            },
            Self::Descendants {
                adopted,
                children,
                leader,
            } => {
                let stop = !adopted || children.into_iter().any(|pid| pid != leader);
                Ok(json!({"stop":stop}))
            },
            Self::Deadline { ended } => Ok(json!({"kill":!ended})),
            Self::Grace { until, now } => Ok(json!({"seconds":(until-now).max(0.0)})),
            Self::Caller { events, caller } => Ok(json!({"cancel":events.contains(&caller)})),
            Self::Start { line } => {
                if line.is_empty() {
                    return Err("lint caller ended before verification".to_owned());
                }
                Ok(json!({}))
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
