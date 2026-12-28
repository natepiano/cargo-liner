//! The scenarios about the size of the mailboxes and the time of their upkeep.

use std::fs;
use std::fs::File;
use std::io;
use std::iter;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::SystemTime;

use serde_json::Value;
use serde_json::json;

use super::attempt;
use super::attempt::Attempt;
use super::claim::ClaimFile;
use super::claude_scenarios;
use super::constants::ABSENT_PROCESS;
use super::constants::BUILDER_NAME;
use super::constants::CHECK_WAKE;
use super::constants::CLAUDE_ON;
use super::constants::DAY_BATCHES;
use super::constants::DAY_HOURS;
use super::constants::DELIVERY_DELAY;
use super::constants::DUE_MAILBOXES;
use super::constants::EXPIRED_AGE;
use super::constants::EXPIRED_ENTRIES;
use super::constants::FILL;
use super::constants::FULL_ROUTINE_TEXT_BYTES;
use super::constants::GROUP_TEXT_BYTES;
use super::constants::HELD_PROMPT;
use super::constants::HELD_PROMPTS;
use super::constants::KILLED_STATUS;
use super::constants::LARGE_TEXT_BYTES;
use super::constants::LONG_QUIET;
use super::constants::PAST;
use super::constants::PLANNER;
use super::constants::PLANNER_NAME;
use super::constants::PREPARING_THREADS;
use super::constants::QUIET_WAIT;
use super::constants::REPAIR;
use super::constants::RESTORE;
use super::constants::RESTORED_MAILBOXES;
use super::constants::SEND;
use super::constants::SEND_URGENT;
use super::constants::SHORT_QUIET;
use super::constants::SHORT_TEXT;
use super::constants::SHORT_URGENT;
use super::constants::SMALL_TEXT_BYTES;
use super::constants::STAFF_INDEX_BUILD;
use super::constants::STATUS;
use super::constants::TENTHS_PER_WHOLE;
use super::constants::TESTER_NAME;
use super::constants::TRAFFIC_MAILBOXES;
use super::constants::TRAFFIC_MESSAGES;
use super::constants::WAKE;
use super::disk_use::DiskUse;
use super::microseconds;
use super::peers;
use super::peers::BUILDER;
use super::peers::ClaudePeers;
use super::peers::Machine;
use super::peers::Recording;
use super::peers::THERE;
use super::report::Fact;
use super::report::Run;
use super::report::StorageArea;
use super::scenarios;
use super::step;
use super::step::StepError;
use super::test_settings;
use super::timer_calls;
use super::workspace::Workspace;
use crate::constants::FROM;
use crate::constants::TO;
use crate::mailbox::DIRECT_CLAIMS;
use crate::mailbox::RECORD_SUFFIX;
use crate::mailbox::ROUTINE_RECEIPTS_FOLDER;
use crate::mailbox::SCHEDULE_FILE;
use crate::mailbox::TEMPORARY_FOLDER;
use crate::mailbox::TEMPORARY_SUFFIX;
use crate::message::Timestamp;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;
use crate::send::TEXT;
use crate::send::URGENT;
use crate::transport::claude::SEND_PLACES;
use crate::wake::constants::INSTANCE_OPTION;
use crate::wake::constants::SERVICE_SUFFIX;
use crate::wake::constants::TIMER_SUFFIX;

/// A staff member with a mailbox.
struct Recipient {
    name:    String,
    mailbox: String,
}

impl Recipient {
    fn new(name: &str, mailbox: &str) -> Self {
        Self {
            name:    name.to_owned(),
            mailbox: mailbox.to_owned(),
        }
    }

    /// The words of a pass over the mailbox.
    fn wake(&self) -> [&str; 3] { claude_scenarios::wake_words(&self.mailbox) }

    /// Stores `text`.
    fn store(&self, attempt: &Attempt, name: &str, text: &str) -> Result<(), StepError> {
        scenarios::send_stored_to(attempt, name, &self.name, text).map(drop)
    }

    /// Delivers the mail that is due with the command `name`, which must empty the mailbox. Gives
    /// the size of the notice.
    fn deliver(
        &self,
        attempt: &Attempt,
        peers: &ClaudePeers<'_>,
        name: &str,
    ) -> Result<usize, StepError> {
        let arrival = claude_scenarios::deliver_stored(attempt, peers, name, &self.mailbox)?;
        Ok(arrival.notice_bytes)
    }
}

