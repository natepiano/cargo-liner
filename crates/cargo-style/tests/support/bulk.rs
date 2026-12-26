//! Read workspace and refusal decisions without changing ticket membership.

use std::fs;
use std::path::Path;

use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

use super::TestResult;
use super::call;
use super::edit_fixture;
use super::successful;
use super::test_process;

fn setup(path: &Path) -> TestResult<Connection> {
    let db = edit_fixture(path)?;
    db.execute_batch(
        "ALTER TABLE held_findings ADD COLUMN kind TEXT DEFAULT 'restructure';
        ALTER TABLE held_findings ADD COLUMN before TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN after TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN line INTEGER DEFAULT 1;
        ALTER TABLE held_findings ADD COLUMN text TEXT DEFAULT '';
        CREATE TABLE bulk_workspace_tickets(ticket TEXT PRIMARY KEY,batch TEXT);",
    )?;
    Ok(db)
}

fn refused(path: &Path, request: &Value, message: &str) -> TestResult<()> {
    let output = call(path, "checkpoint", request)?;
    assert!(!output.status.success());
    assert_eq!(String::from_utf8(output.stderr)?.trim(), message);
    Ok(())
}

#[test]
fn bulk_share_checks_the_entire_group_and_limits_companions() -> TestResult<()> {
    let root = test_process::private_directory("bulk-share-");
    let path = root.path().join("db");
    let db = setup(&path)?;
    let request = json!({"operation":"share_checkpoint","ids":["2","1","1"]});
    refused(&path, &request, "unknown ticket 2")?;
    db.execute_batch(r#"UPDATE tickets SET state='checkpointed',branch='main',base='base',checkpoint='tip',rules='["rule"]',finding_ids='["finding"]';
        INSERT INTO tickets(id,kind,family,crate,state,branch,base,checkpoint,rules,finding_ids)
        VALUES ('2','proposal','names','.','merged','main','base','other','["rule"]','["b"]');
        UPDATE held_findings SET path='a.rs',kind='rename',before='old',after=finding_id;"#)?;
    refused(
        &path,
        &request,
        "workspace proof requires one rule, base, branch and checkpoint on same-family names or values proposal tickets",
    )?;
    db.execute_batch("UPDATE tickets SET checkpoint='tip'")?;
    let answer = successful(&call(&path, "checkpoint", &request)?)?;
    assert_eq!(answer["status"], "ready");
    assert_eq!(answer["members"], json!(["1", "2"]));
    successful(&call(&path, "share-checkpoint", &answer["members"])?)?;
    assert_eq!(
        successful(&call(&path, "checkpoint", &request)?)?["status"],
        "matching"
    );
    refused(
        &path,
        &json!({"operation":"share_checkpoint","ids":["2"]}),
        "workspace ticket already belongs to another proof group",
    )?;
    for (commit, count) in [("tip", 2), ("other", 1)] {
        let read = json!({"operation":"binding_renames","id":"1","paths":["a.rs","empty.rs"],"commit":commit});
        let result = successful(&call(&path, "checkpoint", &read)?)?;
        let pairs = result["renames"]["a.rs"]
            .as_array()
            .ok_or("missing pairs")?;
        assert_eq!(pairs.len(), count);
        assert_eq!(pairs[0]["new"], "finding");
        assert_eq!(result["renames"]["empty.rs"], json!([]));
    }
    Ok(())
}

#[test]
fn bulk_refusals_check_person_membership_and_publication() -> TestResult<()> {
    let root = test_process::private_directory("bulk-checks-");
    let path = root.path().join("db");
    let db = setup(&path)?;
    let mut request =
        json!({"operation":"ticket_refuse","id":"1","findings":[],"by":" ","reason":"skip"});
    refused(
        &path,
        &request,
        "ticket refuse requires a non-empty --by and --reason",
    )?;
    request["by"] = json!("person");
    refused(
        &path,
        &request,
        "ticket refuse requires at least one finding",
    )?;
    request["findings"] = json!(["b", "missing"]);
    refused(&path, &request, "unknown held finding missing")?;
    request["findings"] = json!(["b"]);
    db.execute_batch("UPDATE held_findings SET build_ticket='' WHERE finding_id='b'")?;
    refused(&path, &request, "b: finding does not belong to ticket 1")?;
    db.execute_batch("INSERT INTO ticket_publications VALUES('1')")?;
    refused(&path, &request, "1: publication is pending")?;
    db.execute_batch("DELETE FROM ticket_publications; UPDATE tickets SET state='merged'")?;
    refused(
        &path,
        &request,
        "1: refusal requires an assigned or checkpointed proposal ticket",
    )?;
    request["reason"] = json!(" ");
    refused(
        &path,
        &request,
        "ticket refuse requires a non-empty --by and --reason",
    )?;
    Ok(())
}

#[test]
fn bulk_refusals_preserve_each_rule_and_skip_repeats() -> TestResult<()> {
    let root = test_process::private_directory("bulk-decisions-");
    let path = root.path().join("db");
    let db = setup(&path)?;
    for (name, rule) in [("proposal.md", "rule"), ("other.md", "other")] {
        let issue = root.path().join(name);
        fs::write(&issue, format!("---\nstyle_rule: {rule}\n---\n"))?;
        let file = issue.to_str().ok_or("invalid path")?;
        db.execute(
            "UPDATE ticket_proposals SET proposal=? WHERE proposal=?",
            [file, name],
        )?;
        db.execute(
            "UPDATE held_findings SET proposal=? WHERE proposal=?",
            [file, name],
        )?;
    }
    let mut request = json!({"operation":"ticket_refuse","id":"1","findings":["d"],"by":"person","reason":"skip"});
    let other = root.path().join("other.md");
    refused(
        &path,
        &request,
        &format!(
            "1: refusal leaves issue {} without a finding of its rule other",
            other.display()
        ),
    )?;
    db.execute_batch("UPDATE held_findings SET state='waived' WHERE finding_id='b'")?;
    request["findings"] = json!(["c", "b", "c"]);
    for state in ["assigned", "checkpointed"] {
        db.execute("UPDATE tickets SET state=?", [state])?;
        let result = successful(&call(&path, "checkpoint", &request)?)?;
        assert_eq!(result["kept"], json!(["finding", "d"]));
        assert_eq!(result["edit"]["entries"][0]["identity"], "c");
        assert_eq!(result["edit"]["entries"][1]["identity"], "b");
    }
    db.execute_batch(
        "INSERT INTO bulk_refusals VALUES ('b','1','skip','now'),('c','1','skip','now')",
    )?;
    assert_eq!(
        successful(&call(&path, "checkpoint", &request)?)?["status"],
        "matching"
    );
    Ok(())
}

#[test]
fn build_checks_claims_prefixes_and_person_readings() -> TestResult<()> {
    let root = test_process::private_directory("build-claims-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    let request = |decision: Value| json!({"operation":"build","decision":decision});
    let built = request(json!({"mark_built":{"id":"b"}}));
    let unbuilt = request(json!({"mark_unbuilt":{"names":["c","b","b"],"by":"ana"}}));
    for (decision, message) in [
        (
            json!({"mark_built":{"id":"missing"}}),
            "unknown held finding missing",
        ),
        (
            json!({"mark_unbuilt":{"names":["q"],"by":"ana"}}),
            "no finding q",
        ),
        (
            json!({"mark_unbuilt":{"names":[""],"by":"ana"}}),
            " matches 4 findings",
        ),
        (
            json!({"record_person_applied":{"b":"ana"}}),
            "b: finding is not built",
        ),
        (
            json!({"return_to_filed":{"b":null}}),
            "b: finding is not built",
        ),
    ] {
        let output = call(&path, "checkpoint", &request(decision))?;
        assert!(!output.status.success());
        assert_eq!(String::from_utf8(output.stderr)?.trim_end(), message);
    }
    for input in [&built, &unbuilt] {
        refused(&path, input, "b: build ticket 1 still holds the finding")?;
    }
    for (ticket, message) in [
        ("missing", "unknown ticket missing"),
        ("", "b: no merged build ticket"),
    ] {
        db.execute(
            "UPDATE held_findings SET build_ticket=? WHERE finding_id='b'",
            [ticket],
        )?;
        refused(&path, &built, message)?;
        refused(&path, &unbuilt, message)?;
    }
    db.execute_batch(
        "UPDATE held_findings SET build_ticket='1'; UPDATE tickets SET state='dropped'",
    )?;
    refused(&path, &built, "b: no merged build ticket")?;
    db.execute_batch("UPDATE tickets SET state='merged',kind='read'")?;
    refused(&path, &unbuilt, "b: no merged build ticket")?;
    db.execute_batch("UPDATE tickets SET kind='proposal'")?;
    let reply = successful(&call(&path, "checkpoint", &unbuilt)?)?;
    assert_eq!(
        reply["effects"],
        json!([{"unbuilt":{"identities":["b","c"],"person":"ana"}}])
    );
    db.execute(
        "UPDATE held_findings SET state='waived' WHERE finding_id='c'",
        [],
    )?;
    refused(&path, &unbuilt, "c: cannot mark a waived finding unbuilt")?;
    db.execute_batch("UPDATE held_findings SET state='waived'")?;
    refused(&path, &built, "b: cannot mark a waived finding built")?;
    refused(&path, &unbuilt, "b: cannot mark a waived finding unbuilt")?;
    db.execute_batch("UPDATE held_findings SET state='built'")?;
    assert_eq!(
        successful(&call(&path, "checkpoint", &built)?)?["effects"],
        json!([])
    );
    for (decision, effects) in [
        (
            json!({"return_to_filed":{"c":"ana","b":null}}),
            json!([{"refile":{"identity":"b","person":"preserve"}},{"refile":{"identity":"c","person":{"by":"ana"}}}]),
        ),
        (
            json!({"record_person_applied":{"b":"ana"}}),
            json!([{"confirm":{"identity":"b","person":"ana"}}]),
        ),
    ] {
        assert_eq!(
            successful(&call(&path, "checkpoint", &request(decision))?)?["effects"],
            effects
        );
    }
    Ok(())
}
