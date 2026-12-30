//! Shared checks for edit hook responses.

use std::error::Error;

use serde_json::Value;

pub(super) fn edit_context(notice: &Value) -> Result<&str, Box<dyn Error>> {
    let answer = &notice["hookSpecificOutput"];
    assert_eq!(answer["hookEventName"], "PreToolUse");
    assert!(answer.get("permissionDecision").is_none(), "{notice}");
    assert!(answer.get("permissionDecisionReason").is_none(), "{notice}");
    answer["additionalContext"]
        .as_str()
        .ok_or_else(|| "missing edit context".into())
}
