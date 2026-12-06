//! Select the Python checkout and interpreter for parity tests.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::path;
use std::path::PathBuf;

use cargo_berth_test_support::FixtureCommand;

const PYTHON_LAUNCHER: &str = "scripts/lib/py";
const CHECK_UNICODE_VERSION: &str = include_str!("parity_python.py");
const PYTHON_OVERRIDE: &str = "CLAUDE_PYTHON";

/// The explicit permission to read the Python checkout.
pub(crate) enum ParityCheckout {
    Enabled(ParityPython),
    Disabled,
}

/// The checkout and interpreter with the required Unicode version.
pub(crate) struct ParityPython {
    checkout:    PathBuf,
    interpreter: PathBuf,
}

impl ParityPython {
    fn read(checkout: PathBuf) -> io::Result<Self> {
        let checkout = path::absolute(checkout)?;
        let output = FixtureCommand::new(checkout.join(PYTHON_LAUNCHER))
            .current_dir(&checkout)
            .args(["-B", "-s", "-c", CHECK_UNICODE_VERSION])
            .output()
            .map_err(|error| io::Error::other(format!("Could not check parity Python: {error}")))?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::other(format!(
                "Parity Python check failed ({}). {}",
                output.status,
                message.trim_end()
            )));
        }
        let interpreter = PathBuf::from(OsString::from_vec(output.stdout));
        if !interpreter.is_absolute() {
            return Err(io::Error::other(
                "Parity Python did not return an absolute executable path.",
            ));
        }
        Ok(Self {
            checkout,
            interpreter,
        })
    }

    pub(crate) fn command(&self) -> FixtureCommand {
        let mut command = FixtureCommand::new(self.checkout.join(PYTHON_LAUNCHER));
        self.pin_interpreter(command.current_dir(&self.checkout));
        command
    }

    pub(crate) fn pin_interpreter<'a>(
        &self,
        command: &'a mut FixtureCommand,
    ) -> &'a mut FixtureCommand {
        command.env(PYTHON_OVERRIDE, &self.interpreter)
    }
}

/// Read the checkout setting before a parity test creates its fixtures.
pub(crate) fn parity_checkout() -> io::Result<ParityCheckout> {
    std::env::var_os("STYLE_PARITY_CHECKOUT").map_or_else(
        || {
            eprintln!("Parity test skipped: set STYLE_PARITY_CHECKOUT to the Python checkout.");
            Ok(ParityCheckout::Disabled)
        },
        |path| ParityPython::read(path.into()).map(ParityCheckout::Enabled),
    )
}
