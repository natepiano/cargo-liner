//! Keep Python bytecode for `reader_scenario.py` and `installed.rs` in the build folder.
//! The reader script imports `reader_scenario_cases.py`, which uses `fixture_events.py`.

use std::io;
use std::path::Path;
use std::process::Command;

use super::native_fixture;

/// An inherited request that stops Python from writing bytecode. With it set, each
/// scenario process compiles `reader_scenario_cases.py` again, 45-180 ms under load.
const DONT_WRITE_BYTECODE_ENVIRONMENT: &str = "PYTHONDONTWRITEBYTECODE";

/// Cache Python bytecode for the life of the build folder.
pub(super) fn cache_python_modules(command: &mut Command) -> io::Result<()> {
    command
        .env(
            "PYTHONPYCACHEPREFIX",
            native_fixture::test_cache()?.join("python"),
        )
        .env_remove(DONT_WRITE_BYTECODE_ENVIRONMENT);
    Ok(())
}

/// Check the bytecode location on the command before Python starts.
#[test]
fn python_bytecode_stays_in_the_build_folder() -> io::Result<()> {
    let mut command = Command::new("python3");
    cache_python_modules(&mut command)?;
    let prefix = command
        .get_envs()
        .find(|(key, _)| *key == "PYTHONPYCACHEPREFIX")
        .and_then(|(_, value)| value)
        .ok_or_else(|| io::Error::other("missing Python cache prefix"))?;
    assert!(Path::new(prefix).starts_with(env!("CARGO_TARGET_TMPDIR")));
    Ok(())
}
