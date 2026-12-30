//! Delivery to a staff mailbox.

mod support;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::process::Output;
use std::process::Stdio;
use std::sync::Barrier;
use std::thread;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;
use serde_json::json;
use support::entries;
use support::machine::INBOX;
use support::machine::Machine;
use support::machine::READER;
use support::machine::SENDER;
use support::saved;

const DAY_MS: i64 = 86_400_000;

fn refused(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.starts_with(b"REFUSED:"), "{output:?}");
}

#[test]
fn send_keeps_one_complete_private_file() -> Result<(), Box<dyn std::error::Error>> {
    let machine = Machine::new(&[])?;
    let address = "PrEvIoUs";
    let body = "first line\nsecond line";
    let before = jiff::Timestamp::now().as_millisecond();
    let output = machine.send(address, body).output()?;
    let id = saved(&output)?;
    let after = jiff::Timestamp::now().as_millisecond();
    assert_eq!(uuid::Uuid::parse_str(&id)?.get_version_num(), 7);
    assert!(!machine.state().join("settings-notice").try_exists()?);
    let mailbox = machine.mailbox(INBOX);
    let files = entries(&mailbox.join("new"))?;
    assert_eq!(files.len(), 1);
    let file = &files[0];
    let mail: Value = serde_json::from_slice(&fs::read(file)?)?;
    let sent = sent_time(&mail)?;
    assert!((before..=after).contains(&sent));
    assert_eq!(
        file,
        &mailbox.join(format!("new/{}-routine-{id}", sent + 900_000))
    );
    let due = jiff::Timestamp::from_millisecond(due_time(file)?)?.to_zoned(jiff::tz::TimeZone::UTC);
    let time = due.strftime("%Y-%m-%d %H:%M");
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("SAVED: {id} for reader, due {time} UTC, not live\n")
    );
    assert_eq!(
        mail,
        json!({
            "id": id,
            "from": {
                "name": "writer",
                "identity": {
                    "kind": "staff",
                    "staff_id": "s00000000001",
                    "native_id": format!("codex:{SENDER}")
                }
            },
            "to": address,
            "recipient": INBOX,
            "sent_at": mail["sent_at"],
            "priority": "routine",
            "body": body
        })
    );
    for folder in ["", "new", "tmp", "read"] {
        let meta = fs::metadata(mailbox.join(folder))?;
        assert!(meta.is_dir());
        assert_eq!(meta.permissions().mode() & 0o7777, 0o700);
    }
    for path in [file, &mailbox.join("lock")] {
        let meta = fs::metadata(path)?;
        assert!(meta.is_file());
        assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
    }
    assert_eq!(
        entries(&mailbox.join("tmp"))?,
        [] as [std::path::PathBuf; 0]
    );
    Ok(())
}

#[test]
fn refused_addresses_leave_the_mailbox_tree_absent() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let tree = machine.state().join("mailboxes");
    let before = machine.snapshot()?;
    assert!(!tree.try_exists()?);
    let path = machine.0.path().join("staff.json");
    let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
    for index in [2, 7] {
        staff["rows"][index]["parent"] = json!("s00000000004");
    }
    fs::write(path, staff.to_string())?;
    let worker = &["is a worker", "worker:<unit>/<worker>"][..];
    let remote = &["remote", "not on this machine", "send.py"][..];
    for (address, details) in [
        ("unknown", &[][..]),
        ("shared", &["writer", "reader"]),
        ("helper", worker),
        ("staff:s00000000003", remote),
        ("session:00000000-0000-4000-8000-000000000003", remote),
        ("assistant", worker),
        ("staff:s00000000008", remote),
        ("session:00000000-0000-4000-8000-000000000008", remote),
        ("away", &["remote", "not on this machine", "send.py"]),
    ] {
        let output = machine.send(address, "draft").output()?;
        refused(&output);
        assert_eq!(machine.snapshot()?, before);
        for &detail in details {
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(detail),
                "{output:?}"
            );
        }
        assert!(!tree.try_exists()?, "{address}");
    }
    Ok(())
}

