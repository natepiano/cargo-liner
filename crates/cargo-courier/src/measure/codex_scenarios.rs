//! The Codex route and the quiet period of a Codex thread.

use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use uuid::Uuid;

use super::attempt::Attempt;
use super::claim::ClaimFile;
use super::claude_scenarios;
use super::constants::BUILDER_NAME;
use super::constants::CHECK_TIMES;
use super::constants::CODEX_HOME;
use super::constants::CODEX_ON;
use super::constants::CODEX_SHORT_QUIET;
use super::constants::CODEX_STARTED;
use super::constants::COURIER_NAME;
use super::constants::FILL;
use super::constants::GROUP_TEXT_BYTES;
use super::constants::LARGE_TEXT_BYTES;
use super::constants::LAST_CHECK;
use super::constants::LONG_NOTICE_FACT;
use super::constants::LONG_QUIET;
use super::constants::QUIET_WAIT;
use super::constants::SEND;
use super::constants::SEND_LONG_TEXT;
use super::constants::SEND_SHORT_TEXT;
use super::constants::SHORT_NOTICE_FACT;
use super::constants::SHORT_TEXT;
use super::constants::SMALL_TEXT_BYTES;
use super::constants::STATUS;
use super::constants::TESTER_NAME;
use super::constants::WAKE;
use super::peers;
use super::peers::BUILDER;
use super::peers::Behavior;
use super::peers::CodexServer;
use super::peers::QUEUE_ADD;
use super::report::Fact;
use super::report::Run;
use super::scenarios;
use super::step;
use super::step::StepError;
use super::storage_scenarios;
use super::test_settings;
use super::workspace::Workspace;
use crate::cli::Command;
use crate::constants::CHECKSUM_PREFIX;
use crate::constants::FROM;
use crate::constants::TO;
use crate::mailbox::SCHEDULE_FILE;
use crate::message::Timestamp;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;
use crate::prompt::AT;
use crate::prompt::DIGEST;
use crate::prompt::HOLD;
use crate::prompt::HOLD_COMMAND;
use crate::prompt::SETTLE;
use crate::prompt::SETTLE_COMMAND;
use crate::prompt::THREAD;
use crate::prompt::TURN;
use crate::routing::CODEX_THREAD;
use crate::routing::Duty;
use crate::send::TEXT;
use crate::send::URGENT;
use crate::transport::codex::CONTROL_SOCKET;
use crate::transport::codex::HISTORY_PREFIX;
use crate::transport::codex::HISTORY_SUFFIX;
use crate::transport::codex::SESSIONS;

/// The account and thread of builder on one private machine.
struct Recipient {
    thread:  String,
    history: PathBuf,
    socket:  PathBuf,
}

impl Recipient {
    fn prepare(attempt: &Attempt) -> Result<Self, StepError> {
        let machine = attempt.machine();
        let home = machine.runtime().join(CODEX_HOME);
        let socket = home.join(CONTROL_SOCKET);
        fs::create_dir_all(socket.parent().ok_or_else(|| StepError::Unexpected {
            step:  "create the socket folder".to_owned(),
            found: socket.display().to_string(),
        })?)?;
        let thread = Uuid::now_v7().to_string();
        let day = jiff::Timestamp::now().strftime("%Y/%m/%d").to_string();
        let folder = home.join(SESSIONS).join(day);
        fs::create_dir_all(&folder)?;
        let history = folder.join(format!("{HISTORY_PREFIX}example-{thread}{HISTORY_SUFFIX}"));
        fs::write(&history, b"")?;

        let path = machine.staff_file();
        let mut staff = storage_scenarios::read_json(&path)?;
        let Some(rows) = staff["rows"].as_array_mut() else {
            return Err(StepError::Unexpected {
                step:  "read the staff rows".to_owned(),
                found: staff["rows"].to_string(),
            });
        };
        for row in rows {
            if row["name"] == BUILDER_NAME {
                row["home"] = json!(home);
                row["current_session"] = json!(thread);
            } else if row["name"] == COURIER_NAME {
                row["home"] = json!(home);
                row["duties"] = json!([Duty::CodexDelivery.to_string()]);
            }
        }
        storage_scenarios::index_staff(machine, &staff)?;
        Ok(Self {
            thread,
            history,
            socket,
        })
    }

