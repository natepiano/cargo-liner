//! The gate mode of a fixture repository's configuration.

use std::fs;
use std::path::Path;

use cargo_berth_test_support::CONFIGURATION_PATH;

/// Rewrite the fixture’s configured gate mode.
///
/// # Panics
/// Panics when the fixture configuration cannot be read or written.
pub fn set_gate_mode(repository_root: &Path, mode: &str) {
    let configuration_path = repository_root.join(CONFIGURATION_PATH);
    let configuration = fs::read_to_string(&configuration_path).expect("configuration should read");
    let updated = configuration
        .lines()
        .map(|line| {
            if line.starts_with("gate_mode") {
                format!("gate_mode = \"{mode}\"")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(configuration_path, format!("{updated}\n")).expect("configuration should write");
}