#[test]
fn each_priority_has_its_own_count_and_byte_limits() -> io::Result<()> {
    for (limit, urgent) in [
        ("routine_messages=16", false),
        ("urgent_messages=8", true),
        ("routine_bytes=131072", false),
        ("urgent_bytes=65536", true),
    ] {
        let machine = Machine::new(&[])?;
        let send = |urgent: bool| {
            let mut command = machine.send("reader", "draft");
            if urgent {
                command.arg("--urgent");
            }
            command.output()
        };
        saved(&send(urgent)?)?;
        let folder = machine.mailbox(INBOX).join("new");
        let first = entries(&folder)?;
        assert_eq!(first.len(), 1);
        let size = fs::metadata(&first[0])?.len();
        let (key, _) = limit
            .split_once('=')
            .ok_or_else(|| io::Error::other(limit))?;
        let bound = if key.ends_with("_bytes") {
            size + 100
        } else {
            1
        };
        let path = machine.0.path().join("conf/send.conf");
        let settings = fs::read_to_string(&path)?;
        fs::write(path, settings.replace(limit, &format!("{key}={bound}")))?;
        refused(&send(urgent)?);
        let full = machine.snapshot()?;
        refused(&send(urgent)?);
        assert_eq!(machine.snapshot()?, full);
        assert_eq!(entries(&folder)?, first);
        let other = if urgent {
            saved(&send(false)?)?
        } else {
            let mark = machine.mailbox(INBOX).join("full-notice-routine");
            let notice_id = fs::read(&mark)?;
            assert_ne!(notice_id, [] as [u8; 0]);
            let duty_mail = machine.mailbox("s00000000005").join("new");
            let notices = entries(&duty_mail)?;
            assert_eq!(notices.len(), 1);
            let id = saved(&send(true)?)?;
            assert_eq!(fs::read(&mark)?, notice_id);
            let after_store = machine.snapshot()?;
            refused(&send(false)?);
            assert_eq!(machine.snapshot()?, after_store);
            assert_eq!(entries(&duty_mail)?, notices);
            id
        };
        let files = entries(&folder)?;
        assert_eq!(files.len(), 2);
        assert!(files.contains(&first[0]));
        let priority = if urgent { "routine" } else { "urgent" };
        assert!(files.iter().any(|path| {
            path.to_string_lossy()
                .ends_with(&format!("-{priority}-{other}"))
        }));
    }
    Ok(())
}

