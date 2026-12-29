//! The `prompt record` command.

#[path = "support/command_output.rs"]
mod command_output;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/short_folder.rs"]
mod short_folder;
mod support;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;

use serde_json::Value;
use serde_json::json;
use support::courier;
use support::courier_with;
use tempfile::TempDir;

const CONVERSATION: &str = "session:c-1";
const CONVERSATION_MAILBOX: &str = "session-c-1";
/// The end of the quiet period without a prompt.
const FIRST_DEADLINE: &str = "2026-02-28T10:15:00.000000Z";
const INDEX: &str = "index.json";
const MAIL: &str = "2026-02-28T10:00:00.000000Z";
/// The mailbox of the staff member that has the conversation `CONVERSATION`.
const MEMBER_MAILBOX: &str = "staff-s00000000001";
const PROMPT: &str = "2026-02-28T10:12:00.000000Z";
const PROMPT_RECORD: &str = "prompt record";
/// Two members have a conversation with the ID `c-1`, one of each agent family.
const RECORD: &str = r#"{ "schema": 2, "rows": [
    { "id": "s00000000001", "kind": "unit", "name": "builder",
      "current_session": "c-1", "family": "claude" },
    { "id": "s00000000002", "kind": "unit", "name": "tester",
      "current_session": "c-1", "family": "codex" },
    { "id": "s00000000003", "kind": "unit", "name": "writer",
      "current_session": "c-3", "family": "claude" }
] }"#;
const SCHEDULE: &str = "schedule.json";

/// The mail that waits in a mailbox.
#[derive(Clone, Copy)]
enum Mail {
    None,
    Routine,
}

impl Mail {
    /// The first schedule of a mailbox that got this mail at `MAIL`.
    fn schedule(self) -> Value {
        let (messages, bytes, batch_start, delivery, wake) = match self {
            Self::None => (0, 0, None, None, None),
            Self::Routine => (
                1,
                4,
                Some(MAIL),
                Some(FIRST_DEADLINE),
                Some(json!({
                    "armed_for": FIRST_DEADLINE, "unit": "timer", "version": 1,
                    "state": "confirmed",
                })),
            ),
        };
        json!({
            "layout": 1, "version": 1, "index_version": 1, "writer_generation": 1,
            "receipt_pages": 1,
            "batch_start": batch_start, "last_user_prompt": null, "prompt_holds": [],
            "deadlines": {
                "delivery": delivery, "receipt_check": null, "retry": null, "notice": null,
                "cleanup": null,
            },
            "wake": wake,
            "reservations": [],
            "counts": {
                "routine": { "messages": messages, "bytes": bytes },
                "urgent": { "messages": 0, "bytes": 0 },
                "receipts": { "entries": 0 },
                "allocated_bytes": 0,
            },
            "cleanup_position": null,
            "delay": { "kind": "not_delayed" },
            "notices": [],
        })
    }

    /// The index that belongs to `schedule`.
    fn index(self) -> Value {
        let entries = match self {
            Self::None => json!([]),
            Self::Routine => json!([{
                "id": "01900000-0000-7000-8000-000000000001",
                "priority": "routine",
                "bytes": 4,
                "checksum": format!("sha256:{}", "0".repeat(64)),
                "sent_at": MAIL,
                "sender": "staff:s00000000009",
                "state": "pending",
                "delivery": null,
            }]),
        };
        json!({ "version": 1, "entries": entries })
    }
}

