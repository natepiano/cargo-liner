//! Check and insert a ticket while the caller holds the ledger write lock.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Component;
use std::path::Path;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;

use super::hash;
use super::store;
use super::store::Reply;
use super::write_error::WriteError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TicketDraft {
    id:                     String,
    unit:                   String,
    family:                 String,
    member:                 String,
    kind:                   Kind,
    rule:                   String,
    proposal:               String,
    decisions:              BTreeSet<String>,
    batch:                  Option<String>,
    recorded_at:            String,
    pins:                   Vec<RulePin>,
    // Keep the adapter's ASCII escapes, separators and order in each stored JSON column.
    pub(super) files:       String,
    pub(super) rules:       String,
    sites:                  String,
    cells:                  String,
    pub(super) finding_ids: String,
    rule_blobs:             String,
}

#[derive(Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Read,
    Listed,
    Structure,
    Proposal,
}

impl Kind {
    const fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Listed => "listed",
            Self::Structure => "structure",
            Self::Proposal => "proposal",
        }
    }
}

#[derive(Deserialize)]
struct RulePin {
    rule: String,
    blob: String,
    text: Vec<u8>,
}

struct Finding {
    rule:     String,
    path:     String,
    state:    String,
    proposal: String,
    owner:    String,
}

pub(super) fn check_path(path: &str) -> Result<(), WriteError> {
    if Path::new(path)
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::RootDir))
    {
        return Err(WriteError::Refused(format!(
            "path must be relative to the repository: {path}"
        )));
    }
    Ok(())
}

impl TicketDraft {
    fn refuse(&self, message: &str) -> WriteError {
        WriteError::Refused(format!("{}: {message}", self.id))
    }

    pub(super) fn insert(&self, connection: &Connection) -> Result<Reply, WriteError> {
        let rules: Vec<String> = serde_json::from_str(&self.rules)?;
        let findings: Vec<String> = serde_json::from_str(&self.finding_ids)?;
        if self.admit(connection, &rules, &findings, false)? {
            return Ok(Reply::Matching);
        }
        self.check_pins(&rules)?;
        self.write_rows(connection, &findings)?;
        Ok(Reply::Queued)
    }

