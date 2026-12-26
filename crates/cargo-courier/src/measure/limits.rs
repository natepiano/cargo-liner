//! The scenario `limits`, which proves that a command stops at each limit.

use std::fs;
use std::io;
use std::thread;

use serde_json::Value;

use super::attempt::Attempt;
use super::claim::ClaimFile;
use super::claude_scenarios;
use super::constants::ADDED_PEAK_BYTES;
use super::constants::ADDED_READ_BYTES;
use super::constants::CLAUDE_ON;
use super::constants::CURSOR_DISTANCE;
use super::constants::DELIVERY_BYTES;
use super::constants::EXHAUSTED_CHECK;
use super::constants::FIRST_CHECK;
use super::constants::JSON_VALUES;
use super::constants::LARGE_CHECK_SECONDS;
use super::constants::LARGE_LENGTH;
use super::constants::LOOKUP_BYTES;
use super::constants::NO_BYTES_LEFT;
use super::constants::PLANNER;
use super::constants::SECOND_CHECK;
use super::constants::SEND;
use super::constants::SEND_WITH_LARGE_MESSAGE;
use super::constants::SEND_WITHOUT_LARGE_MESSAGE;
use super::constants::SENT_BODY_BYTES;
use super::constants::SHORT_TEXT;
use super::constants::STATUS_WITH_MANY_VALUES;
use super::constants::STATUS_WITH_NO_VALUE;
use super::constants::WAKE;
use super::peers;
use super::peers::BUILDER;
use super::peers::Recording;
use super::peers::Request;
use super::report::Case;
use super::report::CaseEnd;
use super::report::NamedChild;
use super::report::Report;
use super::report::Run;
use super::scenarios;
use super::step;
use super::step::StepError;
use super::test_settings;
use super::usage::Count;
use super::workspace::Workspace;
use crate::config::SMALLEST_RECEIPT_CHECK;
use crate::constants::RECEIVE;
use crate::mailbox::SCHEDULE_FILE;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;
use crate::transport::RouteError;

/// Gives an error when a command does not stop at its limit.
type Proof = fn(&Attempt) -> Result<(), StepError>;

/// Slow file calls must not make a third check due during the second check.
/// Keep receipts past the last check and all retry delays.
const CHECK_TIMES: &str = "courier.receipt.check_offsets_seconds=0 1000000 2000000 3000000 4000000\n\
    courier.receipt.keep_hours=1200\n";

/// What the machine of a group has in its settings.
enum GroupSettings {
    Defaults,
    ClaudeOn,
    /// The Claude route with the smallest receipt checks. The allowance pays for several of them.
    SmallestChecks,
    /// The Claude route with an allowance that is too small for a second receipt check.
    OneCheck,
}

impl GroupSettings {
    fn text(&self) -> String {
        let check_times = test_settings(CHECK_TIMES);
        match self {
            Self::Defaults => String::new(),
            Self::ClaudeOn => CLAUDE_ON.to_owned(),
            Self::SmallestChecks => format!(
                "{CLAUDE_ON}{check_times}courier.receipt.check_bytes={SMALLEST_RECEIPT_CHECK}\n\
                 courier.receipt.check_seconds={LARGE_CHECK_SECONDS}\n"
            ),
            Self::OneCheck => format!(
                "{CLAUDE_ON}{check_times}courier.receipt.check_bytes={DELIVERY_BYTES}\n\
                 courier.receipt.check_seconds={LARGE_CHECK_SECONDS}\n\
                 courier.attempt.read_bytes={DELIVERY_BYTES}\n"
            ),
        }
    }
}

/// The result of each case of a group, and the commands of the group.
struct GroupResult {
    cases: Vec<Case>,
    run:   Result<Run, StepError>,
}

/// The cases that use one machine, in their order.
struct Group {
    settings: GroupSettings,
    cases:    &'static [(&'static str, Proof)],
}

impl Group {
    fn run(&self, workspace: &Workspace) -> GroupResult {
        let attempt = match Attempt::new(workspace, &self.settings.text()) {
            Ok(attempt) => attempt,
            Err(error) => return self.failed(error),
        };
        let cases = self
            .cases
            .iter()
            .map(|&(name, proof)| Case {
                name,
                end: match proof(&attempt) {
                    Ok(()) => CaseEnd::Passed,
                    Err(error) => CaseEnd::Failed {
                        cause: error.to_string(),
                    },
                },
            })
            .collect();
        GroupResult {
            cases,
            run: attempt.finish(),
        }
    }

