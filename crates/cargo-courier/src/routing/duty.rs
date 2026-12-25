//! The holder of a duty.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::num::NonZeroU64;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::constants::CLAUDE_DELIVERY;
use super::constants::CODEX_DELIVERY;
use super::error::RoutingError;
use super::staff_index;
use super::staff_index::IndexKey;
use super::staff_row::StaffRow;
use crate::budget::Budget;
use crate::config::MachineSettings;
use crate::config::Settings;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::Hold;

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
    staff_id:           StaffId,
    /// The current conversation, with its family.
    pub(crate) session: NativeId,
    pub(crate) machine: MachineName,
    /// A change of this number stops a submission that started before the change.
    generation:         NonZeroU64,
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
    let row = StaffRow::only(duty.name(), rows)?.ok_or(RoutingError::NoHolder(duty))?;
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

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use serde_json::Value;
    use serde_json::json;

    use super::CLAUDE_DELIVERY;
    use super::CODEX_DELIVERY;
    use super::Duty;
    use super::DutyHolder;
    use super::RoutingError;
    use super::holder;
    use crate::routing::fixture;
    use crate::routing::fixture::SECOND_ID;
    use crate::routing::fixture::SESSION;
    use crate::routing::fixture::STAFF_ID;
    use crate::shared_fixture::SERVER;

    fn hold_duty(duty: Duty, rows: &[Value]) -> Result<DutyHolder, RoutingError> {
        holder(
            duty,
            fixture::staff_rows(rows),
            &fixture::settings().machines,
        )
    }

    #[test]
    fn a_duty_has_one_holder_with_its_session_and_generation() {
        let claude = hold_duty(Duty::ClaudeDelivery, &[fixture::row(&json!({}))]).unwrap();
        assert_eq!(claude.staff_id.to_string(), STAFF_ID);
        assert_eq!(claude.session.to_string(), format!("session:{SESSION}"));
        assert_eq!(claude.machine, fixture::machine(SERVER));
        assert_eq!(claude.generation.get(), 4);

        let codex = fixture::row(&json!({ "family": "codex" }));
        let codex = hold_duty(Duty::CodexDelivery, &[codex]).unwrap();
        assert_eq!(codex.session.to_string(), format!("codex:{SESSION}"));
    }

    #[test]
    fn a_holder_without_a_valid_generation_is_refused() {
        for value in [json!(null), json!(0), json!(-1), json!(1.5), json!("4")] {
            let row = fixture::row(&json!({ "delivery_generation": value }));
            assert_eq!(
                hold_duty(Duty::ClaudeDelivery, &[row])
                    .unwrap_err()
                    .to_string(),
                format!("the staff record gives no valid `delivery_generation` for `{STAFF_ID}`"),
                "{value}"
            );
        }
        let mut absent = fixture::row(&json!({}));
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
        let error = |duty, changes| {
            hold_duty(duty, &[fixture::row(&changes)])
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            error(Duty::ClaudeDelivery, json!({ "exited": { "since": "" } })),
            format!("`{STAFF_ID}` holds the duty `{CLAUDE_DELIVERY}` and is `exited`")
        );
        assert_eq!(
            error(Duty::CodexDelivery, json!({})),
            format!(
                "`{STAFF_ID}` holds the duty `{CODEX_DELIVERY}`, but its agent family is claude"
            )
        );
        assert_eq!(
            error(Duty::ClaudeDelivery, json!({ "current_session": "" })),
            format!("the staff record gives no `current_session` for `{STAFF_ID}`")
        );
        assert!(matches!(
            hold_duty(Duty::ClaudeDelivery, &[]),
            Err(RoutingError::NoHolder(Duty::ClaudeDelivery))
        ));
        assert!(matches!(
            hold_duty(
                Duty::ClaudeDelivery,
                &[
                    fixture::row(&json!({})),
                    fixture::row(&json!({ "id": SECOND_ID }))
                ]
            ),
            Err(RoutingError::Ambiguous { .. })
        ));
    }
}
