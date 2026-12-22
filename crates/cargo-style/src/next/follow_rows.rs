//! Columns shared by the transaction reader and the declaration request.
//! Only these fixed names enter SQL. The request supplies values.

pub(super) const TABLES: &[(&str, &str)] = &[
    ("ledger_revision", "revision"),
    ("sync", "id tip style_branch"),
    (
        "held_findings",
        "finding_id path line text followed_at anchor_commit ticket rule rule_blob kind before after followed_from followed_from_line followed_from_commit build_ticket state proposal created_at",
    ),
    (
        "tickets",
        "id checkpoint base state branch rules finding_ids",
    ),
    ("bulk_workspace_tickets", "ticket batch"),
    ("finding_needs", "finding_id path"),
    ("blocked_finding_needs", "finding_id path"),
    ("rule_texts", "blob text"),
    ("judgments", "id rule ticket verdict"),
    (
        "active_judgments",
        "id rule ticket path rule_blob input_fingerprint commit verdict input_scope declared_scope read_files recorded_at",
    ),
];
