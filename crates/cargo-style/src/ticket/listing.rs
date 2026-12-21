//! Check the listed rules on the connection that owns the current read.

use std::collections::BTreeSet;

use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    pub(super) commit: String,
    catalog:           String,
    pub(super) pins:   BTreeSet<(String, String)>,
    regex_tool:        String,
}

impl Observation {
    pub(super) fn retained(
        &self,
        db: &Connection,
        previous: Option<&Self>,
    ) -> rusqlite::Result<Option<Value>> {
        let mut query = db.prepare("SELECT rule,rule_blob FROM listed_rules WHERE tip=?")?;
        let markers = query
            .query_map([&self.commit], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        if markers.is_empty() && self.pins.is_empty() {
            return Ok(Some(json!({"status":"empty","observation":previous})));
        }
        if markers == self.pins {
            if previous == Some(self) {
                return Ok(Some(json!({"status":"matching","observation":self})));
            }
            if previous.is_none()
                && !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM refill_candidates WHERE catalog=?)",
                    [&self.catalog],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(Some(json!({"status":"legacy","observation":self})));
            }
        }
        Ok(None)
    }
}
