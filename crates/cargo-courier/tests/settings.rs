//! Both commands stop on a settings fault. One urgent notice records the fault.

mod support;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use support::entries;
use support::machine::INBOX;
use support::machine::Machine;
use support::machine::SENDER;
use support::saved;

const DUTY: &str = "s00000000005";
const FALLBACK: &str = "s00000000006";

#[derive(Clone, Copy)]
enum ExpectedFault {
    MissingFile,
    Key(&'static str),
}

fn fault(
    machine: &Machine,
    mut command: std::process::Command,
    file: &str,
    expected: ExpectedFault,
) -> io::Result<()> {
    let output = command.output()?;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = if command.get_args().next().is_some_and(|word| word == "send") {
        assert!(output.stderr.is_empty(), "{output:?}");
        String::from_utf8_lossy(&output.stdout)
    } else {
        assert!(output.stdout.is_empty(), "{output:?}");
        String::from_utf8_lossy(&output.stderr)
    };
    assert_eq!(error.lines().count(), 1, "{output:?}");
    assert!(error.starts_with("REFUSED: "), "{output:?}");
    assert!(error.contains(file), "{output:?}");
    if let ExpectedFault::Key(key) = expected {
        assert!(error.replace(file, "").contains(key), "{output:?}");
    }
    assert!(!machine.mailbox(INBOX).try_exists()?);
    Ok(())
}

fn notices(machine: &Machine, recipient: &str, count: usize) -> io::Result<Vec<PathBuf>> {
    assert!(!machine.mailbox("s00000000007").try_exists()?);
    let paths = entries(&machine.mailbox(recipient).join("new"))?;
    assert_eq!(paths.len(), count);
    for path in &paths {
        let mail: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(mail["recipient"], recipient);
        assert_eq!(mail["priority"], "urgent");
        assert!(path.to_string_lossy().contains("-urgent-"));
    }
    Ok(paths)
}

#[test]
fn both_commands_name_each_missing_or_invalid_setting() -> io::Result<()> {
    for (file, key, value, invalid) in [
        ("send.conf", "courier.batch.messages", "8", "zero"),
        (
            "send.conf",
            "courier.alert.phone_command",
            "~/alert --channel mail",
            "",
        ),
        ("send.conf", "producer_batch_minutes", "15", "0.0009"),
        ("send.conf", "session_batch_minutes", "15", "0"),
        ("send.conf", "session_batch_minutes", "15", "5000000000"),
        ("send_repeat_guard.conf", "window_seconds", "1800", "0"),
        ("send_repeat_guard.conf", "repeat_count", "3", "2"),
        ("send.conf", "courier.batch.bytes", "32768", "4095"),
        ("waits.conf", "size.short.seconds", "3600", "0"),
        ("waits.conf", "stall_alert.minutes", "5", "0"),
        ("user_zone.conf", "zone", "UTC", "Invalid/Zone"),
        ("machines.conf", "remote.hosts", "elsewhere.invalid", ""),
    ] {
        let line = format!("{key}={value}\n");
        for replacement in [String::new(), format!("{key}={invalid}\n")] {
            let machine = Machine::new(&[(&line, &replacement)])?;
            let expected = if key == "size.short.seconds" && replacement.is_empty() {
                fs::remove_file(machine.0.path().join("conf").join(file))?;
                ExpectedFault::MissingFile
            } else {
                ExpectedFault::Key(key)
            };
            fault(&machine, machine.send("reader", "draft"), file, expected)?;
            let before = machine.snapshot()?;
            fault(&machine, machine.command(&["read"]), file, expected)?;
            assert_eq!(machine.snapshot()?, before);
        }
    }
    Ok(())
}

#[test]
fn valid_settings_clear_the_mark_and_allow_a_second_notice() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let zone = machine.0.path().join("conf/user_zone.conf");
    let mark = machine.state().join("settings-notice");
    fs::write(&zone, "zone=Invalid/Zone\n")?;
    fault(
        &machine,
        machine.send("reader", "draft"),
        "user_zone.conf",
        ExpectedFault::Key("zone"),
    )?;
    let original = fs::File::open(&mark)?;
    assert!(original.metadata()?.len() > 0);
    let first = notices(&machine, DUTY, 1)?;
    let before = machine.snapshot()?;
    fault(
        &machine,
        machine.command(&["read"]),
        "user_zone.conf",
        ExpectedFault::Key("zone"),
    )?;
    assert_eq!(notices(&machine, DUTY, 1)?, first);
    assert_eq!(machine.snapshot()?, before);

