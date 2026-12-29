//! The index file that `staff-index build` writes and `staff-index lookup` reads.

#[path = "support/short_folder.rs"]
mod short_folder;
mod support;

use std::fs;
use std::io;
use std::os::unix::fs as unix_fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use serde_json::Value;
use serde_json::json;
use support::courier;
use support::courier_with;
use tempfile::TempDir;

const HEADER_BYTES: usize = 4_096;
const INDEX: &str = "staff.index.json";
const MACHINES: &str = "machines.conf";
/// The conversation, the ID and the mailbox of one member of `Staff`.
const MEMBER_CONVERSATION: &str = "session:00000000-0000-4000-8000-000000001995";
const MEMBER_ID: &str = "s00000001995";
const MEMBER_MAILBOX: &str = "staff-s00000001995";
/// The content of an index that no build wrote.
const OLD: &str = "old";
/// The largest value of `courier.attempt.read_bytes`.
const READ_LIMIT: usize = 2_097_152;
const RECORD: &str = r#"{ "schema": 2, "rows": [
    { "id": "s00000000001", "kind": "unit", "name": "builder", "current_session": "c-1" }
] }"#;
const STAFF: &str = "staff.json";

fn build(options: &[&Path]) -> io::Result<Output> {
    let mut words = vec!["staff-index", "build"];
    for (name, path) in ["--staff", "--out"].into_iter().zip(options) {
        words.extend([name, path.to_str().unwrap_or_default()]);
    }
    courier(&words, b"")
}

/// Writes `bytes` in place of the file `path`. A second write to one file can wait for the disk.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::remove_file(path)?;
    fs::write(path, bytes)
}

