//! The values and the files that the tests of several modules use.

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::identity::MachineName;
use crate::routing;

pub(crate) const LAPTOP: &str = "laptop";
/// The machine of the test.
pub(crate) const SERVER: &str = "server";
/// A UUID of version 4, which a Claude conversation has.
pub(crate) const VERSION_4: &str = "0b0e5c1a-8d5f-4c55-9a3e-2f1d6c7b8a90";
/// A UUID of version 7, which a message has.
pub(crate) const VERSION_7: &str = "01900000-0000-7000-8000-00000000000a";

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
    settings.waits.short = Ok(Duration::from_secs(30));
    settings.waits.fast = Ok(Duration::from_secs(8));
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

/// Writes the staff record with `rows` at `staff`, and its index.
pub(crate) fn write_staff(staff: &Path, rows: &[Value], settings: &Settings) {
    replace_file(staff, &json!({ "schema": 2, "rows": rows }).to_string());
    // The replacement of an old index can wait for the disk.
    drop(fs::remove_file(staff.with_extension("index.json")));
    let words = ["build".into(), "--staff".into(), staff.into()];
    assert_eq!(
        routing::run(Arguments::new("staff-index", words.into_iter()), settings),
        ExitCode::SUCCESS
    );
}
