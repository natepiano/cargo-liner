//! The scenarios with the Courier and a Claude recipient.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;
use std::process::Output;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;

use super::attempt::Attempt;
use super::child;
use super::claim::ClaimFile;
use super::constants::BUILDER_NAME;
use super::constants::CLAUDE_ON;
use super::constants::CODEX_CONVERSATION;
use super::constants::EACH_WAKE;
use super::constants::FILL;
use super::constants::GROUP_TEXT_BYTES;
use super::constants::IDLE_TIME;
use super::constants::LAST_CHECK;
use super::constants::LISTEN;
use super::constants::ONE_MESSAGE;
use super::constants::QUIET_WAIT;
use super::constants::SEND;
use super::constants::SHORT_QUIET;
use super::constants::SHORT_TEXT;
use super::constants::SHORT_URGENT;
use super::constants::SHORT_WAKES;
use super::constants::SMALL_TEXT_BYTES;
use super::constants::WAKE;
use super::constants::WAKES;
use super::peers;
use super::peers::BUILDER;
use super::peers::ClaudePeers;
use super::peers::Recording;
use super::platform::LiveMemory;
use super::report::FirstInput;
use super::report::MailboxTime;
use super::report::MemoryPoint;
use super::report::RouteTimes;
use super::report::Run;
use super::step;
use super::step::StepError;
use super::workspace::Workspace;
use crate::constants::PROGRAM;
use crate::constants::TO;
use crate::mailbox::SCHEDULE_FILE;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;
use crate::routing::CODEX_THREAD;
use crate::send::TEXT;
use crate::send::URGENT;
use crate::transport::claude::SEND_LIMIT_FOLDER;
use crate::transport::claude::SEND_PLACES;
use crate::wake::constants::SCHEDULE_VERSION_OPTION;

/// What the recipient of one delivery got.
#[derive(Clone, Copy)]
pub(super) struct Arrival {
    /// The time of `child::now` at which the recipient recorded the message.
    first_input:             FirstInput,
    /// The bytes of the text that arrived.
    pub(super) notice_bytes: usize,
}

/// The stored messages of one notice, with a name for each of their commands.
struct StoredDelivery {
    name:  &'static str,
    /// The name of each `send` and the bytes of its text.
    sends: &'static [(&'static str, usize)],
    wake:  &'static str,
}

impl StoredDelivery {
    const ALL: [Self; 2] = [
        Self {
            name:  ONE_MESSAGE,
            sends: &[(SEND, SMALL_TEXT_BYTES)],
            wake:  WAKE[0],
        },
        Self {
            name:  "a group",
            sends: &[
                ("send first of group", GROUP_TEXT_BYTES[0]),
                ("send second of group", GROUP_TEXT_BYTES[1]),
            ],
            wake:  "wake for group",
        },
    ];

    /// Stores the messages, and delivers all of them with one `wake` after the quiet period.
    fn run(&self, attempt: &Attempt, peers: &ClaudePeers<'_>) -> Result<Arrival, StepError> {
        for (name, bytes) in self.sends {
            let text = FILL.repeat(*bytes);
            let words = [SEND, TO, BUILDER_NAME, TEXT, &text];
            let output = attempt.run(name, &words, b"")?;
            step::require_result(name, &output, Outcome::Kept, DeliveryState::Saved)?;
        }
        thread::sleep(QUIET_WAIT);
        deliver_stored(attempt, peers, self.wake, BUILDER)
    }

    fn times(&self, run: &Run, arrival: Arrival) -> Result<RouteTimes, StepError> {
        let ([(first, _), ..], [.., (last, _)]) = (self.sends, self.sends) else {
            return Err(StepError::Unexpected {
                step:  self.name.to_owned(),
                found: "no message".to_owned(),
            });
        };
        let stored = run.child(last)?.ended;
        let mailbox_time = MailboxTime::Lasted {
            time: run.child(self.wake)?.ended.saturating_sub(stored),
        };
        route_times(run, self.name, first, arrival, mailbox_time)
    }
}

/// The command that sends the urgent `text` to builder and stores nothing.
pub(super) fn direct(attempt: &Attempt, name: &str, text: &str) -> Command {
    direct_to(attempt, name, BUILDER_NAME, text)
}

/// The command that sends the urgent `text` to `recipient` and stores nothing.
pub(super) fn direct_to(attempt: &Attempt, name: &str, recipient: &str, text: &str) -> Command {
    let words = [SEND, TO, recipient, URGENT, TEXT, text];
    attempt.command(name, &words)
}

/// The command that stores the urgent `text` for builder and then delivers it at once.
pub(super) fn through_mailbox(attempt: &Attempt, name: &str, text: &str) -> Command {
    let mut command = direct(attempt, name, text);
    command.env(CODEX_THREAD, CODEX_CONVERSATION);
    command
}

/// The words of a pass over `mailbox`.
pub(super) const fn wake_words(mailbox: &str) -> [&str; 3] { [WAKE[0], WAKE[1], mailbox] }