    /// The result of a group that `error` stopped. No case of it has a proof.
    fn failed(&self, error: StepError) -> GroupResult {
        let cause = error.to_string();
        let cases = self.cases.iter().map(|&(name, _)| Case {
            name,
            end: CaseEnd::Failed {
                cause: cause.clone(),
            },
        });
        GroupResult {
            cases: cases.collect(),
            run:   Err(error),
        }
    }
}

static GROUPS: [Group; 6] = [
    Group {
        settings: GroupSettings::Defaults,
        cases:    &[("receive-allowance", receive_allowance)],
    },
    Group {
        settings: GroupSettings::SmallestChecks,
        // The second case uses the claim that the first one leaves.
        cases:    &[
            ("receipt-allowance", receipt_allowance),
            ("restart", restart),
        ],
    },
    Group {
        settings: GroupSettings::OneCheck,
        cases:    &[("exhausted", exhausted)],
    },
    Group {
        settings: GroupSettings::Defaults,
        cases:    &[("json-values", json_values)],
    },
    Group {
        settings: GroupSettings::ClaudeOn,
        cases:    &[("http-length", http_length)],
    },
    Group {
        settings: GroupSettings::ClaudeOn,
        cases:    &[("native-request", native_request)],
    },
];

/// Runs all groups at the same time, and adds the result of each case to `report`. The run has the
/// commands of all groups.
pub(super) fn run(workspace: &Workspace, report: &mut Report) -> Run {
    let results = thread::scope(|scope| {
        GROUPS
            .each_ref()
            .map(|group| (group, scope.spawn(move || group.run(workspace))))
            .map(|(group, thread)| {
                thread
                    .join()
                    .unwrap_or_else(|_| group.failed(StepError::Thread))
            })
    });
    add_results(results, report)
}

/// Adds each case to `report`, and the cause of each group that has no usage. Gives the commands of
/// all other groups.
fn add_results(results: impl IntoIterator<Item = GroupResult>, report: &mut Report) -> Run {
    let mut children = Vec::new();
    let mut allocated_bytes = 0;
    for GroupResult { cases, run } in results {
        let names = names(&cases);
        report.cases.extend(cases);
        match run {
            Ok(run) => {
                allocated_bytes += run.allocated_bytes;
                children.extend(run.children.into_iter().map(|child| NamedChild {
                    name: format!("{names}: {}", child.name),
                    ..child
                }));
            },
            Err(error) => report.failures.push(format!("{names}: {error}")),
        }
    }
    Run::new(children, allocated_bytes)
}

fn names(cases: &[Case]) -> String {
    let names: Vec<_> = cases.iter().map(|case| case.name).collect();
    names.join(", ")
}

/// A request from another machine whose allowance ends in the lookup of the recipient.
fn receive_allowance(attempt: &Attempt) -> Result<(), StepError> {
    let request = Request::new(SHORT_TEXT).with("/remaining/read_bytes", LOOKUP_BYTES.into());
    let output = attempt.run(RECEIVE, &[RECEIVE], &request.input())?;
    let reply = peers::reply(&output)?;
    let stopped = reply["result"] == "failed"
        && reply["detail"]
            == format!("the staff index: the read needs 1 bytes and {NO_BYTES_LEFT}")
        && reply["bytes_read"] == LOOKUP_BYTES;
    step::require(stopped, RECEIVE, &reply)?;
    let pending = attempt.machine().pending(BUILDER)?;
    step::require(pending.is_empty(), RECEIVE, format_args!("{pending:?}"))
}

/// Stores one message whose recipient records only its queue row and many later records. Its
/// `send` must end with `outcome` and `delivery_state`. Gives the claim after the first receipt
/// check.
fn submit(
    attempt: &Attempt,
    outcome: Outcome,
    delivery_state: DeliveryState,
) -> Result<ClaimFile, StepError> {
    let peers = attempt.peers()?;
    let command = claude_scenarios::through_mailbox(attempt, SEND, SHORT_TEXT);
    let (output, _) = claude_scenarios::deliver(&peers, command, Recording::Queued)?;
    step::require_result(SEND, &output, outcome, delivery_state)?;
    peers.require_no_arrival()?;
    peers.finish()?;
    let claim = ClaimFile::read(attempt.machine())?;
    claim.require_checks(FIRST_CHECK, 1)?;
    Ok(claim)
}

/// Moves the submission of `claim` back to the time of the second check, runs `wake` in a new
/// process and gives the claim after it.
fn wake_later(attempt: &Attempt, claim: ClaimFile) -> Result<ClaimFile, StepError> {
    let [wake, ..] = WAKE;
    let settings = attempt.settings();
    let offsets = &settings.receipts.check_offsets;
    let second = offsets.get(1).ok_or_else(|| StepError::Unexpected {
        step:  "read the time of the second check".to_owned(),
        found: format!("{offsets:?}"),
    })?;
    claim.submit_earlier(*second)?;
    let output = attempt.run(wake, &WAKE, b"")?;
    step::require_success(wake, &output)?;
    ClaimFile::read(attempt.machine())
}

