//! Deliver worker mail directly in the hook response.

use serde::Serialize;
use serde_json::json;

use super::event;
use super::event::LoadSettings;
use crate::config::Settings;
use crate::identity::NativeId;
use crate::mailbox::Mailbox;
use crate::notice;
use crate::notice::UnreadMail;
use crate::outcome::Problem;
use crate::read;
use crate::read::DeliveryTarget;
use crate::routing::Staff;
use crate::routing::StaffMatch;
use crate::routing::StaffRow;

#[derive(Clone, Copy, Serialize)]
pub(crate) enum ContextEvent {
    UserPromptSubmit,
    PostToolUse,
    PostToolUseFailure,
}

pub(super) fn tool(
    conversation: &NativeId,
    event: ContextEvent,
    load: LoadSettings,
) -> Result<(), Problem> {
    let staff = Staff::load()?;
    let StaffMatch::Unique(row) = staff.conversation(conversation)? else {
        return Ok(());
    };
    if !row.is_worker() || !Mailbox::has_mail(&row.id)? {
        return Ok(());
    }
    let settings = event::load_settings(load, conversation)?;
    let mailbox = Mailbox::open(&row.id)?;
    deliver(&mailbox, &settings, event)
}

pub(super) fn prompt(
    row: &StaffRow,
    pid: i32,
    settings: Result<Settings, Problem>,
) -> Result<(), Problem> {
    let mailbox = Mailbox::open(&row.id)?;
    mailbox.begin_turn(pid)?;
    deliver(&mailbox, &settings?, ContextEvent::UserPromptSubmit)
}

pub(super) fn stop(
    staff: &Staff,
    row: &StaffRow,
    conversation: NativeId,
    settings: Result<Settings, Problem>,
) -> Result<(), Problem> {
    let mailbox = Mailbox::open(&row.id)?;
    drop(mailbox.end_turn()?);
    let sender = staff.sender(conversation)?;
    let mail = UnreadMail::AtStop(&sender);
    if let Err(error) = notice::unread(&mailbox, staff, row, &settings?, mail) {
        event::report(&error);
    }
    Ok(())
}

fn deliver(mailbox: &Mailbox, settings: &Settings, event: ContextEvent) -> Result<(), Problem> {
    read::deliver(mailbox, settings, DeliveryTarget::Worker(event))
}

pub(crate) fn context(event: ContextEvent, text: &str) -> String {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event,
            "additionalContext": text,
        }
    })
    .to_string()
}