/// Adds `count` staff members that share the conversation of builder. The members of the machine
/// stay.
fn add_recipients(attempt: &Attempt, count: u32) -> Result<Vec<Recipient>, StepError> {
    let path = attempt.machine().staff_file();
    let mut staff = read_json(&path)?;
    let mut recipients = Vec::new();
    if let Some(rows) = staff["rows"].as_array_mut()
        && let Some(builder) = rows.iter().find(|row| row["name"] == BUILDER_NAME).cloned()
    {
        for number in 0..count {
            let id = format!("s1{number:010}");
            let name = format!("recipient-{number}");
            let mut row = builder.clone();
            row["id"] = json!(id);
            row["name"] = json!(name);
            rows.push(row);
            recipients.push(Recipient::new(&name, &format!("staff-{id}")));
        }
    }
    index_staff(attempt.machine(), &staff)?;
    Ok(recipients)
}

/// Saves the staff record and builds its index. Nothing measures this command.
pub(super) fn index_staff(machine: &Machine, staff: &Value) -> Result<(), StepError> {
    fs::write(machine.staff_file(), staff.to_string())?;
    let output = machine.run(&STAFF_INDEX_BUILD, b"")?;
    step::require_success(&STAFF_INDEX_BUILD.join(" "), &output)
}

pub(super) fn read_json(path: &Path) -> Result<Value, StepError> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Changes the schedule of `mailbox`.
fn change_schedule(
    machine: &Machine,
    mailbox: &str,
    change: impl FnOnce(&mut Value),
) -> Result<(), StepError> {
    let path = machine.mailbox(mailbox).join(SCHEDULE_FILE);
    let mut schedule = read_json(&path)?;
    change(&mut schedule);
    Ok(fs::write(path, schedule.to_string())?)
}

/// Stores one message for each of `recipients` with several commands at one time.
fn store_for_each(attempt: &Attempt, recipients: &[Recipient]) -> Result<(), StepError> {
    let size = recipients.len().div_ceil(PREPARING_THREADS).max(1);
    thread::scope(|scope| {
        let mut threads = Vec::new();
        for recipients in recipients.chunks(size) {
            threads.push(scope.spawn(move || {
                recipients
                    .iter()
                    .try_for_each(|recipient| recipient.store(attempt, SEND, SHORT_TEXT))
            }));
        }
        threads
            .into_iter()
            .try_for_each(|thread| thread.join().map_err(|_| StepError::Thread)?)
    })
}

/// The run with one group for the commands that share their name, and with what each part of
/// `mailbox` uses on the disk.
fn finish(attempt: &Attempt, mailbox: &str) -> Result<Run, StepError> {
    let folder = attempt.machine().mailbox(mailbox);
    let mut run = attempt.finish()?;
    run.group_commands();
    for entry in fs::read_dir(&folder)? {
        let entry = entry?;
        run.storage.push(StorageArea {
            name:     entry.file_name().to_string_lossy().into_owned(),
            disk_use: DiskUse::of(&entry.path())?,
        });
    }
    run.storage
        .sort_unstable_by(|first, second| first.name.cmp(&second.name));
    run.storage.push(StorageArea {
        name:     "all".to_owned(),
        disk_use: DiskUse::of(&folder)?,
    });
    Ok(run)
}

