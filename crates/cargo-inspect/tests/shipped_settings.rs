//! Check the settings file that the crate ships.

mod support;

use std::fs;
use std::io;

use support::SETTINGS;
use support::refusal;
use support::tool_directory;
use support::with_tools;

const SHIPPED: &str = include_str!("../config.toml");

fn refused_settings(contents: &str) -> io::Result<String> {
    let dir = tool_directory()?;
    let file = dir.path().join("shipped.toml");
    fs::write(&file, contents)?;
    refusal(with_tools(&dir)?.env(SETTINGS, file), &["check"])
}

#[test]
fn the_shipped_file_has_each_key() -> io::Result<()> {
    // `settings::load` reads each key before it looks for the file of `verify_script`.
    assert_eq!(
        refused_settings(SHIPPED)?,
        "verify.sh: verify_script is not a file: /path/to/verify.sh\n"
    );
    Ok(())
}

#[test]
fn a_missing_key_is_named() -> io::Result<()> {
    let shipped: toml::Table = toml::from_str(SHIPPED).map_err(io::Error::other)?;
    for key in shipped.keys() {
        let mut settings = shipped.clone();
        settings.remove(key);
        let message = refused_settings(&toml::to_string(&settings).map_err(io::Error::other)?)?;
        assert!(
            message.contains(&format!("missing field `{key}`")),
            "{message}"
        );
    }
    Ok(())
}
