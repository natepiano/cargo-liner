//! Read a ticket decision in one ledger snapshot.

use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::yield_couplings;
use super::yields;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    #[serde(rename = "yield_couplings")]
    Couplings {
        commit: String,
        freed:  Vec<String>,
        kept:   Vec<String>,
    },
    #[serde(rename = "yield_path")]
    Path { id: String, path: String },
    #[serde(rename = "yield_findings")]
    Findings { id: String, named: Vec<String> },
}

pub(super) fn requested(input: &str) -> Result<bool, serde_json::Error> {
    Ok(serde_json::from_str::<Value>(input)?
        .get("operation")
        .is_some())
}

pub(super) fn read(
    db: &mut Connection,
    repo: &Path,
    action: &str,
    input: &str,
) -> Result<Value, Box<dyn Error>> {
    let tx = db.transaction()?;
    let reply = match (action, serde_json::from_str(input)?) {
        (
            "yield-path",
            Request::Couplings {
                commit,
                freed,
                kept,
            },
        ) => json!(yield_couplings::read(&tx, repo, &commit, &freed, &kept)?),
        ("yield-path", Request::Path { id, path }) => yields::path(&tx, repo, &id, &path)?,
        ("yield-findings", Request::Findings { id, named }) => {
            yields::findings(&tx, repo, &id, &named)?
        },
        _ => return Err("ticket action does not match read operation".into()),
    };
    tx.commit()?;
    Ok(reply)
}