    fn server(&self, behavior: Behavior) -> Result<CodexServer, StepError> {
        Ok(CodexServer::start(&self.socket, behavior, &[&self.thread])?)
    }
}

/// Requires exactly `N` queue requests and returns them.
fn submissions<const N: usize>(server: &CodexServer) -> Result<[Value; N], StepError> {
    server
        .received(QUEUE_ADD)
        .try_into()
        .map_err(|requests: Vec<Value>| StepError::Unexpected {
            step:  QUEUE_ADD.to_owned(),
            found: requests.len().to_string(),
        })
}

/// Measures the size of the notice with its headers.
fn notice(name: &'static str, request: &Value) -> Result<Fact, StepError> {
    let text = request["input"][0]["text"]
        .as_str()
        .ok_or_else(|| StepError::Unexpected {
            step:  name.to_owned(),
            found: request.to_string(),
        })?;
    Ok(Fact {
        name,
        value: text.len() as u64,
    })
}

/// Delivers two single messages and a group through the mailbox.
pub(super) fn stored(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, CODEX_SHORT_QUIET)?;
    let recipient = Recipient::prepare(&attempt)?;
    let server = recipient.server(Behavior::Complete(recipient.history.clone()))?;
    for (wake, messages) in [
        (
            "wake for short text",
            &[(SEND_SHORT_TEXT, SMALL_TEXT_BYTES)][..],
        ),
        (
            "wake for long text",
            &[(SEND_LONG_TEXT, LARGE_TEXT_BYTES)][..],
        ),
        (
            "wake for group",
            &[
                ("send first of group", GROUP_TEXT_BYTES[0]),
                ("send second of group", GROUP_TEXT_BYTES[1]),
            ][..],
        ),
    ] {
        for &(name, bytes) in messages {
            scenarios::send_stored_to(&attempt, name, BUILDER_NAME, &FILL.repeat(bytes))?;
        }
        thread::sleep(QUIET_WAIT);
        let output = attempt.run(wake, &WAKE, b"")?;
        step::require_success(wake, &output)?;
        attempt.require_no_mail(wake, BUILDER)?;
    }
    let [short, long, group] = submissions(&server)?;
    let mut run = attempt.finish()?;
    run.facts = vec![
        notice(SHORT_NOTICE_FACT, &short)?,
        notice(LONG_NOTICE_FACT, &long)?,
        notice("group notice bytes", &group)?,
    ];
    Ok(run)
}

/// Sends short and long urgent messages directly to a Codex thread.
pub(super) fn send_direct(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, CODEX_ON)?;
    let recipient = Recipient::prepare(&attempt)?;
    let server = recipient.server(Behavior::Complete(recipient.history.clone()))?;
    let sender = Uuid::now_v7().to_string();
    for (name, bytes) in [
        (SEND_SHORT_TEXT, SMALL_TEXT_BYTES),
        (SEND_LONG_TEXT, LARGE_TEXT_BYTES),
    ] {
        let output = claude_scenarios::direct(&attempt, name, &FILL.repeat(bytes))
            .env(CODEX_THREAD, &sender)
            .output()?;
        step::require_result(name, &output, Outcome::Sent, DeliveryState::Confirmed)?;
    }
    let [short, long] = submissions(&server)?;
    let mut run = attempt.finish()?;
    run.facts = vec![
        notice(SHORT_NOTICE_FACT, &short)?,
        notice(LONG_NOTICE_FACT, &long)?,
    ];
    Ok(run)
}

