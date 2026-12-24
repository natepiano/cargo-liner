//! The two texts that a recipient reads. Each one shows the original sender of each message.

use super::ReplyRoute;
use super::Sender;
use super::SenderIdentity;
use super::StoredMessage;
use super::UnavailableReason;
use super::constants::DELIVERY_LABEL;
use super::constants::ENTRY_INDENT;
use super::constants::LINE_BREAKS;
use super::constants::LINE_LABELS;
use super::constants::LINE_QUOTE;
use super::constants::NATIVE_ID_LABEL;
use super::constants::REPLY_LABEL;
use super::constants::SENDER_LABEL;
use super::constants::SENT_LABEL;
use super::urgency;
use crate::identity::DeliveryId;
use crate::outcome;
use crate::zone::Zone;

/// The text of one message. The first line of the body is the first line of the text.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
pub(super) fn single(message: &StoredMessage, delivery: DeliveryId, zone: &Zone) -> String {
    let mut lines = body_lines(message);
    lines.splice(
        1..1,
        [
            sender_lines(&message.from, &message.reply_route),
            sent_line(message, zone),
        ],
    );
    format!("{}\n\n{DELIVERY_LABEL} {delivery}", lines.join("\n"))
}

/// The text of several messages, by time and then by ID.
pub(super) fn grouped(messages: &[StoredMessage], delivery: DeliveryId, zone: &Zone) -> String {
    let mut messages: Vec<_> = messages.iter().collect();
    messages.sort_by_key(|message| (message.sent_at, message.id));
    let mut names = Vec::new();
    for message in &messages {
        let name = one_line(&message.from.name);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let entries: Vec<_> = (1..)
        .zip(&messages)
        .map(|(number, message)| entry(number, message, zone))
        .collect();
    format!(
        "Grouped messages: {} from {}\n\n{}\n\n{DELIVERY_LABEL} {delivery}",
        messages.len(),
        names.join(", "),
        entries.join("\n\n")
    )
}

/// The bytes of the `grouped` text. Each delivery ID has the same length.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
pub(super) fn grouped_bytes(messages: &[StoredMessage], zone: &Zone) -> u64 {
    grouped(messages, DeliveryId::new(), zone).len() as u64
}

/// The lines that name the original sender and the address of a reply.
fn sender_lines(sender: &Sender, reply: &ReplyRoute) -> String {
    [
        native_id_line(sender),
        format!("{SENDER_LABEL} {}", one_line(&sender.name)),
        reply_line(sender, reply),
    ]
    .join("\n")
}

fn entry(number: usize, message: &StoredMessage, zone: &Zone) -> String {
    let mut lines = vec![
        format!("{number}. {}", one_line(&message.from.name)),
        sent_line(message, zone),
        native_id_line(&message.from),
        reply_line(&message.from, &message.reply_route),
    ];
    lines.extend(body_lines(message));
    lines.join(&format!("\n{ENTRY_INDENT}"))
}

fn native_id_line(sender: &Sender) -> String {
    match &sender.identity {
        SenderIdentity::Staff { native_id, .. } | SenderIdentity::Session { native_id } => {
            format!("{NATIVE_ID_LABEL} {native_id}")
        },
        SenderIdentity::Unavailable { reason } => {
            format!("{NATIVE_ID_LABEL} unavailable ({})", reason_text(*reason))
        },
    }
}

const fn reason_text(reason: UnavailableReason) -> &'static str {
    match reason {
        UnavailableReason::NoSession => "the sender has no session",
        UnavailableReason::RecordUnreadable => "the sender record is unreadable",
    }
}

/// A staff address is valid on each machine. Another address is valid only on its own machine.
fn reply_line(sender: &Sender, reply: &ReplyRoute) -> String {
    let address = one_line(&reply.address);
    match sender.identity {
        SenderIdentity::Staff { .. } => format!("{REPLY_LABEL} {address}"),
        SenderIdentity::Session { .. } | SenderIdentity::Unavailable { .. } => {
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