#[test]
fn sixteen_senders_share_three_places() -> io::Result<()> {
    let machine = Machine::new(&[("routine_messages=16", "routine_messages=3")])?;
    let start = Barrier::new(16);
    let outputs = thread::scope(|scope| {
        let jobs: Vec<_> = (0..16)
            .map(|number| {
                let mut command = machine.send("reader", &number.to_string());
                let barrier = &start;
                scope.spawn(move || {
                    barrier.wait();
                    command.output()
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.join().map_err(|_| io::Error::other("sender stopped"))?)
            .collect::<io::Result<Vec<_>>>()
    })?;
    let mut reported = Vec::new();
    let mut refusals = 0;
    for output in outputs {
        if output.status.success() {
            reported.push(saved(&output)?);
        } else {
            refused(&output);
            refusals += 1;
        }
    }
    assert_eq!((reported.len(), refusals), (3, 13));
    check_saved_ids(&machine, reported)
}

fn check_saved_ids(machine: &Machine, mut reported: Vec<String>) -> io::Result<()> {
    reported.sort_unstable();
    let files = entries(&machine.mailbox(INBOX).join("new"))?;
    let mut ids = Vec::new();
    for file in files {
        let mail: Value = serde_json::from_slice(&fs::read(file)?)?;
        ids.push(
            mail["id"]
                .as_str()
                .ok_or_else(|| io::Error::other("missing id"))?
                .to_owned(),
        );
    }
    ids.sort_unstable();
    assert_eq!(ids, reported);
    Ok(())
}

fn only_message(machine: &Machine) -> io::Result<Value> {
    let paths = entries(&machine.mailbox(INBOX).join("new"))?;
    assert_eq!(paths.len(), 1);
    Ok(serde_json::from_slice(&fs::read(&paths[0])?)?)
}

fn check_program_address(address: &str, body: &str) -> io::Result<()> {
    let worker = "s00000000003";
    for (session, sender) in [
        ("", "night-check"),
        (READER, "night-check, started by reader"),
    ] {
        let machine = Machine::new(&[])?;
        let output = machine
            .send(address, body)
            .arg("--program=night-check")
            .env_remove("CODEX_THREAD_ID")
            .env("CLAUDE_CODE_SESSION_ID", session)
            .output()?;
        if address == "helper" {
            refused(&output);
            let reason = String::from_utf8_lossy(&output.stdout);
            assert!(
                reason.contains("helper is a worker. Use worker:<unit>/<worker>."),
                "{reason}"
            );
            assert!(!machine.mailbox(worker).try_exists()?);
            assert_eq!(
                entries(&machine.mailbox("s00000000005").join("new"))?.len(),
                1
            );
            continue;
        }
        let id = saved(&output)?;
        assert!(output.stdout.ends_with(b", not in a turn\n"));
        let files = entries(&machine.mailbox(worker).join("new"))?;
        assert_eq!(files.len(), 1);
        let mail: Value = serde_json::from_slice(&fs::read(&files[0])?)?;
        assert_eq!(mail["id"], id);
        assert_eq!(mail["recipient"], worker);
        assert_eq!(mail["from"]["name"], sender);
        assert_eq!(mail["body"], body);
        let notice = only_message(&machine)?;
        assert_eq!(
            notice["from"]["name"],
            format!("cargo-courier, started by {sender}")
        );
        let detail = notice["body"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing notice body"))?;
        assert!(detail.contains(&id) && detail.contains(sender), "{detail}");
    }
    Ok(())
}

#[test]
fn conversation_and_staff_addresses_use_the_staff_mailbox() -> io::Result<()> {
    for (address, body, program) in [
        (format!("session:{READER}"), "from the pipe", false),
        (format!("staff:{INBOX}"), "from the pipe\n", false),
        ("worker:reader/helper".to_owned(), "report", true),
        ("helper".to_owned(), "report", true),
    ] {
        if program {
            check_program_address(&address, body)?;
            continue;
        }
        let machine = Machine::new(&[])?;
        let id = saved(
            &machine
                .command(&["send", "--to", &address])
                .stdin(support::body_pipe(body.as_bytes())?)
                .output()?,
        )?;
        let mail = only_message(&machine)?;
        assert_eq!(mail["id"], id);
        assert_eq!(mail["to"], address);
        assert_eq!(mail["recipient"], INBOX);
        assert_eq!(mail["body"], "from the pipe");
        assert_eq!(
            mail["from"],
            json!({
                "name": "writer",
                "identity": {
                    "kind": "staff",
                    "staff_id": "s00000000001",
                    "native_id": format!("codex:{SENDER}")
                }
            })
        );
    }
    Ok(())
}

#[test]
fn both_body_sources_accept_the_byte_limit_and_refuse_one_more_byte() -> io::Result<()> {
    for use_pipe in [false, true] {
        let machine = Machine::new(&[("body_bytes=4096", "body_bytes=4")])?;
        let send = |body: &str| {
            if use_pipe {
                machine
                    .command(&["send", "--to", "reader"])
                    .stdin(support::body_pipe(body.as_bytes())?)
                    .output()
            } else {
                machine.send("reader", body).output()
            }
        };
        let before = machine.snapshot()?;
        refused(&send("éabc")?);
        assert_eq!(machine.snapshot()?, before);
        assert!(!machine.state().join("mailboxes").try_exists()?);
        let id = saved(&send("éab")?)?;
        let mail = only_message(&machine)?;
        assert_eq!(mail["id"], id);
        assert_eq!(mail["body"], "éab");
    }
    Ok(())
}

#[test]
fn text_accepts_null_and_an_open_empty_pipe() -> io::Result<()> {
    let (input, writer) = io::pipe()?;
    for source in [Stdio::null(), Stdio::from(input)] {
        let machine = Machine::new(&[])?;
        let id = saved(&machine.send("reader", "from text").stdin(source).output()?)?;
        let mail = only_message(&machine)?;
        assert_eq!(mail["id"], id);
        assert_eq!(mail["body"], "from text");
    }
    drop(writer);
    Ok(())
}

#[test]
fn invalid_send_arguments_and_missing_identity_leave_no_mailbox() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let tree = machine.state().join("mailboxes");
    let before = machine.snapshot()?;
    let mut conflict = machine.send("reader", "first body");
    conflict.stdin(support::body_pipe(b"second body")?);
    refused(&conflict.output()?);
    assert_eq!(machine.snapshot()?, before);
    assert!(!tree.try_exists()?);

    for (option, value) in [("--file", "-"), ("--from", "alias")] {
        let output = machine
            .command(&["send", "--to", "reader", option, value])
            .stdin(support::body_pipe(b"valid body")?)
            .output()?;
        refused(&output);
        assert_eq!(machine.snapshot()?, before);
        let error = String::from_utf8_lossy(&output.stdout);
        assert!(
            error.contains("unknown option") && error.contains(option),
            "{error}"
        );
        assert!(!tree.try_exists()?);
    }

    let mut anonymous = machine.send("reader", "valid body");
    let variables = ["CODEX_THREAD_ID", "CLAUDE_CODE_SESSION_ID"];
    for variable in variables {
        anonymous.env_remove(variable);
    }
    let output = anonymous.output()?;
    refused(&output);
    assert_eq!(machine.snapshot()?, before);
    let error = String::from_utf8_lossy(&output.stdout);
    assert!(error.contains("--program"), "{error}");
    for variable in variables {
        assert!(error.contains(variable), "{error}");
    }
    assert!(!tree.try_exists()?);
    Ok(())
}

#[test]
fn a_file_in_place_of_the_mailbox_folder_prevents_a_store() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    fs::create_dir_all(machine.state())?;
    let path = machine.state().join("mailboxes");
    fs::write(&path, b"original")?;
    let output = machine.send("reader", "draft").output()?;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.starts_with(b"FAILED:"), "{output:?}");
    assert_eq!(fs::read(path)?, b"original");
    Ok(())
}

#[test]
fn a_closed_output_pipe_preserves_the_store_and_reports_the_id() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let (reader, output_pipe) = io::pipe()?;
    drop(reader);
    let output = machine
        .send("reader", "draft")
        .stdout(output_pipe)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let mail = only_message(&machine)?;
    let id = mail["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing id"))?;
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.to_ascii_lowercase().contains("saved") && error.contains(id),
        "{error}"
    );
    Ok(())
}

