//! Each command changes only its own files. The program runs in a sandbox of `bwrap`, and hostile
//! entries stand where it looks.
//!
//! `Sandbox::run` and `Sandbox::watch` compare the outside folder before and after each command.

#[path = "support/claude_peers.rs"]
mod claude_peers;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/live_process.rs"]
mod live_process;
#[path = "support/machine.rs"]
mod machine;
#[path = "support/mark_names.rs"]
mod mark_names;
#[path = "support/recorded_machine.rs"]
mod recorded_machine;
#[path = "support/recorders.rs"]
mod recorders;
#[path = "support/request.rs"]
mod request;
#[path = "support/request_replies.rs"]
mod request_replies;
#[path = "support/review_claims.rs"]
mod review_claims;
#[path = "support/sandbox.rs"]
mod sandbox;
#[path = "support/short_folder.rs"]
mod short_folder;
#[path = "support/staff_record.rs"]
mod staff_record;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;

use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

use claude_peers::ClaudePeers;
use claude_peers::SMALL_RECORD;
use claude_peers::Scene;
use machine::BUILDER;
use machine::Machine;
use machine::SYSTEMD_RUN;
use machine::THERE;
use mark_names::DIRECT_FAILURES;
use mark_names::MACHINE_FAILURES;
use mark_names::SESSION_RECORDS;
use request::Request;
use review_claims::claim;
use review_claims::claim_record;
use review_claims::failed_notice;
use review_claims::input_record;
use review_claims::rejected;
use review_claims::submitted_text;
use review_claims::uncertain;
use review_claims::write_evidence;
use sandbox::Names;
use sandbox::Planted;
use sandbox::Sandbox;
use sandbox::Writable;
use serde_json::Value;
use serde_json::json;
use staff_record::OWNER_DUTY;
use uuid::Uuid;

/// A mailbox whose recipient is not in the staff record.
const ABSENT: &str = "staff-s00000000099";
const BUILDER_SESSION: &str = "00000000-0000-4000-8000-000000000001";
/// The start of the text of a checksum.
const CHECKSUM_PREFIX: &str = "sha256:";
const CLAUDE_ON: &str = "courier.route.claude=on\ncourier.slots.urgent=1\n";
const COURIER: &str = "staff-s00000000006";
const COURIER_SESSION: &str = "00000000-0000-4000-8000-000000000006";
const INDEX: &str = "index.json";
const LISTEN: [&str; 3] = ["listen", "--session", COURIER_SESSION];
const LOG: &str = "log";
/// The current file of the log.
const LOG_FILE: &str = "courier.jsonl";
/// The ends of the names of a mark.
const MARK_ENDS: [&str; 2] = [".open", ".sent"];
/// The digits of the checksum in the name of the folder of a `listen` process.
const NAME_DIGITS: usize = 16;
/// A time that is past.
const PAST: &str = "2026-01-01T00:00:00Z";
/// The position of a stopped `restore`.
const POSITION: &str = "restore.json";
/// The mailbox of reader.
const READER: &str = "staff-s00000000007";
const RECEIVE: [&str; 1] = ["receive"];
const REPEAT: &str = "repeat.json";
const RESTORE: [&str; 1] = ["restore"];
const SCHEDULE: &str = "schedule.json";
/// The ID of a process that never runs, because it is above the limit of the system.
const STOPPED: u32 = 4_194_305;
const TEMPORARY_END: &str = ".tmp";
/// Entries that no folder of the program has.
const UNKNOWN: Names<'static> = Names {
    file_link:   "file-link",
    folder_link: "folder-link",
    file:        "notes",
    folder:      "folder",
};
/// The mailboxes that wait for a slot.
const WAITING: &str = "waiting.json";
const WAKE: [&str; 3] = ["wake", "--mailbox", BUILDER];

fn read_json(path: &Path) -> io::Result<Value> { Ok(serde_json::from_slice(&fs::read(path)?)?) }

/// The path `name` in the state of the program.
fn state(sandbox: &Sandbox, name: &str) -> PathBuf {
    sandbox.machine.state().join("cargo-courier").join(name)
}

/// The path `name` in the mailbox of builder.
fn mailbox(sandbox: &Sandbox, name: &str) -> PathBuf { sandbox.machine.mailbox(BUILDER).join(name) }

/// The name of the repair request of builder.
fn repair_name() -> String { format!("{THERE}-{BUILDER}.json") }

/// A sandbox with one message in the mailbox of builder.
fn sandbox_with_mail(settings: &str) -> io::Result<Sandbox> {
    let sandbox = Sandbox::new(settings, Writable::State)?;
    Request::new("first").assert_reply(&sandbox.machine, "kept")?;
    assert_ne!(sandbox.machine.calls(SYSTEMD_RUN)?, "");
    Ok(sandbox)
}

/// Stores one message for builder.
fn receive(sandbox: &Sandbox, body: &str) -> io::Result<Output> {
    let output = sandbox.run(sandbox.command(&RECEIVE), &Request::new(body).input())?;
    assert_result(&output, "kept")?;
    Ok(output)
}

/// Requires that `receive` answered with `result`.
fn assert_result(output: &Output, result: &str) -> io::Result<()> {
    let reply = request::reply(output)?;
    assert_eq!(reply["result"], result, "{output:?}");
    Ok(())
}

/// Requires that the output has the error about a link in the place of `folder`.
fn assert_names_link(output: &Output, folder: &Path) {
    let text = [&output.stdout[..], &output.stderr].concat();
    let error = format!(
        "`{}` is a link or a file in the place of a folder",
        folder.display()
    );
    assert!(
        String::from_utf8_lossy(&text).contains(&error),
        "{output:?}"
    );
}

/// Requires that each entry of `planted`, also each link, is the same as before.
fn assert_all_kept(planted: &[Planted]) -> io::Result<()> {
    planted.iter().try_for_each(|planted| {
        planted.assert_kept()?;
        planted.assert_links_kept()
    })
}

/// Runs `words`, which must end with no error.
fn run(sandbox: &Sandbox, words: &[&str]) -> io::Result<()> {
    let output = sandbox.run(sandbox.command(words), b"")?;
    assert!(output.status.success(), "{words:?}: {output:?}");
    Ok(())
}

/// Runs a wake whose cleanup must keep the mailbox because of an unknown entry in `folder`.
fn assert_cleanup_refused(sandbox: &Sandbox, folder: &Path, case: &str) -> io::Result<()> {
    let output = sandbox.run(sandbox.command(&WAKE), b"")?;
    assert!(!output.status.success(), "{case}: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("is no part of a mailbox"), "{stderr}");
    assert!(stderr.contains(&folder.display().to_string()), "{stderr}");
    Ok(())
}

/// Sends the urgent `text` to reader. The one urgent slot must be in use.
fn send_with_no_slot(sandbox: &Sandbox, text: &str) -> io::Result<()> {
    let words = send_words("reader", text);
    let words = [&words[..], &["--from", "tester"]].concat();
    assert_kept_message(&sandbox.run(sandbox.command(&words), b"")?);
    Ok(())
}

const fn send_words<'a>(recipient: &'a str, text: &'a str) -> [&'a str; 6] {
    ["send", "--to", recipient, "--urgent", "--text", text]
}

