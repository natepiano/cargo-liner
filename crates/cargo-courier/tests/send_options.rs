//! What `send` does with each option.

#[path = "support/short_folder.rs"]
mod short_folder;
mod support;

use std::io;
use std::iter;

use support::courier;

const HANDLED: [(&str, Option<&str>); 11] = [
    ("--to", Some("builder")),
    ("--from", Some("tester")),
    ("--id", Some(ID)),
    ("--text", Some("body")),
    ("--file", Some("input")),
    ("--urgent", None),
    ("--summary", Some("short")),
    ("--human", None),
    ("--machine", Some("laptop")),
    ("--here", None),
    ("--timeout", Some("2.5")),
];
const ID: &str = "01900000-0000-7000-8000-00000000000a";
const REFUSED: [(&str, Option<&str>); 39] = [
    // A push to the user.
    ("--text-id", Some("a")),
    ("--value", Some("a=b")),
    ("--need", Some("note")),
    ("--question", Some("a")),
    ("--due", Some("a")),
    ("--action", Some("a")),
    ("--no-action", None),
    ("--clears-when", Some("a")),
    ("--self-clearing", None),
    ("--through-silence", None),
    ("--user-asked", None),
    ("--answerable", None),
    ("--priority", Some("1")),
    ("--push-reference", Some("a")),
    // A send with a key.
    ("--key", Some("a")),
    ("--recipient-key", Some("a")),
    ("--repeat-minutes", Some("1")),
    ("--once-per-key", None),
    // A special caller.
    ("--announcement", None),
    ("--arrival-warning", None),
    ("--review-delivery", None),
    ("--review-ask", Some("a")),
    ("--retry-words", None),
    ("--report-recipient", None),
    ("--skip-closed", None),
    ("--recipient-kind", Some("a")),
    ("--result-context", Some("a")),
    ("--peer-receipt", Some("a")),
    ("--prior-copies", Some("1")),
    ("--broadcast-notice", Some("a")),
    ("--broadcast-retry", None),
    ("--no-accounting", None),
    // The old form of a forwarded message.
    ("--owner-generation", Some("1")),
    ("--delivery-id", Some("a")),
    ("--forwarded-kept", None),
    ("--forwarded-shown-sender", Some("a")),
    ("--forwarded-sender-stamp", Some("a")),
    ("--forwarded-relay-staff", Some("a")),
    ("--forwarded-conversation", None),
];
const LIMIT: usize = 16_384;

/// Runs `send` and gives its exit code, its output and its last error line.
fn send(words: &[&str], input: &[u8]) -> io::Result<(Option<i32>, String, String)> {
    let output = courier(&[&["send"], words].concat(), input)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr.lines().last().unwrap_or_default().to_owned(),
    ))
}

fn assert_refused(words: &[&str], input: &[u8], line: &str) -> io::Result<()> {
    let (code, stdout, _) = send(words, input)?;
    assert_eq!((code, stdout.as_str()), (Some(2), line));
    Ok(())
}

/// Requires that the command accepts its options and its body. The home folder has no staff record,
/// so the search for the recipient then fails.
fn assert_accepted(words: &[&str], input: &[u8]) -> io::Result<()> {
    let sender_and_recipient = ["--from", "tester", "--to", "builder"];
    let (code, stdout, _) = send(&[&sender_and_recipient, words].concat(), input)?;
    assert_eq!(code, Some(3), "{words:?}: {stdout}");
    assert!(stdout.starts_with("FAILED: the staff "), "{stdout}");
    Ok(())
}

fn assert_usage_error(words: &[&str], input: &[u8], message: &str) -> io::Result<()> {
    let (code, stdout, last) = send(words, input)?;
    assert_eq!((code, stdout.as_str()), (Some(2), ""), "{words:?}");
    assert_eq!(last, format!("cargo-courier send: {message}"));
    Ok(())
}

#[test]
fn each_handled_option_passes_the_option_check() -> io::Result<()> {
    for (name, value) in HANDLED {
        // Each command has the first two. The last one changes the result of a failure.
        if !["--from", "--to", "--id"].contains(&name) {
            let words: Vec<_> = iter::once(name).chain(value).collect();
            assert_accepted(&words, b"body")?;
        }
    }
    Ok(())
}

#[test]
fn a_failure_with_an_id_does_not_hide_an_earlier_send() -> io::Result<()> {
    let words = ["--from", "tester", "--to", "builder", "--id", ID];
    let (code, stdout, _) = send(&words, b"body")?;
    assert_eq!(code, Some(5), "{stdout}");
    assert!(
        stdout.starts_with(
            "PENDING: this command failed, and an earlier one can have stored the message: the \
             staff "
        ),
        "{stdout}"
    );
    let state = format!("\nSEND_ID: {ID}\nSEND_STATE: unknown\nSEND_ACTION: ask with status\n");
    assert!(stdout.ends_with(&state), "{stdout}");
    Ok(())
}

#[test]
fn a_bad_id_is_refused_before_a_read() -> io::Result<()> {
    for id in [
        "00000000-0000-4000-8000-000000000001",
        "01900000-0000-7000-8000-00000000000A",
        "text",
    ] {
        let line = format!("REFUSED: `--id`: `{id}` is not a message ID\n");
        let words = ["--to", "builder", "--id", id, "--file", "absent"];
        assert_refused(&words, b"", &line)?;
    }
    Ok(())
}