#[test]
fn only_human_permits_the_third_urgent_copy_without_a_pause() -> io::Result<()> {
    for archive in [false, true] {
        let machine = Machine::new(&[("window_seconds=1800", "window_seconds=86400")])?;
        let urgent = |body: &str| {
            let mut command = machine.send("reader", body);
            command.arg("--urgent");
            command
        };
        let first = saved(&urgent("same").output()?)?;
        let second = saved(&urgent("same").output()?)?;
        if archive {
            let output = machine.command(&["read"]).output()?;
            assert!(output.status.success(), "{output:?}");
            check_saved_ids(&machine, Vec::new())?;
        }
        let before = machine.snapshot()?;
        for flags in [&["--during-pause"][..], &[]] {
            let output = urgent("same").args(flags).output()?;
            assert_eq!(output.status.code(), Some(3), "{output:?}");
            assert!(output.stdout.starts_with(b"HELD: "), "{output:?}");
            assert_eq!(machine.snapshot()?, before);
        }
        let mut ids = if archive {
            Vec::new()
        } else {
            vec![first, second]
        };
        ids.push(saved(&urgent("same").arg("--human").output()?)?);
        ids.push(saved(&urgent("different").output()?)?);
        ids.push(saved(
            &urgent("same").env_remove("CODEX_THREAD_ID").output()?,
        )?);
        for _ in 0..3 {
            ids.push(saved(&machine.send("reader", "same").output()?)?);
        }
        check_saved_ids(&machine, ids)?;
    }
    Ok(())
}

