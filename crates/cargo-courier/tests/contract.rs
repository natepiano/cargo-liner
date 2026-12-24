//! The result line and the exit code that a caller reads.

mod support;

use std::io;

use support::courier;

#[test]
fn the_process_returns_the_code_of_its_header() -> io::Result<()> {
    let output = courier(&["measure"], b"")?;
    assert!(output.stdout.starts_with(b"REFUSED: "), "{output:?}");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    Ok(())
}
