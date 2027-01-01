//! Read due mail and keep each file in the archive.

mod support;

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

#[cfg(target_os = "linux")]
use jiff::Timestamp;
#[cfg(target_os = "linux")]
use jiff::tz::TimeZone;
use serde_json::Value;
use serde_json::json;
use support::entries;
use support::machine::INBOX;
use support::machine::Machine;
use support::machine::SENDER;
use support::saved;

fn deliver(machine: &Machine, body: &str, due: u64) -> io::Result<PathBuf> {
    let id = saved(
        &machine
            .command(&["send", "--to", "reader"])
            .stdin(support::body_pipe(body.as_bytes())?)
            .output()?,
    )?;
    let folder = machine.mailbox(INBOX).join("new");
    let suffix = format!("-routine-{id}");
    let path = entries(&folder)?
        .into_iter()
        .find(|path| path.to_string_lossy().ends_with(&suffix))
        .ok_or_else(|| io::Error::other(id))?;
    let target = folder.join(format!("{due}{suffix}"));
    fs::rename(path, &target)?;
    Ok(target)
}

fn read_batch(machine: &Machine, expected: &[&Path], damaged: &[&Path]) -> io::Result<Output> {
    let archive = machine.mailbox(INBOX).join("read");
    let mut originals = Vec::new();
    for &path in expected {
        originals.push((path, fs::read(path)?));
    }
    let today = || {
        jiff::Timestamp::now()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date()
            .to_string()
    };
    let before = today();
    let output = machine.command(&["read"]).output()?;
    let after = today();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    if expected.is_empty() {
        assert_eq!(text, "No due mail.\n");
    } else {
        let introduction = "Mail from other agents of your user:\n\n";
        assert!(text.starts_with(introduction), "{text}");
        assert_eq!(text.matches(introduction).count(), 1);
    }
    let ids: Vec<_> = text
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("Delivery ID: "))
        .collect();
    assert_eq!(ids.len(), expected.len(), "{text}");
    for ((_, bytes), id) in originals.iter().zip(ids) {
        let mail: serde_json::Value = serde_json::from_slice(bytes)?;
        assert_eq!(mail["id"], id);
        assert!(
            text.contains(
                mail["body"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing body"))?
            ),
            "{text}"
        );
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(errors.lines().count(), damaged.len(), "{errors}");
    for path in damaged {
        assert!(errors.contains(&path.display().to_string()), "{errors}");
    }
    for (path, bytes) in originals {
        assert!(!path.try_exists()?);
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("missing name"))?;
        let saved = fs::read(archive.join(&before).join(name))
            .or_else(|_| fs::read(archive.join(&after).join(name)))?;
        assert_eq!(saved, bytes);
    }
    Ok(output)
}

#[test]
fn the_group_limit_excludes_the_introduction() -> io::Result<()> {
    let machine = Machine::new(&[
        ("body_bytes=4096", "body_bytes=128"),
        ("batch.bytes=32768", "batch.bytes=512"),
    ])?;
    // The group fits in 512 bytes only without the introduction.
    let first = deliver(&machine, &"first".repeat(7), 1)?;
    let second = deliver(&machine, &"second".repeat(7), 2)?;
    // The final newline does not count.
    let output = read_batch(&machine, &[&first, &second], &[])?;
    assert!(output.stdout.len() - 1 > 512, "{output:?}");
    Ok(())
}

#[test]
fn quiet_time_leaves_routine_mail_in_new() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let folder = machine.mailbox(INBOX);
    let routine = deliver(&machine, "routine", 1)?;
    fs::write(folder.join("quiet-until"), u64::MAX.to_string())?;
    saved(
        &machine
            .command(&["send", "--to", "reader", "--urgent", "--text", "urgent"])
            .output()?,
    )?;
    let new = folder.join("new");
    let urgent = entries(&new)?
        .into_iter()
        .find(|path| path != &routine)
        .ok_or_else(|| io::Error::other("missing urgent message"))?;
    read_batch(&machine, &[&urgent], &[])?;
    read_batch(&machine, &[], &[])?;
    assert_eq!(entries(&new)?, [routine]);
    Ok(())
}

