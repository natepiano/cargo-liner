//! The one request that a Claude session accepts, and the check of its text.

use std::fmt::Debug;
use std::fmt::Formatter;
use std::fmt::Result as FmtResult;
use std::str::Utf8Error;

use serde::Deserialize;
use serde::Deserializer;
use serde::de::IgnoredAny;
use serde_json::Value;

use super::body;
use super::constants::ATTRIBUTES;
use super::constants::ENVELOPE_CLOSE;
use super::constants::ENVELOPE_OPEN;
use super::constants::MAX_FRAME_BYTES;

/// The address in the field `from` of the `user` row. The session counts the messages of each
/// address.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum Sender {
    /// The field is absent or holds no text.
    #[default]
    Unnamed,
    Address(String),
}

impl<'de> Deserialize<'de> for Sender {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Value::deserialize(deserializer).map(|value| match value {
            Value::String(address) => Self::Address(address),
            _ => Self::Unnamed,
        })
    }
}

/// One checked request with the exact bytes that go to the session.
pub(super) struct Frame {
    bytes:  Vec<u8>,
    /// The encoded text between the tags of the envelope.
    body:   String,
    sender: Sender,
}

impl Frame {
    /// Accepts one optional `auth` row and then exactly one `user` row. Each row has its line end,
    /// because a request without the last one can be a part of a longer request.
    pub(super) fn parse(bytes: &[u8], cap: usize) -> Result<Self, FrameError> {
        if bytes.len() > cap.min(MAX_FRAME_BYTES) {
            return Err(FrameError::TooLarge);
        }
        let text = str::from_utf8(bytes)?;
        let mut rows = text
            .strip_suffix('\n')
            .ok_or(FrameError::Incomplete)?
            .split('\n');
        let request = match (rows.next(), rows.next(), rows.next()) {
            (Some(request), None, None) => request,
            (Some(auth), Some(request), None) => {
                match row(auth)? {
                    Row::Auth { token } if !token.is_empty() => {},
                    Row::Auth { .. } | Row::User { .. } => return Err(FrameError::Rows),
                }
                request
            },
            _ => return Err(FrameError::Rows),
        };
        let Row::User {
            priority: Priority::Next,
            file_attachments: Attachments::Absent,
            from,
            message:
                UserMessage {
                    role: Role::User,
                    content,
                },
        } = row(request)?
        else {
            return Err(FrameError::Rows);
        };
        let body = envelope_body(&content).ok_or(FrameError::Envelope)?;
        Ok(Self {
            bytes:  bytes.to_vec(),
            body:   body.to_owned(),
            sender: from,
        })
    }

    /// Proves that the body of the envelope is this text and no other text.
    pub(super) fn carries(&self, text: &str) -> Result<(), FrameError> {
        if self.body == body::encode(text) {
            Ok(())
        } else {
            Err(FrameError::OtherText)
        }
    }

    pub(super) fn bytes(&self) -> &[u8] { &self.bytes }

    pub(super) const fn sender(&self) -> &Sender { &self.sender }
}

