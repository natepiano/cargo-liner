use serde_json::Value;
use serde_json::json;

pub(super) const SCHEMA: &str = "
    CREATE TABLE schema_version(version INTEGER NOT NULL);
    INSERT INTO schema_version VALUES(54);
    CREATE TABLE ticket_counter(id INTEGER PRIMARY KEY, value INTEGER NOT NULL);
    INSERT INTO ticket_counter VALUES(1, 0);
    CREATE TABLE tickets(id TEXT PRIMARY KEY, unit TEXT, kind TEXT, family TEXT, rule TEXT,
        crate TEXT, files TEXT, sites TEXT, rules TEXT, rule_blobs TEXT, state TEXT,
        branch TEXT, checkpoint TEXT, created_at TEXT, updated_at TEXT, proposal TEXT,
        cells TEXT, finding_ids TEXT, base TEXT DEFAULT '');
    CREATE TABLE ticket_proposals(ticket TEXT, proposal TEXT, PRIMARY KEY(ticket, proposal));
    CREATE TABLE ticket_reservations(ticket TEXT PRIMARY KEY, plan TEXT);
    CREATE TABLE ticket_publications(ticket TEXT PRIMARY KEY);
    CREATE TABLE ticket_predecessors(ticket TEXT, predecessor TEXT, PRIMARY KEY(ticket,predecessor));
    CREATE TABLE blocked_finding_needs(finding_id TEXT, path TEXT, PRIMARY KEY(finding_id,path));
    CREATE TABLE finding_needs(finding_id TEXT, path TEXT, recorded_at TEXT, PRIMARY KEY(finding_id,path));
    CREATE TABLE ticket_batch_owners(ticket TEXT PRIMARY KEY, batch TEXT);
    CREATE TABLE rule_texts(blob TEXT PRIMARY KEY, text BLOB);
    CREATE TABLE held_findings(finding_id TEXT PRIMARY KEY, rule TEXT, path TEXT, state TEXT,
        proposal TEXT, build_ticket TEXT, updated_at TEXT);
    INSERT INTO held_findings VALUES('finding','rule','src/lib.rs','filed','proposal.md','','');
    CREATE TABLE ledger_revision(revision INTEGER);
    INSERT INTO ledger_revision VALUES(0);
    CREATE TRIGGER ticket_revision AFTER INSERT ON tickets BEGIN
        UPDATE ledger_revision SET revision=revision+1;
    END;";

pub(super) fn draft() -> Value {
    let blob = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    json!({
        "id": "1", "unit": "names", "kind": "proposal", "family": "names", "member": ".",
        "files": "[\"src/lib.rs\"]", "rules": "[\"rule\"]", "rule": "", "sites": "[]",
        "cells": "[]", "proposal": "proposal.md", "decisions": ["proposal.md"],
        "batch": "batch", "recorded_at": "stamp", "finding_ids": "[\"finding\"]",
        "pins": [{"rule": "rule", "text": [], "blob": blob}],
        "rule_blobs": format!("{{\"rule\": \"{blob}\"}}")
    })
}
