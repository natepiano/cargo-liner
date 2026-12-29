use crate::cli::output;
use crate::config::Settings;
use crate::identity::Priority;
use crate::mailbox::Mailbox;
use crate::message::StoredMessage;
use crate::notice;
use crate::notice::UnreadMail;
use crate::outcome;
use crate::routing::Staff;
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
                "cannot record the signal for {name}: {error}"
            )));
            ""
        },
        Ok(RecipientState::NotLive) => NOT_LIVE,
        Err(error) => {
            output::error(outcome::one_line(&format!("cannot signal {name}: {error}")));
            NOT_LIVE
        },
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) const fn suffix(_: &StaffRow, _: Priority, _: u64, _: u64) -> &'static str { NOT_LIVE }

pub(super) fn worker_suffix(
    mailbox: &Mailbox,
    staff: &Staff,
    worker: &StaffRow,
    settings: &Settings,
    message: &StoredMessage,
) -> &'static str {
    match mailbox.in_turn() {
        Ok(true) => return "",
        Ok(false) => {},
        Err(error) => output::error(error),
    }
    if let Err(error) = notice::unread(mailbox, staff, worker, settings, UnreadMail::Saved(message))
    {
        output::error(outcome::one_line(&format!(
            "cannot store the unread mail notice: {error}"
        )));
    }
    ", not in a turn"
}
