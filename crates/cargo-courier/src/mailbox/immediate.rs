//! The delivery of one stored message in the process that stored it.

use std::cell::Cell;

use super::Mailbox;
use super::arming;
use super::claim::ClaimError;
use super::delivery;
use super::delivery::Delivered;
use super::delivery::DeliveryContext;
use super::delivery::DeliveryError;
use super::delivery::Mail;
use super::delivery::ReadRecipient;
use super::delivery::SlotUse;
use super::settlement;
use super::support;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::config::Settings;
use crate::identity::Priority;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::transport::Transport;
use crate::wake::pass;
use crate::wake::slots::Slots;
use crate::wake::timer::Timers;

/// Submits one stored message now, one time. Without a proof, a pass at once arms the later checks
/// and the next attempt. After an error in a step before the delivery, the wake that the admission
/// left remains, and its pass delivers the message.
pub(crate) fn deliver_now(
    message: &StoredMessage,
    transport: &dyn Transport,
    read_recipient: &ReadRecipient<'_>,
    now: Timestamp,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    let timers = Timers::from_path(settings.machines.timer_place())?;
    let slots = Slots::open().map_err(DeliveryError::Slot)?;
    let Some(mailbox) = Mailbox::existing(&super::root()?, &message.mailbox(), budget)? else {
        return Err(ClaimError::NotWaiting(message.id).into());
    };
    let slot_use = Cell::default();
    let context = DeliveryContext {
        mailbox: &mailbox,
        transport,
        read_recipient,
        slots: &slots,
        slot_use: &slot_use,
        settings,
        now,
    };
    let mail = Mail::Message {
        id:       message.id,
        priority: message.priority,
    };
    let delivered = delivery::deliver(&context, mail, budget);
    if !matches!(delivered, Ok(Delivered::Confirmed)) {
        let budget = &mut settlement::budget_after(budget.deadline, settings);
        // The admission left a wake too, so the message is not lost after an error here.
        support::print_failure(arming::wake_again(&mailbox, now, &timers, settings, budget));
    }
    if slot_use.get() == SlotUse::Held {
        wake_next(&slots, message.priority, budget.deadline, settings);
    }
    delivered
}

/// Wakes the mailbox that waits longest for a slot of `priority`, after a delivery of this process
/// gave its slot back. The delivery can use its budget up to `deadline`, so this has its own. That
/// mailbox also has its own next wake, so an error here stops nothing.
pub(crate) fn wake_next(
    slots: &Slots,
    priority: Priority,
    deadline: Deadline,
    settings: &Settings,
) {
    let timers = Timers::from_path(settings.machines.timer_place());
    let (Ok(root), Ok(timers)) = (super::root(), timers) else {
        return;
    };
    pass::wake_waiting(
        &root,
        slots,
        priority,
        Timestamp::now(),
        &timers,
        settings,
        &mut settlement::budget_after(deadline, settings),
    );
}