#[test]
fn an_old_urgent_copy_does_not_count_toward_the_limit() -> io::Result<()> {
    let machine = Machine::new(&[("window_seconds=1800", "window_seconds=86400")])?;
    let send = || machine.send("reader", "same").arg("--urgent").output();
    let recent = saved(&send()?)?;
    let old_time = jiff::Timestamp::now().as_millisecond() - 2 * DAY_MS;
    let time = jiff::Timestamp::from_millisecond(old_time).map_err(io::Error::other)?;
    let timestamp = uuid::Timestamp::from_unix_time(
        u64::try_from(old_time / 1000).map_err(io::Error::other)?,
        u32::try_from(old_time % 1000).map_err(io::Error::other)? * 1_000_000,
        0,
        0,
    );
    let old = uuid::Uuid::new_v7(timestamp).to_string();
    let mail = json!({
        "id": old, "from": {"name":"writer", "identity":{
            "kind":"staff", "staff_id":"s00000000001", "native_id":format!("codex:{SENDER}")
        }},
        "to":"reader", "recipient":INBOX, "sent_at":time.to_string(),
        "priority":"urgent", "body":"same"
    });
    let folder = machine.mailbox(INBOX).join("new");
    fs::write(
        folder.join(format!("{old_time}-urgent-{old}")),
        serde_json::to_vec(&mail)?,
    )?;
    let next = saved(&send()?)?;
    check_saved_ids(&machine, vec![old, recent, next])?;
    let output = machine.command(&["read"]).output()?;
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    Ok(())
}

fn sent_time(mail: &Value) -> io::Result<i64> {
    let time = mail["sent_at"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing time"))?
        .parse::<jiff::Timestamp>()
        .map_err(io::Error::other)?;
    Ok(time.as_millisecond())
}

fn due_time(path: &std::path::Path) -> io::Result<i64> {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split_once('-'))
        .ok_or_else(|| io::Error::other("missing due time"))?
        .0
        .parse()
        .map_err(io::Error::other)
}

#[test]
fn quiet_period_depends_on_recipient_and_priority() -> io::Result<()> {
    for (kind, urgent, delay) in [
        ("producer", false, 150_000),
        ("test_producer", false, 150_000),
        ("unit", false, 75_000),
        ("producer", true, 0),
        ("unit", true, 0),
    ] {
        let machine = Machine::new(&[
            ("producer_batch_minutes=15", "producer_batch_minutes=2.5"),
            ("session_batch_minutes=15", "session_batch_minutes=1.25"),
        ])?;
        let path = machine.0.path().join("staff.json");
        let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
        staff["rows"][1]["kind"] = json!(kind);
        fs::write(path, serde_json::to_vec(&staff)?)?;
        let mut command = machine.send("reader", "draft");
        if urgent {
            command.arg("--urgent");
        }
        let before = jiff::Timestamp::now().as_millisecond();
        let output = command.output()?;
        let after = jiff::Timestamp::now().as_millisecond();
        saved(&output)?;
        let files = entries(&machine.mailbox(INBOX).join("new"))?;
        assert_eq!(files.len(), 1);
        let due = due_time(&files[0])?;
        let mail: Value = serde_json::from_slice(&fs::read(&files[0])?)?;
        assert_eq!(due, sent_time(&mail)? + delay, "{kind} {urgent}");
        assert!(
            (before + delay..=after + delay).contains(&due),
            "{kind} {urgent} {due}"
        );
    }
    Ok(())
}

