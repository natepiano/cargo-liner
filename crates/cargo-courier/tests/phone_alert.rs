//! A new delivery clears the phone mark only when the alert holder has room.

#[path = "support/machine.rs"]
mod machine;

use std::fs;
use std::io;

use machine::Machine;

#[test]
fn saved_program_mail_and_failure_notices_check_the_phone_mark() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let mark = machine.0.path().join("cargo-courier-phone-alert");
    let program = |to: &str, key: &str| {
        machine
            .command(&[
                "send",
                "--program=check",
                "--to",
                to,
                "--text",
                "report",
                "--key",
                key,
            ])
            .output()
    };
    let first = program("reader", "one")?;
    assert!(first.stdout.starts_with(b"SAVED: "), "{first:?}");
    assert!(!mark.try_exists()?);
    fs::write(&mark, "pending")?;
    let agent = machine
        .command(&["send", "--to", "reader", "--text", "report"])
        .output()?;
    assert!(agent.stdout.starts_with(b"SAVED: "), "{agent:?}");
    assert_eq!(fs::read(&mark)?, b"pending");
    let held = program("reader", "one")?;
    assert!(held.stdout.starts_with(b"HELD: "), "{held:?}");
    assert_eq!(fs::read(&mark)?, b"pending");
    let notice = program("missing", "two")?;
    assert_eq!(notice.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&notice.stdout).contains("in the mail of monitor"));
    assert_eq!(fs::metadata(&mark)?.len(), 0);
    fs::write(&mark, "pending")?;
    let repeated = program("missing", "two")?;
    assert_eq!(repeated.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&repeated.stdout).contains("in the mail of monitor"));
    assert_eq!(fs::read(&mark)?, b"pending");
    let saved = program("reader", "two")?;
    assert!(saved.stdout.starts_with(b"SAVED: "), "{saved:?}");
    assert_eq!(fs::metadata(mark)?.len(), 0);
    Ok(())
}

fn save_elsewhere(machine: &Machine) -> io::Result<Vec<u8>> {
    let mark = machine.0.path().join("cargo-courier-phone-alert");
    fs::write(&mark, "pending")?;
    let output = machine
        .command(&[
            "send",
            "--program=other",
            "--to",
            "reader",
            "--text",
            "news",
        ])
        .output()?;
    assert!(output.stdout.starts_with(b"SAVED: "), "{output:?}");
    fs::read(mark)
}

#[test]
fn either_priority_can_keep_the_mark() -> io::Result<()> {
    for (old, new) in [
        ("urgent_messages=8", "urgent_messages=1"),
        ("urgent_bytes=65536", "urgent_bytes=8192"),
        ("urgent_bytes=65536", "urgent_bytes=8000"),
    ] {
        let machine = Machine::new(&[(old, new)])?;
        let fill = machine
            .command(&["send", "--to", "monitor", "--urgent", "--text", "news"])
            .output()?;
        assert!(fill.stdout.starts_with(b"SAVED: "), "{fill:?}");
        assert_eq!(save_elsewhere(&machine)?, b"pending");
        let notice = machine
            .command(&[
                "send",
                "--program=check",
                "--to",
                "missing",
                "--text",
                "news",
            ])
            .output()?;
        assert_eq!(notice.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&notice.stdout).contains("in the mail of monitor"));
        let mark = machine.0.path().join("cargo-courier-phone-alert");
        assert_eq!(fs::read(&mark)?, b"pending");
        let read = machine
            .command(&["read"])
            .env(
                "CLAUDE_CODE_SESSION_ID",
                "00000000-0000-4000-8000-000000000005",
            )
            .output()?;
        assert!(read.status.success(), "{read:?}");
        assert_eq!(save_elsewhere(&machine)?, [] as [u8; 0]);
    }
    Ok(())
}

#[test]
fn a_missing_folder_differs_from_a_missing_holder_or_an_unreadable_mailbox() -> io::Result<()> {
    let machine = Machine::new(&[("duty=mail-alerts", "duty=vacant")])?;
    assert_eq!(save_elsewhere(&machine)?, b"pending");
    let machine = Machine::new(&[])?;
    let holder = machine
        .0
        .path()
        .join("state/cargo-courier/mailboxes/s00000000005");
    assert_eq!(save_elsewhere(&machine)?, [] as [u8; 0]);
    assert!(!holder.try_exists()?);
    fs::create_dir(&holder)?;
    fs::write(holder.join("new"), "blocked")?;
    assert_eq!(save_elsewhere(&machine)?, b"pending");
    Ok(())
}

#[test]
fn a_settings_fault_uses_the_configured_holder_and_fallback_limits() -> io::Result<()> {
    for urgent in [0, 8] {
        let machine = Machine::new(&[("urgent_messages=8", "urgent_messages=16")])?;
        for _ in 0..urgent {
            let fill = machine
                .command(&[
                    "send", "--to", "monitor", "--urgent", "--human", "--text", "news",
                ])
                .output()?;
            assert!(fill.stdout.starts_with(b"SAVED: "), "{fill:?}");
        }
        let root = machine.0.path();
        fs::write(root.join("conf/user_zone.conf"), "zone=Invalid/Zone\n")?;
        let mark = root.join("cargo-courier-phone-alert");
        let pending = [b'x'; 80];
        fs::write(&mark, pending)?;
        let notice = machine
            .command(&[
                "send",
                "--program=check",
                "--to",
                "reader",
                "--text",
                "report",
            ])
            .output()?;
        assert_eq!(notice.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&notice.stdout).contains("in the mail of monitor"));
        if urgent == 0 {
            assert_eq!(fs::metadata(mark)?.len(), 0);
        } else {
            assert_eq!(fs::read(mark)?, pending);
        }
    }
    Ok(())
}
