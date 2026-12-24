//! The headers and exit codes that the callers of the old sender read.

mod support;

#[path = "../src/outcome.rs"]
mod outcome;

mod identity {
    //! A stand-in for the message ID, which has no part in this contract.

    use std::fmt;
    use std::fmt::Display;
    use std::fmt::Formatter;

    #[derive(Clone, Copy, Debug)]
    pub(crate) struct MessageId;

    impl MessageId {
        pub(crate) const fn new() -> Self { Self }
    }

    impl Display for MessageId {
        fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str("id") }
    }
}

use std::io;

use outcome::Outcome;
use outcome::Report;
use support::courier;

/// Each header of the old sender with its exit code.
const OLD_SENDER: [(&str, u8); 12] = [
    ("SENT", 0),
    ("SKIPPED", 0),
    ("QUEUED", 1),
    ("FAILED", 3),
    ("REFUSED", 2),
    ("HELD", 4),
    ("REPLACED", 0),
    ("KEPT", 0),
    ("PENDING", 5),
    ("RETRY", 6),
    ("CLOSED", 7),
    ("ABSENT", 8),
];

#[test]
fn each_outcome_keeps_its_header_and_exit_code() -> io::Result<()> {
    for (outcome, header) in [
        (Outcome::Sent, "SENT"),
        (Outcome::Kept, "KEPT"),
        (Outcome::Pending, "PENDING"),
        (Outcome::Failed, "FAILED"),
        (Outcome::Refused, "REFUSED"),
        (Outcome::Held, "HELD"),
    ] {
        let pair = (outcome.header(), outcome.exit_code());
        assert_eq!(pair.0, header);
        assert!(OLD_SENDER.contains(&pair), "{pair:?}");

        let mut text = Vec::new();
        let report = Report::new(outcome, "detail".to_owned());
        report.write(&mut text)?;
        assert_eq!(text, format!("{header}: detail\n").as_bytes());
        assert_eq!(
            format!("{:?}", report.exit_code()),
            format!("{:?}", std::process::ExitCode::from(pair.1))
        );
    }
    Ok(())
}

#[test]
fn the_process_returns_the_code_of_its_header() -> io::Result<()> {
    let output = courier(&["send"])?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let pair = OLD_SENDER
        .iter()
        .find(|(header, _)| text.starts_with(&format!("{header}: ")));
    assert_eq!(
        pair.map(|(_, code)| i32::from(*code)),
        output.status.code(),
        "{output:?}"
    );
    Ok(())
}