    fs::write(&zone, "zone=UTC\n")?;
    let staff = machine.0.path().join("staff.json");
    let record = fs::read(&staff)?;
    fs::write(&staff, b"invalid")?;
    let refused = machine.send("reader", "draft").output()?;
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert_eq!(original.metadata()?.len(), 0);
    assert_eq!(notices(&machine, DUTY, 1)?, first);
    fs::write(staff, record)?;
    fs::write(&mark, "notice")?;
    saved(
        &machine
            .command(&["send", "--to", "writer"])
            .stdin(support::body_pipe(b"draft")?)
            .output()?,
    )?;
    assert_eq!(fs::metadata(&mark)?.len(), 0);
    assert_eq!(fs::metadata(&mark)?.ino(), original.metadata()?.ino());
    fs::write(zone, "zone=Invalid/Zone\n")?;
    fault(
        &machine,
        machine.send("reader", "draft"),
        "user_zone.conf",
        ExpectedFault::Key("zone"),
    )?;
    assert!(notices(&machine, DUTY, 2)?.contains(&first[0]));
    assert!(original.metadata()?.len() > 0);
    Ok(())
}

#[test]
fn an_unreadable_duty_uses_the_builtin_duty() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let file = machine.0.path().join("conf/send.conf");
    fs::write(file, "courier.message.body_bytes=0\ncourier.alert.duty=\n")?;
    fault(
        &machine,
        machine.send("reader", "draft"),
        "send.conf",
        ExpectedFault::Key("courier.message.body_bytes"),
    )?;
    notices(&machine, FALLBACK, 1)?;
    assert!(!machine.mailbox(DUTY).try_exists()?);
    Ok(())
}

#[test]
fn settings_notice_identifies_the_caller_without_a_reply_address() -> io::Result<()> {
    let unknown = "00000000-0000-4000-8000-000000000099";
    let address = format!("session:{unknown}");
    for (session, caller) in [
        (support::machine::READER, "reader"),
        (unknown, address.as_str()),
        ("", "an unknown caller"),
    ] {
        let machine = Machine::new(&[("zone=UTC", "zone=Invalid/Zone")])?;
        let mut read = machine.command(&["read"]);
        read.env("CLAUDE_CODE_SESSION_ID", session);
        fault(&machine, read, "user_zone.conf", ExpectedFault::Key("zone"))?;
        let paths = notices(&machine, DUTY, 1)?;
        let mail: serde_json::Value = serde_json::from_slice(&fs::read(&paths[0])?)?;
        let native = format!("session:{session}");
        let sender = format!("cargo-courier, started by {caller}");
        assert_eq!(mail["from"]["name"], sender);
        if session.is_empty() {
            assert_eq!(mail["from"]["identity"]["kind"], "unavailable");
            assert_eq!(mail["from"]["identity"]["reason"], "service_notice");
        } else {
            assert_eq!(mail["from"]["identity"]["native_id"], native);
        }
        fs::write(machine.0.path().join("conf/user_zone.conf"), "zone=UTC\n")?;
        let output = machine
            .command(&["read"])
            .env(
                "CLAUDE_CODE_SESSION_ID",
                "00000000-0000-4000-8000-000000000005",
            )
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        let identity = if session.is_empty() {
            "unavailable"
        } else {
            &native
        };
        assert!(
            text.contains(&format!("Sender native id: {identity}")),
            "{text}"
        );
        assert!(text.contains("Reply to: unavailable"), "{text}");
    }
    Ok(())
}

#[test]
fn settings_notices_name_only_valid_programs() -> io::Result<()> {
    let address = format!("night-check, started by codex:{SENDER}");
    for (program, caller, ambiguous) in [
        ("night-check", "night-check, started by writer", false),
        ("night-check", address.as_str(), true),
        ("bin/Helper.py", "helper-program, started by writer", false),
    ] {
        let machine = Machine::new(&[("zone=UTC", "zone=Invalid/Zone")])?;
        if ambiguous {
            let path = machine.0.path().join("staff.json");
            let record = fs::read_to_string(&path)?;
            fs::write(
                path,
                record.replace("00000000-0000-4000-8000-000000000009", SENDER),
            )?;
        }
        let mut command = machine.send("reader", "report");
        command.args(["--program", program, "--urgent"]);
        fault(
            &machine,
            command,
            "user_zone.conf",
            ExpectedFault::Key("zone"),
        )?;
        for path in notices(&machine, DUTY, 2)? {
            let mail: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
            let expected = if mail["body"]
                .as_str()
                .is_some_and(|body| body.starts_with("Not delivered to "))
            {
                caller.replacen(", started by ", " for reader, started by ", 1)
            } else {
                caller.to_owned()
            };
            assert_eq!(
                mail["from"]["name"],
                format!("cargo-courier, started by {expected}")
            );
        }
    }
    Ok(())
}
