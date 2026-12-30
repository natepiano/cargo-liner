//! Only a new delivery from a program clears the runtime mark.

#[path = "support/machine.rs"]
mod machine;

use std::fs;
use std::io;

use machine::Machine;

#[test]
fn only_a_saved_program_message_clears_the_phone_mark() -> io::Result<()> {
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
    assert_eq!(fs::read(&mark)?, b"pending");
    let saved = program("reader", "two")?;
    assert!(saved.stdout.starts_with(b"SAVED: "), "{saved:?}");
    assert_eq!(fs::metadata(mark)?.len(), 0);
    Ok(())
}