#[test]
fn a_pause_makes_new_mail_routine_unless_the_sender_uses_during_pause() -> io::Result<()> {
    let reader = ("reader", INBOX, 1_usize);
    let worker = ("worker:reader/helper", "s00000000003", 2_usize);
    let program = &["--urgent", "--program=check"][..];
    let urgent = &["--urgent"][..];
    let during = &["--during-pause"][..];
    let routine_program = &["--program=check", "--during-pause"][..];
    let urgent_program = &["--program=check", "--during-pause", "--urgent"][..];
    let paused = || Some(json!({}));
    let paused_director = (worker.0, worker.1, reader.2);
    for ((to, inbox, row), text, flags, pause, priority, waits) in [
        (reader, "report", urgent, paused(), "routine", true),
        (reader, "URGENT: report", &[], paused(), "routine", true),
        (
            reader,
            "report",
            &["--urgent", "--human"],
            paused(),
            "routine",
            true,
        ),
        (reader, "report", during, paused(), "urgent", false),
        (reader, "report", routine_program, paused(), "urgent", false),
        (
            reader,
            "report",
            program,
            Some(Value::Null),
            "urgent",
            false,
        ),
        (reader, "report", program, None, "urgent", false),
        (reader, "report", routine_program, None, "routine", false),
        (reader, "report", urgent_program, None, "urgent", false),
        (reader, "report", &[], None, "routine", false),
        (reader, "report", during, None, "routine", false),
        (reader, "report", urgent, None, "urgent", false),
        (
            reader,
            "report",
            &["--urgent", "--during-pause"],
            None,
            "urgent",
            false,
        ),
        (worker, "report", program, paused(), "urgent", false),
        (paused_director, "report", urgent, paused(), "urgent", false),
    ] {
        let machine = Machine::new(&[])?;
        if let Some(value) = pause {
            let path = machine.0.path().join("staff.json");
            let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
            staff["rows"][row]["paused"] = value;
            fs::write(path, staff.to_string())?;
        }
        let output = machine.send(to, text).args(flags).output()?;
        let id = saved(&output)?;
        let files = entries(&machine.mailbox(inbox).join("new"))?;
        assert_eq!(files.len(), 1);
        let mail: Value = serde_json::from_slice(&fs::read(&files[0])?)?;
        assert_eq!(mail["priority"], priority);
        let delay = if priority == "urgent" { 0 } else { 900_000 };
        let due = due_time(&files[0])?;
        assert_eq!(due, sent_time(&mail)? + delay);
        let suffix = ", waits for the end of the pause";
        let answer = String::from_utf8_lossy(&output.stdout);
        assert_eq!(answer.contains(suffix), waits, "{output:?}");
        if inbox == INBOX {
            let time = Timestamp::from_millisecond(due)
                .map_err(io::Error::other)?
                .to_zoned(TimeZone::UTC);
            let time = time.strftime("%Y-%m-%d %H:%M");
            let pause = if waits { suffix } else { "" };
            assert_eq!(
                answer,
                format!("SAVED: {id} for reader, due {time} UTC, not live{pause}\n")
            );
        }
    }
    Ok(())
}

#[test]
fn routine_mail_uses_the_earliest_future_routine_due_time() -> io::Result<()> {
    let machine = Machine::new(&[("session_batch_minutes=15", "session_batch_minutes=5760")])?;
    let folder = machine.mailbox(INBOX).join("new");
    let now = jiff::Timestamp::now().as_millisecond();
    let earliest = now + 2 * DAY_MS;
    for (priority, due) in [
        ("routine", now + 3 * DAY_MS),
        ("routine", earliest),
        ("routine", now - DAY_MS),
        ("urgent", now + DAY_MS),
    ] {
        let mut send = machine.send("reader", "draft");
        if priority == "urgent" {
            send.arg("--urgent");
        }
        let id = saved(&send.output()?)?;
        let suffix = format!("-{priority}-{id}");
        let path = entries(&folder)?
            .into_iter()
            .find(|path| path.to_string_lossy().ends_with(&suffix))
            .ok_or_else(|| io::Error::other(id))?;
        fs::rename(path, folder.join(format!("{due}{suffix}")))?;
    }
    let output = machine.send("reader", "last").output()?;
    let id = saved(&output)?;
    assert!(folder.join(format!("{earliest}-routine-{id}")).is_file());
    let due = jiff::Timestamp::from_millisecond(earliest)
        .map_err(io::Error::other)?
        .to_zoned(jiff::tz::TimeZone::UTC);
    let time = due.strftime("%Y-%m-%d %H:%M");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("SAVED: {id} for reader, due {time} UTC, not live\n")
    );
    Ok(())
}

