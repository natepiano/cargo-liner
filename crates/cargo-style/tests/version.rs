//! Check the public version command with both invocation forms.

#[path = "../src/child_wait.rs"]
mod child_wait;
#[path = "../src/test_process.rs"]
#[expect(dead_code, reason = "This test uses only part of the process runner.")]
mod test_process;

use std::error::Error;
use std::process::Command;

use test_process::output;

#[test]
fn version_names_the_package_and_protocol_with_both_invocation_forms() -> Result<(), Box<dyn Error>>
{
    let mut outputs = Vec::new();
    for arguments in [vec!["--version"], vec!["style", "--version"]] {
        let output = output(Command::new(env!("CARGO_BIN_EXE_cargo-style")).args(arguments))?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let line = String::from_utf8(output.stdout)?;
        let prefix = format!("cargo-style {} protocol ", env!("CARGO_PKG_VERSION"));
        let protocol = line
            .strip_prefix(&prefix)
            .ok_or("the version line has the wrong prefix")?
            .trim_end_matches('\n')
            .parse::<u64>()?;
        assert_eq!(line, format!("{prefix}{protocol}\n"));
        outputs.push(line);
    }
    assert_eq!(outputs[0], outputs[1]);
    Ok(())
}