/// Stores the largest number of messages that the settings permit for `planner`, and gives this
/// number. The routine mail must also use almost all of its bytes. Urgent mail reaches its message
/// limit before its byte limit.
fn fill_mailbox(attempt: &Attempt, planner: &Recipient) -> Result<u64, StepError> {
    let limits = attempt.settings().mailbox;
    let fill = FILL.repeat(FULL_ROUTINE_TEXT_BYTES);
    for number in 0..limits.routine.messages {
        planner.store(attempt, SEND, &format!("{number:03}{fill}"))?;
    }
    let fill = FILL.repeat(LARGE_TEXT_BYTES - 1);
    for number in 0..limits.urgent.messages {
        let text = format!("{number}{fill}");
        let words = [
            SEND,
            FROM,
            TESTER_NAME,
            TO,
            PLANNER_NAME,
            URGENT,
            TEXT,
            &text,
        ];
        let output = attempt.run(SEND_URGENT, &words, b"")?;
        step::require_result(SEND_URGENT, &output, Outcome::Kept, DeliveryState::Saved)?;
    }
    let schedule = read_json(
        &attempt
            .machine()
            .mailbox(&planner.mailbox)
            .join(SCHEDULE_FILE),
    )?;
    let bytes = &schedule["counts"]["routine"]["bytes"];
    let limit = limits.routine.bytes;
    let minimum = limit - limit / TENTHS_PER_WHOLE;
    step::require(
        bytes.as_u64().is_some_and(|used| used >= minimum),
        "fill the mailbox",
        format_args!("routine mail uses {bytes} bytes, but the minimum is {minimum}"),
    )?;
    Ok(limits.routine.messages + limits.urgent.messages)
}

/// The claim of one direct message to builder whose `send` ends with no proof of its arrival.
fn direct_claim(attempt: &Attempt) -> Result<ClaimFile, StepError> {
    let peers = attempt.peers()?;
    let command = claude_scenarios::direct(attempt, SEND, SHORT_TEXT);
    let (output, _) = claude_scenarios::deliver(&peers, command, Recording::Queued)?;
    step::require_result(SEND, &output, Outcome::Sent, DeliveryState::Submitted)?;
    peers.finish()?;
    ClaimFile::read(attempt.machine())
}

/// One pass over a mailbox with the maximum number of routine and urgent messages.
pub(super) fn mailbox_full(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, "")?;
    // Another machine makes the claim, because the settings of the full mailbox are the defaults.
    let direct = Attempt::new(workspace, SHORT_URGENT)?;
    let planner = Recipient::new(PLANNER_NAME, PLANNER);
    let stored = fill_mailbox(&attempt, &planner)?;
    // The claim comes last, so its first check is not due before the end of the scenario.
    let claim = direct_claim(&direct)?;
    for _ in 0..DIRECT_CLAIMS {
        claim.add_copy(attempt.machine(), PLANNER)?;
    }
    // A hold of the present does not expire, so the pass keeps each one.
    let held_at = Timestamp::now().to_string();
    change_schedule(attempt.machine(), PLANNER, |schedule| {
        let hold = json!({
            "thread": HELD_PROMPT,
            "turn": HELD_PROMPT,
            "at": held_at,
            "digest": peers::checksum(b""),
        });
        schedule["prompt_holds"] = json!(vec![hold; HELD_PROMPTS]);
    })?;
    let output = attempt.run(WAKE[0], &planner.wake(), b"")?;
    step::require_success(WAKE[0], &output)?;
    let pending = attempt.machine().pending(PLANNER)?.len();
    step::require(pending as u64 == stored, WAKE[0], pending)?;
    claim.require_copies(attempt.machine(), PLANNER, DIRECT_CLAIMS, WAKE[0])?;
    finish(&attempt, PLANNER)
}

/// The receipts of the largest number of messages in one day, and one question about a message of
/// the largest page.
pub(super) fn receipts_day(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, SHORT_QUIET)?;
    let peers = attempt.peers()?;
    let builder = Recipient::new(BUILDER_NAME, BUILDER);
    let batch_messages = attempt.settings().batch.messages;
    for batch in 0..DAY_BATCHES {
        if batch.is_multiple_of(SEND_PLACES) {
            claude_scenarios::remove_send_limit(&attempt.machine().state())?;
        }
        for message in 0..batch_messages {
            builder.store(&attempt, SEND, &format!("batch {batch}, message {message}"))?;
        }
        thread::sleep(QUIET_WAIT);
        builder.deliver(&attempt, &peers, WAKE[0])?;
    }
    peers.finish()?;
    let receipts = attempt
        .machine()
        .mailbox(BUILDER)
        .join(ROUTINE_RECEIPTS_FOLDER);
    let page = largest_file(&receipts)?;
    let page = read_json(&page)?;
    let id = page["entries"][0]["id"].as_str().unwrap_or_default();
    let words = scenarios::status_words_to(BUILDER_NAME, id);
    let output = attempt.run(STATUS, &words, b"")?;
    step::require_result(STATUS, &output, Outcome::Sent, DeliveryState::Confirmed)?;
    let mut run = finish(&attempt, BUILDER)?;
    run.facts = vec![Fact {
        name:  "entries of the largest receipt page",
        value: page["entries"].as_array().map_or(0, Vec::len) as u64,
    }];
    Ok(run)
}

