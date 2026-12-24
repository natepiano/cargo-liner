//! Hook response construction and invocation shared by acceptance and reader checks.

use std::error::Error;
use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::AmbientHarnessSession;
use cargo_berth_test_support::spawn_hook_verb;
use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub(crate) fn bash_payload(working_directory: &Path, session_id: &str) -> Value {
    serde_json::json!({
        "tool_name": "Bash",
        "cwd": working_directory,
        "tool_input": {"command": "true"},
        "session_id": session_id,
    })
}

/// Save the worktree fingerprint before the test writes a file.
pub(crate) fn begin_bash_with(executable: &Path, root: &Path, session: &str) -> TestResult<Value> {
    let payload = bash_payload(root, session);
    let output = spawn_hook_verb(
        executable,
        root,
        "post-tool-use",
        &serde_json::to_vec(&payload)?,
        &AmbientHarnessSession::Absent,
    )?;
    if !output.status.success() {
        return Err(failure(format!("Bash baseline failed: {output:?}")));
    }
    Ok(payload)
}

/// The harness event one hook response answers, and the continuation field it states.
///
/// The two events state different response objects, and the difference is a contract:
/// `berth_post_bash.sh` reports `continue`, and `berth_session_start.sh` deliberately
/// reports none, because a session-start response cannot stop anything the harness is
/// already going to do. Naming the event rather than passing its bare string keeps that
/// difference on one type instead of at every comparison.
#[derive(Clone, Copy)]
pub(crate) enum HookResponseEvent {
    /// A `PostToolUse` response, which states that the session continues.
    PostToolUse,
    /// A `SessionStart` response, which states no continuation field at all.
    SessionStart,
}

impl HookResponseEvent {
    const fn name(self) -> &'static str {
        match self {
            Self::PostToolUse => "PostToolUse",
            Self::SessionStart => "SessionStart",
        }
    }
}

/// The two sentences one hook response puts in front of the reader.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct HookFeedback {
    pub(crate) system_message:     String,
    pub(crate) additional_context: String,
}

/// One hook response, read the way a harness reads it.
pub(crate) fn hook_feedback(
    output: &Output,
    event: HookResponseEvent,
    context: &str,
) -> TestResult<HookFeedback> {
    let event_name = event.name();
    if output.status.code() != Some(0) {
        return Err(failure(format!(
            "{context} should exit 0 like the hook it replaces, exited with {:?}: stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    if !output.stderr.is_empty() {
        return Err(failure(format!(
            "{context} should keep its response on stdout: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let response: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        failure(format!(
            "{context} stdout should be one hook response object: {error}; stdout={}",
            String::from_utf8_lossy(&output.stdout)
        ))
    })?;
    let observed_event = required_string(&response, "/hookSpecificOutput/hookEventName", context)?;
    if observed_event != event_name {
        return Err(failure(format!(
            "{context} should name the {event_name} event, named {observed_event:?}"
        )));
    }
    assert_stated_continuation(&response, event, context)?;
    expected_hook_feedback(&response, context)
}

/// Each event states its own continuation field, and `SessionStart` states none.
///
/// `berth_post_bash.sh` reports `continue`, so a `PostToolUse` response reports it too. The
/// installed `berth_session_start.sh` deliberately reports no continuation field, because a
/// session-start response cannot stop anything the harness is already going to do; moving
/// the two events onto one shared writer must not add the field the installed hook omits.
fn assert_stated_continuation(
    response: &Value,
    event: HookResponseEvent,
    context: &str,
) -> TestResult {
    let stated = response.get("continue");
    match event {
        HookResponseEvent::PostToolUse => {
            if stated == Some(&Value::Bool(true)) {
                return Ok(());
            }
            Err(failure(format!(
                "{context} should report that the session continues: {response}"
            )))
        },
        HookResponseEvent::SessionStart => stated.map_or_else(
            || Ok(()),
            |stated| {
                Err(failure(format!(
                    "{context} states a continuation field the installed hook omits: {stated}"
                )))
            },
        ),
    }
}

/// Read the expected message and context from a frozen hook response object.
pub(crate) fn expected_hook_feedback(response: &Value, context: &str) -> TestResult<HookFeedback> {
    Ok(HookFeedback {
        system_message:     required_string(response, "/systemMessage", context)?.to_owned(),
        additional_context: required_string(
            response,
            "/hookSpecificOutput/additionalContext",
            context,
        )?
        .to_owned(),
    })
}

fn required_string<'value>(
    value: &'value Value,
    pointer: &str,
    context: &str,
) -> TestResult<&'value str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| failure(format!("{context} should carry string {pointer}")))
}

fn failure(message: impl Into<String>) -> Box<dyn Error> {
    std::io::Error::other(message.into()).into()
}