fn urgent_file(machine: &Machine) -> io::Result<PathBuf> {
    let id = saved(
        &machine
            .send("reader", "urgent")
            .arg("--during-pause")
            .output()?,
    )?;
    let suffix = format!("-urgent-{id}");
    entries(&machine.mailbox(INBOX).join("new"))?
        .into_iter()
        .find(|path| path.to_string_lossy().ends_with(&suffix))
        .ok_or_else(|| io::Error::other("missing urgent mail"))
}

#[test]
fn a_paused_reader_keeps_routine_mail_and_reads_only_announcements() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let path = machine.0.path().join("staff.json");
    let staff = fs::read(&path)?;
    let mut paused: Value = serde_json::from_slice(&staff)?;
    paused["rows"][1]["paused"] = json!({});
    fs::write(&path, paused.to_string())?;
    let read = || -> io::Result<String> {
        let output = machine.command(&["read"]).output()?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stderr, [] as [u8; 0]);
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    assert_eq!(read()?, "No due mail.\n");
    fs::write(&path, &staff)?;
    let routine = deliver(&machine, "earlier mail", 1)?;
    let original = fs::read(&routine)?;
    fs::write(&path, paused.to_string())?;
    assert_eq!(
        read()?,
        "No due mail.\n1 message waits for the end of the pause.\n"
    );
    assert_eq!(fs::read(&routine)?, original);

    let future = deliver(&machine, "later mail", u64::MAX)?;
    let later = fs::read(&future)?;
    let urgent = urgent_file(&machine)?;
    let bytes = fs::read(&urgent)?;
    let (_, suffix) = urgent
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split_once('-'))
        .ok_or_else(|| io::Error::other("missing due time"))?;
    let delayed = urgent.with_file_name(format!("{}-{suffix}", u64::MAX));
    fs::rename(&urgent, &delayed)?;
    let id = saved(
        &machine
            .send("reader", "announcement")
            .arg("--during-pause")
            .output()?,
    )?;
    let text = read()?;
    assert!(text.contains("announcement"), "{text}");
    assert_eq!(text.matches("Delivery ID:").count(), 1);
    assert!(
        text.ends_with(&format!(
            "Delivery ID: {id}\n2 messages wait for the end of the pause.\n"
        )),
        "{text}"
    );
    assert_eq!(fs::read(&routine)?, original);
    assert_eq!(fs::read(&future)?, later);
    assert_eq!(fs::read(delayed)?, bytes);

    fs::write(path, staff)?;
    let output = read_batch(&machine, &[&routine], &[])?;
    assert!(!String::from_utf8_lossy(&output.stdout).contains("end of the pause"));
    assert_eq!(fs::read(future)?, later);
    Ok(())
}

#[test]
fn read_orders_due_mail_by_time_then_id_and_leaves_future_mail() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let last = deliver(&machine, "last", 1_000_000_000_002)?;
    let future = deliver(&machine, "future", 9_000_000_000_000)?;
    let mut first = [
        deliver(&machine, "alpha", 1_000_000_000_001)?,
        deliver(&machine, "beta", 1_000_000_000_001)?,
    ];
    first.sort_unstable();
    read_batch(&machine, &[&first[0], &first[1], &last], &[])?;
    assert_eq!(entries(&machine.mailbox(INBOX).join("new"))?, [future]);
    Ok(())
}

