#[cfg(target_os = "linux")]
use crate::cli::output;
use crate::identity::Priority;
#[cfg(target_os = "linux")]
use crate::outcome;
use crate::routing::StaffRow;
#[cfg(target_os = "linux")]
use crate::wait;
#[cfg(target_os = "linux")]
use crate::wait::RecipientState;

const NOT_LIVE: &str = ", not live";

#[cfg(target_os = "linux")]
pub(super) fn suffix(
    recipient: &StaffRow,
    priority: Priority,
    due_ms: u64,
    seconds: u64,
) -> &'static str {
    let name = &recipient.name;
    match wait::notify(
        &recipient.id,
        &recipient.codex_account(),
        priority,
        due_ms,
        seconds,
    ) {
        Ok(RecipientState::Live) => "",
        Ok(RecipientState::LiveUnrecorded(error)) => {
            output::error(outcome::one_line(&format!(
                "cannot record the signal for {name}: {error:#}"
            )));
            ""
        },
        Ok(RecipientState::NotLive) => NOT_LIVE,
        Err(error) => {
            output::error(outcome::one_line(&format!(
                "cannot signal {name}: {error:#}"
            )));
            NOT_LIVE
        },
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) const fn suffix(_: &StaffRow, _: Priority, _: u64, _: u64) -> &'static str { NOT_LIVE }
