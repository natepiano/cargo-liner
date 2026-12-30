//! Notices for a full mailbox.

mod support;

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;

use support::entries;
use support::machine::INBOX;
use support::machine::Machine;
use support::saved;

const DUTY: &str = "s00000000005";

#[test]
fn a_full_mailbox_reports_once_until_the_next_store() -> io::Result<()> {
    for (name, recipient) in [("reader", INBOX), ("monitor", DUTY)] {
        let machine = Machine::new(&[("urgent_messages=8", "urgent_messages=1")])?;
        let send = |body: &str| machine.send(name, body).arg("--urgent").output();
        saved(&send("first")?)?;
        let mark = machine.mailbox(recipient).join("full-notice-urgent");
        assert!(!mark.try_exists()?);
        let before = machine.snapshot()?;
        let refused = |body: &str| -> io::Result<()> {
            let output = send(body)?;
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert!(output.stdout.starts_with(b"REFUSED: "), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            Ok(())
        };
        refused("second")?;
        if recipient == DUTY {
            assert_eq!(machine.snapshot()?, before);
            continue;
        }
        let notices = entries(&machine.mailbox(DUTY).join("new"))?;
        assert_eq!(notices.len(), 1);
        let notice: serde_json::Value = serde_json::from_slice(&fs::read(&notices[0])?)?;
        assert_eq!(notice["priority"], "urgent");
        assert_eq!(notice["recipient"], DUTY);
        let body = notice["body"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing body"))?;
        for detail in [name, "urgent", "1"] {
            assert!(body.contains(detail), "{body}");
        }
        assert!(mark.metadata()?.len() > 0);
        let original = fs::File::open(&mark)?;
        let full = machine.snapshot()?;
        refused("third")?;
        assert_eq!(machine.snapshot()?, full);
        let read = machine.command(&["read"]).output()?;
        assert!(read.status.success(), "{read:?}");
        assert!(mark.metadata()?.len() > 0);
        saved(
            &machine
                .command(&["send", "--to", name, "--urgent"])
                .stdin(support::body_pipe(b"next")?)
                .output()?,
        )?;
        assert_eq!(mark.metadata()?.len(), 0);
        assert_eq!(mark.metadata()?.ino(), original.metadata()?.ino());
    }
    Ok(())
}

#[test]
fn a_full_mailbox_notice_names_the_program() -> io::Result<()> {
    let machine = Machine::new(&[("routine_messages=16", "routine_messages=1")])?;
    saved(&machine.send("reader", "first").output()?)?;
    let output = machine
        .send("reader", "next")
        .arg("--program=tools/Previous.sh")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .output()?;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let notices = entries(&machine.mailbox(DUTY).join("new"))?;
    assert_eq!(notices.len(), 1);
    let notice: serde_json::Value = serde_json::from_slice(&fs::read(&notices[0])?)?;
    assert_eq!(
        notice["from"]["name"],
        "cargo-courier, started by previous-program for reader"
    );
    assert_eq!(notice["from"]["identity"]["kind"], "unavailable");
    Ok(())
}
