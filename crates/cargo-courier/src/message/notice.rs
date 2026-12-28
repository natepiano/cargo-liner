//! The two texts that a recipient reads. Each one shows the original sender of each message.

use super::ReplyAddress;
use super::Sender;
use super::SenderIdentity;
use super::SenderKey;
use super::StoredMessage;
use super::UnavailableReason;
use super::constants::DELIVERY_LABEL;
use super::constants::ENTRY_INDENT;
use super::constants::LINE_LABELS;
use super::constants::LINE_QUOTE;
use super::constants::NATIVE_ID_LABEL;
use super::constants::REPLY_LABEL;
use super::constants::SENDER_LABEL;
use super::constants::SENT_LABEL;
use super::constants::UNAVAILABLE;
use super::urgency;
use crate::constants::LINE_BREAKS;
use crate::identity::DeliveryId;
use crate::outcome;
use crate::zone::Zone;

/// The text of one message. The first line of the body is the first line of the text.
pub(crate) fn single(message: &StoredMessage, delivery: DeliveryId, zone: &Zone) -> String {
    let mut lines = body_lines(message);
    lines.splice(1..1, [sender_lines(message), sent_line(message, zone)]);
    format!("{}\n\n{DELIVERY_LABEL} {delivery}", lines.join("\n"))
}

/// The text of several messages, by time and then by ID.
pub(crate) fn grouped(messages: &[StoredMessage], delivery: DeliveryId, zone: &Zone) -> String {
    let mut messages: Vec<_> = messages.iter().collect();
    messages.sort_by_key(|message| (message.sent_at, message.id));
    let entries: Vec<_> = (1..)
        .zip(&messages)
        .map(|(number, message)| entry(number, message, zone))
        .collect();
    format!(
        "Grouped messages: {} from {}\n\n{}\n\n{DELIVERY_LABEL} {delivery}",
        messages.len(),
        sender_names(&messages).join(", "),
        entries.join("\n\n")
    )
}

/// Reads the delivery ID from the final line of a single or grouped notice.
pub(crate) fn delivery_id(text: &str) -> Option<&str> {
    let (_, line) = text.rsplit_once("\n\n")?;
    line.strip_prefix(DELIVERY_LABEL)?.strip_prefix(' ')
}

/// The bytes of the `grouped` text. Each delivery ID has the same length.
pub(crate) fn grouped_bytes(messages: &[StoredMessage], zone: &Zone) -> u64 {
    grouped(messages, DeliveryId::new(), zone).len() as u64
}

/// The name of each sender one time, in the order of `messages`. The conversation tells the senders
/// that have the same name apart.
fn sender_names(messages: &[&StoredMessage]) -> Vec<String> {
    let mut senders = Vec::new();
    for message in messages {
        let sender = (one_line(&message.from.name), SenderKey::from(*message));
        if !senders.iter().any(|(known, _)| *known == sender) {
            senders.push((sender, &message.from));
        }
    }
    senders
        .iter()
        .map(|((name, _), sender)| {
            let same_name = senders.iter().filter(|((other, _), _)| other == name);
            if same_name.count() > 1 {
                format!("{name} ({})", native_id_text(sender))
            } else {
                name.clone()
            }
        })
        .collect()
}

/// The lines that name the original sender and the address of a reply.
fn sender_lines(message: &StoredMessage) -> String {
    [
        native_id_line(&message.from),
        format!("{SENDER_LABEL} {}", one_line(&message.from.name)),
        reply_line(message),
    ]
    .join("\n")
}

fn entry(number: usize, message: &StoredMessage, zone: &Zone) -> String {
    let mut lines = vec![
        format!("{number}. {}", one_line(&message.from.name)),
        sent_line(message, zone),
        native_id_line(&message.from),
        reply_line(message),
    ];
    lines.extend(body_lines(message));
    lines.join(&format!("\n{ENTRY_INDENT}"))
}

fn native_id_line(sender: &Sender) -> String {
    format!("{NATIVE_ID_LABEL} {}", native_id_text(sender))
}

fn native_id_text(sender: &Sender) -> String {
    match &sender.identity {
        SenderIdentity::Staff { native_id, .. } | SenderIdentity::Session { native_id } => {
            native_id.to_string()
        },
        SenderIdentity::Unavailable { reason } => {
            format!("{UNAVAILABLE} ({})", reason_text(*reason))
        },
    }
}

const fn reason_text(reason: UnavailableReason) -> &'static str {
    match reason {
        UnavailableReason::NoSession => "the sender has no session",
        UnavailableReason::InvalidSession => "the session ID of the sender is not valid",
        UnavailableReason::RecordUnreadable => "the sender record is unreadable",
        UnavailableReason::ServiceNotice => "the delivery service wrote this notice",
    }
}

fn reply_line(message: &StoredMessage) -> String {
    let Some(reply) = &message.reply_route else {
        return format!("{REPLY_LABEL} {UNAVAILABLE}");
    };
    let address = &reply.address;
    match address {
        ReplyAddress::Staff(_) => format!("{REPLY_LABEL} {address}"),
        ReplyAddress::Conversation(_) => {
            format!("{REPLY_LABEL} {address} on {}", reply.machine)
        },
    }
}

fn sent_line(message: &StoredMessage, zone: &Zone) -> String {
    format!("{SENT_LABEL} {}", message.sent_at.to_minute(zone))
}

/// The labelled body, which has at least one line. A line that looks like a line of the notice gets
/// `LINE_QUOTE` before it.
fn body_lines(message: &StoredMessage) -> Vec<String> {
    let body = urgency::labelled(&message.body, message.priority);
    with_one_line_break(&body)
        .split('\n')
        .map(|line| {
            let start = line.trim_start();
            if LINE_LABELS.iter().any(|label| start.starts_with(label)) {
                format!("{LINE_QUOTE}{line}")
            } else {
                line.to_owned()
            }
        })
        .collect()
}

fn one_line(text: &str) -> String { outcome::one_line(&with_one_line_break(text)) }

/// Makes each line break `\n`, so that a reader with another set of breaks sees the same lines.
fn with_one_line_break(text: &str) -> String {
    text.replace("\r\n", "\n").replace(LINE_BREAKS, "\n")
}