#[test]
fn a_program_without_a_conversation_has_no_reply_address() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let send = |body: &str| {
        machine
            .send("reader", body)
            .args(["--program", "tools/Writer.py", "--urgent"])
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .output()
    };
    let id = saved(&send("report")?)?;
    let mail = only_message(&machine)?;
    assert_eq!(
        mail,
        json!({
            "id": id, "to": "reader", "recipient": INBOX, "sent_at": mail["sent_at"],
            "priority": "urgent", "body": "report",
            "from": {"name": "writer-program", "identity": {"kind": "unavailable", "reason": "service_notice"}}
        })
    );
    for (count, heading) in [
        (1, "Sender: writer-program"),
        (2, "Grouped messages: 2 from writer-program"),
    ] {
        if count == 2 {
            saved(&send("report")?)?;
            saved(&send("another report")?)?;
        }
        let read = machine.command(&["read"]).output()?;
        assert!(read.status.success(), "{read:?}");
        let text = String::from_utf8_lossy(&read.stdout);
        assert!(text.contains(heading), "{text}");
        for line in [
            "Reply to: unavailable",
            "Sender native id: unavailable (a program wrote this message)",
        ] {
            assert_eq!(text.matches(line).count(), count, "{text}");
        }
    }
    Ok(())
}

#[test]
fn a_program_keeps_the_conversation_of_the_starting_agent() -> io::Result<()> {
    let other = "00000000-0000-4000-8000-000000000099";
    for (id, agent) in [
        (SENDER, "writer".to_owned()),
        (other, format!("codex:{other}")),
    ] {
        let machine = Machine::new(&[])?;
        saved(
            &machine
                .send("reader", "report")
                .env("CODEX_THREAD_ID", id)
                .args(["--program=night-check", "--urgent"])
                .output()?,
        )?;
        let name = format!("night-check, started by {agent}");
        let native = format!("codex:{id}");
        assert_eq!(
            only_message(&machine)?["from"],
            json!({
                "name": name, "identity": {"kind": "session", "native_id": native}
            })
        );
        let read = machine.command(&["read"]).output()?;
        assert!(read.status.success(), "{read:?}");
        let text = String::from_utf8_lossy(&read.stdout);
        assert!(text.contains(&format!("Sender: {name}")), "{text}");
        assert!(
            text.contains(&format!("Sender native id: {native}")),
            "{text}"
        );
        assert!(text.contains("Reply to: unavailable"), "{text}");
    }
    Ok(())
}

#[test]
fn program_files_give_sender_names() -> io::Result<()> {
    let long = "a".repeat(48);
    let suffixed = format!("{long}-program");
    for (value, name) in [
        ("/tools/Night-Check.py", "night-check"),
        ("../bin/check.sh", "check"),
        ("bin/check_1", "check_1"),
        ("bin/.tool-wrapped.sh", "tool"),
        ("Upper", "upper"),
        ("Package/__main__.py", "package"),
        ("__main__.py", "runner"),
        (".tool-wrapped", "tool"),
        ("night-check", "night-check"),
        ("writer", "writer-program"),
        ("previous", "previous-program"),
        ("helper", "helper-program"),
        ("retired", "retired-program"),
        ("away", "away-program"),
        (long.as_str(), suffixed.as_str()),
    ] {
        let machine = Machine::new(&[])?;
        let root = machine.0.path();
        let folder = root.join("Runner");
        fs::create_dir(&folder)?;
        let staff = root.join("staff.json");
        let rows = fs::read_to_string(&staff)?
            .replace("previous", "Previous")
            .replace("helper", "Helper")
            .replace("backup", &long);
        fs::write(staff, rows)?;
        let output = machine
            .send("reader", "report")
            .current_dir(folder)
            .args(["--program", value])
            .output()?;
        saved(&output)?;
        assert_eq!(
            only_message(&machine)?["from"]["name"],
            format!("{name}, started by writer"),
            "{value}"
        );
    }
    Ok(())
}