#[test]
fn read_stops_at_each_batch_limit() -> io::Result<()> {
    for (limit, value) in [
        ("batch.messages=8", "batch.messages=1"),
        ("batch.bytes=32768", "batch.bytes=16"),
    ] {
        let machine = Machine::new(&[(limit, value), ("body_bytes=4096", "body_bytes=16")])?;
        let first = deliver(&machine, "first message", 1_000_000_000_001)?;
        let second = deliver(&machine, "second message", 1_000_000_000_002)?;
        read_batch(&machine, &[&first], &[])?;
        assert_eq!(
            entries(&machine.mailbox(INBOX).join("new"))?,
            std::slice::from_ref(&second)
        );
        read_batch(&machine, &[&second], &[])?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn block_archive(folder: &Path, file: &Path) -> io::Result<()> {
    let today = Timestamp::now().to_zoned(TimeZone::UTC).date();
    let name = file
        .file_name()
        .ok_or_else(|| io::Error::other("missing name"))?;
    // Cover a read that crosses midnight.
    for date in [today, today.tomorrow().map_err(io::Error::other)?] {
        fs::create_dir_all(folder.join("read").join(date.to_string()).join(name))?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn check_urgent_conflict(machine: &Machine, routine: &Path) -> io::Result<()> {
    let folder = machine.mailbox(INBOX);
    let urgent = urgent_file(machine)?;
    block_archive(&folder, &urgent)?;
    let signaled = folder.join("signaled");
    let name = |file: &Path| {
        file.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| io::Error::other("missing name"))
    };
    let expected = format!("{} twice\n", name(&urgent)?);
    fs::write(&signaled, format!("{}\n{expected}", name(routine)?))?;
    let read = || -> io::Result<()> {
        let output = machine.command(&["read"]).output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(!output.stderr.is_empty(), "{output:?}");
        assert!(urgent.try_exists()? && routine.try_exists()?);
        assert_eq!(fs::read_to_string(&signaled)?, expected);
        Ok(())
    };
    read()?;
    let first = signaled.metadata()?.ino();
    read()?;
    assert_eq!(signaled.metadata()?.ino(), first);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn read_resets_signals_for_held_mail_or_a_partial_batch() -> io::Result<()> {
    enum Case {
        ArchiveConflict,
        Partial,
        Future,
        PausedRoutine,
        PausedUrgent,
        PausedConflict,
    }
    for case in [
        Case::ArchiveConflict,
        Case::Partial,
        Case::Future,
        Case::PausedRoutine,
        Case::PausedUrgent,
        Case::PausedConflict,
    ] {
        let machine = Machine::new(&[("batch.messages=8", "batch.messages=1")])?;
        let folder = machine.mailbox(INBOX);
        let first = deliver(&machine, "first", 1)?;
        if matches!(case, Case::PausedUrgent) {
            saved(&machine.send("reader", "urgent").arg("--urgent").output()?)?;
        } else if !matches!(case, Case::PausedConflict) {
            let due = if matches!(case, Case::Future) {
                u64::MAX
            } else {
                2
            };
            deliver(&machine, "routine", due)?;
        }
        if matches!(
            case,
            Case::PausedRoutine | Case::PausedUrgent | Case::PausedConflict
        ) {
            let staff = machine.0.path().join("staff.json");
            let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&staff)?)?;
            record["rows"][1]["paused"] = serde_json::json!({});
            fs::write(staff, record.to_string())?;
        }
        if matches!(case, Case::PausedConflict) {
            check_urgent_conflict(&machine, &first)?;
            continue;
        }
        let signaled = folder.join("signaled");
        let quiet = folder.join("quiet-until");
        if matches!(case, Case::PausedRoutine | Case::PausedUrgent) {
            let name = first
                .file_name()
                .ok_or_else(|| io::Error::other("missing name"))?;
            fs::write(&signaled, format!("{} twice\n", name.to_string_lossy()))?;
        } else {
            fs::write(&signaled, "old\n")?;
        }
        fs::write(&quiet, "1")?;
        let original = signaled.metadata()?.ino();
        let deadline = quiet.metadata()?.ino();
        if matches!(case, Case::ArchiveConflict) {
            block_archive(&folder, &first)?;
            let output = machine.command(&["read"]).output()?;
            assert!(output.status.success(), "{output:?}");
            assert!(!output.stderr.is_empty(), "{output:?}");
            assert!(first.try_exists()?);
        } else if matches!(case, Case::PausedRoutine | Case::PausedUrgent) {
            let output = machine.command(&["read"]).output()?;
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8_lossy(&output.stdout);
            assert_eq!(text.contains("urgent"), matches!(case, Case::PausedUrgent));
            assert!(first.try_exists()?);
        } else {
            read_batch(&machine, &[&first], &[])?;
        }
        if matches!(
            case,
            Case::Partial | Case::PausedRoutine | Case::PausedUrgent
        ) {
            assert_ne!(signaled.metadata()?.ino(), original);
            assert_eq!(fs::read_to_string(signaled)?, "");
        } else {
            assert_eq!(signaled.metadata()?.ino(), original);
            assert_eq!(fs::read_to_string(signaled)?, "old\n");
        }
        assert_eq!(quiet.metadata()?.ino(), deadline);
        assert_eq!(fs::read_to_string(quiet)?, "1");
    }
    Ok(())
}

#[test]
fn read_moves_damage_and_retries_unreadable_mail_without_using_a_batch_place() -> io::Result<()> {
    enum Damage {
        Contents(&'static [u8]),
        WrongRecipient,
        Oversized,
        Unreadable,
    }
    for damage in [
        Damage::Contents(b"{"),
        Damage::Contents(b""),
        Damage::WrongRecipient,
        Damage::Oversized,
        Damage::Unreadable,
    ] {
        let unreadable = matches!(damage, Damage::Unreadable);
        let machine = Machine::new(&[("batch.messages=8", "batch.messages=1")])?;
        if unreadable && machine.0.path().metadata()?.uid() == 0 {
            continue;
        }
        let bad = deliver(&machine, "broken", 1_000_000_000_001)?;
        let good = deliver(&machine, "intact", 1_000_000_000_002)?;
        match damage {
            Damage::Contents(bytes) => fs::write(&bad, bytes)?,
            Damage::WrongRecipient => {
                let mut mail: serde_json::Value = serde_json::from_slice(&fs::read(&bad)?)?;
                mail["recipient"] = serde_json::json!("s00000000001");
                fs::write(&bad, serde_json::to_vec(&mail)?)?;
            },
            Damage::Oversized => fs::File::options()
                .write(true)
                .open(&bad)?
                .set_len(1 << 30)?,
            Damage::Unreadable => {
                let original = fs::read(&bad)?;
                fs::set_permissions(&bad, fs::Permissions::from_mode(0o000))?;
                for batch in [&[good.as_path()][..], &[]] {
                    read_batch(&machine, batch, &[&bad])?;
                    assert_eq!(
                        entries(&machine.mailbox(INBOX).join("new"))?,
                        std::slice::from_ref(&bad)
                    );
                    assert_eq!(bad.metadata()?.mode() & 0o777, 0);
                }
                fs::set_permissions(&bad, fs::Permissions::from_mode(0o600))?;
                assert_eq!(fs::read(&bad)?, original);
                continue;
            },
        }
        let original = bad.metadata()?;
        let folder = machine.mailbox(INBOX).join("damaged");
        let target = folder.join(
            bad.file_name()
                .ok_or_else(|| io::Error::other("missing name"))?,
        );
        let output = read_batch(&machine, &[&good], &[&target])?;
        let errors = String::from_utf8_lossy(&output.stderr);
        if matches!(damage, Damage::Oversized) {
            assert!(errors.contains("exceeds"), "{errors}");
        }
        assert_eq!(
            entries(&machine.mailbox(INBOX).join("new"))?,
            [] as [std::path::PathBuf; 0]
        );
        assert_eq!(target.metadata()?.ino(), original.ino());
        assert_eq!(target.metadata()?.len(), original.len());
        if let Damage::Contents(bytes) = damage {
            assert_eq!(fs::read(&target)?, bytes);
        }
        read_batch(&machine, &[], &[])?;
    }
    Ok(())
}

#[test]
fn read_leaves_mail_in_place_on_identity_or_staff_errors() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    for name in ["reader", "writer"] {
        saved(&machine.send(name, "draft").arg("--urgent").output()?)?;
    }
    let mut pending = Vec::new();
    for id in [INBOX, "s00000000001"] {
        let folder = machine.mailbox(id).join("new");
        let files = entries(&folder)?;
        assert_eq!(files.len(), 1);
        pending.push((folder, fs::read(&files[0])?, files));
    }
    let before = machine.snapshot()?;
    for thread in [SENDER, "00000000-0000-4000-8000-000000000099"] {
        let output = machine
            .command(&["read"])
            .env("CODEX_THREAD_ID", thread)
            .output()?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(machine.snapshot()?, before);
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.starts_with("REFUSED: "), "{error}");
        if thread == SENDER {
            for name in ["reader", "writer"] {
                assert!(error.contains(name), "{error}");
            }
        }
        for (folder, bytes, files) in &pending {
            assert_eq!(&entries(folder)?, files);
            assert_eq!(&fs::read(&files[0])?, bytes);
        }
    }
    let staff = machine.0.path().join("staff.json");
    fs::rename(&staff, machine.0.path().join("unavailable"))?;
    fs::create_dir(staff)?;
    let output = machine.command(&["read"]).output()?;
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("staff.json"));
    for (folder, bytes, files) in pending {
        assert_eq!(entries(&folder)?, files);
        assert_eq!(fs::read(&files[0])?, bytes);
    }
    Ok(())
}
