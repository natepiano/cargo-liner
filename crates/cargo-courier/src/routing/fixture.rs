//! Staff rows and settings for the tests of the routing.

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::constants::CLAUDE_DELIVERY;
use super::staff_row::StaffRow;
use crate::config::Settings;
use crate::identity::MachineName;
use crate::shared_fixture;
use crate::shared_fixture::SERVER;

pub(super) const NAME: &str = "builder";
pub(super) const SECOND_ID: &str = "s00000000002";
/// The conversation of `row` without its family.
pub(super) const SESSION: &str = "00000000-0000-4000-8000-0000000000c1";
pub(super) const STAFF_ID: &str = "s00000000001";

pub(super) fn settings() -> Settings { shared_fixture::settings(TempDir::new().unwrap().path()) }

pub(super) fn machine(name: &str) -> MachineName { MachineName::try_from(name).unwrap() }

/// One unit with the values of `changes` in place of its own. `null` removes a value.
pub(super) fn row(changes: &Value) -> Value {
    let row = json!({
        "id": STAFF_ID,
        "kind": "unit",
        "name": NAME,
        "current_session": SESSION,
        "home": "/home/a/.claude3",
        "worktree": { "machine": SERVER, "path": "/w" },
        "duties": [CLAUDE_DELIVERY],
        "delivery_generation": 4,
    });
    shared_fixture::changed(row, changes)
}

pub(super) fn staff_rows(rows: &[Value]) -> Vec<StaffRow> {
    rows.iter()
        .map(|row| serde_json::from_str(&row.to_string()).unwrap())
        .collect()
}
