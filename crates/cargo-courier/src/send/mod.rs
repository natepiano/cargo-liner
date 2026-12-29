mod body;

use crate::cli::arguments::Arguments;
use crate::cli::arguments::SEND_OPTIONS;
use crate::cli::arguments::TEXT;
use crate::cli::arguments::TO;
use crate::cli::arguments::URGENT;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::NativeId;
use crate::mailbox::Mailbox;
use crate::message;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome::Problem;
use crate::routing::Staff;

pub(crate) fn run(args: &Arguments, settings: &Settings, id: NativeId) -> Result<String, Problem> {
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
    let detail = format!(
        "{} for {}, due {}",
        message.id,
        recipient.name,
        message.sent_at.to_minute(&settings.zone)
    );
    let mailbox = Mailbox::open(&recipient.id)?;
    mailbox.store(
        &message,
        message.sent_at.unix_millis(),
        settings.limits(priority),
    )?;
    Ok(detail)
}