/// Delivers the mail of `mailbox` that is due with the pass `name`, which must empty the mailbox.
pub(super) fn deliver_stored(
    attempt: &Attempt,
    peers: &ClaudePeers<'_>,
    name: &str,
    mailbox: &str,
) -> Result<Arrival, StepError> {
    let command = attempt.command(name, &wake_words(mailbox));
    let (output, arrival) = deliver(peers, command, Recording::Written)?;
    step::require_success(name, &output)?;
    attempt.require_no_mail(name, mailbox)?;
    Ok(arrival)
}

/// Runs `command` while `peers` deliver its message. Gives its output and what the recipient
/// got.
pub(super) fn deliver(
    peers: &ClaudePeers<'_>,
    command: Command,
    recording: Recording,
) -> Result<(Output, Arrival), StepError> {
    let mut first_input = FirstInput::NotRecorded;
    let (output, text) = peers::output_during(command, || {
        peers.deliver_next(recording, || {
            first_input = FirstInput::Recorded {
                after: child::now(),
            };
        })
    })?;
    let arrival = Arrival {
        first_input,
        notice_bytes: text.len(),
    };
    Ok((output, arrival))
}

/// The size and the times of the delivery `name`, whose first `send` is the command `send` of
/// `run`.
fn route_times(
    run: &Run,
    name: &'static str,
    send: &str,
    arrival: Arrival,
    mailbox_time: MailboxTime,
) -> Result<RouteTimes, StepError> {
    let send = run.child(send)?;
    Ok(RouteTimes {
        name,
        notice_bytes: arrival.notice_bytes,
        first_input: match arrival.first_input {
            FirstInput::Recorded { after } => FirstInput::Recorded {
                after: after.saturating_sub(send.started),
            },
            FirstInput::NotRecorded => FirstInput::NotRecorded,
        },
        result: send.elapsed(),
        mailbox_time,
    })
}

/// One urgent message to a recipient that reads it at once.
pub(super) fn send_direct(workspace: &Workspace) -> Result<Run, StepError> {
    direct_run(
        workspace,
        CLAUDE_ON,
        Recording::Written,
        DeliveryState::Confirmed,
    )
}

/// The deadline of urgent mail with a recipient whose input queue has the message.
pub(super) fn urgent_deadline(workspace: &Workspace) -> Result<Run, StepError> {
    direct_run(
        workspace,
        SHORT_URGENT,
        Recording::Queued,
        DeliveryState::Submitted,
    )
}

/// One urgent message that no mailbox stores. Its `send` must end with `delivery_state`.
fn direct_run(
    workspace: &Workspace,
    settings: &str,
    recording: Recording,
    delivery_state: DeliveryState,
) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, settings)?;
    let peers = attempt.peers()?;
    let command = direct(&attempt, SEND, &FILL.repeat(SMALL_TEXT_BYTES));
    let (output, arrival) = deliver(&peers, command, recording)?;
    step::require_result(SEND, &output, Outcome::Sent, delivery_state)?;
    peers.finish()?;
    let mut run = attempt.finish()?;
    let times = route_times(&run, ONE_MESSAGE, SEND, arrival, MailboxTime::Direct)?;
    run.routes.push(times);
    Ok(run)
}

/// One stored message, and then two stored messages that share one notice.
pub(super) fn stored(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, SHORT_QUIET)?;
    let peers = attempt.peers()?;
    let [single, group] = StoredDelivery::ALL;
    let single_arrival = single.run(&attempt, &peers)?;
    let group_arrival = group.run(&attempt, &peers)?;
    peers.finish()?;
    let mut run = attempt.finish()?;
    run.routes = vec![
        single.times(&run, single_arrival)?,
        group.times(&run, group_arrival)?,
    ];
    Ok(run)
}

/// The memory of one `listen` that waits.
pub(super) fn listen_idle(workspace: &Workspace) -> Result<Run, StepError> {
    listen(workspace, IDLE_TIME, WAKES)
}

/// The work of `listen_idle` with no idle time and with the fewest messages that need the removal
/// of the send limit.
pub(super) fn listen_short(workspace: &Workspace) -> Result<Run, StepError> {
    listen(workspace, Duration::ZERO, SHORT_WAKES)
}

/// The memory of one `listen` before and after `idle_time`, and after `wakes` messages.
fn listen(workspace: &Workspace, idle_time: Duration, wakes: u32) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, CLAUDE_ON)?;
    let peers = attempt.peers()?;
    let pid = attempt.pid(LISTEN)?;
    let memory = |moment| -> Result<MemoryPoint, StepError> {
        let LiveMemory {
            resident,
            added,
            swapped,
        } = LiveMemory::of(pid)?;
        Ok(MemoryPoint {
            moment,
            resident_bytes: resident,
            added_bytes: added,
            swapped_bytes: swapped,
        })
    };
    let start = memory("after its start")?;
    thread::sleep(idle_time);
    let idle = memory("after the idle time")?;
    for number in 0..wakes {
        if number.is_multiple_of(SEND_PLACES) {
            remove_send_limit(&attempt.machine().state())?;
        }
        // Each text is different, because the program holds a text that comes again and again.
        let command = direct(&attempt, SEND, &format!("wake {number}"));
        let (output, _) = deliver(&peers, command, Recording::Written)?;
        step::require_result(SEND, &output, Outcome::Sent, DeliveryState::Confirmed)?;
    }
    let used = memory("after the wakes")?;
    peers.finish()?;
    let mut run = attempt.finish()?;
    run.memory = vec![start, idle, used];
    Ok(run)
}