/// Confirms one submission on the last receipt check.
pub(super) fn receipt_late(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(
        workspace,
        &format!("{CODEX_ON}{}", test_settings(CHECK_TIMES)),
    )?;
    let recipient = Recipient::prepare(&attempt)?;
    let server = recipient.server(Behavior::Accept)?;
    let text = FILL.repeat(SMALL_TEXT_BYTES);
    let words = [
        SEND,
        FROM,
        TESTER_NAME,
        TO,
        BUILDER_NAME,
        URGENT,
        TEXT,
        &text,
    ];
    let output = attempt.run(SEND, &words, b"")?;
    let id = step::require_result(SEND, &output, Outcome::Kept, DeliveryState::Submitted)?;
    let [request] = submissions(&server)?;
    let offsets = attempt.settings().receipts.check_offsets;
    let mut claim = ClaimFile::read(attempt.machine())?;
    let mut checks = 1;
    claim.require_checks(SEND, checks)?;
    let mut intervals = offsets.windows(2);
    let last = intervals.next_back().ok_or_else(|| StepError::Unexpected {
        step:  LAST_CHECK.to_owned(),
        found: format!("{offsets:?}"),
    })?;
    let wake = |claim: ClaimFile, pair: &[Duration], input: &Value| -> Result<String, StepError> {
        let name = format!("wake after {} seconds", pair[1].as_secs());
        claim.submit_earlier(pair[1].saturating_sub(pair[0]))?;
        peers::append_input(&recipient.history, input)?;
        let output = attempt.run(&name, &WAKE, b"")?;
        step::require_success(&name, &output)?;
        Ok(name)
    };
    // The history was empty at submission.
    let mut offset = 0;
    for pair in intervals {
        let unrelated = json!({
            "threadId": recipient.thread,
            "clientUserMessageId": Uuid::now_v7().to_string(),
            "input": [{"text": SHORT_TEXT}],
        });
        let name = wake(claim, pair, &unrelated)?;
        claim = ClaimFile::read(attempt.machine())?;
        let next = claim.cursor_offset()?;
        step::require(
            next > offset,
            &name,
            format_args!("the cursor moved from {offset} to {next}"),
        )?;
        offset = next;
        checks += 1;
        claim.require_checks(&name, checks)?;
    }
    wake(claim, last, &request)?;
    attempt.require_no_mail(LAST_CHECK, BUILDER)?;
    let count = server.received(QUEUE_ADD).len();
    step::require(count == 1, QUEUE_ADD, count)?;
    let output = attempt
        .machine()
        .run(&scenarios::status_words_to(BUILDER_NAME, &id), b"")?;
    step::require_result(STATUS, &output, Outcome::Sent, DeliveryState::Confirmed)?;
    // The confirmed status proves the last check.
    checks += 1;
    let mut run = attempt.finish()?;
    run.facts.push(Fact {
        name:  "receipt checks",
        value: checks,
    });
    Ok(run)
}

/// Stores routine mail and measures both prompt commands for a user turn.
pub(super) fn prompt_hold_settle(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(
        workspace,
        &format!("{CODEX_ON}{}", test_settings(LONG_QUIET)),
    )?;
    let recipient = Recipient::prepare(&attempt)?;
    scenarios::send_stored_to(&attempt, SEND, BUILDER_NAME, SHORT_TEXT)?;
    let mut record: Value = serde_json::from_str(CODEX_STARTED)?;
    record["payload"]["turn_attribution"]["turn_trigger"] = json!("user");
    let turn = record["payload"]["turn_id"]
        .as_str()
        .ok_or_else(|| StepError::Unexpected {
            step:  "read the turn ID".to_owned(),
            found: record.to_string(),
        })?;
    let now = Timestamp::now().to_string();
    let digest = peers::checksum(SHORT_TEXT.as_bytes());
    let prompt = Command::Prompt.word();
    let words = [
        prompt,
        HOLD,
        THREAD,
        &recipient.thread,
        TURN,
        turn,
        AT,
        &now,
        DIGEST,
        digest.trim_start_matches(CHECKSUM_PREFIX),
    ];
    let output = attempt.run(HOLD_COMMAND, &words, b"")?;
    step::require_success(HOLD_COMMAND, &output)?;
    let path = attempt.machine().mailbox(BUILDER).join(SCHEDULE_FILE);
    let held = storage_scenarios::read_json(&path)?;
    step::require(held["prompt_holds"][0]["turn"] == turn, HOLD_COMMAND, &held)?;
    fs::write(recipient.history, format!("{record}\n"))?;
    let words = [prompt, SETTLE, THREAD, &recipient.thread, TURN, turn];
    let output = attempt.run(SETTLE_COMMAND, &words, b"")?;
    step::require_success(SETTLE_COMMAND, &output)?;
    let after = storage_scenarios::read_json(&path)?;
    let mut run = attempt.finish()?;
    run.facts.push(Fact {
        name:  "settled prompt holds",
        value: if after["last_user_prompt"] == now && after["prompt_holds"] == json!([]) {
            1
        } else {
            step::require(after == held, SETTLE_COMMAND, &after)?;
            0
        },
    });
    Ok(run)
}