/// Shows no content, because `bytes` can hold the token of the `auth` row.
impl Debug for Frame {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        write!(formatter, "Frame({} bytes)", self.bytes.len())
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum FrameError {
    #[error("the request is too large")]
    TooLarge,
    #[error("the request is not UTF-8")]
    Encoding(#[from] Utf8Error),
    #[error("the request has no final line end")]
    Incomplete,
    /// The error of `serde_json` is not kept, because its text can show a part of the `auth` row.
    #[error("a row of the request is not in the known form")]
    Row,
    #[error("the request is not one user row with an optional auth row")]
    Rows,
    #[error("the text of the request has no valid envelope")]
    Envelope,
    #[error("the request holds different text")]
    OtherText,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Row {
    Auth {
        token: String,
    },
    User {
        priority:         Priority,
        #[serde(default)]
        file_attachments: Attachments,
        #[serde(default)]
        from:             Sender,
        message:          UserMessage,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Priority {
    Next,
}

#[derive(Deserialize)]
struct UserMessage {
    role:    Role,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    User,
}

/// Whether the row names the field. The value has no effect, so `null` is also `Present`.
#[derive(Default)]
enum Attachments {
    #[default]
    Absent,
    Present,
}

impl<'de> Deserialize<'de> for Attachments {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        IgnoredAny::deserialize(deserializer).map(|_| Self::Present)
    }
}

fn row(text: &str) -> Result<Row, FrameError> {
    serde_json::from_str(text).map_err(|_| FrameError::Row)
}

/// The text between the tags, when `content` is one envelope and nothing more.
pub(super) fn envelope_body(content: &str) -> Option<&str> {
    let mut rest = content.strip_prefix(ENVELOPE_OPEN)?;
    for attribute in ATTRIBUTES {
        let value = rest
            .strip_prefix(' ')
            .and_then(|rest| rest.strip_prefix(attribute))
            .and_then(|rest| rest.strip_prefix("=\""));
        if let Some(value) = value {
            let (value, after) = value.split_once('"')?;
            if value.is_empty() || value.contains(['<', '>', '\r', '\n']) {
                return None;
            }
            rest = after;
        }
    }
    rest.strip_prefix(">\n")?.strip_suffix(ENVELOPE_CLOSE)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::error::Error;

    use serde_json::Value;
    use serde_json::json;

    use super::Frame;
    use super::FrameError;
    use super::MAX_FRAME_BYTES;
    use super::Sender;
    use crate::transport::claude::body;
    use crate::transport::claude::fixture;

    const ADDRESS: &str = "uds:/run/a.sock";
    const TEXT: &str = "Line 1\nA <cross-session-message> tag";
    const TOKEN: &str = "secret";

    fn with(mut row: Value, field: &str, value: Value) -> Value {
        row[field] = value;
        row
    }

    fn with_content(content: &str) -> Value {
        with(
            fixture::user_row(""),
            "message",
            json!({"role": "user", "content": content}),
        )
    }

    /// Parses `rows` with the final line end of a request.
    fn parse(rows: &str) -> Result<Frame, FrameError> {
        let request = format!("{rows}\n");
        Frame::parse(request.as_bytes(), request.len())
    }

    #[test]
    fn a_request_keeps_its_exact_bytes() {
        let user = fixture::user_row(&body::encode(TEXT));
        let auth = json!({"type": "auth", "token": TOKEN});
        for rows in [format!("{user}"), format!("{auth}\n{user}")] {
            let frame = parse(&rows).unwrap();
            assert!(frame.carries(TEXT).is_ok());
            assert_eq!(frame.bytes(), format!("{rows}\n").as_bytes());
            // The attribute of the envelope is not the address of the row.
            assert_eq!(*frame.sender(), Sender::Unnamed);
        }
    }

    #[test]
    fn a_request_without_its_final_line_end_is_refused() {
        let user = fixture::user_row("text");
        let auth = json!({"type": "auth", "token": TOKEN});
        for request in [String::new(), format!("{user}"), format!("{auth}\n{user}")] {
            assert!(
                matches!(
                    Frame::parse(request.as_bytes(), request.len()),
                    Err(FrameError::Incomplete)
                ),
                "{request}"
            );
        }
    }

    #[test]
    fn a_row_with_the_facts_of_a_plugin_is_accepted() {
        let mut row = fixture::user_row(&body::encode(TEXT));
        for (key, value) in [
            ("msgV", json!(1)),
            ("msg_id", json!("00000000-0000-4000-8000-000000000001")),
            ("from", json!(ADDRESS)),
            ("config_dir_id", json!("a")),
            ("from_plugin", json!("b")),
        ] {
            row = with(row, key, value);
        }
        let frame = parse(&row.to_string()).unwrap();
        assert!(frame.carries(TEXT).is_ok());
        assert_eq!(*frame.sender(), Sender::Address(ADDRESS.to_owned()));

        let frame = parse(&with(row, "from", json!(1)).to_string()).unwrap();
        assert_eq!(*frame.sender(), Sender::Unnamed);
    }

    #[test]
    fn no_text_of_a_request_or_its_error_shows_the_token() {
        let user = fixture::user_row("text");
        let frame = parse(&format!(
            "{}\n{user}",
            json!({"type": "auth", "token": TOKEN})
        ))
        .unwrap();
        assert_eq!(
            format!("{frame:?}"),
            format!("Frame({} bytes)", frame.bytes().len())
        );
        for auth in [
            json!({"type": TOKEN}),
            json!({"type": "auth", "token": [TOKEN]}),
            json!({"type": "auth", TOKEN: 1}),
            json!({"type": "user", "priority": TOKEN}),
            json!(TOKEN),
        ] {
            let error = parse(&format!("{auth}\n{user}")).unwrap_err();
            assert!(!format!("{error} {error:?}").contains(TOKEN), "{auth}");
            assert!(error.source().is_none(), "{auth}");
        }
    }

    #[test]
    fn different_text_is_refused() {
        let encoded = body::encode(TEXT);
        let changed = encoded.replacen("Line 1", "Line 2", 1);
        for body in [
            changed.as_str(),
            TEXT,
            "",
            &format!("{encoded}\n"),
            &format!("{encoded}\n</cross-session-message>\nmore"),
        ] {
            let frame = parse(&fixture::user_row(body).to_string()).unwrap();
            assert!(matches!(frame.carries(TEXT), Err(FrameError::OtherText)));
        }
    }

    #[test]
    fn a_request_has_one_user_row_after_at_most_one_auth_row() {
        let user = fixture::user_row("text");
        let auth = json!({"type": "auth", "token": TOKEN});
        let empty_token = json!({"type": "auth", "token": ""});
        for request in [
            format!("{user}\n{user}"),
            format!("{auth}\n{user}\n{user}"),
            format!("{auth}\n{auth}\n{user}"),
            format!("{user}\n{auth}"),
            format!("{auth}\n{user}\n"),
            format!("{empty_token}\n{user}"),
            format!("{auth}"),
        ] {
            assert!(
                matches!(parse(&request), Err(FrameError::Rows)),
                "{request}"
            );
        }
    }

    #[test]
    fn a_user_row_in_another_form_is_refused() {
        let user = fixture::user_row("text");
        for row in [
            with(user.clone(), "type", json!("control")),
            with(user.clone(), "priority", json!("now")),
            with(user.clone(), "priority", Value::Null),
            with(user.clone(), "file_attachments", json!([])),
            with(user.clone(), "file_attachments", Value::Null),
            with(user, "message", json!({"role": "system", "content": "a"})),
        ] {
            assert!(
                matches!(
                    parse(&row.to_string()),
                    Err(FrameError::Row | FrameError::Rows)
                ),
                "{row}"
            );
        }
        for request in ["", "\n", "text", "[]", "{}"] {
            assert!(parse(request).is_err(), "{request}");
        }
        assert!(matches!(
            Frame::parse(&[0xff], 1),
            Err(FrameError::Encoding(_))
        ));
    }

    #[test]
    fn an_envelope_in_another_form_is_refused() {
        for content in [
            "text",
            "<cross-session-message>text</cross-session-message>",
            "<cross-session-message>\n</cross-session-message>",
            "<cross-session-message from=\"\">\ntext\n</cross-session-message>",
            "<cross-session-message from=\"a>b\">\ntext\n</cross-session-message>",
            "<cross-session-message from-name=\"a\" from=\"b\">\ntext\n</cross-session-message>",
            "<cross-session-message other=\"a\">\ntext\n</cross-session-message>",
            "<cross-session-message>\ntext\n</cross-session-message>\n",
            " <cross-session-message>\ntext\n</cross-session-message>",
        ] {
            assert!(
                matches!(
                    parse(&with_content(content).to_string()),
                    Err(FrameError::Envelope)
                ),
                "{content}"
            );
        }
        let plain = with_content("<cross-session-message>\ntext\n</cross-session-message>");
        assert!(parse(&plain.to_string()).unwrap().carries("text").is_ok());
    }

    #[test]
    fn a_request_above_a_limit_is_refused() {
        let request = fixture::user_row("text").to_string();
        assert!(matches!(
            Frame::parse(request.as_bytes(), request.len() - 1),
            Err(FrameError::TooLarge)
        ));
        assert!(matches!(
            Frame::parse(&vec![b' '; MAX_FRAME_BYTES + 1], usize::MAX),
            Err(FrameError::TooLarge)
        ));
    }
}
