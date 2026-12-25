//! Plan closes and refreshes for issues with withdrawn findings.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::io::ErrorKind;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;

use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::decisions::DecisionFinding;
use crate::ledger_read::decisions::DecisionFindingState;
use crate::ledger_read::decisions::DecisionRows;
use crate::ledger_read::decisions::Withdrawal;
use crate::queue::proposal_header::ProposalHeader;
use crate::queue::proposals::ProposalSource;
use crate::queue::request::QueueError;
use crate::queue::state;

pub(crate) const SUBCOMMAND: &str = "proposal-withdrawal";
const SCHEMA: u32 = 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingWithdrawal {
    issue:  PathBuf,
    reason: Withdrawal,
}

#[derive(Serialize)]
struct WithdrawalPlan {
    schema:          u32,
    ledger_revision: LedgerRevision,
    closes:          Vec<IssueClose>,
    refreshes:       Vec<PathBuf>,
}

#[derive(Serialize)]
struct IssueClose {
    issue:  PathBuf,
    reason: String,
}

#[derive(Debug, thiserror::Error)]
enum PlanFailure {
    #[error(
        "usage: cargo style proposal-withdrawal --ledger <ledger.sqlite> [--proposals <proposals.json>]"
    )]
    Usage,
    #[error(transparent)]
    Ledger(#[from] LedgerReadFailure),
    #[error("cannot read the supplied proposals")]
    Proposals(#[source] QueueError),
    #[error("cannot read record {path}")]
    Record { path: PathBuf, source: io::Error },
    #[error("cannot decode or encode the proposal withdrawal plan")]
    Json(#[from] serde_json::Error),
    #[error("cannot finish the proposal withdrawal plan")]
    Output(#[from] io::Error),
}

pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match answer(arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cargo-style: {}", crate::error_chain(&error));
            ExitCode::FAILURE
        },
    }
}

fn answer(mut arguments: impl Iterator<Item = OsString>) -> Result<(), PlanFailure> {
    let (Some(flag), Some(ledger)) = (arguments.next(), arguments.next()) else {
        return Err(PlanFailure::Usage);
    };
    if flag != "--ledger" {
        return Err(PlanFailure::Usage);
    }
    let proposals = match (arguments.next(), arguments.next(), arguments.next()) {
        (None, None, None) => ProposalSource::Files,
        (Some(flag), Some(path), None) if flag == "--proposals" => {
            state::read_state(Path::new(&path))
                .map(ProposalSource::Supplied)
                .map_err(PlanFailure::Proposals)?
        },
        _ => return Err(PlanFailure::Usage),
    };
    let pending = serde_json::from_reader(io::stdin().lock())?;
    let plan = LedgerSnapshot::read_projection(Path::new(&ledger), |connection| {
        WithdrawalPlan::read(connection, &pending, &proposals)
    })?;
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &plan)?;
    writeln!(output)?;
    Ok(())
}

impl WithdrawalPlan {
    fn read(
        connection: &Connection,
        pending: &BTreeMap<String, PendingWithdrawal>,
        proposals: &ProposalSource,
    ) -> Result<Self, PlanFailure> {
        let mut issues: BTreeSet<&Path> = pending.values().map(|row| row.issue.as_path()).collect();
        let pending_issues = serde_json::to_string(&issues)?;
        let rows = DecisionRows::read_for_proposal_withdrawal(connection, &pending_issues)?;
        let mut plan = Self {
            schema:          SCHEMA,
            ledger_revision: LedgerRevision::read(connection)?,
            closes:          Vec::new(),
            refreshes:       Vec::new(),
        };
        let mut by_issue = BTreeMap::<_, Vec<_>>::new();
        for row in &rows.findings {
            if row.proposal.as_os_str().is_empty() {
                continue;
            }
            let issue = row.proposal.as_path();
            by_issue.entry(issue).or_default().push(row);
            if matches!(&row.state, DecisionFindingState::Withdrawn(reason) if reason.triggers_follow())
            {
                let _ = issues.insert(issue);
            }
        }
        for issue in issues {
            let rows: &[&DecisionFinding] = by_issue.get(issue).map_or(&[], Vec::as_slice);
            match proposals.read(issue) {
                Ok(proposal) => plan.add_issue(issue, &proposal.header(), rows, pending),
                Err(error) if error.kind() == ErrorKind::NotFound => {},
                Err(source) => {
                    return Err(PlanFailure::Record {
                        path: issue.to_owned(),
                        source,
                    });
                },
            }
        }
        Ok(plan)
    }

    fn add_issue(
        &mut self,
        issue: &Path,
        header: &ProposalHeader<'_>,
        rows: &[&DecisionFinding],
        pending: &BTreeMap<String, PendingWithdrawal>,
    ) {
        if header.values("status") != ["open"] {
            return;
        }
        let mut reasons = BTreeMap::new();
        for row in rows {
            let reason = match (pending.get(&row.id), &row.state) {
                (Some(proof), _) => &proof.reason,
                (None, DecisionFindingState::Withdrawn(reason)) => reason,
                (None, _) => {
                    if is_style_decision(header) {
                        self.refreshes.push(issue.to_owned());
                    }
                    return;
                },
            };
            let _ = reasons.insert(&row.id, reason.reason());
        }
        let reasons = reasons
            .into_iter()
            .map(|(id, reason)| format!("{id} ({reason})"))
            .collect::<Vec<_>>()
            .join(", ");
        self.closes.push(IssueClose {
            issue:  issue.to_owned(),
            reason: format!("nothing left to build: withdrawn: {reasons}"),
        });
    }
}

