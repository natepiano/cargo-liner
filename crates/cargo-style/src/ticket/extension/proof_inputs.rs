//! Select the inputs for one repository proof on the caller's connection.

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::Params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::build_marks;
use super::ledger_plan::PlanRequest;
use super::ledger_plan::TicketReservation;
use super::proof_rows;
use super::proof_rows::Evidence;
use super::proof_rows::ProofRows;
use super::reservation;
use super::write_error::WriteError;
use super::yield_path;
use super::yield_path::PathYield;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Proof {
    YieldPath {
        id:          String,
        path:        String,
        reservation: String,
    },
    BindingRenames {
        id:    String,
        paths: Vec<String>,
    },
    TicketRefuse {
        id:       String,
        findings: Vec<String>,
    },
    BulkRelease {
        id:      String,
        entries: Vec<ReleaseEntry>,
    },
    RenameProofs {
        ids: Vec<String>,
    },
    RecheckMerged,
    Build {
        decision: Build,
    },
}

#[derive(Deserialize)]
struct ReleaseEntry {
    identity: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Build {
    Checkpoint { ids: Vec<String> },
    MarkBuilt { id: String },
    MarkBuiltAtMerge { names: Vec<String> },
    Superseding { candidates: Vec<[String; 3]> },
}

struct Selection<'a> {
    db:     &'a Connection,
    groups: Vec<ProofRows>,
}