/// The largest file of `folder`.
fn largest_file(folder: &Path) -> io::Result<PathBuf> {
    let mut largest = (0, PathBuf::new());
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        largest = largest.max((entry.metadata()?.len(), entry.path()));
    }
    Ok(largest.1)
}

/// Check and signal the same process ID even if the parent changes during the check.
fn stop_wake(program: &Path, words: &[&str]) -> io::Result<String> {
    let path = program
        .to_str()
        .ok_or_else(|| io::Error::other("the program path is not UTF-8"))?;
    let arguments = iter::once(path)
        .chain(words.iter().copied())
        .map(|word| format!("'{}'", word.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ");
    Ok(format!(
        "parent=$PPID\nset -- {arguments}\n{CHECK_WAKE}\nkill -KILL \"$parent\"\nexit 0\n"
    ))
}

/// The removal of expired temporary files: a pass that a signal stops when it starts its next
/// timer, the pass after it, and two passes with no interruption. One pass looks at fewer entries
/// than the folder has.
pub(super) fn cleanup(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, test_settings(LONG_QUIET))?;
    let planner = Recipient::new(PLANNER_NAME, PLANNER);
    planner.store(&attempt, SEND, SHORT_TEXT)?;
    let left = |attempt: &Attempt| DiskUse::of(&temporary_folder(attempt)).map(|used| used.files);

    add_expired_files(&attempt)?;
    let wake = planner.wake();
    peers::add_timer_programs(attempt.machine(), &stop_wake(&workspace.program, &wake)?)?;
    let name = "a cleanup with a stop";
    let output = attempt.run(name, &wake, b"")?;
    step::require(
        output.status.code() == Some(KILLED_STATUS),
        name,
        format_args!("{output:?}"),
    )?;
    let left_by_stop = left(&attempt)?;
    peers::add_timer_programs(attempt.machine(), "")?;
    let clean = |name: &str| -> Result<u64, StepError> {
        let output = attempt.run(name, &planner.wake(), b"")?;
        step::require_success(name, &output)?;
        Ok(left(&attempt)?)
    };
    let require_clean = |name: &str| -> Result<(), StepError> {
        let files = clean(name)?;
        step::require(files == 0, name, format_args!("{files} temporary files"))
    };
    require_clean("the cleanup after the stop")?;
    add_expired_files(&attempt)?;
    let left_by_first = clean("the first call of a cleanup")?;
    require_clean("the second call of a cleanup")?;

    attempt.require_one_pending(WAKE[0], PLANNER)?;
    let mut run = finish(&attempt, PLANNER)?;
    run.facts = vec![
        Fact {
            name:  "expired files before each cleanup",
            value: EXPIRED_ENTRIES.into(),
        },
        Fact {
            name:  "expired files after the stop",
            value: left_by_stop,
        },
        Fact {
            name:  "expired files after the first call",
            value: left_by_first,
        },
    ];
    Ok(run)
}

fn temporary_folder(attempt: &Attempt) -> PathBuf {
    attempt.machine().mailbox(PLANNER).join(TEMPORARY_FOLDER)
}

/// Puts expired temporary files of a writer that ended into the mailbox of planner, and makes its
/// cleanup due.
fn add_expired_files(attempt: &Attempt) -> Result<(), StepError> {
    let folder = temporary_folder(attempt);
    let modified = SystemTime::now() - EXPIRED_AGE;
    for number in 0..EXPIRED_ENTRIES {
        let path = folder.join(format!(
            "{number}{RECORD_SUFFIX}.{ABSENT_PROCESS}{TEMPORARY_SUFFIX}"
        ));
        File::create_new(path)?.set_modified(modified)?;
    }
    change_schedule(attempt.machine(), PLANNER, |schedule| {
        schedule["deadlines"]["cleanup"] = json!(PAST);
    })
}

/// One pass over a mailbox whose mail is not due.
pub(super) fn wake_empty(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(
        workspace,
        &format!("{CLAUDE_ON}{}", test_settings(LONG_QUIET)),
    )?;
    Recipient::new(BUILDER_NAME, BUILDER).store(&attempt, SEND, SHORT_TEXT)?;
    let output = attempt.run(WAKE[0], &WAKE, b"")?;
    step::require_success(WAKE[0], &output)?;
    attempt.require_one_pending(WAKE[0], BUILDER)?;
    finish(&attempt, BUILDER)
}

/// One pass with the largest number of messages in its batch, and one with the largest text.
pub(super) fn wake_batch(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, SHORT_QUIET)?;
    let peers = attempt.peers()?;
    let builder = Recipient::new(BUILDER_NAME, BUILDER);
    let mut facts = Vec::new();
    let small: Vec<_> = (0..attempt.settings().batch.messages)
        .map(|_| SMALL_TEXT_BYTES)
        .collect();
    for (name, notice, sizes) in [
        (
            "wake for a full batch",
            "bytes of the notice with a full batch",
            &small[..],
        ),
        (
            "wake for 32 KiB",
            "bytes of the notice with 32 KiB",
            &GROUP_TEXT_BYTES[..],
        ),
    ] {
        for (number, bytes) in sizes.iter().enumerate() {
            let start = format!("{number:02}");
            let fill = FILL.repeat(bytes - start.len());
            builder.store(&attempt, SEND, &[start, fill].concat())?;
        }
        thread::sleep(QUIET_WAIT);
        facts.push(Fact {
            name:  notice,
            value: builder.deliver(&attempt, &peers, name)? as u64,
        });
    }
    peers.finish()?;
    let mut run = finish(&attempt, BUILDER)?;
    run.facts = facts;
    Ok(run)
}

