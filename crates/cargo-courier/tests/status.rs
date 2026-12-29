//! Inspect a delivery without changing the store.

mod support;

use std::fs;
use std::io;

use support::entries;
use support::machine::INBOX;
use support::machine::Machine;
use support::saved;

#[test]
fn status_reports_each_delivery_state_without_writing() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let check = |id: &str, code, expected: &str| -> io::Result<String> {
        let before = machine.snapshot()?;
        let output = machine.command(&["status", id]).output()?;
        assert_eq!(machine.snapshot()?, before);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let line = String::from_utf8_lossy(&output.stdout);
        assert_eq!(line.lines().count(), 1, "{output:?}");
        assert!(line.starts_with(expected), "{output:?}");
        Ok(line.trim_end().to_owned())
    };
    let unknown = uuid::Uuid::now_v7().to_string();
    let missing = format!("UNKNOWN: {unknown}");
    assert_eq!(check(&unknown, 2, &missing)?, missing);
    for malformed in ["invalid", "01900000-0000-7000-0000-000000000001"] {
        check(malformed, 2, "REFUSED: ")?;
    }

    let send = machine.send("reader", "first").arg("--urgent").output()?;
    let id = saved(&send)?;
    let line = String::from_utf8_lossy(&send.stdout);
    let (_, due) = line
        .trim_end()
        .strip_suffix(", not live")
        .and_then(|saved_line| saved_line.split_once(", due "))
        .ok_or_else(|| io::Error::other("missing due time"))?;
    let waits = format!("WAITS: {id}, due {due}");
    assert_eq!(check(&id, 0, &waits)?, waits);
    let mailbox = machine.mailbox(INBOX);
    let broken = saved(
        &machine
            .command(&["send", "--to", "reader", "--urgent"])
            .stdin(support::body_pipe(b"second")?)
            .output()?,
    )?;
    let path = entries(&mailbox.join("new"))?
        .into_iter()
        .find(|path| path.to_string_lossy().ends_with(&broken))
        .ok_or_else(|| io::Error::other("missing file"))?;
    fs::write(path, b"{")?;
    check(&broken, 0, &format!("WAITS: {broken}, due "))?;
    let read = machine.command(&["read"]).output()?;
    assert!(read.status.success(), "{read:?}");
    let dates = entries(&mailbox.join("read"))?;
    assert_eq!(dates.len(), 1);
    let date = dates[0]
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("missing date"))?;
    let archived = format!("READ: {id}, {date}");
    assert_eq!(check(&id, 0, &archived)?, archived);
    let damaged = check(&broken, 2, &format!("UNKNOWN: {broken}"))?;
    assert!(damaged.contains("damaged"), "{damaged}");
    Ok(())
}
