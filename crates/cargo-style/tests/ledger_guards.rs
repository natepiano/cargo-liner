//! Check that no ledger change can lose a finding.

#[path = "../src/child_wait.rs"]
mod child_wait;
#[path = "../src/test_process.rs"]
#[expect(dead_code, reason = "This test uses only part of the process runner.")]
mod test_process;
#[path = "support/test_result.rs"]
mod test_result;
#[path = "support/ticket_fixture.rs"]
mod ticket_fixture;
#[path = "support/ticket_writer.rs"]
mod ticket_writer;

use std::path::Path;
use std::process::Output;
use std::time::Instant;

use rusqlite::Connection;
use rusqlite::StatementStatus;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use test_process::private_directory;
use test_result::TestResult;
use ticket_fixture::draft;
use ticket_writer::call;
use ticket_writer::fixture_ledger;
use ticket_writer::successful;

const LEDGER: &str = include_str!("../src/ticket/extension/ledger.sql");
const VERSION: i64 = 54;
const FINDINGS: usize = 2000;

const CLEAN: i64 = 1;
const EXCEPTION: i64 = 2;
const FIXED: i64 = 3;
const WAIVED: i64 = 4;
const HELD: i64 = 5;
const REMOVED: i64 = 6;
const MISSING: i64 = 7;
const EARLIER: i64 = 8;
const OTHER_TICKET: i64 = 9;
const EARLIER_EXCEPTION: i64 = 10;
const EARLIER_HELD: i64 = 11;
const EARLIER_WAIVED: i64 = 12;
const EARLIER_FIXED: i64 = 13;

const DELETE_REFUSAL: &str = "a finding is never deleted";
const JUDGMENT_REFUSAL: &str = "open the finding before the delete";
const WITHDRAWAL_REFUSAL: &str = "a finding is withdrawn only for";
const DECISION_REFUSAL: &str = "a ticket keeps at least one decision with a finding";

/// A current ledger with two open findings and one judgment for each verdict.
fn ledger(path: &Path) -> TestResult<Connection> {
    let db = fixture_ledger(path, LEDGER)?;
    db.execute_batch("CREATE TABLE schema_version(version INTEGER NOT NULL)")?;
    db.execute("INSERT INTO schema_version VALUES(?)", [VERSION])?;
    for identity in ["finding", "other"] {
        add_finding(&db, identity, "src/lib.rs", "")?;
    }
    for (id, verdict) in [
        (CLEAN, "clean"),
        (EXCEPTION, "exception"),
        (FIXED, "fixed"),
        (WAIVED, "waived"),
        (HELD, "held"),
        (REMOVED, "removed"),
    ] {
        add_judgment(&db, id, "src/lib.rs", verdict)?;
    }
    Ok(db)
}

/// A ledger for a test that starts no other process.
fn memory_ledger() -> TestResult<Connection> { ledger(Path::new(":memory:")) }

/// Add an unfiled finding, or a filed finding when it has a decision.
fn add_finding(
    db: &Connection,
    identity: &str,
    path: &str,
    decision: &str,
) -> rusqlite::Result<usize> {
    db.execute(
        "INSERT INTO held_findings(finding_id,rule,path,line,text,kind,before,after,rule_blob,
             ticket,state,proposal,created_at,updated_at)
         VALUES(?1,'rule',?2,1,?1,'rename','','','blob','reader',
             CASE WHEN ?3='' THEN 'unfiled' ELSE 'filed' END,?3,'then','then')",
        [identity, path, decision],
    )
}

fn add_judgment(db: &Connection, id: i64, path: &str, verdict: &str) -> rusqlite::Result<usize> {
    db.execute(
        r#"INSERT INTO judgments(id,rule,rule_blob,input_scope,input_fingerprint,path,"commit",
             verdict,verdict_detail,ticket,worker,recorded_at)
         VALUES(?1,'rule','blob','scope','fingerprint-'||?1,?2,'base',?3,'','1','worker','then')"#,
        params![id, path, verdict],
    )
}

/// Add an assigned ticket with two findings of one decision and one finding of another.
fn add_ticket(db: &Connection) -> rusqlite::Result<()> {
    for (identity, path, decision) in [
        ("a", "a.rs", "one.md"),
        ("b", "b.rs", "one.md"),
        ("c", "c.rs", "two.md"),
    ] {
        add_finding(db, identity, path, decision)?;
    }
    db.execute_batch(
        r#"UPDATE held_findings SET build_ticket='1' WHERE finding_id IN ('a','b','c');
        INSERT INTO tickets(id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,state,
            branch,checkpoint,created_at,updated_at,proposal,finding_ids)
        VALUES('1','names','proposal','names','','.','["a.rs","b.rs","c.rs"]','[]','["rule"]',
            '{"rule":"blob"}','assigned','refs/heads/test','','then','then','one.md',
            '["a","b","c"]');
        INSERT INTO ticket_proposals VALUES('1','one.md'),('1','two.md');"#,
    )
}