/// Routine mail of many mailboxes that is due at one time, and one urgent message at the same time.
pub(super) fn batches(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, SHORT_QUIET)?;
    let recipients = add_recipients(&attempt, DUE_MAILBOXES)?;
    store_for_each(&attempt, &recipients)?;
    thread::sleep(QUIET_WAIT);
    let peers = attempt.peers()?;
    let calls = timer_calls::record_calls(attempt.machine())?;
    let attempt = &attempt;
    let delivered = AtomicBool::new(false);
    thread::scope(|scope| {
        let timers = scope.spawn(|| timer_calls::run_timers(attempt, calls, &delivered));
        let wakes: Vec<_> = recipients
            .iter()
            .map(|recipient| scope.spawn(|| attempt.command(WAKE[0], &recipient.wake()).output()))
            .collect();
        let urgent = scope
            .spawn(|| claude_scenarios::through_mailbox(attempt, SEND_URGENT, SHORT_TEXT).output());
        let arrivals = (0..=recipients.len()).try_for_each(|_| {
            peers
                .deliver_next(Recording::Written, || thread::sleep(DELIVERY_DELAY))
                .map(drop)
        });
        // The timers end also after an error.
        delivered.store(true, Ordering::Relaxed);
        for wake in wakes {
            attempt::joined(WAKE[0], wake)?;
        }
        attempt::joined(SEND_URGENT, urgent)?;
        timers.join().map_err(|_| StepError::Thread)??;
        Ok::<_, StepError>(arrivals?)
    })?;
    for recipient in &recipients {
        attempt.require_no_mail(WAKE[0], &recipient.mailbox)?;
    }
    peers.finish()?;

    let children = attempt.children()?;
    let ended = |name: &str| {
        let records = children.iter().filter(|child| child.name == name);
        records.map(|child| child.record.ended).max()
    };
    let started = children
        .iter()
        .filter(|child| child.name == WAKE[0])
        .map(|child| child.record.started)
        .min()
        .unwrap_or_default();
    let mut run = finish(attempt, BUILDER)?;
    run.facts = [
        (
            "microseconds from the first `wake` to the end of the urgent message",
            SEND_URGENT,
        ),
        (
            "microseconds from the first `wake` to the end of the last one",
            WAKE[0],
        ),
    ]
    .map(|(name, command)| Fact {
        name,
        value: microseconds::of(ended(command).unwrap_or_default().saturating_sub(started)),
    })
    .into();
    Ok(run)
}

