use serde_json::Value;
use serde_json::json;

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
