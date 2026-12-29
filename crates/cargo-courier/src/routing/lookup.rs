//! The recipient of an address.

use std::path::Path;
use std::path::PathBuf;

use serde::Serialize;

use super::command;
use super::constants::WORKER;
use super::error::RoutingError;
use super::sender;
use super::sender::ResolvedSender;
use super::sender::SenderError;
use super::sender::SenderName;
use super::staff_index;
use super::staff_index::IndexError;
use super::staff_index::IndexKey;
use super::staff_row::StaffMailbox;
use super::staff_row::StaffRow;
use crate::address::Address;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::config::MachineSettings;
use crate::config::Settings;
use crate::constants;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::BoundRecipient;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::RecipientRole;
use crate::outcome::Outcome;
use crate::transport::Destination;
use crate::transport::RouteState;

/// Whether a read of the recipient can build a staff index that is absent or stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexBuild {
    /// The build can wait for the build of another process, so the caller holds no lock.
    Allowed,
    /// The read gives `RoutingError::NoIndex` or `RoutingError::StaleIndex`.
    Forbidden,
}

impl IndexBuild {
    /// Finds a local recipient with the build permission of the caller.
    pub(crate) fn resolve_here(
        self,
        address: &Address,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<Recipient, RoutingError> {
        match self {
            Self::Allowed => resolve_here(address, settings, budget),
            Self::Forbidden => resolve_recipient(address, &Scope::Here, settings, budget),
        }
    }
}

/// Which service takes new messages for a recipient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MailService {
    Courier,
    Old,
    NotRecorded,
}

pub(crate) fn mail_service(
    id: &MailboxId,
    index_build: IndexBuild,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<MailService, RoutingError> {
    match index_build.resolve_here(&Address::from(id), settings, budget) {
        Ok(recipient) => Ok(recipient.mail_service),
        Err(RoutingError::Unknown(_)) => Ok(MailService::NotRecorded),
        Err(error) => Err(error),
    }
}

/// Where the crate looks for a recipient.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Any,
    Here,
    Machine(MachineName),
}

/// The machine of a recipient and what names it.
#[derive(Debug, PartialEq, Eq, Serialize)]
enum RecipientMachine {
    /// The staff record names the machine.
    #[serde(rename = "machine")]
    Recorded(MachineName),
    /// No staff row names the conversation. A delivery looks for it on the machine of the `Scope`,
    /// and nothing proves that it is there.
    #[serde(rename = "assumed_machine")]
    Assumed(MachineName),
}

/// The current conversation of a recipient.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
enum CurrentConversation {
    Known(NativeId),
    /// The staff member has no conversation yet.
    None,
}

impl From<Option<NativeId>> for CurrentConversation {
    fn from(native_id: Option<NativeId>) -> Self { native_id.map_or(Self::None, Self::Known) }
}

/// The conversation that a delivery to a recipient goes to now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CurrentDestination {
    Known(Destination),
    /// The staff member has no conversation yet.
    None,
}

/// The one mailbox that an address names, with the facts that decide the delivery.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Recipient {
    pub(crate) mailbox:      MailboxId,
    #[serde(skip)]
    pub(crate) mail_service: MailService,
    pub(crate) bound:        BoundRecipient,
    pub(crate) family:       Family,
    #[serde(flatten)]
    machine:                 RecipientMachine,
    pub(crate) role:         RecipientRole,
    pub(crate) hold:         Hold,
    pub(crate) quiet_period: QuietPeriod,
    current:                 CurrentConversation,
}

impl Recipient {
    /// No staff row names this conversation or its machine.
    pub(crate) const fn has_assumed_machine(&self) -> bool {
        matches!(self.machine, RecipientMachine::Assumed(_))
            && matches!(self.mail_service, MailService::NotRecorded)
    }

    /// The machine that a delivery uses.
    pub(crate) const fn machine(&self) -> &MachineName {
        let (RecipientMachine::Recorded(name) | RecipientMachine::Assumed(name)) = &self.machine;
        name
    }

    /// The present conversation, bound to this recipient.
    pub(crate) fn destination(&self) -> CurrentDestination {
        match &self.current {
            CurrentConversation::Known(native_id) => {
                CurrentDestination::Known(Destination::new(native_id.clone(), &self.bound))
            },
            CurrentConversation::None => CurrentDestination::None,
        }
    }
}