/// A staff record with its index and a folder for the mailboxes.
struct Fixture {
    folder: TempDir,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let fixture = Self {
            folder: folder::temporary()?,
        };
        fs::write(fixture.staff_file(), RECORD)?;
        let output = fixture.run(&["staff-index", "build"])?;
        assert!(output.status.success(), "{output:?}");
        Ok(fixture)
    }

    /// The same with the mail `Mail::Routine` in each mailbox of `names`.
    fn with_mail(names: &[&str]) -> io::Result<Self> {
        let fixture = Self::new()?;
        for name in names {
            fixture.add_mailbox(name, Mail::Routine)?;
        }
        Ok(fixture)
    }

    fn staff_file(&self) -> PathBuf { self.folder.path().join("staff.json") }

    fn staff_index(&self) -> PathBuf { self.folder.path().join("staff.index.json") }

    fn state(&self) -> PathBuf { self.folder.path().join("state") }

    fn mailbox(&self, name: &str) -> PathBuf {
        self.state().join("cargo-courier/mailboxes").join(name)
    }

    fn run(&self, words: &[&str]) -> io::Result<Output> {
        courier_with(
            words,
            b"",
            &[
                ("STAFF_FILE", &self.staff_file()),
                ("XDG_STATE_HOME", &self.state()),
            ],
        )
    }

    fn record(&self, conversation: &str, at: &str) -> io::Result<Output> {
        self.run(&["prompt", "record", "--native", conversation, "--at", at])
    }

    /// Records a prompt that each mailbox accepts.
    fn accept(&self, conversation: &str, at: &str) -> io::Result<()> {
        let output = self.record(conversation, at)?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        Ok(())
    }

    /// Writes the files of a mailbox that got its `mail` at `MAIL`.
    fn add_mailbox(&self, name: &str, mail: Mail) -> io::Result<()> {
        let folder = self.mailbox(name);
        for part in [
            "delivery",
            "pending",
            "receipts/routine",
            "receipts/urgent",
            "tmp",
        ] {
            fs::create_dir_all(folder.join(part))?;
        }
        fs::write(folder.join(INDEX), mail.index().to_string())?;
        fs::write(folder.join(SCHEDULE), mail.schedule().to_string())
    }

    fn schedule(&self, name: &str) -> io::Result<Value> {
        let text = fs::read(self.mailbox(name).join(SCHEDULE))?;
        Ok(serde_json::from_slice(&text)?)
    }

    /// The mailbox `name` has the time `PROMPT` and no other change of its routine mail. The
    /// deadline and the timer stay, because the delivery compares the prompt time itself.
    fn assert_prompt(&self, name: &str) -> io::Result<()> {
        let mut expected = Mail::Routine.schedule();
        expected["version"] = json!(2);
        expected["last_user_prompt"] = json!(PROMPT);
        assert_eq!(self.schedule(name)?, expected, "{name}");
        Ok(())
    }

    /// The mailbox `name` has the first schedule of its `mail`.
    fn assert_unchanged(&self, name: &str, mail: Mail) -> io::Result<()> {
        assert_eq!(self.schedule(name)?, mail.schedule(), "{name}");
        Ok(())
    }
}

#[test]
fn a_prompt_changes_its_own_mailboxes_only() -> io::Result<()> {
    let names = [
        CONVERSATION_MAILBOX,
        MEMBER_MAILBOX,
        "codex-c-1",
        "staff-s00000000002",
        "session-c-3",
        "staff-s00000000003",
    ];
    for (conversation, own) in [
        (CONVERSATION, &names[..2]),
        // The other agent family has a conversation with the same ID.
        ("codex:c-1", &names[2..4]),
    ] {
        let fixture = Fixture::with_mail(&names)?;
        fixture.accept(conversation, PROMPT)?;
        for name in names {
            if own.contains(&name) {
                fixture.assert_prompt(name)?;
            } else {
                fixture.assert_unchanged(name, Mail::Routine)?;
            }
        }
    }
    Ok(())
}

#[test]
fn an_earlier_prompt_does_not_replace_a_later_one() -> io::Result<()> {
    let fixture = Fixture::with_mail(&[MEMBER_MAILBOX])?;
    fixture.accept(CONVERSATION, PROMPT)?;
    let before = fixture.schedule(MEMBER_MAILBOX)?;
    for at in ["2026-02-28T10:05:00Z", PROMPT] {
        fixture.accept(CONVERSATION, at)?;
        assert_eq!(fixture.schedule(MEMBER_MAILBOX)?, before, "{at}");
    }
    Ok(())
}

#[test]
fn a_conversation_with_no_mailbox_creates_nothing() -> io::Result<()> {
    let fixture = Fixture::new()?;
    for conversation in [CONVERSATION, "session:unlisted"] {
        fixture.accept(conversation, PROMPT)?;
        assert!(!fixture.state().exists(), "{conversation}");
    }

    fixture.add_mailbox(MEMBER_MAILBOX, Mail::Routine)?;
    fixture.accept(CONVERSATION, PROMPT)?;
    assert!(!fixture.mailbox(CONVERSATION_MAILBOX).exists());
    fixture.assert_prompt(MEMBER_MAILBOX)
}