fn revision(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT revision FROM ledger_revision", [], |row| row.get(0))
}

/// Call a writer at the present revision of the ledger.
fn send(db: &Connection, path: &Path, action: &str, mut request: Value) -> TestResult<Output> {
    request["revision"] = json!(revision(db)?);
    request["recorded_at"] = json!("now");
    call(path, action, &request)
}

fn apply(db: &Connection, path: &Path, action: &str, request: Value) -> TestResult<()> {
    let reply = successful(&send(db, path, action, request)?)?;
    assert_eq!(reply["status"], "applied", "{action}");
    Ok(())
}

fn assert_refused(output: &Output, reason: &str) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{reason}");
    assert!(error.contains(reason), "{error}");
}

fn assert_guarded(result: rusqlite::Result<usize>, reason: &str) -> TestResult<()> {
    let error = result
        .err()
        .ok_or_else(|| format!("the ledger accepted a change: {reason}"))?
        .to_string();
    assert!(error.contains(reason), "{error}");
    Ok(())
}

fn text(db: &Connection, query: &str) -> rusqlite::Result<String> {
    db.query_row(query, [], |row| row.get(0))
}

/// The state, the builder and the reader of a finding.
fn finding(db: &Connection, identity: &str) -> rusqlite::Result<String> {
    db.query_row(
        "SELECT state||'|'||build_ticket||'|'||ticket FROM held_findings WHERE finding_id=?",
        [identity],
        |row| row.get(0),
    )
}

fn decisions(db: &Connection) -> rusqlite::Result<String> {
    text(
        db,
        "SELECT group_concat(proposal,' ') FROM (
             SELECT proposal FROM ticket_proposals ORDER BY proposal)",
    )
}

/// Write the record, withdraw the finding with these columns, and then undo both.
fn withdraw(db: &Connection, record: &str, columns: &str) -> rusqlite::Result<usize> {
    db.execute_batch("BEGIN")?;
    let result = db.execute_batch(record).and_then(|()| {
        db.execute(
            &format!(
                "UPDATE held_findings SET state='withdrawn'{columns} WHERE finding_id='finding'"
            ),
            [],
        )
    });
    db.execute_batch("ROLLBACK")?;
    result
}

#[test]
fn the_ledger_never_deletes_a_finding() -> TestResult<()> {
    let db = memory_ledger()?;
    assert_guarded(
        db.execute("DELETE FROM held_findings WHERE finding_id='finding'", []),
        DELETE_REFUSAL,
    )?;
    assert_eq!(finding(&db, "finding")?, "unfiled||reader");
    Ok(())
}

#[test]
fn the_ledger_keeps_a_judgment_that_withdrew_a_finding() -> TestResult<()> {
    let db = memory_ledger()?;
    db.execute(
        "UPDATE held_findings SET state='withdrawn',withdrawn_by=? WHERE finding_id='finding'",
        [CLEAN],
    )?;
    let delete = |id: i64| db.execute("DELETE FROM judgments WHERE id=?", [id]);
    assert_guarded(delete(CLEAN), JUDGMENT_REFUSAL)?;
    assert_eq!(delete(FIXED)?, 1);
    db.execute(
        "UPDATE held_findings SET state='unfiled' WHERE finding_id='finding'",
        [],
    )?;
    assert_eq!(delete(CLEAN)?, 1);
    Ok(())
}

#[test]
fn the_ledger_accepts_each_recorded_reason() -> TestResult<()> {
    let db = memory_ledger()?;
    let mut reasons = vec![
        ("", ",duplicate_of='other'".to_owned()),
        ("", ",declaration_gone_at='tip'".to_owned()),
        (
            "INSERT INTO rule_body_withdrawals VALUES('finding','blob')",
            String::new(),
        ),
        (
            "INSERT INTO fold_withdrawals VALUES('finding','now')",
            String::new(),
        ),
    ];
    reasons.extend(
        [CLEAN, EXCEPTION, FIXED, WAIVED].map(|judgment| ("", format!(",withdrawn_by={judgment}"))),
    );
    for (record, columns) in reasons {
        assert_eq!(withdraw(&db, record, &columns)?, 1, "{record}{columns}");
    }
    Ok(())
}

