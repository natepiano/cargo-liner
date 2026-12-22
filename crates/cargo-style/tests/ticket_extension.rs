//! Run the shared SQLite connection proof through the crate test runner.

#[path = "../src/child_wait.rs"]
mod child_wait;
#[path = "../src/test_process.rs"]
#[expect(dead_code, reason = "This test uses only part of the process runner.")]
mod test_process;

use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use test_process::output_within;
use test_process::private_directory;

const PROOF_DEADLINE: Duration = Duration::from_secs(120);

#[test]
#[ignore = "requires the configured Python interpreter and host SQLite headers"]
fn ticket_extension_uses_the_callers_sqlite_transaction() -> io::Result<()> {
    let fixture = private_directory("cargo-style-ticket-extension-");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ticket_extension_prototype/prove.sh");
    let mut command = Command::new("bash");
    command.arg(script).arg(fixture.path());
    let output = output_within(&mut command, PROOF_DEADLINE)?;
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