#[test]
fn a_conversation_with_no_uuid_is_refused_before_a_read() -> io::Result<()> {
    assert_refused(
        &["--to", "session:undefined", "--file", "absent"],
        b"",
        "REFUSED: no conversation has the ID session:undefined; the ID must be a lower-case UUID\n",
    )
}

#[test]
fn a_sender_with_no_record_and_no_name_is_refused() -> io::Result<()> {
    assert_refused(
        &["--to", "builder"],
        b"body",
        "REFUSED: no record names the sender; use `--from`\n",
    )
}

#[test]
fn each_other_option_of_the_old_sender_is_refused_first() -> io::Result<()> {
    for (name, value) in REFUSED {
        let mut words = vec![name];
        words.extend(value);
        // The missing recipient and the missing file must not hide the refusal.
        words.extend(["--file", "absent"]);
        let line = format!("REFUSED: cargo-courier does not handle {name}; use send.py\n");
        assert_refused(&words, b"", &line)?;
    }
    Ok(())
}

#[test]
fn an_address_of_another_route_is_refused() -> io::Result<()> {
    for (address, form) in [
        ("User", "user"),
        ("worker:unit/one", "worker:"),
        ("uds:/run/a.sock", "uds:"),
    ] {
        let line = format!("REFUSED: cargo-courier does not deliver to `{form}`; use send.py\n");
        assert_refused(&["--to", address], b"body", &line)?;
    }
    Ok(())
}

#[test]
fn a_shortened_option_is_a_usage_error() -> io::Result<()> {
    let options = HANDLED.into_iter().chain(REFUSED);
    for (name, _) in options {
        let short = &name[..name.len() - 1];
        assert_usage_error(&[short], b"body", &format!("unknown option `{short}`"))?;
    }
    Ok(())
}

#[test]
fn options_that_do_not_fit_are_usage_errors() -> io::Result<()> {
    for (words, message) in [
        ("--text body", "`--to` is required"),
        ("--to= --text body", "`--to` is empty"),
        ("--to staff:a --text body", "`a` is not a staff ID"),
        ("--to builder --from=", "`--from` is empty"),
        (
            "--to builder --to tester",
            "`--to` is present more than one time",
        ),
        (
            "--to builder --text body --file input",
            "`--text` and `--file` exclude each other",
        ),
        (
            "--to builder --machine laptop --here",
            "`--machine` and `--here` exclude each other",
        ),
        (
            "--to builder --machine -oProxyCommand",
            "`--machine`: `-oProxyCommand` is not a machine name",
        ),
        (
            "--to builder --timeout 0",
            "`0` is not a number of seconds above 0",
        ),
        (
            "--to builder --timeout inf",
            "`inf` is not a number of seconds above 0",
        ),
        ("--to builder body", "unexpected word `body`"),
        (
            "--to builder --summary --urgent --text stop",
            "`--summary` needs a value",
        ),
        ("--to builder --from --human", "`--from` needs a value"),
    ] {
        assert_usage_error(&words.split(' ').collect::<Vec<_>>(), b"body", message)?;
    }
    Ok(())
}

#[test]
fn a_text_can_be_the_name_of_an_option() -> io::Result<()> {
    assert_accepted(&["--text", "--urgent"], b"")
}

#[test]
fn a_body_that_is_no_message_is_a_usage_error() -> io::Result<()> {
    let empty = "the message is empty";
    assert_usage_error(&["--to", "builder", "--text", ""], b"body", empty)?;
    assert_usage_error(&["--to", "builder"], b"", empty)?;
    assert_usage_error(&["--to", "builder", "--file", "input"], b" \n\n", empty)?;
    let not_text = "the message is not UTF-8 text";
    assert_usage_error(&["--to", "builder", "--file", "-"], b"\xff", not_text)?;

    let (code, stdout, last) = send(&["--to", "builder", "--file", "absent"], b"body")?;
    assert_eq!((code, stdout.as_str()), (Some(2), ""));
    assert!(
        last.starts_with("cargo-courier send: cannot read `absent`: "),
        "{last}"
    );
    Ok(())
}

#[test]
fn the_size_limit_holds_for_each_source_of_the_body() -> io::Result<()> {
    let largest = "a".repeat(LIMIT);
    let above = "a".repeat(LIMIT + 1);
    let refusal = format!("REFUSED: the message has more than {LIMIT} bytes\n");
    let to = ["--to", "builder"];
    assert_accepted(&[], largest.as_bytes())?;
    assert_refused(&to, above.as_bytes(), &refusal)?;
    for source in [["--file", "input"], ["--file", "-"]] {
        assert_accepted(&source, largest.as_bytes())?;
        assert_refused(&[to, source].concat(), above.as_bytes(), &refusal)?;
    }
    assert_accepted(&["--text", &largest], b"")?;
    assert_refused(&[&to[..], &["--text", &above]].concat(), b"", &refusal)?;
    // This input never ends.
    assert_refused(&["--to", "builder", "--file", "/dev/zero"], b"", &refusal)
}