#[test]
fn the_ledger_refuses_a_withdrawal_without_a_recorded_reason() -> TestResult<()> {
    let db = memory_ledger()?;
    let mut forms = vec![
        ("", String::new()),
        ("", ",text='not a fault',waived_by='person'".to_owned()),
        ("", ",duplicate_of='finding'".to_owned()),
        ("", ",duplicate_of='missing'".to_owned()),
        ("", ",declaration_gone_at=''".to_owned()),
        (
            "INSERT INTO rule_body_withdrawals VALUES('other','blob')",
            String::new(),
        ),
        (
            "INSERT INTO fold_withdrawals VALUES('other','now')",
            String::new(),
        ),
    ];
    forms
        .extend([HELD, REMOVED, MISSING].map(|judgment| ("", format!(",withdrawn_by={judgment}"))));
    for (record, columns) in forms {
        assert_guarded(withdraw(&db, record, &columns), WITHDRAWAL_REFUSAL)
            .map_err(|error| format!("{record}{columns}: {error}"))?;
    }
    assert_eq!(finding(&db, "finding")?, "unfiled||reader");
    Ok(())
}

#[test]
fn a_finding_that_a_held_judgment_withdrew_before_accepts_other_updates() -> TestResult<()> {
    let db = memory_ledger()?;
    let guard = text(
        &db,
        "SELECT sql FROM sqlite_schema WHERE name='guard_finding_withdrawal'",
    )?;
    // An older program wrote this row before the ledger had the guard.
    db.execute_batch("DROP TRIGGER guard_finding_withdrawal")?;
    let withdrawal =
        "UPDATE held_findings SET state='withdrawn',withdrawn_by=? WHERE finding_id='finding'";
    db.execute(withdrawal, [HELD])?;
    db.execute_batch(&guard)?;

    assert_eq!(db.execute(withdrawal, [HELD])?, 1);
    let update = |columns: &str| {
        db.execute(
            &format!("UPDATE held_findings SET {columns} WHERE finding_id='finding'"),
            [],
        )
    };
    assert_eq!(update("line=2,updated_at='now'")?, 1);
    assert_eq!(update("state='unfiled'")?, 1);
    assert_guarded(db.execute(withdrawal, [HELD]), WITHDRAWAL_REFUSAL)
}

