//! Select the Python checkout and interpreter for parity tests.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::path;
use std::path::PathBuf;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;

const PYTHON_LAUNCHER: &str = "scripts/lib/py";
const CHECK_UNICODE_VERSION: &str = include_str!("parity_python.py");
const PYTHON_OVERRIDE: &str = "CLAUDE_PYTHON";
const PARITY_CHECKOUT: &str = "STYLE_PARITY_CHECKOUT";
const TEMPORARY_ROOT: &str = "TMPDIR";
/// The style source settings that make each Python read its own answer, so a parity test never
/// compares the Rust code with itself.
const PYTHON_SOURCES: [&str; 3] = [
    "STYLE_TEST_READER_SOURCE",
    "STYLE_TEST_SELECTION_SOURCE",
    "STYLE_TEST_MEMBERSHIP_SOURCE",
];
const PYTHON_SOURCE: &str = "python";
/// Python finds cargo-style through this setting. Parity Python gets a path that does not exist,
/// so a Python answer read from cargo-style fails the test.
const READER_BINARY: &str = "STYLE_READER_BINARY";
const NO_READER: &str = "parity-python-reads-no-cargo-style";

/// The checkout and interpreter with the required Unicode version.
pub(crate) struct ParityPython {
    checkout:    PathBuf,
    interpreter: PathBuf,
    /// The parent of each private fixture directory. Python fixture checks accept a
    /// configuration folder only under a temporary root, so Python reads this one as its own.
    scratch:     PathBuf,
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
        let probe = fixture_tempdir("cargo-style-parity-scratch-");
        let scratch = probe
            .path()
            .parent()
            .ok_or_else(|| io::Error::other("The private fixture directory has no parent."))?
            .to_path_buf();
        Ok(Self {
            checkout,
            interpreter,
            scratch,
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
        command
            .env(PYTHON_OVERRIDE, &self.interpreter)
            .env(TEMPORARY_ROOT, &self.scratch)
            .envs(PYTHON_SOURCES.map(|name| (name, PYTHON_SOURCE)))
            .env(READER_BINARY, self.scratch.join(NO_READER))
    }
}

/// Read the checkout setting before a parity test creates its fixtures. A parity test without
/// a checkout fails: a test that did not run must not count as a pass.
pub(crate) fn parity_checkout() -> io::Result<ParityPython> {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or_default();
    let test = name.rsplit("::").next().unwrap_or(name);
    assert!(
        test.starts_with("parity_"),
        "The test {name} needs the parity_ prefix so the nextest ci profile excludes it."
    );
    let checkout = std::env::var_os(PARITY_CHECKOUT).ok_or_else(|| {
        io::Error::other(format!(
            "Set {PARITY_CHECKOUT} to a ~/.claude checkout. A parity test that cannot run fails."
        ))
    })?;
    ParityPython::read(checkout.into())
}
