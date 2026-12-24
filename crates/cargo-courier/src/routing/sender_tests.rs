//! The sender that each way to start a command gives.

use std::fs;
use std::fs::File;
use std::os::unix::process;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::constants::INDEX_FILE;
use super::error::RoutingError;
use super::sender::Caller;
use super::sender::ResolvedSender;
use super::sender::SenderError;
use super::sender::SenderName;
use super::staff_index;
use super::staff_index::Source;
use crate::budget::Budget;
use crate::budget::RemainingBudget;
use crate::budget::tests;
use crate::config::Settings;
use crate::constants::LONGEST_DEADLINE;
use crate::constants::STAFF_PREFIX;
use crate::identity::MachineName;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::ReplyRoute;
use crate::message::Sender;
use crate::message::SenderIdentity;
use crate::message::UnavailableReason;
use crate::outcome::Outcome;
use crate::process as system_process;
use crate::process::Pid;

/// A folder with a staff record, its index and no session record.
struct Fixture {
    folder:   TempDir,
    settings: Settings,
}

impl Fixture {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let mut settings = Settings::load(folder.path());
        settings.machines.this = Some(machine());
        let record = json!({ "rows": [
            { "id": "s00000000001", "kind": "unit", "name": "builder", "current_session": "c-1",
              "home": "/home/a/.claude2" },
            { "id": "s00000000002", "kind": "unit", "name": "tester", "current_session": "t-1",
              "family": "codex" },
            { "id": "s00000000003", "kind": "unit", "name": "first", "current_session": "d-1",
              "family": "codex" },
            { "id": "s00000000004", "kind": "unit", "name": "second", "current_session": "d-1",
              "family": "codex" },
            { "id": "s00000000005", "kind": "unit", "name": "plain", "current_session": "l-1" },
            { "id": "s00000000006", "kind": "unit", "name": "bare", "current_session": "m-1" },
            { "id": "s00000000007", "kind": "unit", "name": "other", "current_session": "m-1",
              "family": "claude" },
        ]})
        .to_string();
        let staff = folder.path().join("staff.json");
        fs::write(&staff, &record).unwrap();
        let source = Source::of(&File::open(&staff).unwrap()).unwrap();
        let index = staff_index::build(&record, source.modified_ns).unwrap();
        fs::write(folder.path().join(INDEX_FILE), index).unwrap();
        Self { folder, settings }
    }

    fn path(&self) -> &Path { self.folder.path() }

    /// The session record of the parent of this test, with the values of `changes`.
    fn write_session(&self, changes: &Value) {
        let parent = process::parent_id();
        let start = system_process::process_start(Pid::from(parent), &mut tests::ample()).unwrap();
        let mut record = json!({ "pid": parent, "sessionId": "c-1", "procStart": start });
        for (key, value) in changes.as_object().unwrap() {
            record[key] = value.clone();
        }
        write_new(&self.session_file(), &record.to_string());
    }

    fn session_file(&self) -> PathBuf { self.path().join(format!("{}.json", process::parent_id())) }

    fn resolve_with(
        &self,
        codex_thread: Option<&str>,
        name: SenderName,
        budget: &mut Budget,
    ) -> Result<ResolvedSender, SenderError> {
        Caller {
            codex_thread: codex_thread.map(str::to_owned),
            process:      Pid::from(std::process::id()),
            sessions:     self.path().to_owned(),
            staff:        self.path().join("staff.json"),
        }
        .resolve(name, &self.settings, budget)
    }

    fn resolve(&self, codex_thread: Option<&str>, name: SenderName) -> ResolvedSender {
        self.resolve_with(codex_thread, name, &mut tests::ample())
            .unwrap()
    }
}

