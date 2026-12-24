//! The recipient of an address and the holder of a duty.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::num::NonZeroU64;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::command;
use super::constants::CLAUDE_DELIVERY;
use super::constants::CODEX_DELIVERY;
use super::constants::WORKER;
use super::error::RoutingError;
use super::staff_index;
use super::staff_index::IndexKey;
use super::staff_row::StaffRow;
use crate::address::Address;
use crate::budget::Budget;
use crate::config::MachineSettings;
use crate::config::Settings;
use crate::constants;
use crate::constants::STAFF_PREFIX;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::BoundRecipient;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::RecipientRole;

/// Where the crate looks for a recipient.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Any,
    Here,
    Machine(MachineName),
}

/// The one mailbox that an address names, with the facts that decide the delivery.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Recipient {
    pub(crate) mailbox:      MailboxId,
    pub(crate) bound:        BoundRecipient,
    pub(crate) family:       Family,
    pub(crate) machine:      MachineName,
    role:                    RecipientRole,
    pub(crate) hold:         Hold,
    pub(crate) quiet_period: QuietPeriod,
    /// The current conversation. A staff member can have none.
    pub(crate) current:      Option<NativeId>,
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

/// Finds a recipient on this machine for a request of another machine. An index that does not fit
/// the staff record is built again one time, because the sender cannot do that.
pub(crate) fn resolve_here(
    address: &Address,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Recipient, RoutingError> {
    match resolve_recipient(address, &Scope::Here, settings, budget) {
        Err(RoutingError::NoIndex | RoutingError::StaleIndex) => {
            command::build_index()?;
            resolve_recipient(address, &Scope::Here, settings, budget)
        },
        result => result,
    }
}

/// Selects the recipient from `rows`, the staff rows that the key of `address` finds.
fn recipient(
    address: &Address,
    scope: &Scope,
    rows: Vec<StaffRow>,
    settings: &Settings,
) -> Result<Recipient, RoutingError> {
    let row = only(&address.to_string(), rows)?;
    if let Some(worker) = row.as_ref().filter(|row| row.base_kind() == WORKER) {
        return Err(RoutingError::Worker(worker.id.clone()));
    }
    let machines = &settings.machines;
    let recipient = match (address, row) {
        (Address::Conversation(native_id), row) => {
            conversation(native_id, row.as_ref(), scope, settings)?
        },
        (Address::Name(_) | Address::Staff(_), Some(row)) => {
            let current = row.native_id()?;
            Recipient {
                mailbox: MailboxId::Staff(row.id.clone()),
                bound: BoundRecipient::Staff {
                    staff_id: row.id.clone(),
                },
                family: row.family()?,
                machine: row.machine(machines)?,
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
        Scope::Here | Scope::Machine(_) if *selected(scope, machines)? != recipient.machine => {
            Err(RoutingError::OtherMachine {
                address: address.to_string(),
                machine: recipient.machine,
            })
        },
        _ => Ok(recipient),
    }
}

/// A conversation keeps its own mailbox, also when it belongs to a staff member. With no staff
/// row, it is on the machine of `scope`.
fn conversation(
    native_id: &NativeId,
    row: Option<&StaffRow>,
    scope: &Scope,
    settings: &Settings,
) -> Result<Recipient, RoutingError> {
    let machines = &settings.machines;
    Ok(Recipient {
        mailbox:      MailboxId::Conversation(native_id.clone()),
        bound:        BoundRecipient::Conversation {
            native_id: native_id.clone(),
        },
        family:       native_id.family(),
        machine:      row.map_or_else(
            || selected(scope, machines).cloned(),
            |row| row.machine(machines),
        )?,
        role:         row.map_or(RecipientRole::Other, StaffRow::role),
        hold:         row.map_or(Hold::Active, StaffRow::hold),
        quiet_period: row.map_or(QuietPeriod::None, |row| row.quiet_period(&settings.quiet)),
        current:      Some(native_id.clone()),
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

/// The delivery of the messages for one agent family. One staff member holds each duty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Duty {
    ClaudeDelivery,
    #[cfg_attr(not(test), expect(dead_code, reason = "first user: the Codex route"))]
    CodexDelivery,
}

impl Duty {
    const fn name(self) -> &'static str {
        match self {
            Self::ClaudeDelivery => CLAUDE_DELIVERY,
            Self::CodexDelivery => CODEX_DELIVERY,
        }
    }

    const fn family(self) -> Family {
        match self {
            Self::ClaudeDelivery => Family::Claude,
            Self::CodexDelivery => Family::Codex,
        }
    }
}

impl Display for Duty {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(self.name()) }
}

/// The one staff member that delivers the messages of a family.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DutyHolder {
    staff_id:              StaffId,
    /// The current conversation, with its family.
    pub(crate) session:    NativeId,
    pub(crate) machine:    MachineName,
    /// An endpoint of the holder with a different number is stale.
    pub(crate) generation: NonZeroU64,
}

/// Finds the holder of `duty` through the index of the staff record `staff`.
pub(crate) fn duty_holder(
    duty: Duty,
    staff: &Path,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<DutyHolder, RoutingError> {
    let key = IndexKey::Duty(duty.name().to_owned());
    holder(
        duty,
        staff_index::lookup(staff, &key, budget)?,
        &settings.machines,
    )
}

/// Selects the holder of `duty` from the staff rows that the duty finds.
fn holder(
    duty: Duty,
    rows: Vec<StaffRow>,
    machines: &MachineSettings,
) -> Result<DutyHolder, RoutingError> {
    let row = only(duty.name(), rows)?.ok_or(RoutingError::NoHolder(duty))?;
    if row.hold() == Hold::Exited {
        return Err(RoutingError::ExitedHolder {
            duty,
            staff_id: row.id,
        });
    }
    let family = row.family()?;
    if family != duty.family() {
        return Err(RoutingError::WrongFamily {
            duty,
            staff_id: row.id,
            family,
        });
    }
    Ok(DutyHolder {
        session:    row
            .native_id()?
            .ok_or_else(|| RoutingError::NoSession(row.id.clone()))?,
        machine:    row.machine(machines)?,
        generation: row.delivery_generation()?,
        staff_id:   row.id,
    })
}

/// The one row of `rows`. More than one row makes `key` ambiguous.
pub(super) fn only(key: &str, mut rows: Vec<StaffRow>) -> Result<Option<StaffRow>, RoutingError> {
    if rows.len() > 1 {
        return Err(RoutingError::Ambiguous {
            key:        key.to_owned(),
            candidates: rows
                .iter()
                .map(|row| format!("{STAFF_PREFIX}{} ({})", row.id, row.kind))
                .collect(),
        });
    }
    Ok(rows.pop())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::Duty;
    use super::DutyHolder;
    use super::Recipient;
    use super::RoutingError;
    use super::Scope;
    use super::StaffRow;
    use super::holder;
    use super::recipient;
    use crate::address::Address;
    use crate::config::Settings;
    use crate::identity::Family;
    use crate::identity::MachineName;
    use crate::message::Hold;
    use crate::message::QuietPeriod;
    use crate::message::RecipientRole;

    /// Settings with the machines `server`, which is this one, and `laptop`.
    fn settings() -> Settings {
        let folder = TempDir::new().unwrap();
        fs::write(
            folder.path().join("machines.conf"),
            "aliases=server laptop\nserver.platform=linux\nserver.hosts=box\n\
             laptop.platform=darwin\nlaptop.hosts=book\n",
        )
        .unwrap();
        let mut settings = Settings::load(folder.path());
        settings.machines.this = Some(machine("server"));
        settings
    }

    fn machine(name: &str) -> MachineName { MachineName::try_from(name).unwrap() }

    /// One unit with the values of `changes` in place of its own. `null` removes a value.
    fn row(changes: &Value) -> Value {
        let mut row = json!({
            "id": "s00000000001",
            "kind": "unit",
            "name": "builder",
            "current_session": "c-1",
            "home": "/home/a/.claude3",
            "worktree": { "machine": "server", "path": "/w" },
            "duties": ["claude-delivery"],
            "delivery_generation": 4,
        });
        for (key, value) in changes.as_object().unwrap() {
            row[key] = value.clone();
        }
        row
    }

    fn staff_rows(rows: &[Value]) -> Vec<StaffRow> {
        rows.iter()
            .map(|row| serde_json::from_str(&row.to_string()).unwrap())
            .collect()
    }

    fn resolve(address: &str, scope: &Scope, rows: &[Value]) -> Result<Recipient, RoutingError> {
        recipient(
            &Address::try_from(address).unwrap(),
            scope,
            staff_rows(rows),
            &settings(),
        )
    }

    #[test]
    fn a_name_and_a_staff_id_bind_to_the_staff_member() {
        for address in ["builder", "staff:s00000000001"] {
            let recipient = resolve(address, &Scope::Any, &[row(&json!({}))]).unwrap();
            assert_eq!(recipient.mailbox.to_string(), "staff-s00000000001");
            assert_eq!(recipient.current.unwrap().to_string(), "session:c-1");
            assert_eq!(recipient.machine, machine("server"));
        }
        let new = row(&json!({ "current_session": "" }));
        assert_eq!(
            resolve("builder", &Scope::Any, &[new]).unwrap().current,
            None
        );
    }

    #[test]
    fn a_conversation_keeps_its_own_mailbox() {
        let rows = [row(&json!({ "worktree": { "machine": "laptop" } }))];
        let member = resolve("session:c-1", &Scope::Any, &rows).unwrap();
        assert_eq!(member.mailbox.to_string(), "session-c-1");
        assert_eq!(member.role, RecipientRole::Director);
        assert_eq!(member.machine, machine("laptop"));

        let other = resolve("codex:c-1", &Scope::Machine(machine("book")), &[]).unwrap();
        assert_eq!(other.mailbox.to_string(), "codex-c-1");
        assert_eq!(other.family, Family::Codex);
        assert_eq!(other.machine, machine("laptop"));
        assert_eq!(other.quiet_period, QuietPeriod::None);
        assert_eq!(other.hold, Hold::Active);
    }

    #[test]
    fn the_kind_gives_the_role_and_the_quiet_period() {
        let quiet = settings().quiet;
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
            let rows = [row(&json!({ "kind": kind }))];
            let recipient = resolve("builder", &Scope::Any, &rows).unwrap();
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
            let recipient = resolve("builder", &Scope::Any, &[row(&changes)]).unwrap();
            assert_eq!(recipient.hold, hold, "{changes}");
        }
    }

    #[test]
    fn the_row_gives_the_family_and_the_machine() {
        let laptop = json!({ "machine": "laptop", "path": "/w" });
        let server = json!({ "machine": "server", "path": "/w" });
        for (changes, family, name) in [
            (
                json!({ "home": "/home/a/.codex2" }),
                Family::Codex,
                "server",
            ),
            (
                json!({ "family": "codex", "worktree": laptop }),
                Family::Codex,
                "laptop",
            ),
            (
                json!({ "launch_folder": server, "worktree": laptop }),
                Family::Claude,
                "server",
            ),
            (
                json!({ "worktree": {}, "doc": laptop }),
                Family::Claude,
                "laptop",
            ),
        ] {
            let recipient = resolve("builder", &Scope::Any, &[row(&changes)]).unwrap();
            assert_eq!(recipient.family, family, "{changes}");
            assert_eq!(recipient.machine, machine(name), "{changes}");
        }
    }

    #[test]
    fn a_missing_fact_is_an_error() {
        for changes in [json!({ "home": null }), json!({ "home": "/home/a/other" })] {
            assert_eq!(
                resolve("builder", &Scope::Any, &[row(&changes)])
                    .unwrap_err()
                    .to_string(),
                "the staff record gives no agent family for `s00000000001`"
            );
        }
        for changes in [
            json!({ "worktree": null }),
            json!({ "worktree": { "machine": "third" } }),
        ] {
            assert!(matches!(
                resolve("builder", &Scope::Any, &[row(&changes)]),
                Err(RoutingError::NoMachine(_))
            ));
        }
        assert!(matches!(
            resolve("builder", &Scope::Any, &[]),
            Err(RoutingError::Unknown(_))
        ));
    }

    #[test]
    fn a_recipient_on_another_machine_is_refused() {
        let rows = [row(&json!({}))];
        for scope in [Scope::Here, Scope::Machine(machine("box"))] {
            assert!(resolve("builder", &scope, &rows).is_ok());
        }
        assert!(matches!(
            resolve("builder", &Scope::Machine(machine("laptop")), &rows),
            Err(RoutingError::OtherMachine { .. })
        ));
        assert!(matches!(
            resolve("builder", &Scope::Machine(machine("third")), &rows),
            Err(RoutingError::UnknownMachine(_))
        ));
    }

    #[test]
    fn a_worker_is_refused_in_each_address_form() {
        for kind in ["worker", "test_worker"] {
            for address in ["builder", "staff:s00000000001", "session:c-1"] {
                assert!(matches!(
                    resolve(address, &Scope::Any, &[row(&json!({ "kind": kind }))]),
                    Err(RoutingError::Worker(_))
                ));
            }
        }
    }

    #[test]
    fn two_rows_are_never_a_choice() {
        let rows = [
            row(&json!({})),
            row(&json!({ "id": "s00000000002", "kind": "worker" })),
        ];
        let error = resolve("builder", &Scope::Any, &rows).unwrap_err();
        assert_eq!(
            error.to_string(),
            "`builder` is more than one staff member, for example \
             staff:s00000000001 (unit), staff:s00000000002 (worker)"
        );
    }

    fn hold_duty(duty: Duty, rows: &[Value]) -> Result<DutyHolder, RoutingError> {
        holder(duty, staff_rows(rows), &settings().machines)
    }

    #[test]
    fn a_duty_has_one_holder_with_its_session_and_generation() {
        let claude = hold_duty(Duty::ClaudeDelivery, &[row(&json!({}))]).unwrap();
        assert_eq!(claude.staff_id.to_string(), "s00000000001");
        assert_eq!(claude.session.to_string(), "session:c-1");
        assert_eq!(claude.machine, machine("server"));
        assert_eq!(claude.generation.get(), 4);

        let codex = row(&json!({ "family": "codex" }));
        let codex = hold_duty(Duty::CodexDelivery, &[codex]).unwrap();
        assert_eq!(codex.session.to_string(), "codex:c-1");
    }

    #[test]
    fn a_holder_without_a_valid_generation_is_refused() {
        for value in [json!(null), json!(0), json!(-1), json!(1.5), json!("4")] {
            let row = row(&json!({ "delivery_generation": value }));
            assert!(resolve("builder", &Scope::Any, std::slice::from_ref(&row)).is_ok());
            assert_eq!(
                hold_duty(Duty::ClaudeDelivery, &[row])
                    .unwrap_err()
                    .to_string(),
                "the staff record gives no valid `delivery_generation` for `s00000000001`",
                "{value}"
            );
        }
        let mut absent = row(&json!({}));
        absent
            .as_object_mut()
            .unwrap()
            .remove("delivery_generation");
        assert!(matches!(
            hold_duty(Duty::ClaudeDelivery, &[absent]),
            Err(RoutingError::NoGeneration(_))
        ));
    }

    #[test]
    fn a_holder_that_cannot_deliver_is_refused() {
        let error = |duty, changes| hold_duty(duty, &[row(&changes)]).unwrap_err().to_string();
        assert_eq!(
            error(Duty::ClaudeDelivery, json!({ "exited": { "since": "" } })),
            "`s00000000001` holds the duty `claude-delivery` and is `exited`"
        );
        assert_eq!(
            error(Duty::CodexDelivery, json!({})),
            "`s00000000001` holds the duty `codex-delivery`, but its agent family is claude"
        );
        assert_eq!(
            error(Duty::ClaudeDelivery, json!({ "current_session": "" })),
            "the staff record gives no `current_session` for `s00000000001`"
        );
        assert!(matches!(
            hold_duty(Duty::ClaudeDelivery, &[]),
            Err(RoutingError::NoHolder(Duty::ClaudeDelivery))
        ));
        assert!(matches!(
            hold_duty(
                Duty::ClaudeDelivery,
                &[row(&json!({})), row(&json!({ "id": "s00000000002" }))]
            ),
            Err(RoutingError::Ambiguous { .. })
        ));
    }
}