#[test]
fn a_mailbox_with_no_routine_mail_does_not_change() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.add_mailbox(MEMBER_MAILBOX, Mail::None)?;
    fixture.accept(CONVERSATION, PROMPT)?;
    fixture.assert_unchanged(MEMBER_MAILBOX, Mail::None)
}

#[test]
fn an_unknown_member_does_not_stop_the_mailbox_of_the_conversation() -> io::Result<()> {
    let names = [CONVERSATION_MAILBOX, MEMBER_MAILBOX];
    let absent = Fixture::with_mail(&names)?;
    fs::remove_file(absent.staff_index())?;
    let stale = Fixture::with_mail(&names)?;
    fs::write(stale.staff_file(), format!("{RECORD}\n"))?;
    for (fixture, cause) in [
        (
            absent,
            "the staff record has no index; run `cargo-courier staff-index build`",
        ),
        (
            stale,
            "the staff index does not fit the staff record; build it again",
        ),
    ] {
        let output = fixture.record(CONVERSATION, PROMPT)?;
        let cause = format!("the staff member of the conversation is not known: {cause}");
        command_output::assert_failure(&output, PROMPT_RECORD, &cause);
        fixture.assert_prompt(CONVERSATION_MAILBOX)?;
        fixture.assert_unchanged(MEMBER_MAILBOX, Mail::Routine)?;

        // The same call completes the work after the repair.
        let output = fixture.run(&["staff-index", "build"])?;
        assert!(output.status.success(), "{output:?}");
        fixture.accept(CONVERSATION, PROMPT)?;
        fixture.assert_prompt(MEMBER_MAILBOX)?;
    }
    Ok(())
}

#[test]
fn a_damaged_mailbox_does_not_stop_the_other_one() -> io::Result<()> {
    let fixture = Fixture::with_mail(&[CONVERSATION_MAILBOX, MEMBER_MAILBOX])?;
    fs::write(fixture.mailbox(CONVERSATION_MAILBOX).join(SCHEDULE), "{")?;
    let output = fixture.record(CONVERSATION, PROMPT)?;
    assert_eq!(
        output.status.code(),
        Some(command_output::FAILURE_STATUS),
        "{output:?}"
    );
    assert_eq!(output.stdout, b"", "{output:?}");
    let error = command_output::last_error_line(&output);
    let cause = "the prompt time in the mailbox `session-c-1` is not confirmed: ";
    assert!(
        error.starts_with(&format!("cargo-courier {PROMPT_RECORD}: {cause}")),
        "{error}"
    );
    fixture.assert_prompt(MEMBER_MAILBOX)
}

#[test]
fn a_wrong_use_changes_no_mailbox() -> io::Result<()> {
    let fixture = Fixture::with_mail(&[MEMBER_MAILBOX])?;
    for (conversation, at, message) in [
        ("c-1", PROMPT, "`--native`: `c-1` is not a conversation ID"),
        (
            CONVERSATION,
            "2026-02-28T10:12:00+00:00",
            "`--at`: `2026-02-28T10:12:00+00:00` is not an RFC 3339 time with `Z`",
        ),
        (
            CONVERSATION,
            "9999-01-01T00:00:00Z",
            "`--at`: `9999-01-01T00:00:00.000000Z` is in the future",
        ),
    ] {
        let output = fixture.record(conversation, at)?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(
            command_output::last_error_line(&output),
            format!("cargo-courier {PROMPT_RECORD}: {message}")
        );
        fixture.assert_unchanged(MEMBER_MAILBOX, Mail::Routine)?;
    }
    for (words, message) in [
        (
            &["prompt", "record", "--at", PROMPT][..],
            "`--native` is required",
        ),
        (
            &["prompt", "record", "--native", CONVERSATION],
            "`--at` is required",
        ),
        (&["prompt", "record", "now"], "unexpected word `now`"),
    ] {
        let output = courier(words, b"")?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(
            command_output::last_error_line(&output),
            format!("cargo-courier {PROMPT_RECORD}: {message}")
        );
    }
    Ok(())
}
