//! Read the finding state and ticket history that decision selection uses.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::Row;
use serde::Deserialize;

use super::LedgerReadFailure;
use super::invalid_row;
use super::read_finding_line;
use crate::constants::SHORT_COMMIT_WIDTH;
use crate::constants::SHORT_RULE_BLOB_WIDTH;
use crate::queue::reply::TicketKind;

#[derive(Default)]
pub(crate) struct DecisionRows {
    pub(crate) findings: Vec<DecisionFinding>,
}

pub(crate) struct DecisionFinding {
    pub(crate) id:           String,
    pub(crate) rule:         String,
    pub(crate) rule_blob:    String,
    pub(crate) path:         String,
    pub(crate) line:         usize,
    pub(crate) text:         String,
    pub(crate) ticket:       String,
    pub(crate) proposal:     PathBuf,
    pub(crate) build_ticket: String,
    pub(crate) state:        DecisionFindingState,
    pub(crate) followed_at:  String,
    pub(crate) observation:  JudgmentObservation,
    pub(crate) kind:         FindingKind,
}

/// The change a finding asks for, as the `held_findings.kind` column stores it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FindingKind {
    Rename,
    Type,
    Restructure,
}

pub(crate) enum JudgmentObservation {
    RecordedAt(String),
    UpdatedInRefill,
}

#[derive(PartialEq, Eq)]
pub(crate) enum DecisionFindingState {
    Unfiled,
    Filed,
    Built,
    Waived,
    Withdrawn(Withdrawal),
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum Withdrawal {
    RuleBodyChanged(String),
    FoldUndone(String),
    DuplicateOf(String),
    DeclarationGone(String),
    ExceptionVerdict(i64),
    JudgedAgain(i64),
}

impl DecisionRows {
    pub(crate) fn positions(&self) -> HashMap<&str, usize> {
        self.findings
            .iter()
            .enumerate()
            .map(|(index, row)| (row.id.as_str(), index))
            .collect()
    }

    pub(crate) fn read(connection: &Connection) -> Result<Self, LedgerReadFailure> {
        Self::read_ordered(connection, "", "h.created_at,h.finding_id", [])
    }

    pub(crate) fn read_for_proposal_withdrawal(
        connection: &Connection,
        pending_issues: &str,
    ) -> Result<Self, LedgerReadFailure> {
        Self::read_ordered(
            connection,
            "WHERE h.proposal IN (
                SELECT DISTINCT proposal FROM held_findings
                WHERE state='withdrawn' AND proposal<>''
                UNION SELECT value FROM json_each(?1)
            )",
            "h.proposal,h.finding_id",
            [pending_issues],
        )
    }

    /// Read changed-body findings and unfiled findings with a candidate judgment.
    pub(crate) fn read_for_withdrawal(
        connection: &Connection,
        pins: &str,
    ) -> Result<Self, LedgerReadFailure> {
        Self::read_ordered(
            connection,
            "WHERE h.rowid IN (
                SELECT f.rowid FROM json_each(?1) pin
                CROSS JOIN held_findings f
                LEFT JOIN tickets owner ON owner.id=f.ticket
                WHERE f.rule=json_extract(pin.value,'$[0]')
                    AND f.rule_blob=json_extract(pin.value,'$[1]')
                    AND f.state IN ('unfiled','filed')
                    AND CASE json_extract(pin.value,'$[2]') WHEN 'changed' THEN 1
                        ELSE f.state='unfiled'
                            AND COALESCE(owner.state,'') NOT IN ('assigned','checkpointed')
                            AND EXISTS (
                                SELECT 1 FROM active_judgments j
                                WHERE j.rule=f.rule AND j.ticket!=f.ticket
                                    AND j.verdict!='removed'
                                    AND j.recorded_at>CASE WHEN f.followed_at!=''
                                        THEN f.updated_at ELSE f.created_at END
                                    AND (json_extract(pin.value,'$[2]')='manifest' OR j.path=f.path)
                            )
                    END
            )",
            "h.rule,h.rule_blob,h.created_at,h.finding_id",
            [pins],
        )
    }

    fn read_ordered(
        connection: &Connection,
        filter: &str,
        order: &str,
        parameters: impl rusqlite::Params,
    ) -> Result<Self, LedgerReadFailure> {
        let mut statement = connection.prepare(&format!(
            "SELECT h.finding_id,h.rule,h.rule_blob,h.path,h.line,h.text,h.ticket,h.proposal,h.kind,
                    h.build_ticket,h.state,h.followed_at,h.created_at,h.updated_at,h.withdrawn_by,
                    h.duplicate_of,h.declaration_gone_at,w.rule_blob AS rule_body,u.unfolded_at
             FROM held_findings h
             LEFT JOIN rule_body_withdrawals w ON w.finding_id=h.finding_id
             LEFT JOIN fold_withdrawals u ON u.finding_id=h.finding_id
             {filter} ORDER BY {order}",
        ))?;
        let mut rows = statement.query(parameters)?;
        let mut findings = Vec::new();
        while let Some(row) = rows.next()? {
            findings.push(DecisionFinding::read(row)?);
        }
        Ok(Self { findings })
    }

    pub(crate) fn named(&self, names: &[String]) -> Result<BTreeSet<String>, LedgerReadFailure> {
        let mut ids = BTreeSet::new();
        for name in names {
            let mut matches = self.findings.iter().filter(|row| row.id.starts_with(name));
            let Some(row) = matches.next() else {
                return Err(invalid_row(
                    "held_findings",
                    name,
                    "finding_id",
                    &"no matching finding",
                ));
            };
            let others = matches.count();
            if others != 0 {
                return Err(invalid_row(
                    "held_findings",
                    name,
                    "finding_id",
                    &format!("matches {} findings", others + 1),
                ));
            }
            let _ = ids.insert(row.id.clone());
        }
        Ok(ids)
    }
}