fn is_style_decision(header: &ProposalHeader<'_>) -> bool {
    ["proposal", "style"]
        .iter()
        .all(|tag| header.values("tags").contains(tag))
        && ["style_rule", "style_crate", "style_rule_blob"]
            .iter()
            .all(|key| !header.value(key).is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::fs;
    use std::path::Path;

    use rusqlite::Connection;
    use serde_json::json;

    use super::PlanFailure;
    use super::ProposalSource;
    use super::WithdrawalPlan;
    use crate::test_process;

    const DECISION: &str = "---\nstatus: open\ntags: [proposal, style]\n\
        style_rule: names\nstyle_crate: demo\nstyle_rule_blob: pin\n---\n";
    const LEDGER: &str = "
        CREATE TABLE held_findings (
            finding_id TEXT PRIMARY KEY, rule TEXT DEFAULT 'names', rule_blob TEXT DEFAULT 'pin',
            path TEXT DEFAULT 'src/lib.rs', line INTEGER DEFAULT 1, text TEXT DEFAULT 'old',
            ticket TEXT DEFAULT '1', proposal TEXT, kind TEXT DEFAULT 'rename',
            build_ticket TEXT DEFAULT '', state TEXT, followed_at TEXT DEFAULT '',
            created_at TEXT DEFAULT '', updated_at TEXT DEFAULT '', withdrawn_by INTEGER DEFAULT 0,
            duplicate_of TEXT DEFAULT '', declaration_gone_at TEXT DEFAULT ''
        );
        CREATE TABLE rule_body_withdrawals (finding_id TEXT, rule_blob TEXT);
        CREATE TABLE fold_withdrawals (finding_id TEXT, unfolded_at TEXT);
        CREATE TABLE ledger_revision (id INTEGER PRIMARY KEY, revision INTEGER);
        INSERT INTO ledger_revision VALUES (1, 17);
    ";

    #[test]
    fn plans_pending_withdrawals_and_recovers_after_the_ledger_write() -> Result<(), Box<dyn Error>>
    {
        let directory = test_process::private_directory("cargo-style-proposal-withdrawal-");
        let close = directory.path().join("close.md");
        let refresh = directory.path().join("refresh.md");
        let closed = directory.path().join("closed.md");
        let duplicate = directory.path().join("duplicate.md");
        let missing = directory.path().join("missing.md");
        fs::write(&close, DECISION)?;
        fs::write(&refresh, DECISION)?;
        fs::write(&closed, DECISION.replace("status: open", "status: closed"))?;
        fs::write(&duplicate, DECISION)?;
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(LEDGER)?;
        for (id, issue, state, judgment, duplicate_of) in [
            ("z", &close, "withdrawn", 0, "a"),
            ("a", &close, "filed", 0, ""),
            ("b", &refresh, "withdrawn", 42, ""),
            ("c", &refresh, "built", 0, ""),
            ("d", &closed, "withdrawn", 12, ""),
            ("e", &duplicate, "withdrawn", 0, "q"),
            ("f", &missing, "withdrawn", 11, ""),
        ] {
            let _ = connection.execute(
                "INSERT INTO held_findings(finding_id,proposal,state,withdrawn_by,duplicate_of)
                 VALUES (?1,?2,?3,?4,?5)",
                rusqlite::params![id, issue.to_string_lossy(), state, judgment, duplicate_of],
            )?;
        }
        let pending = serde_json::from_value(json!({
            "a": {"issue": close, "reason": {"kind": "rule_body_changed", "value": "123456789"}}
        }))?;
        let expected = json!({
            "schema": 1, "ledger_revision": {"revision": 17},
            "closes": [{
                "issue": close,
                "reason": "nothing left to build: withdrawn: a (rule body changed to 12345678), z (duplicate of a)"
            }],
            "refreshes": [refresh],
        });
        assert_eq!(
            serde_json::to_value(WithdrawalPlan::read(
                &connection,
                &pending,
                &ProposalSource::Files
            )?)?,
            expected
        );

        let _ = connection.execute(
            "UPDATE held_findings SET state='withdrawn' WHERE finding_id='a'",
            [],
        )?;
        let _ = connection.execute(
            "INSERT INTO rule_body_withdrawals VALUES ('a','123456789')",
            [],
        )?;
        assert_eq!(
            serde_json::to_value(WithdrawalPlan::read(
                &connection,
                &BTreeMap::new(),
                &ProposalSource::Files
            )?)?,
            expected
        );

        // The supplied state is live. The saved files keep their earlier state.
        let decision = |status: &str| {
            json!({"fields": {
                "status": [status], "tags": ["issue", "proposal", "style"],
                "style_rule": ["names"], "style_crate": ["demo"], "style_rule_blob": ["pin"],
            }, "body": ""})
        };
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let supplied = ProposalSource::Supplied(serde_json::from_value(json!({
            text(&close): decision("closed"),
            text(&refresh): decision("closed"),
            text(&closed): decision("open"),
        }))?);
        let plan = serde_json::to_value(WithdrawalPlan::read(
            &connection,
            &BTreeMap::new(),
            &supplied,
        )?)?;
        assert_eq!(plan["refreshes"], json!([]));
        assert_eq!(
            plan["closes"]
                .as_array()
                .ok_or("the closes are not a list")?
                .iter()
                .map(|close| &close["issue"])
                .collect::<Vec<_>>(),
            [&json!(closed)]
        );

        // An absent file is skipped above. A file without UTF-8 text stops the plan.
        fs::write(&close, b"---\nstatus: \xff\n---\n")?;
        assert!(matches!(
            WithdrawalPlan::read(&connection, &BTreeMap::new(), &ProposalSource::Files),
            Err(PlanFailure::Record { path, .. }) if path == close
        ));
        Ok(())
    }
}