/// A check that uses the bytes of its own limit and stops before the end of the transcript.
fn receipt_allowance(attempt: &Attempt) -> Result<(), StepError> {
    let claim = submit(attempt, Outcome::Kept, DeliveryState::Submitted)?;
    let limit = attempt.settings().receipts.check_bytes;
    // The delivery has bytes for one more check, so its own allowance did not stop this one.
    let left = claim.read_bytes()?;
    step::require(
        left > limit,
        FIRST_CHECK,
        format_args!("the delivery has {left} bytes left, and a check can read {limit}"),
    )?;
    let offset = claim.cursor_offset()?;
    step::require(
        offset.abs_diff(limit) <= CURSOR_DISTANCE,
        FIRST_CHECK,
        format_args!("the cursor is at {offset}, and a check can read {limit} bytes"),
    )?;
    let transcript = claim.cursor()["path"].as_str().unwrap_or_default();
    let length = fs::metadata(transcript)?.len();
    step::require(
        offset < length,
        FIRST_CHECK,
        format_args!("the cursor is at {offset} of {length} bytes"),
    )
}

/// A new process that continues at the cursor and with the allowance of the claim.
fn restart(attempt: &Attempt) -> Result<(), StepError> {
    let before = ClaimFile::read(attempt.machine())?;
    let (offset, read_bytes) = (before.cursor_offset()?, before.read_bytes()?);
    let after = wake_later(attempt, before)?;
    // With another number, the check did not run and the case proves nothing.
    after.require_checks(SECOND_CHECK, 2)?;
    let moved = after.cursor_offset()?.saturating_sub(offset);
    step::require(
        moved > 0,
        SECOND_CHECK,
        format_args!("the cursor {} did not move from {offset}", after.cursor()),
    )?;
    let used = read_bytes.saturating_sub(after.read_bytes()?);
    step::require(
        used >= moved,
        SECOND_CHECK,
        format_args!("it used {used} bytes, and the cursor moved by {moved}"),
    )
}

/// A delivery with too few bytes left for its second check. It is uncertain after the first one,
/// and at the time of the second one the cursor, the claim and the message stay.
fn exhausted(attempt: &Attempt) -> Result<(), StepError> {
    let before = submit(attempt, Outcome::Pending, DeliveryState::Uncertain)?;
    let (cursor, read_bytes) = (before.cursor().clone(), before.read_bytes()?);
    let after = wake_later(attempt, before)?;
    let uncertain = DeliveryState::Uncertain.to_string();
    step::require(*after.state() == uncertain, EXHAUSTED_CHECK, after.state())?;
    step::require(
        *after.cursor() == cursor,
        EXHAUSTED_CHECK,
        format_args!("the cursor {cursor} became {}", after.cursor()),
    )?;
    let left = after.read_bytes()?;
    step::require(
        left <= read_bytes,
        EXHAUSTED_CHECK,
        format_args!("{read_bytes} bytes were left before it, and {left} bytes after it"),
    )?;
    attempt.require_one_pending(EXHAUSTED_CHECK, BUILDER)
}

/// A stored schedule with too many values. The memory of the refusal does not grow with them.
fn json_values(attempt: &Attempt) -> Result<(), StepError> {
    let id = scenarios::send_to_planner(attempt, SEND, SHORT_TEXT)?;
    let path = attempt.machine().mailbox(PLANNER).join(SCHEDULE_FILE);
    let mut schedule: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut status = |name: &str, values: usize| -> Result<String, StepError> {
        // A schedule has no such field, so the program refuses both files.
        schedule["a"] = vec![0; values].into();
        fs::write(&path, schedule.to_string())?;
        let output = attempt.run(name, &scenarios::status_words(&id), b"")?;
        let text = String::from_utf8_lossy(&output.stdout);
        let code = i32::from(Outcome::Pending.exit_code());
        step::require(output.status.code() == Some(code), name, &text)?;
        Ok(text.lines().next().unwrap_or_default().to_owned())
    };
    status(STATUS_WITH_NO_VALUE, 0)?;
    let refusal = status(STATUS_WITH_MANY_VALUES, JSON_VALUES)?;
    let expected = format!(
        "{}: the schedule cannot be read: the JSON text has too many values",
        Outcome::Pending.header()
    );
    step::require(refusal == expected, STATUS_WITH_MANY_VALUES, &refusal)?;

    let run = attempt.finish()?;
    let few = run.child(STATUS_WITH_NO_VALUE)?.usage.peak_resident_bytes;
    let many = run
        .child(STATUS_WITH_MANY_VALUES)?
        .usage
        .peak_resident_bytes;
    step::require(
        many < few + ADDED_PEAK_BYTES,
        STATUS_WITH_MANY_VALUES,
        format_args!("the peak is {many} bytes, and {few} bytes with no value"),
    )
}