/// Finds the recipient through the index of the staff record.
pub(crate) fn resolve_recipient(
    address: &Address,
    scope: &Scope,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Recipient, RoutingError> {
    let staff = constants::staff_record()?;
    let rows = staff_index::lookup(&staff, &IndexKey::from(address), budget)?;
    recipient(address, scope, rows, settings)
}

/// The sender and the recipient of one message.
#[derive(Debug)]
pub(crate) struct MessageEnds {
    pub(crate) sender:    ResolvedSender,
    pub(crate) recipient: Recipient,
}

/// Why an end of a message is not known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum EndsError {
    #[error(transparent)]
    Sender(#[from] SenderError),
    #[error(transparent)]
    Recipient(#[from] RoutingError),
}

impl EndsError {
    pub(crate) const fn outcome(&self) -> Outcome {
        match self {
            Self::Sender(error) => error.outcome(),
            Self::Recipient(error) => error.outcome(),
        }
    }
}

/// Finds the sender with the name `name` and the recipient of `address`. An index that does not fit
/// the staff record is built again one time for both.
pub(crate) fn resolve_ends(
    name: &SenderName,
    address: &Address,
    scope: &Scope,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<MessageEnds, EndsError> {
    let find = |budget: &mut Budget| -> Result<MessageEnds, EndsError> {
        Ok(MessageEnds {
            sender:    sender::resolve_sender(name.clone(), settings, budget)?,
            recipient: resolve_recipient(address, scope, settings, budget)?,
        })
    };
    let index_error = match find(budget) {
        Err(
            error @ (EndsError::Sender(SenderError::Routing(
                RoutingError::NoIndex | RoutingError::StaleIndex,
            ))
            | EndsError::Recipient(RoutingError::NoIndex | RoutingError::StaleIndex)),
        ) => error,
        result => return result,
    };
    rebuild_index(index_error, budget)?;
    find(budget)
}

/// The staff member that has a conversation now.
#[derive(Debug)]
pub(crate) enum CurrentMember {
    Known(StaffId),
    /// No staff row names the conversation.
    None,
}

/// Finds the staff member whose current conversation is `native_id`.
pub(crate) fn current_member(
    native_id: &NativeId,
    budget: &mut Budget,
) -> Result<CurrentMember, RoutingError> {
    let staff = constants::staff_record()?;
    let rows = staff_index::lookup(&staff, &IndexKey::from(native_id), budget)?;
    let member = StaffRow::member(native_id, rows)?;
    Ok(member.map_or(CurrentMember::None, |row| CurrentMember::Known(row.id)))
}

/// The account of the staff member who has this conversation now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CurrentAccount {
    Known {
        staff_id: StaffId,
        home:     PathBuf,
    },
    None,
}

/// Reads the member and the account from the same staff row.
pub(crate) fn current_account(
    native_id: &NativeId,
    staff: &Path,
    budget: &mut Budget,
) -> Result<CurrentAccount, RoutingError> {
    let rows = staff_index::lookup(staff, &IndexKey::from(native_id), budget)?;
    let Some(row) = StaffRow::member(native_id, rows)? else {
        return Ok(CurrentAccount::None);
    };
    let home = row.account_home()?;
    Ok(CurrentAccount::Known {
        staff_id: row.id,
        home,
    })
}

/// The configuration folder of the account of a staff member.
pub(crate) fn account_home(
    staff_id: &StaffId,
    staff: &Path,
    budget: &mut Budget,
) -> Result<PathBuf, RoutingError> {
    let address = Address::Staff(staff_id.clone());
    let rows = staff_index::lookup(staff, &IndexKey::from(&address), budget)?;
    StaffRow::only(&address.to_string(), rows)?
        .ok_or_else(|| RoutingError::Unknown(address.to_string()))?
        .account_home()
}

/// Finds the holder of the duty `name` on this machine as the recipient of a message. It compares
/// no family with the duty and needs no `delivery_generation`. An index that does not fit the staff
/// record is built again one time.
pub(crate) fn duty_recipient(
    name: &str,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Recipient, RoutingError> {
    let holder = match duty_member(name, budget) {
        Err(error @ (RoutingError::NoIndex | RoutingError::StaleIndex)) => {
            rebuild_index(error, budget)?;
            duty_member(name, budget)
        },
        holder => holder,
    }?;
    resolve_here(&Address::Staff(holder), settings, budget)
}

/// The one staff member that holds the duty `name`.
fn duty_member(name: &str, budget: &mut Budget) -> Result<StaffId, RoutingError> {
    let staff = constants::staff_record()?;
    let rows = staff_index::lookup(&staff, &IndexKey::Duty(name.to_owned()), budget)?;
    StaffRow::only(name, rows)?
        .map(|row| row.id)
        .ok_or_else(|| RoutingError::Unknown(name.to_owned()))
}

impl From<&MailboxId> for Address {
    /// The address that always names the owner of the mailbox. A name can get another owner.
    fn from(id: &MailboxId) -> Self {
        match id {
            MailboxId::Staff(staff_id) => Self::Staff(staff_id.clone()),
            MailboxId::Conversation(native_id) => Self::Conversation(native_id.clone()),
        }
    }
}

/// Finds a recipient on this machine for a delivery or for a request of another machine. An index
/// that does not fit the staff record is built again one time.
pub(crate) fn resolve_here(
    address: &Address,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Recipient, RoutingError> {
    let index_error = match resolve_recipient(address, &Scope::Here, settings, budget) {
        Err(error @ (RoutingError::NoIndex | RoutingError::StaleIndex)) => error,
        result => return result,
    };
    rebuild_index(index_error, budget)?;
    resolve_recipient(address, &Scope::Here, settings, budget)
}

/// Builds the index again after `index_error`. A record that does not fit in the allowance that is
/// left keeps that error.
fn rebuild_index<E: From<RoutingError>>(index_error: E, budget: &mut Budget) -> Result<(), E> {
    match command::build_index(budget) {
        Ok(()) => Ok(()),
        Err(IndexError::Read {
            error: ReadError::Allowance(_),
            ..
        }) => Err(index_error),
        Err(error) => Err(RoutingError::from(error).into()),
    }
}

/// Selects the recipient from `rows`, the staff rows that the key of `address` finds.
fn recipient(
    address: &Address,
    scope: &Scope,
    rows: Vec<StaffRow>,
    settings: &Settings,
) -> Result<Recipient, RoutingError> {
    let row = match address {
        Address::Conversation(native_id) => StaffRow::member(native_id, rows),
        Address::Name(_) | Address::Staff(_) => StaffRow::only(&address.to_string(), rows),
    }?;
    if let Some(worker) = row.as_ref().filter(|row| row.base_kind() == WORKER) {
        return Err(RoutingError::Worker(worker.id.clone()));
    }
    let machines = &settings.machines;
    let recipient = match (address, row) {
        (Address::Conversation(native_id), row) => {
            conversation(native_id, row.as_ref(), scope, settings)?
        },
        (Address::Name(_) | Address::Staff(_), Some(row)) => {
            let current = CurrentConversation::from(row.native_id()?);
            Recipient {
                mailbox: MailboxId::Staff(row.id.clone()),
                mail_service: match row.mailbox {
                    StaffMailbox::Courier => MailService::Courier,
                    StaffMailbox::Old => MailService::Old,
                },
                bound: BoundRecipient::Staff {
                    staff_id: row.id.clone(),
                },
                family: row.family()?,
                machine: RecipientMachine::Recorded(row.machine(machines)?),
                role: row.role(),
                hold: row.hold(),
                quiet_period: row.quiet_period(&settings.quiet),
                current,
            }
        },
        (Address::Name(_) | Address::Staff(_), None) => {
            return Err(RoutingError::Unknown(address.to_string()));
        },
    };
    match scope {
        Scope::Here | Scope::Machine(_) if selected(scope, machines)? != recipient.machine() => {
            Err(RoutingError::OtherMachine {
                address: address.to_string(),
                machine: recipient.machine().clone(),
            })
        },
        _ => Ok(recipient),
    }
}

/// A conversation keeps its own mailbox, also when it belongs to a staff member.
fn conversation(
    native_id: &NativeId,
    row: Option<&StaffRow>,
    scope: &Scope,
    settings: &Settings,
) -> Result<Recipient, RoutingError> {
    let machines = &settings.machines;
    Ok(Recipient {
        mailbox:      MailboxId::Conversation(native_id.clone()),
        mail_service: if row.is_none() {
            MailService::NotRecorded
        } else {
            let route = match native_id.family() {
                Family::Claude => settings.routes.claude,
                Family::Codex => settings.routes.codex,
            };
            match route {
                RouteState::On => MailService::Courier,
                RouteState::Off => MailService::Old,
            }
        },
        bound:        BoundRecipient::Conversation {
            native_id: native_id.clone(),
        },
        family:       native_id.family(),
        machine:      row.map_or_else(
            || selected(scope, machines).map(|name| RecipientMachine::Assumed(name.clone())),
            |row| row.machine(machines).map(RecipientMachine::Recorded),
        )?,
        role:         row.map_or(RecipientRole::Other, StaffRow::role),
        hold:         row.map_or(Hold::Active, StaffRow::hold),
        quiet_period: row.map_or(QuietPeriod::None, |row| row.quiet_period(&settings.quiet)),
        current:      CurrentConversation::Known(native_id.clone()),
    })
}

/// The machine that `scope` names. `Scope::Any` starts on this machine.
fn selected<'a>(
    scope: &Scope,
    machines: &'a MachineSettings,
) -> Result<&'a MachineName, RoutingError> {
    match scope {
        Scope::Any | Scope::Here => machines.this.as_ref().ok_or(RoutingError::ThisMachine),
        Scope::Machine(name) => machines
            .named(name)
            .ok_or_else(|| RoutingError::UnknownMachine(name.clone())),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::slice;

    use serde_json::Value;
    use serde_json::json;

    use super::CurrentConversation;
    use super::CurrentDestination;
    use super::Destination;
    use super::MailService;
    use super::Recipient;
    use super::RecipientMachine;
    use super::RouteState;
    use super::RoutingError;
    use super::Scope;
    use super::recipient;
    use crate::address::Address;
    use crate::identity::Family;
    use crate::identity::NativeId;
    use crate::message::Hold;
    use crate::message::QuietPeriod;
    use crate::message::RecipientRole;
    use crate::routing::fixture;
    use crate::routing::fixture::NAME;
    use crate::routing::fixture::SECOND_ID;
    use crate::routing::fixture::SESSION;
    use crate::routing::fixture::STAFF_ID;
    use crate::routing::fixture::machine;
    use crate::shared_fixture::LAPTOP;
    use crate::shared_fixture::SERVER;

    const STAFF_ADDRESS: &str = "staff:s00000000001";

    fn claude_address() -> String { format!("session:{SESSION}") }

    fn codex_address() -> String { format!("codex:{SESSION}") }

    fn resolve(address: &str, scope: &Scope, rows: &[Value]) -> Result<Recipient, RoutingError> {
        recipient(
            &Address::try_from(address).unwrap(),
            scope,
            fixture::staff_rows(rows),
            &fixture::settings(),
        )
    }

    #[test]
    fn a_conversation_uses_its_route_and_a_staff_member_uses_its_mailbox() {
        let mut settings = fixture::settings();
        for (row, service) in [
            (fixture::row(&json!({})), MailService::Old),
            (
                fixture::row(&json!({"mailbox": "cargo-courier"})),
                MailService::Courier,
            ),
        ] {
            let rows = [row];
            assert_eq!(
                resolve(STAFF_ADDRESS, &Scope::Here, &rows)
                    .unwrap()
                    .mail_service,
                service
            );
            let address = Address::try_from(claude_address().as_str()).unwrap();
            for (route, expected) in [
                (RouteState::On, MailService::Courier),
                (RouteState::Off, MailService::Old),
            ] {
                settings.routes.claude = route;
                let found = recipient(
                    &address,
                    &Scope::Here,
                    fixture::staff_rows(&rows),
                    &settings,
                )
                .unwrap();
                assert_eq!(found.mail_service, expected);
            }
        }
        assert_eq!(
            resolve(&claude_address(), &Scope::Here, &[])
                .unwrap()
                .mail_service,
            MailService::NotRecorded
        );
    }

    #[test]
    fn a_name_and_a_staff_id_bind_to_the_staff_member() {
        for address in [NAME, STAFF_ADDRESS] {
            let recipient = resolve(address, &Scope::Any, &[fixture::row(&json!({}))]).unwrap();
            assert_eq!(recipient.mailbox.to_string(), format!("staff-{STAFF_ID}"));
            assert_eq!(
                recipient.current,
                CurrentConversation::Known(NativeId::Claude(SESSION.to_owned()))
            );
            let native_id = NativeId::Claude(SESSION.to_owned());
            assert_eq!(
                recipient.destination(),
                CurrentDestination::Known(Destination::new(native_id, &recipient.bound))
            );
            assert_eq!(
                recipient.machine,
                RecipientMachine::Recorded(machine(SERVER))
            );
        }
        let new = fixture::row(&json!({ "current_session": "" }));
        let recipient = resolve(NAME, &Scope::Any, &[new]).unwrap();
        assert_eq!(recipient.current, CurrentConversation::None);
        assert_eq!(recipient.destination(), CurrentDestination::None);
    }

    #[test]
    fn a_conversation_keeps_its_own_mailbox() {
        let rows = [fixture::row(&json!({ "worktree": { "machine": LAPTOP } }))];
        let member = resolve(&claude_address(), &Scope::Any, &rows).unwrap();
        assert_eq!(member.mailbox.to_string(), format!("session-{SESSION}"));
        assert_eq!(member.role, RecipientRole::Director);
        assert_eq!(member.machine, RecipientMachine::Recorded(machine(LAPTOP)));

        let other = resolve(&codex_address(), &Scope::Machine(machine("book")), &[]).unwrap();
        assert_eq!(other.mailbox.to_string(), format!("codex-{SESSION}"));
        assert_eq!(other.family, Family::Codex);
        assert_eq!(other.machine, RecipientMachine::Assumed(machine(LAPTOP)));
        assert_eq!(other.quiet_period, QuietPeriod::None);
        assert_eq!(other.hold, Hold::Active);

        let line = serde_json::to_value(&other).unwrap();
        assert_eq!(line.get("machine"), None);
        assert_eq!(line["assumed_machine"], LAPTOP);
    }

    #[test]
    fn a_member_of_the_other_family_says_nothing_about_a_conversation() {
        let alone = resolve(&codex_address(), &Scope::Any, &[]).unwrap();
        for changes in [
            json!({ "worktree": { "machine": LAPTOP }, "paused": { "since": "" } }),
            json!({ "kind": "worker" }),
        ] {
            let member = fixture::row(&changes);
            let recipient =
                resolve(&codex_address(), &Scope::Any, slice::from_ref(&member)).unwrap();
            assert_eq!(recipient, alone, "{changes}");

            let codex = fixture::row(&json!({ "id": SECOND_ID, "family": "codex" }));
            let recipient = resolve(&codex_address(), &Scope::Any, &[member, codex]).unwrap();
            assert_eq!(recipient.role, RecipientRole::Director, "{changes}");
        }

        let no_family = fixture::row(&json!({ "home": null }));
        let recipient = resolve(&codex_address(), &Scope::Any, &[no_family]).unwrap();
        assert_eq!(recipient.role, RecipientRole::Director);
    }

    #[test]
    fn a_recipient_needs_no_generation() {
        for value in [json!(null), json!(0), json!("4")] {
            let row = fixture::row(&json!({ "delivery_generation": value }));
            assert!(resolve(NAME, &Scope::Any, &[row]).is_ok(), "{value}");
        }
    }

    #[test]
    fn the_kind_gives_the_role_and_the_quiet_period() {
        let quiet = fixture::settings().quiet;
        let producer = QuietPeriod::Minutes(quiet.producer_minutes);
        let session = QuietPeriod::Minutes(quiet.session_minutes);
        for (kind, role, quiet_period) in [
            ("producer", RecipientRole::Director, producer),
            ("test_producer", RecipientRole::Director, producer),
            ("showrunner", RecipientRole::Director, session),
            ("test_unit", RecipientRole::Director, session),
            ("session", RecipientRole::Other, QuietPeriod::None),
            ("later", RecipientRole::Other, QuietPeriod::None),
        ] {
            let rows = [fixture::row(&json!({ "kind": kind }))];
            let recipient = resolve(NAME, &Scope::Any, &rows).unwrap();
            assert_eq!(recipient.role, role, "{kind}");
            assert_eq!(recipient.quiet_period, quiet_period, "{kind}");
        }
    }

    #[test]
    fn an_end_comes_before_a_pause() {
        let mark = json!({ "since": "", "by": "", "why": "" });
        for (changes, hold) in [
            (json!({}), Hold::Active),
            (json!({ "paused": mark }), Hold::Paused),
            (json!({ "paused": mark, "exited": mark }), Hold::Exited),
            (json!({ "paused": null }), Hold::Active),
        ] {
            let recipient = resolve(NAME, &Scope::Any, &[fixture::row(&changes)]).unwrap();
            assert_eq!(recipient.hold, hold, "{changes}");
        }
    }

    #[test]
    fn the_row_gives_the_family_and_the_machine() {
        let laptop = json!({ "machine": LAPTOP, "path": "/w" });
        let server = json!({ "machine": SERVER, "path": "/w" });
        for (changes, family, name) in [
            (json!({ "home": "/home/a/.codex2" }), Family::Codex, SERVER),
            (
                json!({ "family": "codex", "worktree": laptop }),
                Family::Codex,
                LAPTOP,
            ),
            (
                json!({ "launch_folder": server, "worktree": laptop }),
                Family::Claude,
                SERVER,
            ),
            (
                json!({ "worktree": {}, "doc": laptop }),
                Family::Claude,
                LAPTOP,
            ),
        ] {
            let recipient = resolve(NAME, &Scope::Any, &[fixture::row(&changes)]).unwrap();
            assert_eq!(recipient.family, family, "{changes}");
            assert_eq!(recipient.machine(), &machine(name), "{changes}");
        }
    }

    #[test]
    fn a_missing_fact_is_an_error() {
        for changes in [json!({ "home": null }), json!({ "home": "/home/a/other" })] {
            assert_eq!(
                resolve(NAME, &Scope::Any, &[fixture::row(&changes)])
                    .unwrap_err()
                    .to_string(),
                format!("the staff record gives no agent family for `{STAFF_ID}`")
            );
        }
        for changes in [
            json!({ "worktree": null }),
            json!({ "worktree": { "machine": "third" } }),
        ] {
            assert!(matches!(
                resolve(NAME, &Scope::Any, &[fixture::row(&changes)]),
                Err(RoutingError::NoMachine(_))
            ));
        }
        assert!(matches!(
            resolve(NAME, &Scope::Any, &[]),
            Err(RoutingError::Unknown(_))
        ));
    }

    #[test]
    fn a_recipient_on_another_machine_is_refused() {
        let rows = [fixture::row(&json!({}))];
        for scope in [Scope::Here, Scope::Machine(machine("box"))] {
            assert!(resolve(NAME, &scope, &rows).is_ok());
        }
        assert!(matches!(
            resolve(NAME, &Scope::Machine(machine(LAPTOP)), &rows),
            Err(RoutingError::OtherMachine { .. })
        ));
        assert!(matches!(
            resolve(NAME, &Scope::Machine(machine("third")), &rows),
            Err(RoutingError::UnknownMachine(_))
        ));
    }

    #[test]
    fn a_worker_is_refused_in_each_address_form() {
        for kind in ["worker", "test_worker"] {
            for address in [NAME, STAFF_ADDRESS, &claude_address()] {
                assert!(matches!(
                    resolve(
                        address,
                        &Scope::Any,
                        &[fixture::row(&json!({ "kind": kind }))]
                    ),
                    Err(RoutingError::Worker(_))
                ));
            }
        }
    }

    #[test]
    fn two_rows_are_never_a_choice() {
        let rows = [
            fixture::row(&json!({})),
            fixture::row(&json!({ "id": SECOND_ID, "kind": "worker" })),
        ];
        let error = resolve(NAME, &Scope::Any, &rows).unwrap_err();
        assert_eq!(
            error.to_string(),
            "`builder` is more than one staff member, for example \
             staff:s00000000001 (unit), staff:s00000000002 (worker)"
        );
    }
}