    /// Check the draft before the caller reads the pins and again under the write lock.
    pub(super) fn admit(
        &self,
        connection: &Connection,
        rules: &[String],
        findings: &[String],
        extra: bool,
    ) -> Result<bool, WriteError> {
        let files: Vec<String> = serde_json::from_str(&self.files)?;
        self.check_fields(&files, rules, false)?;
        if self.matches_existing(connection)? {
            return Ok(true);
        }
        if self.id.is_empty()
            || self.id.starts_with('0')
            || !self.id.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(self.refuse("ticket id must be a positive decimal number"));
        }
        store::check_ids(connection)?;
        if self.kind == Kind::Proposal {
            self.check_claims(connection, findings, &files, rules)?;
        } else if extra
            || !self.proposal.is_empty()
            || !self.decisions.is_empty()
            || !findings.is_empty()
        {
            return Err(self.refuse("proposal findings are for proposal tickets only"));
        }
        Ok(false)
    }

    pub(super) fn check_fields(
        &self,
        files: &[String],
        rules: &[String],
        showrunner: bool,
    ) -> Result<bool, WriteError> {
        if showrunner && (self.kind != Kind::Proposal || self.batch.is_none()) {
            return Err(WriteError::Refused(
                "a showrunner holds only bulk proposal tickets".into(),
            ));
        }
        let sites: Vec<Value> = serde_json::from_str(&self.sites)?;
        let cells: Vec<(String, String)> = serde_json::from_str(&self.cells)?;
        if self.kind == Kind::Listed
            && (self.rule.is_empty()
                || !rules.contains(&self.rule)
                || self.rule.ends_with("#uncovered"))
        {
            return Err(self.refuse("listed ticket requires its canonical rule in rules"));
        }
        if self.kind != Kind::Listed && !self.rule.is_empty() {
            return Err(self.refuse("rule is for listed tickets only"));
        }
        if self.kind == Kind::Read && !sites.is_empty() {
            return Err(self.refuse("sites are for listed or structure tickets only"));
        }
        if rules.is_empty() {
            return Err(self.refuse("ticket must cover at least one rule"));
        }
        if !cells.is_empty() && self.kind != Kind::Structure {
            return Err(self.refuse("explicit cells are for structure tickets only"));
        }
        for (_, path) in &cells {
            check_path(path)?;
        }
        for (rule, _) in cells {
            if !rules.contains(&rule) {
                return Err(self.refuse("cell rule is outside ticket rules"));
            }
        }
        for path in files {
            check_path(path)?;
        }
        check_path(&self.member)?;
        Ok(self.kind == Kind::Proposal && self.decisions.len() > 1)
    }

    fn matches_existing(&self, connection: &Connection) -> Result<bool, WriteError> {
        let mut query = connection.prepare(
            "SELECT t.*, b.batch FROM main.tickets t LEFT JOIN main.ticket_batch_owners b
             ON b.ticket=t.id WHERE t.id=?1",
        )?;
        let mut rows = query.query([&self.id])?;
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        if row.get::<_, Option<String>>("batch")? != self.batch {
            return Err(self.refuse("ticket already exists with a different batch owner"));
        }
        let proposal: String = row.get("proposal")?;
        let mut links =
            connection.prepare("SELECT proposal FROM main.ticket_proposals WHERE ticket=?1")?;
        let mut decisions = links
            .query_map([&self.id], |link| link.get::<_, String>(0))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        if decisions.is_empty() && !proposal.is_empty() {
            decisions.insert(proposal.clone());
        }
        if decisions != self.decisions {
            return Err(self.refuse("ticket already exists with different proposal decisions"));
        }
        let state: String = row.get("state")?;
        let different = || {
            self.refuse(&format!(
                "ticket already exists in state {state} with different fields"
            ))
        };
        if proposal != self.proposal
            || row.get::<_, String>("kind")? != self.kind.name()
            || row.get::<_, String>("unit")? != self.unit
            || row.get::<_, String>("family")? != self.family
            || row.get::<_, String>("rule")? != self.rule
            || row.get::<_, String>("crate")? != self.member
        {
            return Err(different());
        }
        for (column, expected) in [
            ("files", &self.files),
            ("rules", &self.rules),
            ("sites", &self.sites),
            ("cells", &self.cells),
            ("finding_ids", &self.finding_ids),
        ] {
            let stored: String = row.get(column)?;
            if serde_json::from_str::<Value>(&stored)? != serde_json::from_str::<Value>(expected)? {
                return Err(different());
            }
        }
        Ok(true)
    }

    fn check_claims(
        &self,
        connection: &Connection,
        ids: &[String],
        files: &[String],
        rules: &[String],
    ) -> Result<(), WriteError> {
        let mut query = connection.prepare(
            "SELECT rule,path,state,proposal,build_ticket FROM main.held_findings WHERE finding_id=?1",
        )?;
        let mut found = Vec::new();
        for id in ids {
            let finding = query
                .query_row([id], |row| {
                    Ok(Finding {
                        rule:     row.get(0)?,
                        path:     row.get(1)?,
                        state:    row.get(2)?,
                        proposal: row.get(3)?,
                        owner:    row.get(4)?,
                    })
                })
                .optional()?
                .ok_or_else(|| WriteError::Refused(format!("unknown held finding {id}")))?;
            found.push((id, finding));
        }
        if self.proposal.is_empty() || ids.is_empty() || !self.decisions.contains(&self.proposal) {
            return Err(self.refuse("proposal requires filed findings"));
        }
        let mut decisions = BTreeSet::new();
        let mut paths = BTreeSet::new();
        let mut covered = BTreeSet::new();
        for (id, finding) in found {
            if finding.state != "filed" || !self.decisions.contains(&finding.proposal) {
                return Err(self.refuse(&format!(
                    "proposal requires filed findings; {id} is not filed to {}",
                    self.proposal
                )));
            }
            if !finding.owner.is_empty() {
                let owner = finding.owner;
                let state: String = connection
                    .query_row(
                        "SELECT state FROM main.tickets WHERE id=?1",
                        [&owner],
                        |row| row.get(0),
                    )
                    .optional()?
                    .ok_or_else(|| WriteError::Refused(format!("unknown ticket {owner}")))?;
                if !matches!(state.as_str(), "merged" | "dropped") {
                    return Err(WriteError::Refused(format!(
                        "{id}: build ticket {owner} already holds finding"
                    )));
                }
            }
            decisions.insert(finding.proposal);
            paths.insert(finding.path);
            covered.insert(finding.rule);
        }
        if decisions != self.decisions {
            return Err(self.refuse("each proposal decision must hold a ticket finding"));
        }
        if paths != files.iter().cloned().collect() || covered != rules.iter().cloned().collect() {
            return Err(self.refuse("proposal files and rules must match its filed findings"));
        }
        Ok(())
    }

    fn check_pins(&self, rules: &[String]) -> Result<(), WriteError> {
        let blobs: BTreeMap<String, String> = serde_json::from_str(&self.rule_blobs)?;
        let pinned: BTreeSet<_> = self.pins.iter().map(|pin| &pin.rule).collect();
        if pinned != rules.iter().collect()
            || pinned.len() != self.pins.len()
            || blobs.len() != pinned.len()
        {
            return Err(self.refuse("rule pins must match ticket rules"));
        }
        for pin in &self.pins {
            let mut hash = hash::hasher(hash::Kind::Sha1);
            hash.update(format!("blob {}\0", pin.text.len()).as_bytes());
            hash.update(&pin.text);
            let id = hash
                .try_finalize()
                .map_err(|error| self.refuse(&error.to_string()))?;
            if blobs.get(&pin.rule) != Some(&pin.blob)
                || id.hex_to_buf(&mut hash::Kind::hex_buf()).as_bytes() != pin.blob.as_bytes()
            {
                return Err(self.refuse(&format!("invalid rule pin for {}", pin.rule)));
            }
        }
        Ok(())
    }

    fn write_rows(&self, connection: &Connection, findings: &[String]) -> Result<(), WriteError> {
        for pin in &self.pins {
            connection.execute(
                "INSERT INTO main.rule_texts VALUES (?1,?2) ON CONFLICT(blob) DO NOTHING",
                params![pin.blob, pin.text],
            )?;
        }
        connection.execute(
            "INSERT INTO main.tickets(id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,state,
             branch,checkpoint,created_at,updated_at,proposal,cells,finding_ids)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'queued','','',?11,?11,?12,?13,?14)",
            params![self.id, self.unit, self.kind.name(), self.family, self.rule, self.member, self.files,
                    self.sites, self.rules, self.rule_blobs, self.recorded_at, self.proposal, self.cells, self.finding_ids],
        )?;
        for decision in &self.decisions {
            connection.execute(
                "INSERT INTO main.ticket_proposals VALUES (?1,?2)",
                [&self.id, decision],
            )?;
        }
        if let Some(batch) = &self.batch {
            connection.execute(
                "INSERT INTO main.ticket_batch_owners VALUES (?1,?2)",
                [&self.id, batch],
            )?;
        }
        for finding in findings {
            connection.execute(
                "UPDATE main.held_findings SET build_ticket=?1, updated_at=?2 WHERE finding_id=?3",
                [&self.id, &self.recorded_at, finding],
            )?;
        }
        Ok(())
    }
}