/// Takes the one urgent slot. It is free again when the file closes.
fn take_slot(sandbox: &Sandbox) -> io::Result<File> {
    fs::create_dir_all(state(sandbox, "slots"))?;
    let slot = File::create(state(sandbox, "slots/urgent-1.lock"))?;
    slot.try_lock()?;
    Ok(slot)
}

/// The mailbox has the message, and no delivery sent it.
fn assert_kept_message(output: &Output) {
    assert!(output.stdout.starts_with(b"KEPT"), "{output:?}");
}

/// The program put its own file in the place of the link.
fn assert_replaced(path: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    assert!(kind.is_file(), "{}: {kind:?}", path.display());
    Ok(())
}

/// Nothing is at `path`, also no link.
fn assert_removed(path: &Path) {
    assert!(
        fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
        "{}",
        path.display()
    );
}

/// Runs `words` while a link is at the temporary name of the file `name` of `folder`. The program
/// must remove the link and keep the unknown entries of `folder`.
fn remove_temporary_link(
    sandbox: &Sandbox,
    folder: &Path,
    name: &str,
    words: &[&str],
    input: &[u8],
) -> io::Result<Output> {
    let temporary = folder.join("tmp");
    fs::create_dir_all(&temporary)?;
    let planted = sandbox.plant(folder, &UNKNOWN)?;
    let command = sandbox.command_with_link(&temporary.join(name), TEMPORARY_END, words)?;
    let output = sandbox.run(command, input)?;
    assert_eq!(names(&temporary)?, BTreeSet::new(), "{name}: {output:?}");
    assert_all_kept(&[planted])?;
    Ok(output)
}

/// Runs `words` while a link to the outside folder is in the place of `folder`. The program must
/// name the link.
fn run_with_folder_link(
    sandbox: &Sandbox,
    folder: &Path,
    words: &[&str],
    input: &[u8],
) -> io::Result<Output> {
    let moved = sandbox.machine.root().join("moved");
    fs::rename(folder, &moved)?;
    symlink(sandbox.outside_folder(), folder)?;
    let output = sandbox.run(sandbox.command(words), input)?;
    fs::remove_file(folder)?;
    fs::rename(moved, folder)?;
    assert_names_link(&output, folder);
    Ok(output)
}