fn check_invalid_starter(machine: &Machine, output: &Output) -> io::Result<()> {
    let paths = entries(&machine.mailbox("s00000000005").join("new"))?;
    assert_eq!(paths.len(), 1);
    let notice: Value = serde_json::from_slice(&fs::read(&paths[0])?)?;
    let reason = "CODEX_THREAD_ID has an invalid ID.";
    assert_eq!(
        notice["body"],
        format!("Not delivered to reader: {reason}\n\nreport")
    );
    assert_eq!(
        notice["from"],
        json!({
            "name": "cargo-courier, started by one for reader",
            "identity": {"kind": "unavailable", "reason": "service_notice"}
        })
    );
    let id = notice["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing ID"))?;
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("REFUSED: {reason} The text is in the mail of monitor: {id}\n")
    );
    assert!(!machine.mailbox(INBOX).try_exists()?, "{output:?}");
    Ok(())
}

#[test]
fn invalid_program_calls_save_no_mail() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    fs::create_dir(machine.state())?;
    fs::write(machine.state().join("settings-notice"), "notice")?;
    let before = machine.snapshot()?;
    let send = || machine.send("reader", "report");
    for name in [
        "",
        "/",
        "..",
        "two words",
        "tool.tar.gz",
        ".tool.py-wrapped",
        "user",
        "/tools/User.sh",
        "/tools/CARGO-COURIER.exe",
        "a,b",
        &"a".repeat(49),
        "cargo-courier",
    ] {
        let output = send().args(["--program", name]).output()?;
        refused(&output);
        assert_eq!(machine.snapshot()?, before, "{name}");
    }
    let path_bytes = OsStr::from_bytes(b"private-dir/secret-file\xff.py");
    let inline = OsStr::from_bytes(b"--program=private-dir/secret-file\xff.py");
    for output in [
        send()
            .args(["--program", "private-dir/secret-file!.py"])
            .output()?,
        send()
            .arg("--program=private-dir/secret-file!.py")
            .output()?,
        send().arg("--program").arg(path_bytes).output()?,
        send().arg(inline).output()?,
        machine
            .command(&["send", "--to", "--program=private-dir/secret-file.py"])
            .output()?,
        machine.command(&["status"]).arg(inline).output()?,
        send().arg("--program").output()?,
        send()
            .args(["--program", "one", "--program", "two"])
            .output()?,
    ] {
        refused(&output);
        for bytes in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(bytes);
            for part in ["private-dir", "secret-file", ".py"] {
                assert!(!text.contains(part), "{output:?}");
            }
        }
        assert_eq!(machine.snapshot()?, before);
    }
    let output = send()
        .env("CODEX_THREAD_ID", "bad id")
        .arg("--program=one")
        .output()?;
    refused(&output);
    check_invalid_starter(&machine, &output)?;
    for name in ["check_1", &"a".repeat(48)] {
        saved(&send().args(["--program", name]).output()?)?;
    }
    Ok(())
}

#[test]
fn urgent_copies_count_by_program_across_conversations() -> io::Result<()> {
    let machine = Machine::new(&[("window_seconds=1800", "window_seconds=86400")])?;
    let urgent = || {
        let mut command = machine.send("reader", "report");
        command.arg("--urgent");
        command
    };
    saved(&urgent().arg("--program=bin/One.sh").output()?)?;
    saved(
        &urgent()
            .arg("--program=tools/one.py")
            .env_remove("CODEX_THREAD_ID")
            .output()?,
    )?;
    saved(&urgent().arg("--program=two").output()?)?;
    saved(&urgent().arg("--program=two").output()?)?;
    saved(&urgent().output()?)?;
    saved(&urgent().output()?)?;
    let standalone = |name: &str| {
        urgent()
            .args(["--program", name])
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .output()
    };
    saved(&standalone("three")?)?;
    let before = machine.snapshot()?;
    let held = standalone("one")?;
    assert_eq!(held.status.code(), Some(3), "{held:?}");
    assert!(held.stdout.starts_with(b"HELD:"), "{held:?}");
    assert_eq!(machine.snapshot()?, before);
    Ok(())
}
