use std::io::Error;
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::constants::PREFIX;
use crate::settings::Settings;

#[derive(Debug, thiserror::Error)]
#[error("{PREFIX} cannot start bash for verify_script: {0}")]
pub(crate) struct StartError(Error);

pub(crate) fn replace(settings: &Settings, words: &[String]) -> StartError {
    StartError(
        Command::new(crate::constants::BASH)
            .arg(&settings.verify_script)
            .args(words)
            .exec(),
    )
}
