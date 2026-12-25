//! The original sender of a message.

use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::process;

use super::constants::CODEX_THREAD;
use super::error::RoutingError;
use super::staff_index;
use super::staff_index::IndexKey;
use super::staff_row::StaffRow;
use crate::budget::Budget;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::identity::Family;
use crate::identity::IdentityError;
use crate::identity::NativeId;
use crate::message::ReplyAddress;
use crate::message::ReplyRoute;
use crate::message::Sender;
use crate::message::SenderIdentity;
use crate::message::UnavailableReason;
use crate::outcome::Outcome;
use crate::process::Pid;
use crate::transport::claude::session_record;
use crate::transport::claude::session_record::ParentError;

/// The sender name that the recipient sees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SenderName {
    /// The record of the sender gives the name.
    FromRecord,
    Given(String),
}

/// The original sender with the facts that a stored message keeps about it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ResolvedSender {
    pub(crate) sender:      Sender,
    /// Absent when a reply cannot reach the sender.
    pub(crate) reply_route: Option<ReplyRoute>,
}

/// Why the conversation of the sender is not known. None of these causes proves that no
/// conversation started the command.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ConversationError {
    #[error("`{CODEX_THREAD}` is not UTF-8 text")]
    ThreadNotText,
    #[error("`{CODEX_THREAD}` is not valid")]
    Thread(#[source] IdentityError),
    #[error(transparent)]
    Parent(#[from] ParentError),
}

impl ConversationError {
    /// The text that a recipient can read in place of the conversation.
    const fn reason(&self) -> UnavailableReason {
        match self {
            Self::ThreadNotText | Self::Thread(_) => UnavailableReason::InvalidSession,
            Self::Parent(_) => UnavailableReason::RecordUnreadable,
        }
    }

    /// Only a new value of the variable can repair the variable, so it is a refusal.
    const fn outcome(&self) -> Outcome {
        match self {
            Self::ThreadNotText | Self::Thread(_) => Outcome::Refused,
            Self::Parent(_) => Outcome::Failed,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SenderError {
    /// No conversation started the command.
    #[error("no record names the sender; use `--from`")]
    NoName,
    #[error("the conversation of the sender is not known; use `--from`")]
    Conversation(#[from] ConversationError),
    #[error("the records of the sender have no folder")]
    Home(#[from] HomeError),
    /// The staff record can know a better name and a staff ID for the sender.
    #[error("the staff member of the sender is not known")]
    Routing(#[from] RoutingError),
}

impl SenderError {
    pub(crate) const fn outcome(&self) -> Outcome {
        match self {
            Self::NoName => Outcome::Refused,
            Self::Conversation(error) => error.outcome(),
            Self::Home(_) => Outcome::Failed,
            Self::Routing(error) => error.outcome(),
        }
    }
}

/// What names the conversation that started this command.
enum ConversationSource {
    /// The value of `CODEX_THREAD_ID`.
    CodexThread(OsString),
    /// The Claude session record of a parent process.
    Parents {
        /// Only the parents of this process can be the sender.
        process:  Pid,
        /// The folder of the Claude session records.
        sessions: PathBuf,
    },
}

impl ConversationSource {
    /// `CODEX_THREAD_ID` comes first. A Codex command that a Claude session starts has both, and
    /// its sender is the Codex conversation. A Claude session below a Codex process is not a case
    /// that exists here.
    fn of_command() -> Result<Self, HomeError> {
        match env::var_os(CODEX_THREAD).filter(|id| !id.is_empty()) {
            Some(id) => Ok(Self::CodexThread(id)),
            None => Ok(Self::Parents {
                process:  Pid::from(process::id()),
                sessions: constants::session_records()?,
            }),
        }
    }

    /// The conversation, or `None` when no conversation started the command.
    fn conversation(&self, budget: &mut Budget) -> Result<Option<NativeId>, ConversationError> {
        match self {
            Self::CodexThread(id) => {
                let id = id.to_str().ok_or(ConversationError::ThreadNotText)?;
                NativeId::new(Family::Codex, id)
                    .map(Some)
                    .map_err(ConversationError::Thread)
            },
            Self::Parents { process, sessions } => {
                let parent = session_record::find_parent(*process, sessions, budget)?;
                Ok(parent.map(|parent| parent.session))
            },
        }
    }
}

/// Finds the conversation that started this command and its staff member.
pub(crate) fn resolve_sender(
    name: SenderName,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<ResolvedSender, SenderError> {
    let staff = constants::staff_record()?;
    let conversation = ConversationSource::of_command()?.conversation(budget);
    resolve(conversation, name, &staff, settings, budget)
}

/// The sender with the `conversation`, as the staff record `staff` knows it.
fn resolve(
    conversation: Result<Option<NativeId>, ConversationError>,
    name: SenderName,
    staff: &Path,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<ResolvedSender, SenderError> {
    let native_id = match (conversation, &name) {
        (Ok(Some(native_id)), _) => native_id,
        (Ok(None), SenderName::Given(name)) => {
            return Ok(unavailable(name, UnavailableReason::NoSession));
        },
        (Err(error), SenderName::Given(name)) => return Ok(unavailable(name, error.reason())),
        (Ok(None), SenderName::FromRecord) => return Err(SenderError::NoName),
        (Err(error), SenderName::FromRecord) => return Err(error.into()),
    };
    // An error of the staff record is not an absent row, because it can hide a member that the
    // record knows.
    let rows = staff_index::lookup(staff, &IndexKey::from(&native_id), budget)?;
    let row = StaffRow::member(&native_id, rows)?;
    let (address, record_name, identity) = match row {
        Some(row) => (
            ReplyAddress::Staff(row.id.clone()),
            row.name,
            SenderIdentity::Staff {
                staff_id: row.id,
                native_id,
            },
        ),
        None => (
            ReplyAddress::Conversation(native_id.clone()),
            native_id.to_string(),
            SenderIdentity::Session { native_id },
        ),
    };
    Ok(ResolvedSender {
        sender:      Sender {
            name: match name {
                SenderName::FromRecord => record_name,
                SenderName::Given(name) => name,
            },
            identity,
        },
        reply_route: settings
            .machines
            .this
            .clone()
            .map(|machine| ReplyRoute { address, machine }),
    })
}

/// The sender with no known conversation.
fn unavailable(name: &str, reason: UnavailableReason) -> ResolvedSender {
    ResolvedSender {
        sender:      Sender {
            name:     name.to_owned(),
            identity: SenderIdentity::Unavailable { reason },
        },
        reply_route: None,
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::process as unix_process;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process;

    use anyhow::Error;
    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::CODEX_THREAD;
    use super::ConversationError;
    use super::ConversationSource;
    use super::ParentError;
    use super::ResolvedSender;
    use super::RoutingError;
    use super::SenderError;
    use super::SenderName;
    use super::resolve;
    use crate::budget::Budget;
    use crate::budget::RemainingBudget;
    use crate::budget::tests;
    use crate::config::Settings;
    use crate::constants::LONGEST_DEADLINE;
    use crate::identity::NativeId;
    use crate::identity::StaffId;
    use crate::message::ReplyAddress;
    use crate::message::ReplyRoute;
    use crate::message::Sender;
    use crate::message::SenderIdentity;
    use crate::message::UnavailableReason;
    use crate::outcome::Outcome;
    use crate::process as system_process;
    use crate::process::Pid;
    use crate::routing::constants::INDEX_FILE;
    use crate::routing::fixture;
    use crate::routing::fixture::NAME;
    use crate::routing::fixture::SECOND_ID;
    use crate::routing::fixture::SESSION;
    use crate::routing::fixture::STAFF_ID;
    use crate::routing::staff_index;
    use crate::shared_fixture;
    use crate::shared_fixture::SERVER;

    const SCRIPT: &str = "script";
    /// The conversation of two members.
    const SHARED_SESSION: &str = "d-1";
    const STAFF_FILE: &str = "staff.json";
    const TESTER: &str = "tester";
    const TESTER_SESSION: &str = "t-1";

    /// A folder with a staff record, its index and no session record.
    struct Fixture {
        folder:   TempDir,
        settings: Settings,
    }

    impl Fixture {
        fn new() -> Self {
            let folder = TempDir::new().unwrap();
            let mut settings = Settings::load(folder.path());
            settings.machines.this = Some(fixture::machine(SERVER));
            let record = json!({ "rows": [
                { "id": STAFF_ID, "kind": "unit", "name": NAME, "current_session": SESSION,
                  "home": "/home/a/.claude2" },
                { "id": SECOND_ID, "kind": "unit", "name": TESTER, "current_session": TESTER_SESSION,
                  "family": "codex" },
                { "id": "s00000000003", "kind": "unit", "name": "first", "current_session": SHARED_SESSION,
                  "family": "codex" },
                { "id": "s00000000004", "kind": "unit", "name": "second", "current_session": SHARED_SESSION,
                  "family": "codex" },
                { "id": "s00000000005", "kind": "unit", "name": "plain", "current_session": "l-1" },
                { "id": "s00000000006", "kind": "unit", "name": "bare", "current_session": "m-1" },
                { "id": "s00000000007", "kind": "unit", "name": "other", "current_session": "m-1",
                  "family": "claude" },
            ]})
            .to_string();
            let staff = folder.path().join(STAFF_FILE);
            fs::write(&staff, record).unwrap();
            let index = folder.path().join(INDEX_FILE);
            staff_index::write_index(&staff, &index, &mut tests::ample()).unwrap();
            Self { folder, settings }
        }

        fn path(&self) -> &Path { self.folder.path() }

        /// The session record of the parent of this test, with the values of `changes`.
        fn write_session(&self, changes: &Value) {
            let parent = unix_process::parent_id();
            let start =
                system_process::process_start(Pid::from(parent), &mut tests::ample()).unwrap();
            let record = shared_fixture::changed(
                json!({ "pid": parent, "sessionId": SESSION, "procStart": start }),
                changes,
            );
            shared_fixture::replace_file(&self.session_file(), &record.to_string());
        }

        fn session_file(&self) -> PathBuf {
            self.path()
                .join(format!("{}.json", unix_process::parent_id()))
        }

        fn resolve_with(
            &self,
            codex_thread: Option<&str>,
            name: SenderName,
            budget: &mut Budget,
        ) -> Result<ResolvedSender, SenderError> {
            let source = codex_thread.map_or_else(
                || self.parents(),
                |id| ConversationSource::CodexThread(id.into()),
            );
            self.resolve_source(&source, name, budget)
        }

        fn resolve_source(
            &self,
            source: &ConversationSource,
            name: SenderName,
            budget: &mut Budget,
        ) -> Result<ResolvedSender, SenderError> {
            let conversation = source.conversation(budget);
            let staff = self.path().join(STAFF_FILE);
            resolve(conversation, name, &staff, &self.settings, budget)
        }

        /// The parents of this test.
        fn parents(&self) -> ConversationSource {
            ConversationSource::Parents {
                process:  Pid::from(process::id()),
                sessions: self.path().to_owned(),
            }
        }

        fn resolve(&self, codex_thread: Option<&str>, name: SenderName) -> ResolvedSender {
            self.resolve_with(codex_thread, name, &mut tests::ample())
                .unwrap()
        }
    }

    fn given() -> SenderName { SenderName::Given(SCRIPT.to_owned()) }

    /// The sender of the conversation `native_id`. A `staff_id` names its member.
    fn known(name: &str, native_id: &str, staff_id: Option<&str>) -> ResolvedSender {
        let native_id = NativeId::try_from(native_id).unwrap();
        let (address, identity) = if let Some(staff_id) = staff_id {
            let staff_id = StaffId::try_from(staff_id).unwrap();
            (
                ReplyAddress::Staff(staff_id.clone()),
                SenderIdentity::Staff {
                    staff_id,
                    native_id,
                },
            )
        } else {
            (
                ReplyAddress::Conversation(native_id.clone()),
                SenderIdentity::Session { native_id },
            )
        };
        ResolvedSender {
            sender:      Sender {
                name: name.to_owned(),
                identity,
            },
            reply_route: Some(ReplyRoute {
                address,
                machine: fixture::machine(SERVER),
            }),
        }
    }

    fn unavailable(reason: UnavailableReason) -> ResolvedSender {
        ResolvedSender {
            sender:      Sender {
                name:     SCRIPT.to_owned(),
                identity: SenderIdentity::Unavailable { reason },
            },
            reply_route: None,
        }
    }

    #[test]
    fn a_codex_thread_comes_before_a_session_record() {
        let other_family = format!("codex:{SESSION}");
        let fixture = Fixture::new();
        fixture.write_session(&json!({}));
        for (thread, name, sender) in [
            (
                TESTER_SESSION,
                SenderName::FromRecord,
                known(TESTER, "codex:t-1", Some(SECOND_ID)),
            ),
            (
                TESTER_SESSION,
                given(),
                known(SCRIPT, "codex:t-1", Some(SECOND_ID)),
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
                SESSION,
                SenderName::FromRecord,
                known(&other_family, &other_family, None),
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
            known(NAME, &format!("session:{SESSION}"), Some(STAFF_ID))
        );

        // The sender does not use the socket of its own session.
        fixture.write_session(&json!({ "sessionId": "c-2", "messagingSocketPath": 5 }));
        assert_eq!(
            fixture.resolve(None, given()),
            known(SCRIPT, "session:c-2", None)
        );
    }

    #[test]
    fn a_sender_without_a_session_needs_a_name() {
        let fixture = Fixture::new();
        let staff = fixture.path().join(STAFF_FILE);
        let result = |name| {
            resolve(
                Ok(None),
                name,
                &staff,
                &fixture.settings,
                &mut tests::ample(),
            )
        };
        assert_eq!(
            result(given()).unwrap(),
            unavailable(UnavailableReason::NoSession)
        );
        assert!(matches!(
            result(SenderName::FromRecord),
            Err(SenderError::NoName)
        ));
    }

    /// The first process belongs to root. macOS does not show its record to another user, and Linux
    /// gives it no parent.
    #[test]
    fn the_first_process_ends_the_search() {
        let fixture = Fixture::new();
        let source = ConversationSource::Parents {
            process:  Pid::from(1),
            sessions: fixture.path().to_owned(),
        };
        assert_eq!(source.conversation(&mut tests::ample()).unwrap(), None);
    }

    #[test]
    fn a_thread_id_that_is_not_valid_is_not_an_absent_one() {
        let fixture = Fixture::new();
        for (id, cause) in [
            (OsString::from("../t"), "is not valid"),
            (OsString::from_vec(vec![0xff]), "is not UTF-8 text"),
        ] {
            let source = ConversationSource::CodexThread(id);
            let result = |name| fixture.resolve_source(&source, name, &mut tests::ample());
            assert_eq!(
                result(given()).unwrap(),
                unavailable(UnavailableReason::InvalidSession)
            );
            let error = result(SenderName::FromRecord).unwrap_err();
            assert_eq!(error.outcome(), Outcome::Refused);
            let text = format!("{:#}", Error::from(error));
            let start = format!(
                "the conversation of the sender is not known; use `--from`: `{CODEX_THREAD}` {cause}"
            );
            assert!(text.starts_with(&start), "{text}");
        }
    }

    #[test]
    fn a_session_record_that_cannot_be_read_is_not_an_absent_one() {
        let fixture = Fixture::new();
        let assert_unknown = |is_cause: fn(&ParentError) -> bool| {
            assert_eq!(
                fixture.resolve(None, given()),
                unavailable(UnavailableReason::RecordUnreadable)
            );
            let error = fixture
                .resolve_with(None, SenderName::FromRecord, &mut tests::ample())
                .unwrap_err();
            assert_eq!(error.outcome(), Outcome::Failed);
            assert!(
                matches!(
                    &error,
                    SenderError::Conversation(ConversationError::Parent(cause)) if is_cause(cause)
                ),
                "{error:?}"
            );
        };
        for text in ["", "{}"] {
            shared_fixture::replace_file(&fixture.session_file(), text);
            assert_unknown(|cause| matches!(cause, ParentError::Record { .. }));
        }
        // A valid record above the size limit.
        fixture.write_session(&json!({ "name": "a".repeat(4_096) }));
        assert_unknown(|cause| matches!(cause, ParentError::Record { .. }));
        fixture.write_session(&json!({ "sessionId": "../c" }));
        assert_unknown(|cause| matches!(cause, ParentError::Session { .. }));
    }

    #[test]
    fn a_process_that_cannot_be_read_is_not_an_absent_session() {
        let fixture = Fixture::new();
        let limits = RemainingBudget::new(1, LONGEST_DEADLINE);
        let mut used = Budget::for_attempt(&fixture.settings, limits);
        assert_eq!(
            fixture.resolve_with(None, given(), &mut used).unwrap(),
            unavailable(UnavailableReason::RecordUnreadable)
        );

        // No process has this ID.
        let source = ConversationSource::Parents {
            process:  Pid::from(i32::MAX.unsigned_abs()),
            sessions: fixture.path().to_owned(),
        };
        let error = fixture
            .resolve_source(&source, SenderName::FromRecord, &mut tests::ample())
            .unwrap_err();
        assert_eq!(error.outcome(), Outcome::Failed);
        assert!(matches!(
            error,
            SenderError::Conversation(ConversationError::Parent(ParentError::Process(_)))
        ));
    }

    #[test]
    fn an_error_of_the_staff_record_never_hides_the_sender() {
        let fixture = Fixture::new();
        fixture.write_session(&json!({}));
        let error = |thread| {
            let [named, unnamed] = [given(), SenderName::FromRecord].map(|name| {
                fixture
                    .resolve_with(thread, name, &mut tests::ample())
                    .unwrap_err()
            });
            assert_eq!(
                named.to_string(),
                "the staff member of the sender is not known"
            );
            assert_eq!(named.to_string(), unnamed.to_string());
            assert_eq!(named.outcome(), unnamed.outcome());
            (named.outcome(), named)
        };
        assert!(matches!(
            error(Some(SHARED_SESSION)),
            (
                Outcome::Refused,
                SenderError::Routing(RoutingError::Ambiguous { .. })
            )
        ));

        // The Codex conversation and the Claude session of this test have the same errors.
        let senders = [Some(TESTER_SESSION), None];
        let staff = fixture.path().join(STAFF_FILE);
        shared_fixture::replace_file(&staff, "{");
        for sender in senders {
            assert!(matches!(
                error(sender),
                (
                    Outcome::Failed,
                    SenderError::Routing(RoutingError::StaleIndex)
                )
            ));
        }
        fs::remove_file(fixture.path().join(INDEX_FILE)).unwrap();
        for sender in senders {
            assert!(matches!(
                error(sender),
                (Outcome::Failed, SenderError::Routing(RoutingError::NoIndex))
            ));
        }
        fs::remove_file(staff).unwrap();
        for sender in senders {
            assert!(matches!(
                error(sender),
                (
                    Outcome::Failed,
                    SenderError::Routing(RoutingError::Record(_))
                )
            ));
        }
    }

    #[test]
    fn a_machine_without_an_alias_gives_no_reply_route() {
        let mut fixture = Fixture::new();
        fixture.settings.machines.this = None;
        let sender = fixture.resolve(Some(TESTER_SESSION), SenderName::FromRecord);
        assert_eq!(sender.reply_route, None);
        assert_eq!(sender.sender.name, TESTER);
    }
}