/// Removes the times of the earlier messages from the state folder `state` of a machine, so the
/// next messages need no wait.
pub(super) fn remove_send_limit(state: &Path) -> io::Result<()> {
    match fs::remove_dir_all(state.join(PROGRAM).join(SEND_LIMIT_FOLDER)) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// One stored message with a recipient that records nothing, and each later check at its default
/// time.
pub(super) fn receipt_checks(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, CLAUDE_ON)?;
    let peers = attempt.peers()?;
    let command = through_mailbox(&attempt, SEND, &FILL.repeat(SMALL_TEXT_BYTES));
    let (output, arrival) = deliver(&peers, command, Recording::Missing)?;
    // The submission was before this moment, so each check is due when its wait ends.
    let submitted = Instant::now();
    step::require_result(SEND, &output, Outcome::Kept, DeliveryState::Submitted)?;
    let settings = attempt.settings();
    // `send` did the check at the offset zero.
    for offset in settings.receipts.check_offsets.iter().skip(1) {
        thread::sleep(offset.saturating_sub(submitted.elapsed()));
        let name = format!("wake after {} seconds", offset.as_secs());
        let output = attempt.run(&name, &WAKE, b"")?;
        step::require_success(&name, &output)?;
    }
    let claim = ClaimFile::read(attempt.machine())?;
    let uncertain = DeliveryState::Uncertain.to_string();
    step::require(*claim.state() == uncertain, LAST_CHECK, claim.state())?;
    attempt.require_one_pending(LAST_CHECK, BUILDER)?;
    peers.require_no_arrival()?;
    peers.finish()?;
    let mut run = attempt.finish()?;
    let mailbox_time = MailboxTime::StillWaiting;
    let times = route_times(&run, ONE_MESSAGE, SEND, arrival, mailbox_time)?;
    run.routes.push(times);
    Ok(run)
}

/// Two passes over a mailbox with urgent mail whose recipient has no process. The mail stays. Each
/// pass has the version of the stored wake, as its timer gives it, and starts the timer of the next
/// pass.
pub(super) fn wake_not_live(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, CLAUDE_ON)?;
    let output = through_mailbox(&attempt, SEND, SHORT_TEXT).output()?;
    step::require_result(SEND, &output, Outcome::Kept, DeliveryState::Saved)?;
    for name in EACH_WAKE {
        let version = stored_wake_version(&attempt)?;
        let words = [&WAKE[..], &[SCHEDULE_VERSION_OPTION, &version]].concat();
        let output = attempt.run(name, &words, b"")?;
        step::require_success(name, &output)?;
        attempt.require_one_pending(name, BUILDER)?;
    }
    attempt.finish()
}

/// The version at the end of the name of the timer that the schedule of builder has.
pub(super) fn stored_wake_version(attempt: &Attempt) -> Result<String, StepError> {
    let path = attempt.machine().mailbox(BUILDER).join(SCHEDULE_FILE);
    let schedule: Value = serde_json::from_slice(&fs::read(path)?)?;
    schedule["wake"]["unit"]
        .as_str()
        .and_then(|unit| unit.rsplit_once('-'))
        .map(|(_, version)| version.to_owned())
        .ok_or_else(|| StepError::Unexpected {
            step:  "read the version of the wake".to_owned(),
            found: schedule.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;

    use tempfile::TempDir;

    use super::PROGRAM;
    use super::SEND_LIMIT_FOLDER;
    use crate::mailbox::MAILBOXES_FOLDER;

    const KNOWN_FILE: &str = "known";

    #[test]
    fn only_the_send_limit_of_the_machine_is_removed() -> io::Result<()> {
        let state = TempDir::new()?;
        // A folder of the same name outside the folder of the program stays.
        let removed = state.path().join(PROGRAM).join(SEND_LIMIT_FOLDER);
        let kept = [
            state.path().join(SEND_LIMIT_FOLDER),
            state.path().join(PROGRAM).join(MAILBOXES_FOLDER),
        ];
        for folder in kept.iter().chain([&removed]) {
            fs::create_dir_all(folder)?;
            fs::write(folder.join(KNOWN_FILE), "")?;
        }

        // The second call has no folder to remove.
        for _ in 0..2 {
            super::remove_send_limit(state.path())?;
            assert!(!removed.exists());
            for folder in &kept {
                assert!(folder.join(KNOWN_FILE).exists(), "{}", folder.display());
            }
        }
        Ok(())
    }
}
