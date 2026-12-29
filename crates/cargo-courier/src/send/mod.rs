mod body;
mod live;

use crate::cli::arguments::Arguments;
use crate::cli::arguments::Flag;
use crate::cli::arguments::HUMAN;
use crate::cli::arguments::SEND_OPTIONS;
use crate::cli::arguments::TEXT;
use crate::cli::arguments::TO;
use crate::cli::arguments::URGENT;
use crate::cli::output;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::NativeId;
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
use crate::routing::Staff;

pub(crate) fn run(
    args: &Arguments,
    settings: &Settings,
    id: NativeId,
) -> Result<(Outcome, String), Problem> {
    let options = args.read(&SEND_OPTIONS)?;
    options.no_words()?;
    let to = options.required(TO)?;
    let urgent = options.flag(URGENT);
    let staff = Staff::load()?;
    let recipient = staff.recipient(to, settings)?;
    let from = staff.sender(id)?;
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
        Priority::Routine => Delivery::Routine(recipient.delay_ms(settings)),
        Priority::Urgent if options.flag(HUMAN) == Flag::Present => Delivery::Immediate,
        Priority::Urgent => Delivery::Guarded(settings),
    };
    let mailbox = Mailbox::open(&recipient.id)?;
    match mailbox.store(&message, delivery, settings.limits(priority))? {
        StoreResult::Saved(due) => {
            notice::clear_full(&mailbox, priority);
            Ok((
                Outcome::Saved,
                format!(
                    "{} for {}, due {}{}",
                    message.id,
                    recipient.name,
                    settings.zone.due(due),
                    live::suffix(recipient, priority, due, settings.signal_seconds)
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