impl Selection<'_> {
    fn select(
        &mut self,
        evidence: Evidence,
        filter: &str,
        keys: impl Params,
    ) -> Result<(), WriteError> {
        let (table, columns) = evidence.columns();
        let sql = format!("SELECT json_group_array(json_array({columns})) FROM {table} {filter}");
        let rows = self.db.query_row(&sql, keys, |row| row.get(0))?;
        self.groups.push(ProofRows { evidence, rows });
        Ok(())
    }

    fn yield_path(&mut self, id: &str, path: &str, words: &str) -> Result<Value, WriteError> {
        let path = TicketReservation::relative(path).map_err(WriteError::Refused)?;
        let decision = yield_path::select(self.db, id, path.clone())
            .map_err(|error| WriteError::Refused(error.to_string()))?;
        let prepare = |freed| {
            let plan = PlanRequest::after_yield(self.db, id.to_owned(), path, freed, ())
                .map_err(|error| WriteError::Refused(error.to_string()))?;
            reservation::prepare(self.db, plan)
        };
        match decision {
            PathYield::Local(mut reply) => {
                if reply["status"] == "ready" {
                    reply["reservation"] = prepare(HashSet::new())?;
                }
                Ok(reply)
            },
            PathYield::Proposal(proposal) => {
                self.select(Evidence::YieldFindings,
                    "WHERE finding_id IN (SELECT value FROM json_each((SELECT finding_ids FROM tickets WHERE id=?)))",
                    [id])?;
                // Coupling refusals precede errors in the saved reservation.
                let reservation = prepare(proposal.freed.iter().cloned().collect())
                    .unwrap_or_else(|error| json!({"error":error.to_string()}));
                let request = json!({"operation":"yield_proof","id":id,"proposal":proposal,
                                     "reservation":reservation,"word_class":words});
                Ok(json!({"operation":"proof_rows","request":request,"groups":self.groups}))
            },
        }
    }

    fn withdrawal(&mut self, candidates: &[[String; 3]]) -> Result<(), WriteError> {
        let pins = serde_json::to_string(candidates)?;
        let ids: String = self.db.query_row(
            "SELECT json_group_array(h.finding_id) FROM json_each(?) p JOIN held_findings h
             ON h.rule=p.value->>0 AND h.rule_blob=p.value->>1
             WHERE h.state='unfiled' AND NOT EXISTS (
                SELECT 1 FROM tickets WHERE id=h.ticket AND state IN ('assigned','checkpointed'))
             AND EXISTS (SELECT 1 FROM active_judgments j WHERE j.rule=h.rule AND j.ticket!=h.ticket
                AND j.verdict!='removed' AND j.recorded_at>CASE WHEN h.followed_at='' THEN h.created_at ELSE h.updated_at END
                AND (p.value->>2='manifest' OR j.path=h.path))",
            [&pins], |row| row.get(0))?;
        // A held judgment settles a candidate only when its ticket has a finding at the cell.
        let evidence: String = self.db.query_row(
            "SELECT json_group_array(value) FROM (
                SELECT value FROM json_each(?1)
                UNION SELECT other.finding_id FROM json_each(?1) p
                    JOIN held_findings h ON h.finding_id=p.value
                    JOIN active_judgments j ON j.rule=h.rule AND j.ticket!=h.ticket AND j.verdict='held'
                    JOIN held_findings other ON other.rule=j.rule AND other.ticket=j.ticket
                    WHERE (j.path=h.path OR j.path='.' OR substr(h.path,1,length(j.path)+1)=j.path||'/')
                    AND (j.path=other.path OR j.path='.' OR substr(other.path,1,length(j.path)+1)=j.path||'/'))",
            [&ids], |row| row.get(0))?;
        let members = "WHERE finding_id IN (SELECT value FROM json_each(?))";
        self.select(Evidence::Findings, members, [&evidence])?;
        self.select(Evidence::RuleWithdrawals, members, [&ids])?;
        self.select(Evidence::FoldWithdrawals, members, [&ids])?;
        self.select(Evidence::Tickets, "WHERE id IN (SELECT ticket FROM held_findings WHERE finding_id IN (SELECT value FROM json_each(?)))", [&evidence])?;
        // The Git reader resolves a manifest cell from the member paths at the synced tip.
        self.select(
            Evidence::Judgments,
            "WHERE (rule,path) IN (SELECT h.rule,j.path FROM json_each(?1) p
             JOIN held_findings h ON h.rule=p.value->>0 AND h.rule_blob=p.value->>1
             JOIN active_judgments j ON j.rule=h.rule
             WHERE h.finding_id IN (SELECT value FROM json_each(?2)) AND
             (j.path=h.path OR j.path='.' OR substr(h.path,1,length(j.path)+1)=j.path||'/'))",
            [&pins, &ids],
        )
    }

    fn release(&mut self, ticket: &str, ids: &[String]) -> Result<(), WriteError> {
        self.select(Evidence::Publications, "WHERE ticket=?", [ticket])?;
        self.select(Evidence::Proposals, "WHERE ticket=?", [ticket])?;
        self.select(Evidence::Refusals, "WHERE ticket=?", [ticket])?;
        self.renames(ids, ticket, &[], true)
    }

    fn renames(
        &mut self,
        ids: &[String],
        ticket: &str,
        paths: &[String],
        release: bool,
    ) -> Result<(), WriteError> {
        let ids = serde_json::to_string(ids)?;
        let paths = serde_json::to_string(paths)?;
        // Symbolic targets resolve in the reader. Include each possible linked checkpoint.
        let owners = if ids == "[]" {
            serde_json::to_string(&[ticket])?
        } else {
            self.db.query_row(
            "SELECT json_group_array(id) FROM (
                SELECT ?1 AS id WHERE ?1!=''
                UNION SELECT build_ticket FROM held_findings WHERE build_ticket!=''
                    AND finding_id IN (SELECT value FROM json_each(?2))
                UNION SELECT t.id FROM tickets t,json_each(t.finding_ids) f
                    WHERE t.state!='dropped' AND t.checkpoint!='' AND f.value IN (SELECT value FROM json_each(?2)))",
                [ticket, &ids], |row| row.get(0))?
        };
        let group = "WHERE batch IN (SELECT batch FROM bulk_workspace_tickets WHERE ticket IN (SELECT value FROM json_each(?)))";
        self.select(Evidence::Companions, group, [&owners])?;
        let tickets: String = self.db.query_row(
            "SELECT json_group_array(value) FROM (
                SELECT value FROM json_each(?1) UNION SELECT ticket FROM bulk_workspace_tickets
                WHERE batch IN (SELECT batch FROM bulk_workspace_tickets WHERE ticket IN (SELECT value FROM json_each(?1))))",
            [&owners], |row| row.get(0))?;
        self.select(
            Evidence::Tickets,
            "WHERE id IN (SELECT value FROM json_each(?1) UNION SELECT ticket FROM held_findings
             WHERE finding_id IN (SELECT value FROM json_each(?2)))",
            [&tickets, &ids],
        )?;
        self.select(Evidence::Findings,
            "WHERE finding_id IN (SELECT value FROM json_each(?1) UNION
                SELECT f.value FROM tickets t JOIN json_each(t.finding_ids) f JOIN held_findings h ON h.finding_id=f.value
                WHERE t.id IN (SELECT value FROM json_each(?2)) AND ((?3 AND t.id=?4)
                OR h.path IN (SELECT value FROM json_each(?5) UNION SELECT path FROM held_findings
                WHERE finding_id IN (SELECT value FROM json_each(?1)))))",
            (&ids, &tickets, release, ticket, &paths))?;
        let rows = self.db.query_row(
            "SELECT json_group_array(json_array(finding_id,path)) FROM (
              SELECT finding_id,path FROM finding_needs WHERE finding_id IN (SELECT value FROM json_each(?1))
              UNION SELECT finding_id,path FROM blocked_finding_needs WHERE finding_id IN (SELECT value FROM json_each(?1)))",
            [&ids], |row| row.get(0))?;
        self.groups.push(ProofRows {
            evidence: Evidence::Needs,
            rows,
        });
        Ok(())
    }
}