impl DecisionFinding {
    fn read(row: &Row<'_>) -> Result<Self, LedgerReadFailure> {
        let id = row.get::<_, String>("finding_id")?;
        let proposal = PathBuf::from(row.get::<_, String>("proposal")?);
        let followed_at = row.get::<_, String>("followed_at")?;
        let state = match row.get::<_, String>("state")?.as_str() {
            "filed" => DecisionFindingState::Filed,
            "unfiled" => DecisionFindingState::Unfiled,
            "built" => DecisionFindingState::Built,
            "waived" => DecisionFindingState::Waived,
            "withdrawn" => DecisionFindingState::Withdrawn(Withdrawal::read(row, &proposal)?),
            state => return Err(invalid_row("held_findings", &id, "state", &state)),
        };
        let kind = match row.get::<_, String>("kind")?.as_str() {
            "rename" => FindingKind::Rename,
            "type" => FindingKind::Type,
            "restructure" => FindingKind::Restructure,
            kind => return Err(invalid_row("held_findings", &id, "kind", &kind)),
        };
        Ok(Self {
            kind,
            line: read_finding_line(row, &id)?,
            id,
            state,
            proposal,
            observation: JudgmentObservation::RecordedAt(row.get(if followed_at.is_empty() {
                "created_at"
            } else {
                "updated_at"
            })?),
            followed_at,
            rule: row.get("rule")?,
            rule_blob: row.get("rule_blob")?,
            path: row.get("path")?,
            text: row.get("text")?,
            ticket: row.get("ticket")?,
            build_ticket: row.get("build_ticket")?,
        })
    }
}

impl Withdrawal {
    fn read(row: &Row<'_>, proposal: &Path) -> Result<Self, LedgerReadFailure> {
        if let Some(pin) = row.get("rule_body")? {
            return Ok(Self::RuleBodyChanged(pin));
        }
        if let Some(at) = row
            .get::<_, Option<String>>("unfolded_at")?
            .filter(|at| !at.is_empty())
        {
            return Ok(Self::FoldUndone(at));
        }
        let duplicate = row.get::<_, String>("duplicate_of")?;
        if !duplicate.is_empty() {
            return Ok(Self::DuplicateOf(duplicate));
        }
        let gone = row.get::<_, String>("declaration_gone_at")?;
        if !gone.is_empty() {
            return Ok(Self::DeclarationGone(gone));
        }
        let judgment = row
            .get::<_, Option<i64>>("withdrawn_by")?
            .unwrap_or_default();
        Ok(if proposal.as_os_str().is_empty() {
            Self::JudgedAgain(judgment)
        } else {
            Self::ExceptionVerdict(judgment)
        })
    }

    pub(crate) const fn triggers_follow(&self) -> bool {
        matches!(
            self,
            Self::RuleBodyChanged(_) | Self::DeclarationGone(_) | Self::ExceptionVerdict(_)
        )
    }

    pub(crate) fn reason(&self) -> String {
        match self {
            Self::RuleBodyChanged(pin) => {
                format!(
                    "rule body changed to {}",
                    pin.get(..SHORT_RULE_BLOB_WIDTH).unwrap_or(pin)
                )
            },
            Self::FoldUndone(at) => format!("fold undone at {at}; its item findings returned"),
            Self::DuplicateOf(id) => format!("duplicate of {id}"),
            Self::DeclarationGone(commit) => {
                format!(
                    "declaration gone at {}",
                    commit.get(..SHORT_COMMIT_WIDTH).unwrap_or(commit)
                )
            },
            Self::ExceptionVerdict(id) => format!("judgment {id} exception"),
            Self::JudgedAgain(id) => format!("judged again in judgment {id}"),
        }
    }
}

pub(crate) fn last_issued_structure(
    connection: &Connection,
    unit: &str,
) -> Result<bool, LedgerReadFailure> {
    let kind = connection
        .query_row(
            "SELECT kind FROM tickets WHERE unit=?1 AND branch<>'' AND id NOT IN (
            SELECT p.predecessor FROM ticket_predecessors p JOIN tickets s ON s.id=p.ticket
            WHERE s.unit=?1 AND s.branch<>'')
         ORDER BY updated_at DESC, CAST(id AS INTEGER) DESC LIMIT 1",
            [unit],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(kind.as_deref() == Some(TicketKind::Structure.name()))
}

pub(crate) fn merged_proposals(
    connection: &Connection,
    proposal: &Path,
) -> Result<Vec<String>, LedgerReadFailure> {
    let mut statement = connection.prepare_cached(
        "SELECT t.id FROM tickets t JOIN ticket_proposals p ON p.ticket=t.id
         WHERE p.proposal=?1 AND t.state='merged' AND t.kind='proposal' ORDER BY t.id",
    )?;
    let tickets = statement
        .query_map([proposal.to_string_lossy()], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(tickets)
}

pub(crate) fn open_structure_tickets(
    connection: &Connection,
) -> Result<Vec<String>, LedgerReadFailure> {
    let mut statement = connection.prepare_cached(
        "SELECT id FROM tickets WHERE kind='structure' AND state IN ('queued','assigned','checkpointed')",
    )?;
    let ids = statement
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}
