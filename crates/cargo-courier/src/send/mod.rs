mod body;
mod live;

use crate::cli::arguments::Flag;
use crate::cli::arguments::HUMAN;
use crate::cli::arguments::ReadArguments;
use crate::cli::arguments::TEXT;
use crate::cli::arguments::TO;
use crate::cli::arguments::URGENT;
use crate::cli::output;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox::Delivery;
use crate::mailbox::Mailbox;
use crate::mailbox::StoreResult;
use crate::message;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::notice;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::routing::AmbiguousAgent;
use crate::routing::Caller;
use crate::routing::Staff;

pub(crate) fn run(
    options: &ReadArguments,
    settings: &Settings,
    caller: &Caller,
) -> Result<(Outcome, String), Problem> {
    let to = options.required(TO)?;
    let urgent = options.flag(URGENT);
    let staff = Staff::load()?;
    let from = caller.sender(&staff, AmbiguousAgent::Refuse)?;
    let recipient = staff.recipient(to, settings, caller)?;
    let body = body::read(options.value(TEXT)?, settings.body_bytes)?;
    let priority = message::priority(urgent, &body, recipient.role());
    let message = StoredMessage {
        id: MessageId::new(),
        from,
        to: to.to_owned(),
        recipient: recipient.id.clone(),
        sent_at: Timestamp::now(),
        priority,
        body,
    };
    let delivery = match priority {
        Priority::Routine if recipient.is_worker() => Delivery::Immediate,
        Priority::Routine => Delivery::Routine(recipient.delay_ms(settings)),
        Priority::Urgent if options.flag(HUMAN) == Flag::Present => Delivery::Immediate,
        Priority::Urgent => Delivery::Guarded(settings),
    };
    let mailbox = Mailbox::open(&recipient.id)?;
    match mailbox.store(&message, delivery, settings.limits(priority))? {
        StoreResult::Saved(due) => {
            notice::clear_full(&mailbox, priority);
            let suffix = if recipient.is_worker() {
                live::worker_suffix(&mailbox, &staff, recipient, settings, &message)
            } else {
                live::suffix(recipient, priority, due, settings.signal_seconds)
            };
            Ok((
                Outcome::Saved,
                format!(
                    "{} for {}, due {}{suffix}",
                    message.id,
                    recipient.name,
                    settings.zone.due(due)
                ),
            ))
        },
        StoreResult::Held => Ok((Outcome::Held, outcome::held(&recipient.name, settings))),
        StoreResult::Full(limit) => {
            let detail = format!(
                "the {priority} mailbox for {} ({}) is full ({limit})",
                recipient.name, recipient.id
            );
            if let Err(error) = notice::full(&mailbox, &staff, settings, &message, &detail) {
                output::error(outcome::one_line(&format!(
                    "cannot store the full mailbox notice: {error}"
                )));
            }
            Err(Problem::Refused(detail))
        },
    }
}