#[test]
fn a_shorter_finding_list_removes_the_decision_without_a_finding() -> TestResult<()> {
    let db = memory_ledger()?;
    add_ticket(&db)?;
    let shorten = |list: &str| db.execute("UPDATE tickets SET finding_ids=?", [list]);
    shorten(r#"["a","c"]"#)?;
    assert_eq!(decisions(&db)?, "one.md two.md");
    shorten(r#"["a"]"#)?;
    assert_eq!(decisions(&db)?, "one.md");
    for list in ["[]", r#"["missing"]"#] {
        db.execute_batch(r#"UPDATE tickets SET finding_ids='["a","b"]'"#)?;
        assert_guarded(shorten(list), DECISION_REFUSAL)?;
        assert_eq!(
            text(&db, "SELECT finding_ids FROM tickets")?,
            r#"["a","b"]"#
        );
        assert_eq!(decisions(&db)?, "one.md");
    }
    Ok(())
}

#[test]
fn a_fold_and_its_separation_record_each_reason() -> TestResult<()> {
    let root = private_directory("guard-fold-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    let fold = json!({"first":"finding","identity":"joined","text":"joined","before":"","after":"",
        "anchor":"base","members":["finding","other"]});
    apply(&db, &path, "fold", fold)?;
    for member in ["finding", "other"] {
        assert_eq!(finding(&db, member)?, "withdrawn||reader");
    }
    let unfold = json!({"restored":["finding","other"],"withdrawn":["joined"]});
    apply(&db, &path, "unfold", unfold)?;
    for member in ["finding", "other"] {
        assert_eq!(finding(&db, member)?, "unfiled||reader");
    }
    assert_eq!(finding(&db, "joined")?, "withdrawn||reader");
    assert_eq!(
        text(&db, "SELECT finding_id FROM fold_withdrawals")?,
        "joined"
    );
    Ok(())
}

#[test]
fn an_equal_finding_must_exist() -> TestResult<()> {
    let root = private_directory("guard-duplicate-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    add_finding(&db, "filed", "src/lib.rs", "one.md")?;
    let duplicate = |target: &str| {
        json!({"identity":"filed","source":"one.md","proposal":"one.md",
            "qualified":target})
    };
    let refused = send(&db, &path, "duplicate", duplicate("missing"))?;
    assert_refused(&refused, WITHDRAWAL_REFUSAL);
    assert_eq!(finding(&db, "filed")?, "filed||reader");
    apply(&db, &path, "duplicate", duplicate("other"))?;
    assert_eq!(finding(&db, "filed")?, "withdrawn||reader");
    Ok(())
}

#[test]
fn a_removed_declaration_withdraws_its_finding() -> TestResult<()> {
    let root = private_directory("guard-follow-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    let follow = json!({"tip":"tip","moves":[],"renames":[],"removals":["finding"]});
    apply(&db, &path, "follow", follow)?;
    assert_eq!(finding(&db, "finding")?, "withdrawn||reader");
    assert_eq!(finding(&db, "other")?, "unfiled||reader");
    Ok(())
}

fn withdrawal(cancelled: &[&str], identity: &str, reason: &Value) -> Value {
    json!({"cancelled":cancelled,"generations":[],
        "withdrawn":[{"identity":identity,"reason":reason}]})
}

#[test]
fn only_a_judgment_without_a_fault_supersedes_a_finding() -> TestResult<()> {
    let root = private_directory("guard-superseded-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    let superseded =
        |judgment: i64| withdrawal(&[], "finding", &json!({"superseding_judgment":judgment}));
    let refused = send(&db, &path, "withdraw-superseded", superseded(HELD))?;
    assert_refused(&refused, WITHDRAWAL_REFUSAL);
    assert_eq!(finding(&db, "finding")?, "unfiled||reader");
    apply(&db, &path, "withdraw-superseded", superseded(CLEAN))?;
    assert_eq!(finding(&db, "finding")?, "withdrawn||reader");
    Ok(())
}

#[test]
fn a_rule_change_and_the_restore_of_its_ticket_pass() -> TestResult<()> {
    let root = private_directory("guard-rule-change-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    add_ticket(&db)?;
    db.execute_batch("UPDATE tickets SET checkpoint='tip'")?;
    let change = withdrawal(&["1"], "a", &json!({"rule_body_changed":"new-blob"}));
    apply(&db, &path, "withdraw-superseded", change)?;
    assert_eq!(finding(&db, "a")?, "withdrawn||reader");
    assert_eq!(finding(&db, "b")?, "filed||reader");
    assert_eq!(text(&db, "SELECT state FROM tickets")?, "dropped");
    apply(&db, &path, "restore-checkpoint", json!({"id":"1"}))?;
    for identity in ["a", "b", "c"] {
        assert_eq!(finding(&db, identity)?, "filed|1|reader");
    }
    assert_eq!(text(&db, "SELECT state FROM tickets")?, "checkpointed");
    assert_eq!(decisions(&db)?, "one.md two.md");
    Ok(())
}

/// Withdraw the finding with this SQL, then hold it for the ticket "next".
/// Give the reply and the finding after it.
fn hold_after(withdrawal: &str) -> TestResult<(Output, String)> {
    let root = private_directory("guard-hold-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    db.execute_batch(withdrawal)?;
    assert_eq!(finding(&db, "finding")?, "withdrawn||reader");
    let hold = json!({"identity":"finding","ticket":"next","anchor":"tip","path":"src/lib.rs",
        "line":2,"text":"finding","change":"take_over"});
    let output = send(&db, &path, "hold", hold)?;
    let row = finding(&db, "finding")?;
    Ok((output, row))
}

fn assert_hold_opens(withdrawal: &str) -> TestResult<()> {
    let (output, row) = hold_after(withdrawal)?;
    assert_eq!(successful(&output)?["status"], "applied");
    assert_eq!(row, "unfiled||next");
    Ok(())
}

fn assert_hold_refuses(withdrawal: &str, reason: &str) -> TestResult<()> {
    let (output, row) = hold_after(withdrawal)?;
    assert_refused(
        &output,
        &format!("finding: the finding stays withdrawn: {reason}"),
    );
    assert_eq!(row, "withdrawn||reader");
    Ok(())
}

#[test]
fn a_hold_opens_a_finding_that_a_later_judgment_withdrew() -> TestResult<()> {
    assert_hold_opens(&format!(
        "UPDATE held_findings SET state='withdrawn',withdrawn_by={CLEAN}
         WHERE finding_id='finding';"
    ))
}

#[test]
fn a_hold_opens_a_finding_whose_declaration_was_gone() -> TestResult<()> {
    assert_hold_opens(
        "UPDATE held_findings SET state='withdrawn',declaration_gone_at='tip'
         WHERE finding_id='finding';",
    )
}

#[test]
fn a_hold_opens_a_finding_whose_joined_finding_does_not_exist() -> TestResult<()> {
    // The guard permits the second update, because it does not change the state.
    assert_hold_opens(
        "UPDATE held_findings SET state='withdrawn',duplicate_of='other'
         WHERE finding_id='finding';
         UPDATE held_findings SET duplicate_of='missing' WHERE finding_id='finding';",
    )
}

#[test]
fn a_hold_opens_a_finding_whose_joined_finding_would_open_too() -> TestResult<()> {
    assert_hold_opens(&format!(
        "UPDATE held_findings SET state='withdrawn',withdrawn_by={CLEAN} WHERE finding_id='other';
         UPDATE held_findings SET state='withdrawn',duplicate_of='other'
         WHERE finding_id='finding';"
    ))
}

#[test]
fn a_hold_opens_a_finding_whose_joined_finding_has_a_new_rule_text() -> TestResult<()> {
    assert_hold_opens(
        "INSERT INTO rule_body_withdrawals VALUES('other','new-blob');
         UPDATE held_findings SET state='withdrawn' WHERE finding_id='other';
         UPDATE held_findings SET state='withdrawn',duplicate_of='other'
         WHERE finding_id='finding';",
    )
}

#[test]
fn a_hold_refuses_a_finding_with_its_own_new_rule_text() -> TestResult<()> {
    assert_hold_refuses(
        "INSERT INTO rule_body_withdrawals VALUES('finding','new-blob');
         UPDATE held_findings SET state='withdrawn' WHERE finding_id='finding';",
        "its rule text changed",
    )
}

#[test]
fn a_hold_refuses_a_member_of_a_separated_fold() -> TestResult<()> {
    assert_hold_refuses(
        "INSERT INTO fold_withdrawals VALUES('other','now');
         UPDATE held_findings SET state='withdrawn' WHERE finding_id='other';
         UPDATE held_findings SET state='withdrawn',duplicate_of='other'
         WHERE finding_id='finding';",
        "it is equal to finding other",
    )
}

#[test]
fn a_hold_refuses_the_joined_finding_of_a_separated_fold() -> TestResult<()> {
    assert_hold_refuses(
        "INSERT INTO fold_withdrawals VALUES('finding','now');
         UPDATE held_findings SET state='withdrawn' WHERE finding_id='finding';",
        "its members are separate again",
    )
}

#[test]
fn a_hold_refuses_a_finding_that_is_equal_to_an_open_finding() -> TestResult<()> {
    assert_hold_refuses(
        "UPDATE held_findings SET state='withdrawn',duplicate_of='other'
         WHERE finding_id='finding';",
        "it is equal to finding other",
    )
}

#[test]
fn a_hold_refuses_a_filed_finding_that_a_later_judgment_withdrew() -> TestResult<()> {
    assert_hold_refuses(
        &format!(
            "UPDATE held_findings SET state='withdrawn',proposal='one.md',withdrawn_by={CLEAN}
             WHERE finding_id='finding';"
        ),
        &format!(
            "judgment {CLEAN} closed its decision; after the ticket merges, \
             correct-clean-to-held --ticket 1 --rule rule --path src/lib.rs can open it"
        ),
    )
}

#[test]
fn a_hold_refusal_names_no_correction_without_a_ticket() -> TestResult<()> {
    let (output, row) = hold_after(&format!(
        "UPDATE judgments SET ticket='outside' WHERE id={CLEAN};
         UPDATE held_findings SET state='withdrawn',proposal='one.md',withdrawn_by={CLEAN}
         WHERE finding_id='finding';"
    ))?;
    assert_refused(&output, &format!("judgment {CLEAN} closed its decision"));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!error.contains("correct-clean-to-held"), "{error}");
    assert_eq!(row, "withdrawn||reader");
    Ok(())
}

fn plan() -> String { json!({"base":"base","paths":[["a.rs","edit"]]}).to_string() }

#[test]
fn a_path_yield_keeps_each_finding_and_opens_what_its_judgment_withdrew() -> TestResult<()> {
    let root = private_directory("guard-yield-path-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    add_ticket(&db)?;
    add_judgment(&db, MISSING, "c.rs", "clean")?;
    add_finding(&db, "unfiled", "c.rs", "")?;
    db.execute_batch("UPDATE held_findings SET ticket='1' WHERE finding_id IN ('unfiled','c')")?;
    db.execute(
        "UPDATE held_findings SET state='withdrawn',withdrawn_by=? WHERE finding_id='finding'",
        [MISSING],
    )?;
    let request = json!({"id":"1","plan":plan(),"edit":{"action":"yield-path","path":"c.rs"}});
    apply(&db, &path, "yield-path", request)?;
    assert_eq!(finding(&db, "c")?, "filed||1");
    assert_eq!(finding(&db, "unfiled")?, "unfiled||1");
    assert_eq!(finding(&db, "finding")?, "unfiled||reader");
    assert_eq!(decisions(&db)?, "one.md");
    // The path has no judgment, so the refill gives it to a reader again.
    let judged: i64 = db.query_row(
        "SELECT count(*) FROM judgments WHERE path='c.rs'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(judged, 0);
    Ok(())
}

#[test]
fn a_finding_yield_removes_the_decision_without_a_finding() -> TestResult<()> {
    let root = private_directory("guard-yield-findings-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    add_ticket(&db)?;
    let request = |named: &[&str]| {
        json!({"id":"1","plan":plan(),"edit":{"action":"yield-findings","named":named,
            "paths":{"a":["a.rs"],"b":["b.rs"],"c":["c.rs"]}}})
    };
    let refused = send(&db, &path, "yield-findings", request(&["a", "b", "c"]))?;
    assert_refused(&refused, "cannot yield all findings");
    apply(&db, &path, "yield-findings", request(&["c"]))?;
    assert_eq!(finding(&db, "c")?, "filed||reader");
    assert_eq!(decisions(&db)?, "one.md");
    Ok(())
}

#[test]
fn a_refusal_keeps_each_decision() -> TestResult<()> {
    let root = private_directory("guard-refuse-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    add_ticket(&db)?;
    let request = |identity: &str| {
        json!({"id":"1","edit":{"action":"refuse",
            "entries":[{"identity":identity,"reason":"not possible"}],
            "decision_rules":{"one.md":"rule","two.md":"rule"}}})
    };
    let refused = send(&db, &path, "refuse", request("c"))?;
    assert_refused(
        &refused,
        "two.md: no remaining finding of the decision rule",
    );
    assert_eq!(finding(&db, "c")?, "filed|1|reader");
    apply(&db, &path, "refuse", request("b"))?;
    assert_eq!(finding(&db, "b")?, "filed||reader");
    assert_eq!(decisions(&db)?, "one.md two.md");
    Ok(())
}

#[test]
fn a_ticket_passes_from_add_to_drop() -> TestResult<()> {
    let root = private_directory("guard-drop-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    db.execute_batch(
        "UPDATE held_findings SET state='filed',proposal='proposal.md' WHERE finding_id='finding'",
    )?;
    let added = successful(&call(&path, "add", &draft())?)?;
    assert_eq!(added["status"], "queued");
    let assignment = json!({"id":"1","branch":"refs/heads/test","tip":"","plan":plan(),
        "predecessors":{},"recorded_at":"now"});
    successful(&call(&path, "assign", &assignment)?)?;
    assert_eq!(finding(&db, "finding")?, "filed|1|reader");
    let drop = json!({"id":"1","state":"assigned","recorded_at":"now"});
    successful(&call(&path, "drop", &drop)?)?;
    assert_eq!(finding(&db, "finding")?, "filed||reader");
    assert_eq!(decisions(&db)?, "proposal.md");
    Ok(())
}

#[test]
fn only_a_held_judgment_accepts_a_waiver() -> TestResult<()> {
    let root = private_directory("guard-waive-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    let waiver = |id: i64| {
        json!({"identities":["finding"],"provenance":"ledger","actor":"ledger",
            "judgments":[[id,"later"]],"detail":"rule does not apply"})
    };
    let judgment = |id: i64| {
        let query = format!(
            "SELECT verdict||'|'||verdict_detail||'|'||recorded_at FROM judgments WHERE id={id}"
        );
        text(&db, &query)
    };
    let row = "SELECT state||'|'||built_at||'|'||waive_provenance||'|'||waived_by||'|'||updated_at
               FROM held_findings WHERE finding_id='finding'";
    let before = revision(&db)?;
    let refused = send(&db, &path, "waive-held", waiver(CLEAN))?;
    assert_refused(&refused, "expected a held judgment");
    assert_eq!(revision(&db)?, before);
    assert_eq!(text(&db, row)?, "unfiled||unrecorded||then");
    assert_eq!(judgment(CLEAN)?, "clean||then");

    apply(&db, &path, "waive-held", waiver(HELD))?;
    assert_eq!(text(&db, row)?, "waived||ledger|ledger|now");
    assert_eq!(judgment(HELD)?, "waived|rule does not apply|later");
    Ok(())
}

/// A waived finding whose judgment withdrew two findings. One of these has a second reason.
fn waived_ledger(path: &Path) -> TestResult<Connection> {
    let db = ledger(path)?;
    add_judgment(&db, MISSING, "waived.rs", "waived")?;
    add_finding(&db, "waived", "waived.rs", "")?;
    db.execute_batch(&format!(
        "UPDATE held_findings SET state='waived',waive_provenance='unit' WHERE finding_id='waived';
         UPDATE held_findings SET state='withdrawn',withdrawn_by={MISSING}
         WHERE finding_id='finding';
         UPDATE held_findings SET state='withdrawn',withdrawn_by={MISSING},duplicate_of='waived'
         WHERE finding_id='other';"
    ))?;
    Ok(db)
}

fn restoration(db: &Connection) -> rusqlite::Result<Value> {
    let cells = [["rule", "waived.rs"]];
    Ok(json!({"revision":revision(db)?,"recorded_at":"now","cells":cells,"detail":"held again"}))
}

/// The waived finding and the finding without a second reason are open.
fn assert_waive_ended(db: &Connection) -> TestResult<()> {
    let verdict = format!("SELECT verdict FROM judgments WHERE id={MISSING}");
    assert_eq!(text(db, &verdict)?, "held");
    assert_eq!(finding(db, "waived")?, "unfiled||reader");
    assert_eq!(finding(db, "finding")?, "unfiled||reader");
    assert_eq!(finding(db, "other")?, "withdrawn||reader");
    Ok(())
}

/// Add earlier judgments, which each withdrew one finding: one of ticket 1 for each verdict
/// except removed, and a clean judgment of ticket 2.
fn add_earlier_judgments(db: &Connection, path: &str) -> rusqlite::Result<()> {
    for (id, identity, ticket, verdict) in [
        (EARLIER, "earlier", "1", "clean"),
        (OTHER_TICKET, "other-ticket", "2", "clean"),
        (EARLIER_EXCEPTION, "exception", "1", "exception"),
        (EARLIER_HELD, "held", "1", "held"),
        (EARLIER_WAIVED, "earlier-waived", "1", "waived"),
        (EARLIER_FIXED, "fixed", "1", "fixed"),
    ] {
        add_judgment(db, id, path, "clean")?;
        add_finding(db, identity, path, "")?;
        db.execute(
            "UPDATE held_findings SET state='withdrawn',withdrawn_by=? WHERE finding_id=?",
            params![id, identity],
        )?;
        db.execute(
            "UPDATE judgments SET recorded_at='before',ticket=?,verdict=? WHERE id=?",
            params![ticket, verdict, id],
        )?;
    }
    Ok(())
}

/// Ticket 1 changed to held for the cell. That opens only what its clean and waived judgments
/// withdrew.
fn assert_earlier_opened(db: &Connection) -> TestResult<()> {
    for identity in ["earlier", "earlier-waived"] {
        assert_eq!(finding(db, identity)?, "unfiled||reader", "{identity}");
    }
    for identity in ["other-ticket", "exception", "held", "fixed"] {
        assert_eq!(finding(db, identity)?, "withdrawn||reader", "{identity}");
    }
    Ok(())
}

#[test]
fn an_unwaive_opens_what_an_earlier_judgment_of_the_ticket_withdrew() -> TestResult<()> {
    let root = private_directory("guard-unwaive-earlier-");
    let path = root.path().join("db");
    let db = waived_ledger(&path)?;
    add_earlier_judgments(&db, "waived.rs")?;
    let request = json!({"restore":restoration(&db)?,"identities":["waived"],"person":"person"});
    successful(&call(&path, "unwaive-held", &request)?)?;
    assert_waive_ended(&db)?;
    assert_earlier_opened(&db)
}

#[test]
fn an_unwaive_opens_what_its_judgment_withdrew() -> TestResult<()> {
    let root = private_directory("guard-unwaive-");
    let path = root.path().join("db");
    let db = waived_ledger(&path)?;
    let request = json!({"restore":restoration(&db)?,"identities":["waived"],"person":"person"});
    successful(&call(&path, "unwaive-held", &request)?)?;
    assert_waive_ended(&db)
}

#[test]
fn a_replaced_waive_opens_what_its_judgment_withdrew() -> TestResult<()> {
    let root = private_directory("guard-replace-");
    let path = root.path().join("db");
    let db = waived_ledger(&path)?;
    let request =
        json!({"restore":restoration(&db)?,"identity":"waived","after":"new","person":""});
    successful(&call(&path, "replace-held", &request)?)?;
    assert_waive_ended(&db)
}

fn merge(restamps: &Value) -> Value {
    json!({"id":"1","checkpoint":"tip","restamps":restamps,"moves":[],"checks":[
        {"identity":"a","outcome":"applied"},{"identity":"b","outcome":"not_applied"},
        {"identity":"c","outcome":"unchecked"}]})
}

/// Merge a held judgment over a stored judgment with this verdict, which withdrew the finding.
/// Give the finding after the merge.
fn restamp_over(verdict: &str) -> TestResult<String> {
    let root = private_directory("guard-restamp-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    add_ticket(&db)?;
    add_judgment(&db, MISSING, "src/lib.rs", "clean")?;
    db.execute_batch(&format!(
        r#"UPDATE tickets SET state='checkpointed',checkpoint='tip';
        UPDATE held_findings SET state='withdrawn',withdrawn_by={MISSING}
        WHERE finding_id='finding';
        UPDATE judgments SET "commit"='tip',input_fingerprint='new',generation=-1,
        verdict='{verdict}' WHERE id={MISSING};"#
    ))?;
    let restamps = json!([{"judgment_id":HELD,"scope":"scope","fingerprint":"new"}]);
    apply(&db, &path, "merge", merge(&restamps))?;
    let stored = format!("SELECT verdict||generation FROM judgments WHERE id={MISSING}");
    assert_eq!(text(&db, &stored)?, "held0");
    Ok(finding(&db, "finding")?)
}

#[test]
fn a_restamp_to_held_opens_what_the_stored_judgment_withdrew() -> TestResult<()> {
    assert_eq!(restamp_over("clean")?, "unfiled||reader");
    Ok(())
}

#[test]
fn a_restamp_over_a_held_judgment_keeps_its_old_finding_closed() -> TestResult<()> {
    assert_eq!(restamp_over("held")?, "withdrawn||reader");
    Ok(())
}

#[test]
fn a_restamp_to_a_new_held_row_opens_what_an_earlier_judgment_withdrew() -> TestResult<()> {
    let root = private_directory("guard-restamp-new-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    add_ticket(&db)?;
    add_earlier_judgments(&db, "src/lib.rs")?;
    db.execute_batch("UPDATE tickets SET state='checkpointed',checkpoint='tip'")?;
    let restamps = json!([{"judgment_id":HELD,"scope":"scope","fingerprint":"new"}]);
    apply(&db, &path, "merge", merge(&restamps))?;
    let verdict = r#"SELECT verdict FROM judgments WHERE "commit"='tip'"#;
    assert_eq!(text(&db, verdict)?, "held");
    assert_earlier_opened(&db)
}

#[test]
fn a_merge_keeps_each_finding_and_decision() -> TestResult<()> {
    let root = private_directory("guard-merge-");
    let path = root.path().join("db");
    let db = ledger(&path)?;
    add_ticket(&db)?;
    db.execute_batch("UPDATE tickets SET state='checkpointed',checkpoint='tip'")?;
    apply(&db, &path, "merge", merge(&json!([])))?;
    assert_eq!(finding(&db, "a")?, "built|1|reader");
    assert_eq!(finding(&db, "b")?, "filed||reader");
    assert_eq!(finding(&db, "c")?, "filed|1|reader");
    assert_eq!(decisions(&db)?, "one.md two.md");
    Ok(())
}

/// Run a change of one row, print its time, and return its count of SQLite steps.
fn steps(db: &Connection, change: &str) -> rusqlite::Result<i32> {
    let mut statement = db.prepare(change)?;
    let start = Instant::now();
    assert_eq!(statement.execute([])?, 1, "{change}");
    println!("{:?}: {change}", start.elapsed());
    Ok(statement.get_status(StatementStatus::VmStep))
}

#[test]
fn the_guards_do_not_scan_the_ledger() -> TestResult<()> {
    let mut counts = Vec::new();
    for size in [1, FINDINGS] {
        let db = memory_ledger()?;
        add_ticket(&db)?;
        let start = Instant::now();
        db.execute_batch(&format!(
            "WITH RECURSIVE number(value) AS (
                 SELECT 1 UNION ALL SELECT value+1 FROM number WHERE value<{size})
             INSERT INTO held_findings(finding_id,rule,path,line,text,kind,before,after,rule_blob,
                 ticket,state,proposal,created_at,updated_at)
             SELECT 'row-'||value,'rule','src/'||value||'.rs',1,'text','rename','','','blob',
                 'reader','unfiled','','then','then' FROM number"
        ))?;
        println!("{:?}: {size} findings", start.elapsed());
        counts.push([
            steps(
                &db,
                &format!(
                    "UPDATE held_findings SET state='withdrawn',withdrawn_by={CLEAN}
                     WHERE finding_id='row-{size}'"
                ),
            )?,
            steps(&db, &format!("DELETE FROM judgments WHERE id={FIXED}"))?,
            steps(
                &db,
                r#"UPDATE tickets SET finding_ids='["a","b"]' WHERE id='1'"#,
            )?,
        ]);
    }
    println!("steps: {counts:?}");
    let [small, large] = counts.as_slice() else {
        return Err("expected two ledgers".into());
    };
    // A scan of the findings needs more steps in the large ledger.
    for (few, many) in small.iter().zip(large) {
        assert!(*many < few * 2, "{few} steps became {many}");
    }
    Ok(())
}
