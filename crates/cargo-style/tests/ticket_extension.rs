//! Run the shared SQLite connection proof through the crate test runner.

use std::io;
use std::path::Path;
use std::time::Duration;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_output_with_deadline;
use cargo_berth_test_support::fixture_tempdir;

const PROOF_DEADLINE: Duration = Duration::from_secs(120);

#[test]
#[ignore = "requires the configured Python interpreter and host SQLite headers"]
fn ticket_extension_uses_the_callers_sqlite_transaction() -> io::Result<()> {
    let fixture = fixture_tempdir("cargo-style-ticket-extension-");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ticket_extension_prototype/prove.sh");
    let mut command = FixtureCommand::new("bash");
    command.arg(script).arg(fixture.path());
    let output = fixture_output_with_deadline(&mut command, PROOF_DEADLINE)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "The ticket extension proof failed ({}).\n{stdout}{stderr}",
            output.status
        )));
    }
    println!("{stdout}{stderr}");
    Ok(())
}
