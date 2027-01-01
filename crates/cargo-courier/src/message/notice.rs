//! The two texts that a recipient reads. Each one shows the original sender of each message.

#[cfg(target_os = "linux")]
use std::path::Path;

use super::Sender;
use super::SenderIdentity;
use super::StoredMessage;
use super::constants::DELIVERY_LABEL;
use super::constants::ENTRY_INDENT;
use super::constants::LINE_LABELS;
use super::constants::LINE_QUOTE;
use super::constants::REPLY_LABEL;
use super::constants::SENDER_LABEL;
use super::constants::SENT_LABEL;
use super::constants::UNAVAILABLE;
use super::urgency;
use crate::constants::LINE_BREAKS;
use crate::constants::NATIVE_ID_LABEL;
use crate::constants::STAFF_PREFIX;
use crate::outcome;
use crate::zone::Zone;

/// The text of one message. The first line of the body is the first line of the text.
pub(crate) fn single(message: &StoredMessage, zone: &Zone) -> String {
    let mut lines = body_lines(message);
    lines.splice(1..1, [sender_lines(message), sent_line(message, zone)]);
    format!("{}\n\n{DELIVERY_LABEL} {}", lines.join("\n"), message.id)
}

#[cfg(target_os = "linux")]
pub(crate) fn oversized(message: &StoredMessage, zone: &Zone, path: &Path) -> String {
    format!(
        "{}\n{}\nThis message is too long for this place. Read its text in the file {}.\n\n{DELIVERY_LABEL} {}",
        sender_lines(message),
        sent_line(message, zone),
        path.display(),
        message.id
    )
}

/// The text of several messages, in the order of the batch.
pub(crate) fn grouped(messages: &[StoredMessage], zone: &Zone) -> String {
    let entries: Vec<_> = (1..)
        .zip(messages)
        .map(|(number, message)| entry(number, message, zone))
        .collect();
    format!(
        "Grouped messages: {} from {}\n\n{}",
        messages.len(),
        sender_names(messages).join(", "),
        entries.join("\n\n")
    )
}

/// The name of each sender one time, in the order of `messages`. The conversation tells the senders
/// that have the same name apart.
fn sender_names(messages: &[StoredMessage]) -> Vec<String> {
    let mut senders = Vec::new();
    let mut members = std::collections::HashSet::new();
    for message in messages {
        if let SenderIdentity::Staff { staff_id, .. } = &message.from.identity
            && !members.insert(staff_id)
        {
            continue;
        }
        let sender = (one_line(&message.from.name), &message.from.identity);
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
    lines.push(format!("{DELIVERY_LABEL} {}", message.id));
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
        SenderIdentity::Unavailable { .. } => {
            format!("{UNAVAILABLE} (a program wrote this message)")
        },
    }
}

fn reply_line(message: &StoredMessage) -> String {
    match &message.from.identity {
        SenderIdentity::Staff { staff_id, .. } => format!("{REPLY_LABEL} {STAFF_PREFIX}{staff_id}"),
        _ => format!("{REPLY_LABEL} {UNAVAILABLE}"),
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
