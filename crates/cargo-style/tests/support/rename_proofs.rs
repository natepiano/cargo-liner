//! Compare the ticket read with the finding read on the same repository.

use std::path::Path;
use std::process::Output;

use serde_json::Value;

use super::support::TestResult;
use super::ticket_proofs;

pub(super) fn compare(
    root: &Path,
    ledger: &Path,
    request: &Value,
    finding: &Output,
) -> TestResult<()> {
    let ticket = ticket_proofs::read(root, ledger, request)?;
    assert_eq!(
        ticket.status.success(),
        finding.status.success(),
        "{request}: {}",
        String::from_utf8_lossy(&ticket.stderr)
    );
    if !finding.status.success() {
        assert_eq!(ticket.stdout.as_slice(), b"");
        assert_eq!(
            String::from_utf8(ticket.stderr)?,
            String::from_utf8_lossy(&finding.stderr).trim_start_matches("cargo-style: ")
        );
        return Ok(());
    }
    let actual: Value = serde_json::from_slice(&ticket.stdout)?;
    let mut expected: Value = serde_json::from_slice(&finding.stdout)?;
    for row in expected["findings"]
        .as_array_mut()
        .ok_or("missing findings")?
    {
        let _ = row
            .as_object_mut()
            .ok_or("missing finding")?
            .remove("footprint");
    }
    assert_eq!(actual, expected, "{request}");
    Ok(())
}
