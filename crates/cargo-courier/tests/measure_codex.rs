//! The reports of the Codex scenarios.

#[path = "support/folder.rs"]
mod folder;
#[path = "support/measurement.rs"]
mod measurement;
#[path = "support/short_folder.rs"]
mod short_folder;
#[path = "support/single_run.rs"]
mod single_run;
mod support;

use std::io;

use measurement::assert_usage;
use measurement::list;
use serde_json::Value;

/// Runs one scenario and checks the totals and each command.
fn measure(scenario: &str) -> io::Result<Value> {
    let run = single_run::measure(scenario, |_| true)?;
    assert!(
        list(&run, "settings")?
            .iter()
            .any(|line| line == "courier.route.codex=on"),
        "{run}"
    );
    assert_usage(&run["sum"]);
    Ok(run)
}

/// Each notice includes the message and its header.
fn assert_notices(run: &Value) -> io::Result<()> {
    let short = single_run::fact(run, "short notice bytes")?;
    let long = single_run::fact(run, "long notice bytes")?;
    assert!((513..16_384).contains(&short), "{run}");
    assert!((16_385..30_720).contains(&long), "{run}");
    Ok(())
}

#[test]
fn stored_mail_includes_a_grouped_notice() -> io::Result<()> {
    let run = measure("codex-stored")?;
    assert_eq!(list(&run, "children")?.len(), 7, "{run}");
    assert_notices(&run)?;
    assert!(
        single_run::fact(&run, "group notice bytes")? > 30_720,
        "{run}"
    );
    Ok(())
}

#[test]
fn direct_mail_reports_both_message_sizes() -> io::Result<()> {
    let run = measure("send-direct-codex")?;
    assert_eq!(list(&run, "children")?.len(), 2, "{run}");
    assert_notices(&run)
}

#[test]
fn a_late_receipt_needs_one_send_and_four_wakes() -> io::Result<()> {
    let run = measure("codex-receipt-late")?;
    let commands: Vec<_> = list(&run, "children")?
        .iter()
        .map(|child| child["name"].as_str().unwrap_or_default())
        .collect();
    // The still clock protects deadlines. Check ages use the time of each command.
    let expected = if cfg!(debug_assertions) {
        [
            "send",
            "wake after 1000000 seconds",
            "wake after 2000000 seconds",
            "wake after 3000000 seconds",
            "wake after 4000000 seconds",
        ]
    } else {
        [
            "send",
            "wake after 30 seconds",
            "wake after 90 seconds",
            "wake after 300 seconds",
            "wake after 900 seconds",
        ]
    };
    assert_eq!(commands, expected);
    assert_eq!(single_run::fact(&run, "receipt checks")?, 5);
    Ok(())
}

#[test]
fn the_prompt_report_includes_hold_and_settle() -> io::Result<()> {
    let run = measure("prompt-hold-settle")?;
    let [send, hold, settle] = list(&run, "children")? else {
        return Err(io::Error::other(format!("missing prompt commands: {run}")));
    };
    assert_eq!(send["name"], "send");
    assert_eq!(hold["name"], "prompt hold");
    assert_eq!(settle["name"], "prompt settle");
    // The command must prove the user turn and settle the hold.
    assert_eq!(single_run::fact(&run, "settled prompt holds")?, 1);
    Ok(())
}
