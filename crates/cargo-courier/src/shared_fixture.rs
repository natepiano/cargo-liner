//! The values and the files that the tests of several modules use.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::config::Settings;
use crate::identity::MachineName;

pub(crate) const LAPTOP: &str = "laptop";
/// The machine of the test.
pub(crate) const SERVER: &str = "server";

/// Writes the machines `SERVER` and `LAPTOP` to `folder` and loads the settings on `SERVER`.
pub(crate) fn settings(folder: &Path) -> Settings {
    fs::write(
        folder.join("machines.conf"),
        format!(
            "aliases={SERVER} {LAPTOP}\n{SERVER}.platform=linux\n{SERVER}.hosts=box\n\
             {LAPTOP}.platform=darwin\n{LAPTOP}.hosts=book\n"
        ),
    )
    .unwrap();
    let mut settings = Settings::load(folder);
    settings.machines.this = Some(MachineName::try_from(SERVER).unwrap());
    settings
}

/// The JSON `object` with the values of `changes` in place of its own.
pub(crate) fn changed(mut object: Value, changes: &Value) -> Value {
    for (key, value) in changes.as_object().unwrap() {
        object[key] = value.clone();
    }
    object
}

/// Puts a new file with `text` at `path`, because a second write to one file can wait for the
/// disk.
pub(crate) fn replace_file(path: &Path, text: &str) {
    if path.exists() {
        fs::remove_file(path).unwrap();
    }
    fs::write(path, text).unwrap();
}
