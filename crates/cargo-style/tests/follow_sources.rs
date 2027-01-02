//! Pass the file checks from a follow reply to the split.

mod schema {
    pub(super) fn owner<'a>(crates: &'a [String], _: &str) -> &'a str {
        assert_eq!(crates, [""; 0]);
        "."
    }
}
#[path = "../src/ticket/extension/coverage/split.rs"]
mod split;
mod support {
    pub(crate) mod parity;
    pub(crate) use parity::TestResult;
}
#[path = "support/ticket_proofs.rs"]
mod ticket_proofs;

use rusqlite::Connection;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use support::TestResult;
use support::parity::test_process::private_directory;

// The split belongs to the separate SQLite extension. This request has no rules or crates.
fn base(rule: &str) -> &str {
    assert_eq!(rule, "");
    rule
}

#[test]
fn follow_sources_supply_the_split() -> TestResult<()> {
    let directory = private_directory("cargo-style-follow-sources-");
    let root = directory.path();
    let restored = support::parity::restore(root, "next/queued-proposal-build")?;
    assert!(restored.status.success(), "{restored:?}");
    let root = root.join("queued-proposal");
    let ledger = root.join("ledger.sqlite");
    let db = Connection::open(&ledger)?;
    let tip: String = db.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
    let path = "crates/alpha/src/other.rs";
    let missing = "crates/alpha/src/missing.rs";
    let moves = "Rename other.rs to renamed.rs and moved.rs to companion.rs.";
    let incomplete = "Rename other.rs to renamed.rs and missing.rs to companion.rs.";
    // Waived findings keep their declarations unread even when both files exist.
    let cases = [
        ("0000000000000002", path, "rename", moves, true),
        ("0000000000000003", path, "rename", incomplete, false),
        ("0000000000000004", missing, "rename", moves, false),
        ("0000000000000005", path, "type", incomplete, true),
    ];
    let transaction = db.unchecked_transaction()?;
    for (id, file, kind, after, _) in cases {
        assert_eq!(
            transaction.execute(
                "INSERT INTO held_findings (finding_id,path,kind,after,before,state,rule,
                 line,text,rule_blob,ticket,proposal,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,'module','waived','rule',1,'','','','','','')",
                params![id, file, kind, after],
            )?,
            1
        );
    }
    transaction.commit()?;
    let rules = root.join("rules.json");
    std::fs::write(&rules, r#"{"rules":{}}"#)?;
    let request = json!({"operation":"follow","tip":tip,"ids":cases.map(|case| case.0),
        "rules":rules});
    let output = ticket_proofs::read(&root, &ledger, &request)?;
    assert!(output.status.success(), "{output:?}");
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    let mut candidates = Vec::new();
    for (index, (id, file, _, _, expected)) in cases.into_iter().enumerate() {
        let row = &reply["findings"][index];
        assert_eq!(row["id"], id);
        assert_eq!(row["declaration"]["status"], "declaration_not_read", "{id}");
        assert_eq!(row["sources_exist"], expected, "{id}");
        candidates.push(json!({"id":id,"path":file,"proposal":"decision.md",
            "declaration":"DeclarationNotRead","facts":{"exists":row["sources_exist"],
            "relocated":false,"ranked":false,"waits":false,"busy":false,
            "uncertain":false,"blocked_edit":false}}));
    }
    let split: split::Decision = serde_json::from_value(json!({"classify":{
        "candidates":candidates,"ready":0,"other":0,"crates":[],"scope":null,
        "unsynced":[],"skipped":[]}}))?;
    assert_eq!(split.read(), json!([{}, 2, 0, 0, 2]));
    Ok(())
}