#[test]
fn a_build_writes_the_index_beside_the_record() -> io::Result<()> {
    let folder = TempDir::new()?;
    let staff = folder.path().join(STAFF);
    let index = folder.path().join(INDEX);
    let other = folder.path().join("other");
    fs::write(&staff, RECORD)?;
    fs::write(&index, OLD)?;

    for output in [build(&[&staff])?, build(&[&staff, &other])?] {
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
    }

    let text = fs::read_to_string(&index)?;
    let (header, blocks) = text.split_at(HEADER_BYTES);
    let bytes = RECORD.len();
    assert!(header.contains(&format!(r#""layout":1,"source":{{"bytes":{bytes},"#)));
    assert_eq!(blocks.lines().count(), 3, "{blocks}");
    assert_eq!(fs::read_to_string(&other)?, text);
    assert_eq!(index.metadata()?.permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::read_dir(folder.path())?.count(), 3);
    Ok(())
}

#[test]
fn a_build_accepts_a_record_above_the_read_limit_of_an_attempt() -> io::Result<()> {
    let folder = TempDir::new()?;
    let staff = folder.path().join(STAFF);
    fs::write(&staff, format!("{RECORD}{}", " ".repeat(READ_LIMIT)))?;
    let output = build(&[&staff])?;
    assert!(output.status.success(), "{output:?}");
    assert!(folder.path().join(INDEX).exists());
    Ok(())
}

#[test]
fn a_failed_build_keeps_the_old_index() -> io::Result<()> {
    let folder = TempDir::new()?;
    let staff = folder.path().join(STAFF);
    let index = folder.path().join(INDEX);
    fs::write(&index, OLD)?;

    let absent = build(&[&staff])?;
    fs::write(&staff, RECORD.replace("s00000000001", "one"))?;
    let bad_row = build(&[&staff])?;
    for (output, message) in [
        (absent, "cargo-courier staff-index build: read `"),
        (
            bad_row,
            "cargo-courier staff-index build: row 1 of the staff record: ",
        ),
    ] {
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let last = stderr.lines().last().unwrap_or_default();
        assert!(last.starts_with(message), "{stderr}");
        assert_eq!(fs::read_to_string(&index)?, OLD);
    }

    write_new(&staff, RECORD.as_bytes())?;
    let blocked = folder.path().join("folder");
    fs::create_dir(&blocked)?;
    let output = build(&[&staff, &blocked])?;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(fs::read_dir(folder.path())?.count(), 3);
    Ok(())
}

#[test]
fn a_build_never_replaces_the_staff_record() -> io::Result<()> {
    let folder = TempDir::new()?;
    let staff = folder.path().join(STAFF);
    let [link, second_name] = ["link", "second"].map(|name| folder.path().join(name));
    fs::write(&staff, RECORD)?;
    unix_fs::symlink(&staff, &link)?;
    fs::hard_link(&staff, &second_name)?;
    fs::create_dir(folder.path().join("inner"))?;
    let spelling = folder.path().join("inner/..").join(STAFF);

    for out in [&staff, &link, &second_name, &spelling] {
        for options in [[&staff, out], [out, &staff]] {
            let output = build(&options.map(PathBuf::as_path))?;
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains(" is the staff record; the index needs another path"),
                "{stderr}"
            );
        }
    }
    assert_eq!(fs::read_to_string(&staff)?, RECORD);
    assert!(link.is_symlink());
    assert_eq!(fs::read_dir(folder.path())?.count(), 4);
    Ok(())
}

/// A staff record of 2,000 members with its index and the settings of one machine.
struct Staff {
    folder: TempDir,
}

impl Staff {
    const MEMBERS: usize = 2_000;

    fn new() -> io::Result<Self> {
        let folder = TempDir::new()?;
        let staff = Self { folder };
        let rows: Vec<_> = (0..Self::MEMBERS).map(Self::row).collect();
        fs::write(
            staff.record(),
            json!({ "schema": 2, "rows": rows }).to_string(),
        )?;
        fs::write(
            staff.folder.path().join(MACHINES),
            "aliases=server\nserver.platform=linux\nserver.hosts=box\n",
        )?;
        let output = build(&[&staff.record()])?;
        assert!(output.status.success(), "{output:?}");
        Ok(staff)
    }

    /// Members 10 and 11 have the same name.
    fn row(number: usize) -> Value {
        json!({
            "id": format!("s{number:011}"),
            "kind": if number.is_multiple_of(5) { "unit" } else { "session" },
            "name": format!("Member-{}", if number == 11 { 10 } else { number }),
            "former_names": [format!("before-{number}")],
            "current_session": format!("00000000-0000-4000-8000-{number:012}"),
            "home": "/home/a/.claude",
            "worktree": { "machine": "server", "path": "/w" },
            "duties": [],
        })
    }

    fn record(&self) -> PathBuf { self.folder.path().join(STAFF) }

    fn index(&self) -> PathBuf { self.folder.path().join(INDEX) }

    fn lookup(&self, address: &str) -> io::Result<Output> {
        courier_with(
            &["staff-index", "lookup", address],
            b"",
            &[
                ("CONF_DIR", self.folder.path()),
                ("STAFF_FILE", &self.record()),
            ],
        )
    }

    fn found(&self, address: &str) -> io::Result<Value> {
        let output = self.lookup(address)?;
        assert!(output.status.success(), "{address}: {output:?}");
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn assert_error(&self, address: &str, status: i32, line: &str) -> io::Result<()> {
        let output = self.lookup(address)?;
        assert_eq!(output.status.code(), Some(status), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{line}\n"),
            "{address}"
        );
        Ok(())
    }
}

#[test]
fn a_lookup_prints_the_recipient_of_each_address_form() -> io::Result<()> {
    let staff = Staff::new()?;
    for (address, mailbox, bound) in [
        (
            "member-1995",
            MEMBER_MAILBOX,
            json!({ "kind": "staff", "staff_id": MEMBER_ID }),
        ),
        (
            "BEFORE-1995",
            MEMBER_MAILBOX,
            json!({ "kind": "staff", "staff_id": MEMBER_ID }),
        ),
        (
            "staff:s00000001995",
            MEMBER_MAILBOX,
            json!({ "kind": "staff", "staff_id": MEMBER_ID }),
        ),
        (
            MEMBER_CONVERSATION,
            "session-00000000-0000-4000-8000-000000001995",
            json!({
                "kind": "conversation",
                "native_id": MEMBER_CONVERSATION,
            }),
        ),
    ] {
        let found = staff.found(address)?;
        assert_eq!(
            found["recipient"],
            json!({
                "mailbox": mailbox,
                "bound": bound,
                "family": "claude",
                "machine": "server",
                "role": "director",
                "hold": "active",
                "quiet_period": { "kind": "minutes", "minutes": 15.0 },
                "current": MEMBER_CONVERSATION,
            }),
            "{address}"
        );
    }
    Ok(())
}

#[test]
fn the_largest_lookup_reads_a_small_part_of_the_record() -> io::Result<()> {
    let staff = Staff::new()?;
    let index = fs::read(staff.index())?;
    let header: Value = serde_json::from_slice(&index[..HEADER_BYTES])?;
    let blocks: Vec<(usize, usize)> = serde_json::from_value(header["blocks"].clone())?;
    let (offset, length) = blocks
        .into_iter()
        .max_by_key(|(_, length)| *length)
        .unwrap_or_default();
    let block = String::from_utf8_lossy(&index[offset..offset + length]).into_owned();
    let entry: Value = block
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|entry| entry["kind"] == "id")
        .unwrap_or_default();
    let address = format!("staff:{}", entry["key"].as_str().unwrap_or_default());

    let read = staff.found(&address)?["bytes_read"]
        .as_u64()
        .unwrap_or_default();
    let settings = staff.folder.path().join(MACHINES).metadata()?.len();
    let row = entry["rows"][0][1].as_u64().unwrap_or_default();
    assert!(row > 0, "{entry}");
    assert_eq!(read, settings + HEADER_BYTES as u64 + length as u64 + row);
    assert!(read <= 65_536, "{read}");
    assert!(read * 4 < staff.record().metadata()?.len(), "{read}");
    Ok(())
}

#[test]
fn an_address_without_one_recipient_is_refused() -> io::Result<()> {
    let staff = Staff::new()?;
    for (address, line) in [
        (
            "member-10",
            "REFUSED: `member-10` is more than one staff member, for example \
             staff:s00000000010 (unit), staff:s00000000011 (session)",
        ),
        (
            "member-11",
            "REFUSED: no staff member has the address `member-11`",
        ),
        (
            "worker:one",
            "REFUSED: cargo-courier does not deliver to `worker:`; use send.py",
        ),
    ] {
        staff.assert_error(address, 2, line)?;
    }
    Ok(())
}

#[test]
fn an_index_that_does_not_fit_the_record_never_means_an_unknown_address() -> io::Result<()> {
    let staff = Staff::new()?;
    let stale = "FAILED: the staff index does not fit the staff record; build it again";
    let index = fs::read(staff.index())?;
    write_new(&staff.index(), &index[..index.len() / 2])?;
    staff.assert_error("staff:s00000001995", 3, stale)?;

    write_new(&staff.index(), &index)?;
    let mut record = fs::read_to_string(staff.record())?;
    record.push('\n');
    write_new(&staff.record(), record.as_bytes())?;
    staff.assert_error("nobody", 3, stale)?;

    fs::remove_file(staff.index())?;
    staff.assert_error(
        "nobody",
        3,
        "FAILED: the staff record has no index; run `cargo-courier staff-index build`",
    )?;
    fs::remove_file(staff.record())?;
    let output = staff.lookup("nobody")?;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(
        output.stdout.starts_with(b"FAILED: the staff record: "),
        "{output:?}"
    );
    Ok(())
}
