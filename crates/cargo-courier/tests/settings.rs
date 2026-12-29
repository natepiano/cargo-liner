//! Both commands stop on a settings fault. One urgent notice records the fault.

mod support;
use std::fs;
use std::io;
use std::path::PathBuf;

use support::entries;
use support::machine::INBOX;
use support::machine::Machine;
use support::saved;

const DUTY: &str = "s00000000005";
const FALLBACK: &str = "s00000000006";

fn fault(
    machine: &Machine,
    mut command: std::process::Command,
    file: &str,
    key: &str,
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
    assert!(
        error.contains(file) && error.replace(file, "").contains(key),
        "{output:?}"
    );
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
        ("send.conf", "courier.batch.bytes", "32768", "4095"),
        ("user_zone.conf", "zone", "UTC", "Invalid/Zone"),
        ("machines.conf", "remote.hosts", "elsewhere.invalid", ""),
    ] {
        let line = format!("{key}={value}\n");
        for replacement in [String::new(), format!("{key}={invalid}\n")] {
            let machine = Machine::new(&[(&line, &replacement)])?;
            for command in [machine.send("reader", "draft"), machine.command(&["read"])] {
                fault(&machine, command, file, key)?;
            }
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
        "zone",
    )?;
    assert!(fs::metadata(&mark)?.len() > 0);
    let first = notices(&machine, DUTY, 1)?;
    fault(
        &machine,
        machine.command(&["read"]),
        "user_zone.conf",
        "zone",
    )?;
    assert_eq!(notices(&machine, DUTY, 1)?, first);

    fs::write(&zone, "zone=UTC\n")?;
    saved(
        &machine
            .command(&["send", "--to", "writer"])
            .stdin(support::body_pipe(b"draft")?)
            .output()?,
    )?;
    assert!(!mark.try_exists()?);
    fs::write(zone, "zone=Invalid/Zone\n")?;
    fault(
        &machine,
        machine.send("reader", "draft"),
        "user_zone.conf",
        "zone",
    )?;
    assert!(notices(&machine, DUTY, 2)?.contains(&first[0]));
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
        "courier.message.body_bytes",
    )?;
    notices(&machine, FALLBACK, 1)?;
    assert!(!machine.mailbox(DUTY).try_exists()?);
    Ok(())
}