/// The names in `folder`.
fn names(folder: &Path) -> io::Result<BTreeSet<String>> {
    fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// Makes the cleanup of builder due.
fn make_cleanup_due(sandbox: &Sandbox, position: &Value) -> io::Result<()> {
    let path = mailbox(sandbox, SCHEDULE);
    let mut schedule = read_json(&path)?;
    schedule["deadlines"]["cleanup"] = json!(PAST);
    schedule["cleanup_position"] = position.clone();
    fs::write(path, schedule.to_string())
}

/// Makes the two marks of `name` in `folder`.
fn make_marks(folder: &Path, name: &str) -> io::Result<[PathBuf; 2]> {
    let marks = MARK_ENDS.map(|end| folder.join(format!("{name}{end}")));
    for mark in &marks {
        fs::write(mark, "")?;
    }
    Ok(marks)
}

/// Puts an expired receipt outside, and a link to its page in the mailbox of builder.
fn link_expired_receipt(sandbox: &Sandbox) -> io::Result<PathBuf> {
    let page = mailbox(sandbox, "receipts/routine/000.json");
    let sender = read_json(&mailbox(sandbox, INDEX))?["entries"][0]["sender"].take();
    let receipt = json!({
        "id": Uuid::now_v7(),
        "sender": sender,
        "recipient": BUILDER,
        "priority": "routine",
        "checksum": request::checksum(b""),
        "sent_at": PAST,
        "delivery": Uuid::now_v7(),
        "result": "confirmed",
        "at": PAST,
        "expires": PAST,
    });
    fs::write(&page, json!({ "entries": [receipt] }).to_string())?;
    sandbox.move_outside(&page)?;
    Ok(page)
}

/// Takes the message and the record of its text out of the mailbox of builder.
fn empty_mailbox(sandbox: &Sandbox) -> io::Result<()> {
    for path in sandbox.machine.pending(BUILDER)? {
        fs::remove_file(path)?;
    }
    fs::write(
        mailbox(sandbox, REPEAT),
        json!({ "entries": [] }).to_string(),
    )?;
    let mut index = read_json(&mailbox(sandbox, INDEX))?;
    index["entries"] = json!([]);
    fs::write(mailbox(sandbox, INDEX), index.to_string())?;
    let mut schedule = read_json(&mailbox(sandbox, SCHEDULE))?;
    schedule["wake"] = Value::Null;
    schedule["batch_start"] = Value::Null;
    schedule["deadlines"] = json!({});
    schedule["counts"]["routine"] = json!({ "messages": 0, "bytes": 0 });
    schedule["counts"]["allocated_bytes"] = json!(0);
    fs::write(mailbox(sandbox, SCHEDULE), schedule.to_string())
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_replaced_record_does_not_change_the_target_of_its_link() -> io::Result<()> {
    let sandbox = sandbox_with_mail(CLAUDE_ON)?;
    let records = [INDEX, REPEAT, SCHEDULE].map(|name| mailbox(&sandbox, name));
    let planted = [
        sandbox.plant(&mailbox(&sandbox, ""), &UNKNOWN)?,
        sandbox.plant(&state(&sandbox, "slots"), &UNKNOWN)?,
    ];
    for record in &records {
        sandbox.move_outside(record)?;
    }
    receive(&sandbox, "second")?;
    for record in &records {
        assert_replaced(record)?;
    }
    assert_eq!(sandbox.machine.pending(BUILDER)?.len(), 2);

    let slot = take_slot(&sandbox)?;
    let waiting = state(&sandbox, "slots").join(WAITING);
    fs::write(&waiting, json!({ "entries": [] }).to_string())?;
    sandbox.move_outside(&waiting)?;
    send_with_no_slot(&sandbox, "third")?;
    assert_replaced(&waiting)?;

    // A list with the name of a mailbox that leads out of the state is damaged.
    for (name, text) in [
        ("../../../outside/file".to_owned(), "fourth"),
        (sandbox.outside_file().display().to_string(), "fifth"),
    ] {
        let entry = |mailbox: &str| json!([{ "mailbox": mailbox, "priority": "urgent" }]);
        fs::write(&waiting, json!({ "entries": entry(&name) }).to_string())?;
        send_with_no_slot(&sandbox, text)?;
        assert_eq!(read_json(&waiting)?["entries"], entry(READER), "{name}");
    }

    // A folder in the place of the record stays, and the temporary file goes.
    fs::remove_file(&waiting)?;
    fs::create_dir(&waiting)?;
    fs::write(waiting.join("one"), "")?;
    send_with_no_slot(&sandbox, "sixth")?;
    drop(slot);
    assert!(waiting.join("one").exists());
    assert_eq!(names(&state(&sandbox, "slots/tmp"))?, BTreeSet::new());
    assert_all_kept(&planted)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_link_at_the_name_of_a_temporary_file_is_removed() -> io::Result<()> {
    let request = Request::new("second").with("/message/priority", json!("urgent"));
    for (name, result) in [
        (request.id().as_str(), "failed"),
        // The message has its final file before the new index, so a repair completes it.
        (INDEX, "unknown"),
        // The record of the texts stops no mail.
        (REPEAT, "kept"),
        (SCHEDULE, "failed"),
    ] {
        let sandbox = sandbox_with_mail("")?;
        let folder = sandbox.machine.mailbox(BUILDER);
        let output = remove_temporary_link(&sandbox, &folder, name, &RECEIVE, &request.input())?;
        assert_result(&output, result)?;
    }

    let sandbox = sandbox_with_mail(CLAUDE_ON)?;
    let slot = take_slot(&sandbox)?;
    let words = send_words("reader", "third");
    let words = [&words[..], &["--from", "tester"]].concat();
    let slots = state(&sandbox, "slots");
    assert_kept_message(&remove_temporary_link(
        &sandbox, &slots, WAITING, &words, b"",
    )?);
    drop(slot);

    // The pass and the restore of a mailbox with no schedule fail and store their failure.
    fs::remove_file(mailbox(&sandbox, SCHEDULE))?;
    for (folder, name, words) in [
        ("repairs", repair_name().as_str(), &WAKE[..]),
        ("", "restore-failure.json", &RESTORE[..]),
    ] {
        let folder = state(&sandbox, folder);
        let output = remove_temporary_link(&sandbox, &folder, name, words, b"")?;
        assert!(!output.status.success(), "{name}: {output:?}");
    }
    Ok(())
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_link_in_the_place_of_a_folder_is_not_followed() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    fs::create_dir_all(state(&sandbox, "repairs"))?;
    fs::create_dir_all(state(&sandbox, "slots"))?;
    fs::create_dir_all(state(&sandbox, "tmp"))?;
    let request = state(&sandbox, "repairs").join(repair_name());
    let position = state(&sandbox, POSITION);
    fs::write(&request, "{}")?;
    // The program removes or replaces a file with one of these names in its own folder.
    for name in [INDEX, SCHEDULE, LOG_FILE, WAITING, &repair_name()] {
        fs::write(sandbox.outside_folder().join(name), "{}")?;
    }
    let index = fs::read(mailbox(&sandbox, INDEX))?;
    fs::write(&position, "{}")?;
    let mut planted = Vec::new();
    for (folder, result) in [
        (sandbox.machine.mailbox(BUILDER), "failed"),
        (mailbox(&sandbox, "tmp"), "failed"),
        (mailbox(&sandbox, "pending"), "failed"),
        // No result depends on the log.
        (state(&sandbox, LOG), "kept"),
    ] {
        planted.push(sandbox.plant(&folder, &UNKNOWN)?);
        // The third copy of one text is held, so each message has its own text.
        let body = Request::new(&folder.display().to_string()).input();
        let output = run_with_folder_link(&sandbox, &folder, &RECEIVE, &body)?;
        assert_result(&output, result)?;
    }
    for (folder, words) in [
        ("repairs", &WAKE[..]),
        ("slots", &WAKE[..]),
        ("tmp", &RESTORE[..]),
    ] {
        let folder = state(&sandbox, folder);
        planted.push(sandbox.plant(&folder, &UNKNOWN)?);
        let output = run_with_folder_link(&sandbox, &folder, words, b"")?;
        assert!(!output.status.success(), "{output:?}");
    }
    assert!(position.exists());

    // The same commands do their work when the folders are there.
    receive(&sandbox, "third")?;
    assert_ne!(fs::read(mailbox(&sandbox, INDEX))?, index);
    run(&sandbox, &WAKE)?;
    assert_removed(&request);
    run(&sandbox, &RESTORE)?;
    assert_removed(&position);
    assert_all_kept(&planted)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn the_cleanup_removes_only_expired_entries_of_the_mailbox() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    let temporary = mailbox(&sandbox, "tmp");
    let left = |name: &str| format!("{name}.{STOPPED}{TEMPORARY_END}");
    let hostile = Names {
        file_link:   &left("file-link"),
        folder_link: &left("folder-link"),
        file:        "notes",
        folder:      &left("folder"),
    };
    let planted = sandbox.plant(&temporary, &hostile)?;
    let hostile_logs = Names {
        file_link:   "courier.2.jsonl",
        folder_link: "courier.3.jsonl",
        file:        "notes",
        folder:      "courier",
    };
    let planted_logs = sandbox.plant(&state(&sandbox, LOG), &hostile_logs)?;
    let expired_log = state(&sandbox, LOG).join("courier.4.jsonl");
    fs::write(&expired_log, "")?;
    sandbox::make_old(&expired_log)?;
    // The second and the third position name a file outside the mailbox.
    for position in [
        Value::Null,
        json!({ "entry": "tmp/../../../../../outside/file", "expiry": null }),
        json!({
            "entry": format!("tmp/{}", sandbox.outside_file().display()),
            "expiry": null,
        }),
    ] {
        let expired = temporary.join(left("own"));
        fs::write(&expired, "")?;
        sandbox::make_old(&expired)?;
        let page = link_expired_receipt(&sandbox)?;
        make_cleanup_due(&sandbox, &position)?;
        run(&sandbox, &WAKE)?;
        assert_removed(&expired);
        assert_replaced(&page)?;
        assert_eq!(read_json(&page)?["entries"], json!([]));
        planted.assert_kept()?;
    }
    assert_removed(&expired_log);
    for link in [hostile_logs.file_link, hostile_logs.folder_link] {
        assert_removed(&state(&sandbox, LOG).join(link));
    }
    planted_logs.assert_kept()
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn the_cleanup_removes_only_the_marks_of_absent_recipients() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    let folder = state(&sandbox, DIRECT_FAILURES);
    // Three entries have the name of a mark of an absent recipient.
    let hostile = Names {
        file_link:   "staff-s00000000098.sent",
        folder_link: "staff-s00000000097.open",
        file:        "notes",
        folder:      "staff-s00000000096.sent",
    };
    let planted = sandbox.plant(&folder, &hostile)?;
    let unknown = [sandbox.plant(&folder.join("folders"), &UNKNOWN)?];
    let absent = make_marks(&folder, ABSENT)?;
    let listed = make_marks(&folder, READER)?;
    make_cleanup_due(&sandbox, &Value::Null)?;
    run(&sandbox, &WAKE)?;
    for mark in &absent {
        assert_removed(mark);
    }
    // A link goes, and its target stays.
    for link in [hostile.file_link, hostile.folder_link] {
        assert_removed(&folder.join(link));
    }
    planted.assert_kept()?;
    assert_all_kept(&unknown)?;
    assert!(listed.iter().all(|mark| mark.exists()));

    make_marks(&sandbox.outside_folder(), ABSENT)?;
    make_cleanup_due(&sandbox, &Value::Null)?;
    let output = run_with_folder_link(&sandbox, &folder, &WAKE, b"")?;
    assert!(output.status.success(), "{output:?}");
    planted.assert_kept()
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn an_empty_mailbox_with_a_hostile_entry_keeps_its_files() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    empty_mailbox(&sandbox)?;
    check_empty_mailbox(&sandbox)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_stopped_empty_mailbox_with_a_hostile_entry_keeps_its_files() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    empty_mailbox(&sandbox)?;
    run(&sandbox, &["move", "stop", "--mailbox", BUILDER])?;
    check_empty_mailbox(&sandbox)
}

fn check_empty_mailbox(sandbox: &Sandbox) -> io::Result<()> {
    let records = [INDEX, REPEAT, SCHEDULE].map(|name| mailbox(sandbox, name));
    for folder in [
        "",
        "tmp",
        "pending",
        "delivery",
        "receipts",
        "receipts/routine",
    ] {
        let folder = mailbox(sandbox, folder);
        sandbox.plant(&folder, &UNKNOWN)?;
        // One entry of a kind is sufficient to keep the files.
        for name in [
            UNKNOWN.file_link,
            UNKNOWN.folder_link,
            UNKNOWN.file,
            UNKNOWN.folder,
        ] {
            make_cleanup_due(sandbox, &Value::Null)?;
            assert_cleanup_refused(sandbox, &folder, name)?;
            for record in &records {
                assert!(record.exists(), "{name}: {}", record.display());
            }
            let entry = folder.join(name);
            if name == UNKNOWN.folder {
                fs::remove_dir_all(entry)?;
            } else {
                fs::remove_file(entry)?;
            }
        }
    }
    make_cleanup_due(sandbox, &Value::Null)?;
    run(sandbox, &WAKE)?;
    let left = names(&sandbox.machine.mailbox(BUILDER))?;
    assert_eq!(left, BTreeSet::from([".lock".to_owned()]));
    Ok(())
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_link_in_the_place_of_the_current_log_file_is_not_followed() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    let log = state(&sandbox, LOG).join(LOG_FILE);
    sandbox.move_outside(&log)?;
    let output = receive(&sandbox, "second")?;
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("the log cannot be changed"),
        "{output:?}"
    );
    assert!(fs::symlink_metadata(&log)?.is_symlink());

    // The same command writes the line when the link is gone.
    fs::remove_file(&log)?;
    receive(&sandbox, "third")?;
    assert_replaced(&log)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn the_log_moves_and_removes_only_its_own_entries() -> io::Result<()> {
    // Each line needs a new file, and the log has two files.
    let sandbox = sandbox_with_mail("courier.log.file_bytes=1\ncourier.log.files=2\n")?;
    let log = state(&sandbox, LOG);
    let before = fs::read(log.join(LOG_FILE))?;
    let hostile = Names {
        file_link:   "courier.1.jsonl",
        folder_link: "courier.7.jsonl",
        file:        "courier.01.jsonl",
        folder:      "courier.jsonl.kept",
    };
    let _ = fs::remove_file(log.join(hostile.file_link));
    let planted = sandbox.plant(&log, &hostile)?;

    // Nothing moves while a folder has the name of a log file, and the current file gets the line.
    let blocking = Names {
        folder: "courier.5.jsonl",
        ..UNKNOWN
    };
    let unknown = sandbox.plant(&log, &blocking)?;
    let output = receive(&sandbox, "second")?;
    let folder = log.join(blocking.folder);
    let error = format!("`{}` has the name of a log file", folder.display());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(&error),
        "{output:?}"
    );
    let current = fs::read(log.join(LOG_FILE))?;
    assert!(current.starts_with(&before) && current.len() > before.len());
    planted.assert_links_kept()?;
    assert_all_kept(&[unknown])?;
    fs::remove_dir_all(folder)?;

    receive(&sandbox, "third")?;
    // The current file took the place of the first link.
    assert_replaced(&log.join(hostile.file_link))?;
    assert_eq!(fs::read(log.join(hostile.file_link))?, current);
    assert_ne!(fs::read(log.join(LOG_FILE))?, before);
    assert_removed(&log.join(hostile.folder_link));
    planted.assert_kept()
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_good_pass_and_a_good_restore_remove_only_their_own_files() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    let position = state(&sandbox, POSITION);
    let failure = state(&sandbox, "restore-failure.json");
    let request = state(&sandbox, "repairs").join(repair_name());
    let planted = [
        sandbox.plant(&state(&sandbox, ""), &UNKNOWN)?,
        sandbox.plant(&state(&sandbox, "repairs"), &UNKNOWN)?,
    ];
    for target in [sandbox.outside_file(), sandbox.outside_folder()] {
        for path in [&position, &failure, &request] {
            symlink(&target, path)?;
        }
        // The target holds no position, and the command then begins with the first mailbox.
        run(&sandbox, &RESTORE)?;
        assert_removed(&position);
        assert_removed(&failure);
        run(&sandbox, &WAKE)?;
        assert_removed(&request);
    }
    // The stored name of a mailbox leads out of the state.
    for name in [
        "../../../outside/file".to_owned(),
        sandbox.outside_file().display().to_string(),
    ] {
        fs::write(&position, json!({ "after": name }).to_string())?;
        run(&sandbox, &RESTORE)?;
        assert_removed(&position);
    }

    // A failure that cannot get its name leaves no temporary file.
    fs::create_dir(&failure)?;
    fs::write(failure.join("one"), "")?;
    fs::write(mailbox(&sandbox, SCHEDULE), "{}")?;
    let output = sandbox.run(sandbox.command(&RESTORE), b"")?;
    assert!(!output.status.success(), "{output:?}");
    assert!(failure.join("one").exists());
    assert_eq!(names(&state(&sandbox, "tmp"))?, BTreeSet::new());
    assert_all_kept(&planted)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_build_of_the_index_removes_only_the_files_of_a_stopped_build() -> io::Result<()> {
    let sandbox = Sandbox::new("", Writable::State)?;
    let folder = state(&sandbox, "index");
    let index = folder.join("staff.index.json");
    let out = index.display().to_string();
    let words = ["staff-index", "build", "--out", &out];
    fs::create_dir_all(&folder)?;
    run(&sandbox, &words)?;
    let content = fs::read(&index)?;

    // The outside file has the content of an index, so only its kind protects a link to it.
    fs::write(sandbox.outside_file(), &content)?;
    let hostile = Names {
        file_link:   "staff.index.json.1",
        folder_link: "staff.index.json.2",
        file:        "staff.index.json.3",
        folder:      "staff.index.json.4",
    };
    let planted = [sandbox.plant(&folder, &hostile)?];
    let left = folder.join("staff.index.json.5");
    fs::write(&left, &content)?;
    sandbox.move_outside(&index)?;
    run(&sandbox, &words)?;
    assert_removed(&left);
    assert_replaced(&index)?;
    assert_eq!(fs::read(&index)?, content);
    assert_all_kept(&planted)?;

    // A link at the temporary name of this build is an error, and the old index stays.
    let output = sandbox.run(sandbox.command_with_link(&index, "", &words)?, b"")?;
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(fs::read(&index)?, content);

    // An index that cannot get its name leaves no temporary file.
    let target = folder.join("target");
    fs::create_dir(&target)?;
    fs::write(target.join("one"), "")?;
    let before = names(&folder)?;
    let out = target.display().to_string();
    let words = ["staff-index", "build", "--out", &out];
    let output = sandbox.run(sandbox.command(&words), b"")?;
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(names(&folder)?, before);
    Ok(())
}

/// The folder of the sockets of the program.
fn run_root(machine: &Machine) -> PathBuf { machine.runtime().join("cargo-courier") }

/// The name of the folder of the `listen` process of the Courier.
fn courier_name() -> String {
    request::checksum(COURIER_SESSION.as_bytes())
        .chars()
        .skip(CHECKSUM_PREFIX.len())
        .take(NAME_DIGITS)
        .collect()
}

/// Puts the folders of ended processes in the folder of the sockets. It gives the folder that the
/// program must remove and the files that must stay.
fn leave_sockets(sandbox: &Sandbox) -> io::Result<(PathBuf, [PathBuf; 4])> {
    let root = run_root(&sandbox.machine);
    let courier = root.join("claude").join(courier_name());
    fs::create_dir_all(&courier)?;
    // `ClaudePeers::start` waits for an endpoint, so this link has no target.
    symlink(
        sandbox.outside_folder().join("absent"),
        courier.join("endpoint.json"),
    )?;
    symlink(sandbox.outside_file(), courier.join("endpoint.json.new"))?;
    symlink(sandbox.outside_folder(), courier.join("wake.sock"))?;
    fs::write(courier.join("notes"), "")?;

    fs::write(sandbox.outside_folder().join("req"), "")?;
    let [ended, shared, link] = [(); 3].map(|()| root.join(Uuid::now_v7().simple().to_string()));
    for folder in [&ended, &shared] {
        fs::create_dir(folder)?;
        symlink(sandbox.outside_file(), folder.join("req"))?;
        symlink(sandbox.outside_folder(), folder.join("out"))?;
    }
    fs::write(shared.join("notes"), "")?;
    symlink(sandbox.outside_folder(), &link)?;
    let other = root.join("other");
    fs::create_dir(&other)?;
    fs::write(other.join("req"), "")?;
    Ok((
        ended,
        [
            courier.join("notes"),
            shared.join("notes"),
            link.join("req"),
            other.join("req"),
        ],
    ))
}

fn start_peers(sandbox: &Sandbox) -> io::Result<ClaudePeers<'_>> {
    let machine = &sandbox.machine;
    ClaudePeers::start(Scene {
        command:   Box::new(|words| sandbox.command(words)),
        home:      machine.root(),
        runtime:   machine.runtime(),
        courier:   COURIER_SESSION,
        recipient: BUILDER_SESSION,
    })
}

/// The words that store an urgent message for builder and deliver it at once.
const fn urgent(text: &str) -> [&str; 6] { send_words("builder", text) }

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn the_claude_route_removes_only_its_own_sockets() -> io::Result<()> {
    let sandbox = Sandbox::new(CLAUDE_ON, Writable::StateAndSockets)?;
    let root = run_root(&sandbox.machine);
    let (removed, kept) = leave_sockets(&sandbox)?;
    let peers = sandbox.watch(|| {
        let peers = start_peers(&sandbox)?;
        // `listen` writes its endpoint before it removes the folders of ended senders.
        live_process::poll(|| Ok((!removed.exists()).then_some(())))?;
        Ok(peers)
    })?;
    deliver(&sandbox, &peers, "text")?;
    // The delivery came after the removal, and its own folder is gone too.
    for path in &kept {
        assert!(path.exists(), "{}", path.display());
    }
    let folders = names(&root)?;
    assert_eq!(folders.len(), 4, "{folders:?}");
    for name in ["endpoint.json", "wake.sock"] {
        let path = root.join("claude").join(courier_name()).join(name);
        assert!(!path.is_symlink(), "{}", path.display());
    }
    drop(peers);

    // The files of the same Courier are behind a link in the place of the parent folder.
    let outside = sandbox.outside_folder().join(courier_name());
    fs::create_dir(&outside)?;
    fs::write(outside.join("wake.sock"), "")?;
    fs::rename(root.join("claude"), root.join("moved"))?;
    symlink(sandbox.outside_folder(), root.join("claude"))?;
    let output = sandbox.run(sandbox.command(&LISTEN), b"")?;
    assert!(!output.status.success(), "{output:?}");
    assert_names_link(&output, &root.join("claude"));
    Ok(())
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_link_in_the_place_of_the_run_folder_of_the_state_is_not_followed() -> io::Result<()> {
    let sandbox = Sandbox::with_short_root(CLAUDE_ON, Writable::StateAndSockets)?;
    // The session record of the Courier stays after the end of its peers.
    drop(start_peers(&sandbox)?);
    let listen_in_state = || {
        let mut command = sandbox.command(&LISTEN);
        command.env_remove("XDG_RUNTIME_DIR");
        command
    };
    // The program removes files with these names in its own folders.
    let ended = Uuid::now_v7().simple().to_string();
    let courier = Path::new("claude").join(courier_name());
    for (folder, file) in [(courier.as_path(), "wake.sock"), (Path::new(&ended), "req")] {
        let folder = sandbox.outside_folder().join(folder);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join(file), "")?;
    }
    let run_folder = state(&sandbox, "run");
    fs::create_dir_all(state(&sandbox, ""))?;
    symlink(sandbox.outside_folder(), &run_folder)?;
    let output = sandbox.run(listen_in_state(), b"")?;
    assert!(!output.status.success(), "{output:?}");
    assert_names_link(&output, &run_folder);

    // The same command does its work in a real folder.
    fs::remove_file(&run_folder)?;
    let left = run_folder.join(&ended);
    fs::create_dir_all(&left)?;
    fs::write(left.join("req"), "")?;
    let output = sandbox.run(listen_in_state(), b"")?;
    assert!(output.status.success(), "{output:?}");
    assert_removed(&left);

    // `XDG_RUNTIME_DIR` can give a folder that is a link.
    let root = run_root(&sandbox.machine);
    let target = sandbox.machine.runtime().join("target");
    fs::rename(&root, &target)?;
    symlink(&target, &root)?;
    let left = target.join(&ended);
    fs::create_dir(&left)?;
    fs::write(left.join("req"), "")?;
    run(&sandbox, &LISTEN)?;
    assert_removed(&left);
    Ok(())
}

/// The file of the claim in the mailbox of builder, while a delivery has one.
fn claim_file(sandbox: &Sandbox) -> io::Result<Option<PathBuf>> {
    let folder = mailbox(sandbox, "delivery");
    if !folder.exists() {
        return Ok(None);
    }
    Ok(names(&folder)?
        .iter()
        .filter_map(|name| name.strip_suffix(".json"))
        .find(|id| Uuid::parse_str(id).is_ok())
        .map(|id| folder.join(format!("{id}.json"))))
}

/// Delivers the urgent `text` to builder at once. The delivery must have a claim, which must be
/// gone at the end.
fn deliver(sandbox: &Sandbox, peers: &ClaudePeers<'_>, text: &str) -> io::Result<()> {
    let (claim, output) = sandbox.watch(|| {
        let sender = codex_command(sandbox.command(&urgent(text)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        // The sender waits for the Courier, so its claim stays until `deliver_next_with`.
        let claim = live_process::poll(|| claim_file(sandbox))?;
        peers.deliver_next_with(|envelope| peers.record(envelope))?;
        Ok((claim, sender.wait_with_output()?))
    })?;
    assert!(output.stdout.starts_with(b"SENT"), "{output:?}");
    assert_removed(&claim);
    Ok(())
}

/// `command` from a Codex conversation, so its message goes through the mailbox.
fn codex_command(mut command: Command) -> Command {
    command.env("CODEX_THREAD_ID", "c-1");
    command
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn the_claude_route_removes_only_its_own_records() -> io::Result<()> {
    let sandbox = Sandbox::new(CLAUDE_ON, Writable::StateAndSockets)?;
    let limit = state(&sandbox, "send_limit");
    let past = limit.join("past.json");
    let hostile = Names {
        file_link:   "file-link.json",
        folder_link: "folder-link.json",
        file:        "notes.json",
        folder:      "folder.json",
    };
    let planted = sandbox.plant(&limit, &hostile)?;
    let record = json!({ "version": 1, "address": "uds:/a", "recipient": "b", "time": PAST });
    fs::write(&past, record.to_string())?;
    sandbox.move_outside(&past)?;
    let before = names(&limit)?;

    let peers = start_peers(&sandbox)?;
    deliver(&sandbox, &peers, "first")?;
    // The delivery removed the old record, the message and the claim.
    assert_removed(&past);
    planted.assert_kept()?;
    assert_eq!(sandbox.machine.pending(BUILDER)?, Vec::<PathBuf>::new());
    let delivery = mailbox(&sandbox, "delivery");
    assert_eq!(names(&delivery)?, BTreeSet::new());

    // The next claim goes from a folder with unknown entries.
    let unknown = [sandbox.plant(&delivery, &UNKNOWN)?];
    let unknown_names = names(&delivery)?;
    deliver(&sandbox, &peers, "again")?;
    assert_eq!(names(&delivery)?, unknown_names);
    assert_all_kept(&unknown)?;

    let after = names(&limit)?;
    let new: Vec<_> = after
        .difference(&before)
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    let [name] = new[..] else {
        return Err(io::Error::other(format!("{after:?}")));
    };
    let record = limit.join(name);

    // A damaged record is replaced before the Courier wakes, so these messages stay here.
    fs::write(&record, "{")?;
    let send = |command: Command| -> io::Result<()> {
        assert_kept_message(&sandbox.run(codex_command(command), b"")?);
        Ok(())
    };
    let temporary = limit.join("tmp");
    send(sandbox.command_with_link(&temporary.join(name), TEMPORARY_END, &urgent("second"))?)?;
    assert_eq!(names(&temporary)?, BTreeSet::new());
    sandbox.move_outside(&record)?;
    send(sandbox.command(&urgent("third")))?;
    assert_replaced(&record)?;
    assert_eq!(read_json(&record)?["recipient"], BUILDER_SESSION);

    fs::rename(&limit, state(&sandbox, "moved"))?;
    symlink(sandbox.outside_folder(), &limit)?;
    send(sandbox.command(&urgent("fourth")))?;
    peers.require_no_arrival()
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_confirmed_delivery_removes_only_its_own_marks() -> io::Result<()> {
    let sandbox = Sandbox::new(CLAUDE_ON, Writable::StateAndSockets)?;
    let peers = start_peers(&sandbox)?;
    // The delivery to builder ends its condition, and its small search ends the one of the machine.
    let conditions = [
        (state(&sandbox, DIRECT_FAILURES), BUILDER),
        (state(&sandbox, MACHINE_FAILURES), SESSION_RECORDS),
    ];
    let mut planted = Vec::new();
    let mut others = Vec::new();
    for (folder, _) in &conditions {
        planted.push(sandbox.plant(folder, &UNKNOWN)?);
        others.extend(make_marks(folder, READER)?);
    }
    for (is_link, text) in [(false, "first"), (true, "second")] {
        let mut marks = Vec::new();
        for (folder, name) in &conditions {
            marks.extend(make_marks(folder, name)?);
        }
        if is_link {
            for mark in &marks {
                sandbox.move_outside(mark)?;
            }
        }
        deliver(&sandbox, &peers, text)?;
        for mark in &marks {
            assert_removed(mark);
        }
    }

    // A link is in the place of each folder.
    for (folder, name) in &conditions {
        make_marks(&sandbox.outside_folder(), name)?;
        let moved = folder.with_extension("moved");
        fs::rename(folder, &moved)?;
        symlink(sandbox.outside_folder(), folder)?;
        deliver(&sandbox, &peers, name)?;
        fs::remove_file(folder)?;
        fs::rename(&moved, folder)?;
    }
    assert!(others.iter().all(|mark| mark.exists()));
    assert_all_kept(&planted)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_measurement_removes_only_its_own_folders() -> io::Result<()> {
    let sandbox = Sandbox::new("", Writable::StateAndTemporary)?;
    // These are the names of the folders of other runs.
    let other = Names {
        file_link:   "courier-1-0",
        folder_link: "courier-1-1",
        file:        "courier-1-2",
        folder:      "courier-1-3",
    };
    let sockets = Names {
        file_link:   "c1-0",
        folder_link: "c1-1",
        file:        "c1-2",
        folder:      "c1-3",
    };
    let temporary = sandbox.temporary_folder();
    let planted = [
        sandbox.plant(&temporary, &sockets)?,
        sandbox.plant(&state(&sandbox, ""), &other)?,
    ];
    let before = names(&temporary)?;
    let limit = [sandbox.plant(&state(&sandbox, "send_limit"), &UNKNOWN)?];
    // The second scenario also removes the send limit of its own machine.
    for scenario in ["wake-not-live", "listen-short"] {
        let out = state(&sandbox, scenario);
        let text = out.display().to_string();
        run(&sandbox, &["measure", scenario, "--out", &text])?;
        assert_eq!(names(&temporary)?, before, "{scenario}");
        assert_eq!(
            names(&out)?,
            BTreeSet::from(["report.json", "report.md"].map(str::to_owned)),
            "{scenario}"
        );
    }
    assert_all_kept(&limit)?;
    assert_all_kept(&planted)
}

/// Sends the urgent `text` to builder direct, with a transcript that gives no proof. It gives the
/// output of the command and the envelope that arrived.
fn send_without_proof(
    sandbox: &Sandbox,
    peers: &ClaudePeers<'_>,
    text: &str,
) -> io::Result<(Output, String)> {
    // The transcript gets shorter during the delivery, so the first check ends the command.
    let transcript = peers.scene.transcript();
    fs::write(&transcript, SMALL_RECORD)?;
    let mut envelope = String::new();
    let output = sandbox.watch(|| {
        let sender = sandbox
            .command(&urgent(text))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        peers.deliver_next_with(|arrived| {
            arrived.clone_into(&mut envelope);
            fs::write(&transcript, "")
        })?;
        sender.wait_with_output()
    })?;
    assert!(output.stdout.starts_with(b"PENDING"), "{output:?}");
    Ok((output, envelope))
}

/// The record that a direct message left for its later checks.
fn direct_record(sandbox: &Sandbox) -> io::Result<PathBuf> {
    claim_file(sandbox)?.ok_or_else(|| io::Error::other("no record"))
}

/// Sends `text` as `send_without_proof` does, and gives its record.
fn leave_direct_record(
    sandbox: &Sandbox,
    peers: &ClaudePeers<'_>,
    text: &str,
) -> io::Result<PathBuf> {
    send_without_proof(sandbox, peers, text)?;
    direct_record(sandbox)
}

/// Runs the last check of the direct message in `record`, which must remove the record.
fn run_last_check(sandbox: &Sandbox, record: &Path) -> io::Result<()> {
    let mut checked = read_json(record)?;
    checked["submitted_at"] = json!(PAST);
    fs::write(record, checked.to_string())?;
    run(sandbox, &WAKE)?;
    assert_removed(record);
    Ok(())
}

/// A machine whose direct mail can leave a record, and the owner of its alerts.
fn sandbox_with_owner() -> io::Result<Sandbox> {
    let sandbox = Sandbox::new(CLAUDE_ON, Writable::StateAndSockets)?;
    staff_record::set_duties(&sandbox.machine, &[("reader", &[OWNER_DUTY])])?;
    let index = sandbox.machine.run(&["staff-index", "build"], b"")?;
    assert!(index.status.success(), "{index:?}");
    Ok(sandbox)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn the_end_of_a_direct_record_removes_only_its_own_file() -> io::Result<()> {
    let sandbox = sandbox_with_owner()?;
    let peers = start_peers(&sandbox)?;
    let delivery = mailbox(&sandbox, "delivery");
    let planted = [sandbox.plant(&delivery, &UNKNOWN)?];
    let before = names(&delivery)?;

    // The last check finds no proof and gives a notice.
    let record = leave_direct_record(&sandbox, &peers, "first")?;
    run_last_check(&sandbox, &record)?;
    assert_eq!(names(&delivery)?, before);
    let notices = sandbox.machine.mailbox(COURIER).join("pending");
    assert_eq!(names(&notices)?.len(), 1);

    // The end of the record makes the cleanup due. The cleanup finds unknown entries, so it keeps
    // the mailbox.
    assert_cleanup_refused(&sandbox, &delivery, "direct record")?;
    assert_eq!(names(&delivery)?, before);

    // The last check finds the proof.
    let (_, envelope) = send_without_proof(&sandbox, &peers, "second")?;
    fs::write(peers.scene.transcript(), SMALL_RECORD)?;
    peers.record(&envelope)?;
    run_last_check(&sandbox, &direct_record(&sandbox)?)?;
    assert_eq!(names(&delivery)?, before);
    assert_eq!(names(&notices)?.len(), 1);

    // The timer does not start. Its program writes the names of the records before it fails.
    let log = sandbox.machine.log(SYSTEMD_RUN);
    let script = format!(
        "echo '{}'/*.json >> '{}'\nexit 1\n",
        delivery.display(),
        log.display()
    );
    sandbox.machine.add_recorder(SYSTEMD_RUN, &script)?;
    send_without_proof(&sandbox, &peers, "third")?;
    let calls = sandbox.machine.calls(SYSTEMD_RUN)?;
    let records = calls.lines().last().unwrap_or_default();
    // With no record the shell writes the `*` of the pattern.
    assert!(records.contains(".json"), "{calls}");
    assert!(!records.contains('*'), "{calls}");
    assert_eq!(names(&delivery)?, before);

    // The schedule cannot be stored after the record. Its folder permits no new name.
    let folder = sandbox.machine.mailbox(BUILDER);
    fs::set_permissions(&folder, Permissions::from_mode(0o500))?;
    let sent = send_without_proof(&sandbox, &peers, "fourth");
    fs::set_permissions(&folder, Permissions::from_mode(0o700))?;
    let (output, _) = sent?;
    let causes = String::from_utf8_lossy(&output.stderr);
    assert!(causes.contains(SCHEDULE), "{causes}");
    assert_eq!(names(&delivery)?, before);
    assert_all_kept(&planted)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_damaged_direct_record_moves_with_no_change_of_its_neighbours() -> io::Result<()> {
    let sandbox = sandbox_with_owner()?;
    let peers = start_peers(&sandbox)?;
    let delivery = mailbox(&sandbox, "delivery");
    let damaged = mailbox(&sandbox, "damaged");
    let alerts = sandbox.machine.mailbox(READER).join("pending");
    let planted = [
        sandbox.plant(&delivery, &UNKNOWN)?,
        sandbox.plant(&damaged, &UNKNOWN)?,
    ];
    let before = names(&delivery)?;

    // A link in the place of a record moves too, and its target stays.
    for (is_link, text) in [(false, "first"), (true, "second")] {
        let record = leave_direct_record(&sandbox, &peers, text)?;
        fs::write(&record, "{")?;
        if is_link {
            sandbox.move_outside(&record)?;
        }
        let target = fs::read_link(&record).ok();
        // The first pass asks for the alert, and the second one sends it.
        run(&sandbox, &WAKE)?;
        run(&sandbox, &WAKE)?;
        let kept = damaged.join(record.file_name().unwrap_or_default());
        assert_removed(&record);
        assert_eq!(names(&delivery)?, before, "{text}");
        assert_eq!(fs::read_link(&kept).ok(), target);
        assert_eq!(fs::read_to_string(&kept)?, "{");
    }
    assert_eq!(names(&alerts)?.len(), 2);
    assert_eq!(names(&damaged)?.len(), before.len() + 2);
    assert_all_kept(&planted)
}

/// Checks the files of both deliveries after the owner acts on the first one.
fn review_delivery(
    end: &Value,
    action: impl FnOnce(&Sandbox, &str, &str) -> io::Result<()>,
) -> io::Result<()> {
    let sandbox = Sandbox::new("", Writable::State)?;
    let machine = &sandbox.machine;
    let first = Request::new("first");
    let other = Request::new("other");
    first.assert_reply(machine, "kept")?;
    other.assert_reply(machine, "kept")?;
    let delivery = claim(machine, 0, |id| claim_record(id, &first.id(), end))?;
    let kept = claim(machine, 1, |id| {
        claim_record(id, &other.id(), &rejected(None))
    })?;
    let pending = mailbox(&sandbox, "pending");
    let claims = mailbox(&sandbox, "delivery");
    let planted = [
        sandbox.plant(&pending, &UNKNOWN)?,
        sandbox.plant(&claims, &UNKNOWN)?,
    ];
    let message = pending.join(format!("{}.json", other.id()));
    let record = claims.join(format!("{kept}.json"));
    let before = [fs::read(&message)?, fs::read(&record)?];
    action(&sandbox, &delivery, &first.id())?;
    assert_removed(&claims.join(format!("{delivery}.json")));
    assert_eq!([fs::read(message)?, fs::read(record)?], before);
    assert_all_kept(&planted)
}

/// Give the link target the same file name that a removal uses.
fn copy_outside(sandbox: &Sandbox, file: &Path) -> io::Result<()> {
    let name = file
        .file_name()
        .ok_or_else(|| io::Error::other("no name"))?;
    fs::copy(file, sandbox.outside_folder().join(name))?;
    Ok(())
}

/// A retry keeps a claim until the message moves.
fn rejected_claim(sandbox: &Sandbox) -> io::Result<PathBuf> {
    let path = mailbox(sandbox, INDEX);
    let mut index = read_json(&path)?;
    let entry = &mut index["entries"][0];
    let delivery = Uuid::now_v7();
    entry["state"] = json!("claimed");
    entry["delivery"] = json!(delivery);
    let claim = json!({
        "delivery": delivery, "state": "rejected", "messages": [entry["id"]],
        "priority": "routine", "attempt": 1, "checks_done": 0,
        "destination": {
            "native_id": format!("session:{BUILDER_SESSION}"),
            "owner": { "kind": "staff", "staff_id": "s00000000001" },
        },
        "owner": { "pid": STOPPED, "start": "1" },
        "retry_at": PAST, "cause": "busy",
    });
    fs::write(path, index.to_string())?;
    let file = mailbox(sandbox, &format!("delivery/{delivery}.json"));
    fs::write(&file, claim.to_string())?;
    Ok(file)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn evidence_removes_only_the_messages_and_the_claim_of_its_delivery() -> io::Result<()> {
    let end = uncertain(&json!({ "kind": "no_stop" }));
    review_delivery(&end, |sandbox, delivery, message| {
        let text = submitted_text(&sandbox.machine, message, "first", delivery)?;
        let evidence = write_evidence(&sandbox.machine, &input_record(&text))?;
        let file = evidence.to_string_lossy();
        let words = [
            "review",
            "--mailbox",
            BUILDER,
            "--delivery",
            delivery,
            "--evidence",
            &file,
        ];
        run(sandbox, &words)?;
        assert_removed(&mailbox(sandbox, &format!("pending/{message}.json")));
        Ok(())
    })
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_second_start_removes_only_the_pending_name_of_a_moved_text() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    let files = sandbox.machine.pending(BUILDER)?;
    let text = &files[0];
    let bytes = fs::read(text)?;
    let start = ["move", "start", "--mailbox", BUILDER];
    run(&sandbox, &["move", "stop", "--mailbox", BUILDER])?;
    run(&sandbox, &start)?;
    let pending = mailbox(&sandbox, "pending");
    let moved = mailbox(&sandbox, "moved");
    let saved = moved.join(text.file_name().unwrap_or_default());
    fs::hard_link(&saved, text)?;
    let name = format!("{}.json", Uuid::now_v7());
    let planted = [
        sandbox.plant(
            &pending,
            &Names {
                file_link: &name,
                ..UNKNOWN
            },
        )?,
        sandbox.plant(&moved, &UNKNOWN)?,
    ];
    fs::hard_link(pending.join(&name), moved.join(&name))?;
    for folder in [&pending, &moved] {
        let output = run_with_folder_link(&sandbox, folder, &start, b"")?;
        assert_eq!(output.status.code(), Some(3), "{output:?}");
    }
    run(&sandbox, &start)?;
    assert_removed(text);
    assert_eq!(fs::read(saved)?, bytes);
    assert!(moved.join(name).is_symlink());
    assert_all_kept(&planted)
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_start_refuses_links_in_the_place_of_message_and_claim_folders() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    let claim = rejected_claim(&sandbox)?;
    let pending = sandbox.machine.pending(BUILDER)?;
    let start = ["move", "start", "--mailbox", BUILDER];
    run(&sandbox, &["move", "stop", "--mailbox", BUILDER])?;
    fs::create_dir_all(mailbox(&sandbox, "moved"))?;
    for file in [&pending[0], &claim] {
        copy_outside(&sandbox, file)?;
    }
    for name in ["pending", "moved", "delivery"] {
        let folder = mailbox(&sandbox, name);
        let output = run_with_folder_link(&sandbox, &folder, &start, b"")?;
        assert_eq!(output.status.code(), Some(3), "{name}: {output:?}");
    }
    run(&sandbox, &start)?;
    assert_removed(&pending[0]);
    assert_removed(&claim);
    Ok(())
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn a_retry_removes_only_the_claim_of_its_delivery() -> io::Result<()> {
    review_delivery(&rejected(None), |sandbox, delivery, message| {
        failed_notice(&sandbox.machine, delivery)?;
        let file = mailbox(sandbox, &format!("pending/{message}.json"));
        let before = fs::read(&file)?;
        let words = [
            "review",
            "--mailbox",
            BUILDER,
            "--delivery",
            delivery,
            "--action",
            "retry",
        ];
        run(sandbox, &words)?;
        assert_eq!(fs::read(file)?, before);
        Ok(())
    })
}

#[test]
#[ignore = "it needs `bwrap`: cargo nextest run -p cargo-courier --test removal --run-ignored only"]
fn recovery_refuses_a_link_to_an_unreferenced_rejected_claim() -> io::Result<()> {
    let sandbox = sandbox_with_mail("")?;
    let claim = rejected_claim(&sandbox)?;
    empty_mailbox(&sandbox)?;
    copy_outside(&sandbox, &claim)?;
    let stop = ["move", "stop", "--mailbox", BUILDER];
    let output = run_with_folder_link(&sandbox, &mailbox(&sandbox, "delivery"), &stop, b"")?;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    run(&sandbox, &stop)?;
    assert_removed(&claim);
    Ok(())
}