pub(super) fn read(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let [mut request]: [Value; 1] = serde_json::from_str(input)?;
    let proof: Proof = serde_json::from_value(request.clone())?;
    let mut selection = Selection {
        db,
        groups: Vec::new(),
    };
    if let Proof::YieldPath {
        id,
        path,
        reservation,
    } = proof
    {
        return selection.yield_path(&id, &path, &reservation);
    }
    selection.select(Evidence::Revision, "WHERE id=1", [])?;
    selection.select(Evidence::Sync, "WHERE id=1", [])?;
    match proof {
        Proof::BindingRenames { id, paths } => selection.renames(&[], &id, &paths, false)?,
        Proof::TicketRefuse { id, findings } => selection.release(&id, &findings)?,
        Proof::BulkRelease { id, entries } => {
            selection.release(
                &id,
                &entries.into_iter().map(|e| e.identity).collect::<Vec<_>>(),
            )?;
        },
        Proof::Build {
            decision: Build::Superseding { candidates },
        } => selection.withdrawal(&candidates)?,
        other => {
            let ids = match other {
                Proof::RenameProofs { ids }
                | Proof::Build {
                    decision: Build::Checkpoint { ids },
                } => ids,
                Proof::Build {
                    decision: Build::MarkBuilt { id },
                } => vec![id],
                Proof::Build {
                    decision: Build::MarkBuiltAtMerge { names },
                } => match build_marks::named(db, &names) {
                    Ok(ids) => ids,
                    Err(WriteError::Refused(error)) => {
                        request["decision"]["mark_built_at_merge"]["name_error"] = json!(error);
                        Vec::new()
                    },
                    Err(error) => return Err(error),
                },
                Proof::RecheckMerged => {
                    let mut query = db.prepare("SELECT h.finding_id FROM held_findings h JOIN tickets t ON t.id=h.build_ticket WHERE h.state='filed' AND t.state='merged' AND t.kind='proposal'")?;
                    query
                        .query_map([], |row| row.get(0))?
                        .collect::<Result<Vec<String>, _>>()?
                },
                _ => return Err(WriteError::Refused("unknown proof".into())),
            };
            selection.renames(&ids, "", &[], false)?;
        },
    }
    Ok(json!({"operation":"proof_rows","request":request,"groups":selection.groups}))
}

pub(super) fn share(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let [ids]: [Vec<String>; 1] = serde_json::from_str(input)?;
    let revision: i64 = db.query_row(
        "SELECT revision FROM ledger_revision WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    let revision =
        u64::try_from(revision).map_err(|error| WriteError::Refused(error.to_string()))?;
    proof_rows::share(db, ids, revision).map_err(|error| WriteError::Refused(error.to_string()))
}
