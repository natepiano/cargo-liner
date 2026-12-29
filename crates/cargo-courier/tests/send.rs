//! Delivery to a staff mailbox.

mod support;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::process::Output;
use std::process::Stdio;
use std::sync::Barrier;
use std::thread;

use serde_json::Value;
use serde_json::json;
use support::entries;
use support::machine::INBOX;
use support::machine::Machine;
use support::machine::READER;
use support::machine::SENDER;
use support::saved;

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
    let mailbox = machine.mailbox(INBOX);
    let files = entries(&mailbox.join("new"))?;
    assert_eq!(files.len(), 1);
    let file = &files[0];
    let mail: Value = serde_json::from_slice(&fs::read(file)?)?;
    let sent = mail["sent_at"]
        .as_str()
        .ok_or("missing time")?
        .parse::<jiff::Timestamp>()?
        .as_millisecond();
    assert!((before..=after).contains(&sent));
    assert_eq!(file, &mailbox.join(format!("new/{sent}-routine-{id}")));
    let (millis, _) = file
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split_once('-'))
        .ok_or("missing due time")?;
    let due = jiff::Timestamp::from_millisecond(millis.parse()?)?.to_zoned(jiff::tz::TimeZone::UTC);
    let time = due.strftime("%Y-%m-%d %H:%M");
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("SAVED: {id} for reader, due {time} UTC\n")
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
    assert!(!tree.try_exists()?);
    let worker = &["is a worker", "send.py"][..];
    for (address, details) in [
        ("unknown", &[][..]),
        ("shared", &["writer", "reader"]),
        ("helper", worker),
        ("staff:s00000000003", worker),
        ("session:00000000-0000-4000-8000-000000000003", worker),
        ("assistant", worker),
        ("staff:s00000000008", worker),
        ("session:00000000-0000-4000-8000-000000000008", worker),
        ("away", &["remote", "not on this machine", "send.py"]),
    ] {
        let output = machine.send(address, "draft").output()?;
        refused(&output);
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
        assert_eq!(entries(&folder)?, first);
        let other = saved(&send(!urgent)?)?;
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

#[test]
fn conversation_and_staff_addresses_use_the_staff_mailbox() -> io::Result<()> {
    for (address, body) in [
        (format!("session:{READER}"), "from the pipe"),
        (format!("staff:{INBOX}"), "from the pipe\n"),
    ] {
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
        refused(&send("éabc")?);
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
    let mut conflict = machine.send("reader", "first body");
    conflict.stdin(support::body_pipe(b"second body")?);
    refused(&conflict.output()?);
    assert!(!tree.try_exists()?);

    for (option, value) in [("--file", "-"), ("--from", "alias")] {
        let output = machine
            .command(&["send", "--to", "reader", option, value])
            .stdin(support::body_pipe(b"valid body")?)
            .output()?;
        refused(&output);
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
    let error = String::from_utf8_lossy(&output.stdout);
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