/// Writes `text` to a new file at `path`, because a second write to one file can wait for the
/// disk.
fn write_new(path: &Path, text: &str) {
    if path.exists() {
        fs::remove_file(path).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn machine() -> MachineName { MachineName::try_from("server").unwrap() }

fn given() -> SenderName { SenderName::Given("script".to_owned()) }

/// The sender of the conversation `native_id`. A `staff_id` names its member.
fn known(name: &str, native_id: &str, staff_id: Option<&str>) -> ResolvedSender {
    let native_id = NativeId::try_from(native_id).unwrap();
    let (address, identity) = if let Some(staff_id) = staff_id {
        let address = format!("{STAFF_PREFIX}{staff_id}");
        let staff_id = StaffId::try_from(staff_id).unwrap();
        (
            address,
            SenderIdentity::Staff {
                staff_id,
                native_id,
            },
        )
    } else {
        (native_id.to_string(), SenderIdentity::Session { native_id })
    };
    ResolvedSender {
        sender:      Sender {
            name: name.to_owned(),
            identity,
        },
        reply_route: Some(ReplyRoute {
            address,
            machine: machine(),
        }),
    }
}

fn unavailable(reason: UnavailableReason) -> ResolvedSender {
    ResolvedSender {
        sender:      Sender {
            name:     "script".to_owned(),
            identity: SenderIdentity::Unavailable { reason },
        },
        reply_route: None,
    }
}

#[test]
fn a_codex_thread_comes_before_a_session_record() {
    let fixture = Fixture::new();
    fixture.write_session(&json!({}));
    for (thread, name, sender) in [
        (
            "t-1",
            SenderName::FromRecord,
            known("tester", "codex:t-1", Some("s00000000002")),
        ),
        (
            "t-1",
            given(),
            known("script", "codex:t-1", Some("s00000000002")),
        ),
        (
            "t-2",
            SenderName::FromRecord,
            known("codex:t-2", "codex:t-2", None),
        ),
        // A row without a family is the member, also beside a row of the other family.
        (
            "l-1",
            SenderName::FromRecord,
            known("plain", "codex:l-1", Some("s00000000005")),
        ),
        (
            "m-1",
            SenderName::FromRecord,
            known("bare", "codex:m-1", Some("s00000000006")),
        ),
        // The same ID in the other family is another conversation.
        (
            "c-1",
            SenderName::FromRecord,
            known("codex:c-1", "codex:c-1", None),
        ),
    ] {
        assert_eq!(fixture.resolve(Some(thread), name), sender);
    }
}

#[test]
fn the_session_record_of_a_parent_names_the_sender() {
    let fixture = Fixture::new();
    fixture.write_session(&json!({}));
    let sender = fixture.resolve(None, SenderName::FromRecord);
    assert_eq!(
        sender,
        known("builder", "session:c-1", Some("s00000000001"))
    );

    fixture.write_session(&json!({ "sessionId": "c-2" }));
    assert_eq!(
        fixture.resolve(None, given()),
        known("script", "session:c-2", None)
    );
}

#[test]
fn a_sender_without_a_session_needs_a_name() {
    let fixture = Fixture::new();
    for changes in [
        None,
        Some(json!({ "procStart": "1" })),
        Some(json!({ "pid": 1 })),
    ] {
        if let Some(changes) = &changes {
            fixture.write_session(changes);
        }
        assert_eq!(
            fixture.resolve(None, given()),
            unavailable(UnavailableReason::NoSession)
        );
        assert!(matches!(
            fixture.resolve_with(None, SenderName::FromRecord, &mut tests::ample()),
            Err(SenderError::NoName)
        ));
    }
    assert_eq!(
        fixture.resolve(Some("../t"), given()),
        unavailable(UnavailableReason::NoSession)
    );
}

#[test]
fn a_session_record_that_cannot_be_read_is_not_an_absent_one() {
    let fixture = Fixture::new();
    for text in ["", "{}"] {
        write_new(&fixture.session_file(), text);
        assert_eq!(
            fixture.resolve(None, given()),
            unavailable(UnavailableReason::RecordUnreadable)
        );
    }
    fixture.write_session(&json!({ "sessionId": "../c" }));
    assert_eq!(
        fixture.resolve(None, given()),
        unavailable(UnavailableReason::RecordUnreadable)
    );

    fixture.write_session(&json!({}));
    let limits = RemainingBudget::new(1, LONGEST_DEADLINE);
    let mut used = Budget::for_attempt(&fixture.settings, limits);
    assert_eq!(
        fixture.resolve_with(None, given(), &mut used).unwrap(),
        unavailable(UnavailableReason::RecordUnreadable)
    );
}

#[test]
fn an_error_of_the_staff_record_never_hides_the_sender() {
    let fixture = Fixture::new();
    let error = |thread| {
        let [named, unnamed] = [given(), SenderName::FromRecord].map(|name| {
            fixture
                .resolve_with(Some(thread), name, &mut tests::ample())
                .unwrap_err()
        });
        assert_eq!(named.to_string(), unnamed.to_string());
        assert_eq!(named.outcome(), unnamed.outcome());
        (named.outcome(), named)
    };
    assert!(matches!(
        error("d-1"),
        (
            Outcome::Refused,
            SenderError::Routing(RoutingError::Ambiguous { .. })
        )
    ));

    let staff = fixture.path().join("staff.json");
    write_new(&staff, "{");
    assert!(matches!(
        error("t-1"),
        (
            Outcome::Failed,
            SenderError::Routing(RoutingError::StaleIndex)
        )
    ));
    fs::remove_file(fixture.path().join(INDEX_FILE)).unwrap();
    assert!(matches!(
        error("t-1"),
        (Outcome::Failed, SenderError::Routing(RoutingError::NoIndex))
    ));
    fs::remove_file(staff).unwrap();
    assert!(matches!(
        error("t-1"),
        (
            Outcome::Failed,
            SenderError::Routing(RoutingError::Record(_))
        )
    ));
}

#[test]
fn a_machine_without_an_alias_gives_no_reply_route() {
    let mut fixture = Fixture::new();
    fixture.settings.machines.this = None;
    let sender = fixture.resolve(Some("t-1"), SenderName::FromRecord);
    assert_eq!(sender.reply_route, None);
    assert_eq!(sender.sender.name, "tester");
}
