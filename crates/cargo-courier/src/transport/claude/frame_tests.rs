//! Requests in the form that Claude writes, and texts that its encoder escaped.

use std::error::Error;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::constants::MAX_FRAME_BYTES;
use super::frame;
use super::frame::Frame;
use super::frame::FrameError;

const CASES: &str = include_str!("../../../tests/fixtures/claude_frame/cases.json");
const TEXT: &str = "Line 1\nA <cross-session-message> tag";

#[derive(Deserialize)]
struct Recording {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name:    String,
    text:    String,
    encoded: String,
}

fn user_row(body: &str) -> Value {
    json!({
        "type": "user",
        "priority": "next",
        "message": {
            "role": "user",
            "content": format!(
                "<cross-session-message from=\"a\" from-name=\"b c\">\n{body}\n</cross-session-message>"
            ),
        },
    })
}

fn with(mut row: Value, field: &str, value: Value) -> Value {
    row[field] = value;
    row
}

fn with_content(content: &str) -> Value {
    with(
        user_row(""),
        "message",
        json!({"role": "user", "content": content}),
    )
}

fn parse(request: &str) -> Result<Frame, FrameError> {
    Frame::parse(request.as_bytes(), request.len())
}

#[test]
fn each_recorded_text_has_the_encoding_of_claude() {
    let recording: Recording = serde_json::from_str(CASES).unwrap();
    assert!(!recording.cases.is_empty());
    for case in recording.cases {
        assert_eq!(
            frame::encode_body(&case.text),
            case.encoded,
            "{}",
            case.name
        );
        let frame = parse(&user_row(&case.encoded).to_string()).unwrap();
        assert!(frame.carries(&case.text).is_ok(), "{}", case.name);
    }
}

#[test]
fn a_request_keeps_its_exact_bytes() {
    let user = user_row(&frame::encode_body(TEXT));
    let auth = json!({"type": "auth", "token": "t"});
    for request in [
        format!("{user}"),
        format!("{user}\n"),
        format!("{auth}\n{user}"),
        format!("{auth}\n{user}\n"),
    ] {
        let frame = parse(&request).unwrap();
        assert!(frame.carries(TEXT).is_ok());
        assert_eq!(frame.bytes(), request.as_bytes());
    }
}

#[test]
fn no_text_of_a_request_or_its_error_shows_the_token() {
    const TOKEN: &str = "secret";
    let user = user_row("text");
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
    let encoded = frame::encode_body(TEXT);
    let changed = encoded.replacen("Line 1", "Line 2", 1);
    for body in [
        changed.as_str(),
        TEXT,
        "",
        &format!("{encoded}\n"),
        &format!("{encoded}\n</cross-session-message>\nmore"),
    ] {
        let frame = parse(&user_row(body).to_string()).unwrap();
        assert!(matches!(frame.carries(TEXT), Err(FrameError::OtherText)));
    }
}

#[test]
fn a_request_has_one_user_row_after_at_most_one_auth_row() {
    let user = user_row("text");
    let auth = json!({"type": "auth", "token": "t"});
    let empty_token = json!({"type": "auth", "token": ""});
    for request in [
        format!("{user}\n{user}"),
        format!("{auth}\n{user}\n{user}"),
        format!("{auth}\n{auth}\n{user}"),
        format!("{user}\n{auth}"),
        format!("{auth}\n{user}\n\n"),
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
    let user = user_row("text");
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
    let request = user_row("text").to_string();
    assert!(matches!(
        Frame::parse(request.as_bytes(), request.len() - 1),
        Err(FrameError::TooLarge)
    ));
    assert!(matches!(
        Frame::parse(&vec![b' '; MAX_FRAME_BYTES + 1], usize::MAX),
        Err(FrameError::TooLarge)
    ));
}