/// An HTTP message that declares a large body and sends a part of it. The program reads only the
/// head, and the request stays open for the true message.
fn http_length(attempt: &Attempt) -> Result<(), StepError> {
    let peers = attempt.peers()?;
    let command = claude_scenarios::direct(attempt, SEND_WITHOUT_LARGE_MESSAGE, "first");
    let (output, _) = claude_scenarios::deliver(&peers, command, Recording::Written)?;
    step::require_result(
        SEND_WITHOUT_LARGE_MESSAGE,
        &output,
        Outcome::Sent,
        DeliveryState::Confirmed,
    )?;
    let command = claude_scenarios::direct(attempt, SEND_WITH_LARGE_MESSAGE, "other");
    let (output, _) = peers::output_during(command, || {
        peers.refuse_large_message(LARGE_LENGTH, SENT_BODY_BYTES)
    })?;
    step::require_result(
        SEND_WITH_LARGE_MESSAGE,
        &output,
        Outcome::Sent,
        DeliveryState::Confirmed,
    )?;
    peers.require_no_arrival()?;
    peers.finish()?;

    let run = attempt.finish()?;
    let without = run.child(SEND_WITHOUT_LARGE_MESSAGE)?.usage.own_counts.read;
    let with = run.child(SEND_WITH_LARGE_MESSAGE)?.usage.own_counts.read;
    let stopped = match (without, with) {
        (Count::Complete { value: without }, Count::Complete { value: with }) => {
            with < without + ADDED_READ_BYTES
        },
        _ => false,
    };
    step::require(
        stopped,
        SEND_WITH_LARGE_MESSAGE,
        format_args!("the count is {with}, and {without} without that message"),
    )
}

/// An input of the Courier that is larger than the allowance of `send`.
fn native_request(attempt: &Attempt) -> Result<(), StepError> {
    let peers = attempt.peers()?;
    let allowance = attempt.settings().delivery.read_bytes;
    let length = usize::try_from(allowance).map_err(io::Error::other)?;
    let command = claude_scenarios::direct(attempt, SEND, SHORT_TEXT);
    let (output, ()) = peers::output_during(command, || peers.submit_large_request(length))?;
    step::require_result(SEND, &output, Outcome::Failed, DeliveryState::Failed)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let read_limit = RouteError::ReadLimit {
        allowance,
        read: allowance,
    };
    step::require(text.contains(&read_limit.to_string()), SEND, &text)?;
    peers.require_no_arrival()?;
    peers.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::iter;

    use super::Case;
    use super::CaseEnd;
    use super::GROUPS;
    use super::GroupResult;
    use super::Report;
    use super::Run;
    use super::StepError;

    /// A group with one case that passed.
    fn passed(name: &'static str, run: Result<Run, StepError>) -> GroupResult {
        let end = CaseEnd::Passed;
        GroupResult {
            cases: vec![Case { name, end }],
            run,
        }
    }

    #[test]
    fn a_failed_group_keeps_the_results_of_the_others() {
        let stopped = &GROUPS[1];
        let stopped_names: Vec<_> = stopped.cases.iter().map(|&(name, _)| name).collect();
        let mut report = Report::new("limits");
        let run = super::add_results(
            [
                passed("first", Ok(Run::new(Vec::new(), 1))),
                stopped.failed(StepError::Thread),
                passed("third", Err(StepError::Thread)),
                passed("last", Ok(Run::new(Vec::new(), 2))),
            ],
            &mut report,
        );
        assert_eq!(run.allocated_bytes, 3);
        let passed_cases: Vec<_> = report
            .cases
            .iter()
            .map(|case| (case.name, matches!(case.end, CaseEnd::Passed)))
            .collect();
        let expected: Vec<_> = iter::once(("first", true))
            .chain(stopped_names.iter().map(|name| (*name, false)))
            .chain([("third", true), ("last", true)])
            .collect();
        assert_eq!(passed_cases, expected);
        assert_eq!(
            report.failures,
            [
                format!("{}: {}", stopped_names.join(", "), StepError::Thread),
                format!("third: {}", StepError::Thread),
            ]
        );
        assert!(report.result().is_err(), "{report:?}");
    }
}
