use std::io::Error;
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::constants::BASH;
use crate::constants::PREFIX;
use crate::constants::SETTINGS;
use crate::settings::Settings;

#[derive(Debug, thiserror::Error)]
#[error("{PREFIX} cannot start bash for verify_script: {0}")]
pub(crate) struct StartError(Error);

pub(crate) fn replace(settings: &Settings, words: &[String]) -> StartError {
    StartError(
        Command::new(BASH)
            .arg(&settings.verify_script)
            .args(words)
            // A `CARGO_*` variable changes each saved-result key of the script.
            .env_remove(SETTINGS)
            .exec(),
    )
}