/// The repair of a mailbox whose last pass failed.
pub(super) fn repair(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, test_settings(LONG_QUIET))?;
    Recipient::new(BUILDER_NAME, BUILDER).store(&attempt, SEND, SHORT_TEXT)?;
    let version = claude_scenarios::stored_wake_version(&attempt)?;
    let instance = format!("{THERE}:{BUILDER}:{version}");
    let output = attempt.run(REPAIR, &[REPAIR, INSTANCE_OPTION, &instance], b"")?;
    step::require_success(REPAIR, &output)?;
    attempt.require_one_pending(REPAIR, BUILDER)?;
    finish(&attempt, BUILDER)
}

/// The check of many mailboxes whose timers all exist.
pub(super) fn restore(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, test_settings(LONG_QUIET))?;
    let recipients = add_recipients(&attempt, RESTORED_MAILBOXES)?;
    store_for_each(&attempt, &recipients)?;
    let mut calls = timer_calls::record_calls(attempt.machine())?;
    let output = attempt.run(RESTORE, &[RESTORE], b"")?;
    step::require_success(RESTORE, &output)?;
    let calls = calls.next()?;
    let units = |call: &Vec<String>| {
        call.iter()
            .filter(|word| word.ends_with(TIMER_SUFFIX) || word.ends_with(SERVICE_SUFFIX))
            .count() as u64
    };
    let mut run = attempt.finish()?;
    run.group_commands();
    run.facts = vec![
        Fact {
            name:  "mailboxes",
            value: RESTORED_MAILBOXES.into(),
        },
        Fact {
            name:  "calls of the timer programs",
            value: calls.len() as u64,
        },
        Fact {
            name:  "units in the largest call",
            value: calls.iter().map(units).max().unwrap_or_default(),
        },
        Fact {
            name:  "units in all calls",
            value: calls.iter().map(units).sum(),
        },
    ];
    Ok(run)
}

/// The mail of one day for several mailboxes. Each hour has one batch and one urgent message for
/// each mailbox.
pub(super) fn traffic_day(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, SHORT_QUIET)?;
    let recipients = add_recipients(&attempt, TRAFFIC_MAILBOXES)?;
    let peers = attempt.peers()?;
    let fill = FILL.repeat(SMALL_TEXT_BYTES);
    for hour in 0..DAY_HOURS {
        claude_scenarios::remove_send_limit(&attempt.machine().state())?;
        for message in 0..TRAFFIC_MESSAGES {
            for recipient in &recipients {
                recipient.store(&attempt, SEND, &format!("{hour} {message} {fill}"))?;
            }
        }
        thread::sleep(QUIET_WAIT);
        for recipient in &recipients {
            recipient.deliver(&attempt, &peers, WAKE[0])?;
            let text = format!("{hour} {fill}");
            let command =
                claude_scenarios::direct_to(&attempt, SEND_URGENT, &recipient.name, &text);
            let (output, _) = claude_scenarios::deliver(&peers, command, Recording::Written)?;
            step::require_result(
                SEND_URGENT,
                &output,
                Outcome::Sent,
                DeliveryState::Confirmed,
            )?;
        }
    }
    peers.finish()?;
    let mut run = attempt.finish()?;
    run.group_commands();
    Ok(run)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::Path;

    use tempfile::TempDir;

    use super::Machine;
    use super::PLANNER;
    use super::PLANNER_NAME;
    use super::Recipient;
    use super::THERE;
    use super::peers;
    use super::peers::Folders;
    use super::stop_wake;
    use crate::constants::MEASURE_FILE;

    #[test]
    fn the_cleanup_timer_spares_a_parent_with_other_arguments() -> io::Result<()> {
        let root = TempDir::new()?;
        let shell = Path::new("/bin/sh");
        let folders = Folders {
            root:    root.path().to_owned(),
            runtime: root.path().to_owned(),
        };
        let machine = Machine::new(THERE, shell, folders)?;
        let planner = Recipient::new(PLANNER_NAME, PLANNER);
        peers::add_timer_programs(&machine, &stop_wake(shell, &planner.wake())?)?;
        // The shell must stay alive to report the exit code of its child.
        let output = machine
            .command(&["-c", "systemctl; echo \"$?\""])
            .env(MEASURE_FILE, root.path().join("count"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"0\n", "{output:?}");
        Ok(())
    }
}
