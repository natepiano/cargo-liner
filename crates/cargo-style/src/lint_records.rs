//! Read workspace lint records from verifier output.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::io::Write as _;
use std::process::ExitCode;

use regex::Regex;
use serde::Serialize;

use crate::constants::CHECKOUT_FLAG;
use crate::coverage::LintTool;

pub(crate) const SUBCOMMAND: &str = "lint-records";
const SCHEMA: u32 = 1;
const TOOLS: [LintTool; 3] = [LintTool::Clippy, LintTool::Mend, LintTool::Rustfmt];

#[derive(Serialize)]
struct LintReply {
    schema:  u32,
    records: [LintRecord; TOOLS.len()],
}

#[derive(Serialize)]
struct LintRecord {
    tool:        LintTool,
    passed:      bool,
    diagnostics: BTreeMap<String, usize>,
}

#[derive(Debug, thiserror::Error)]
enum LintRecordsFailure {
    #[error("usage: cargo style lint-records --checkout <path>")]
    Usage,
    #[error("cannot read or write lint records")]
    Io(#[from] io::Error),
    #[error("cannot encode lint records")]
    Json(#[from] serde_json::Error),
    #[error("invalid lint log pattern")]
    Pattern(#[from] regex::Error),
}

pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match answer(arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cargo-style: {}", crate::error_chain(&error));
            ExitCode::FAILURE
        },
    }
}

fn answer(mut arguments: impl Iterator<Item = OsString>) -> Result<(), LintRecordsFailure> {
    let (Some(flag), Some(checkout), None) = (arguments.next(), arguments.next(), arguments.next())
    else {
        return Err(LintRecordsFailure::Usage);
    };
    if flag != CHECKOUT_FLAG {
        return Err(LintRecordsFailure::Usage);
    }
    let output = io::read_to_string(io::stdin().lock())?;
    let records = read_records(&output, checkout.to_str().unwrap_or_default())?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(
        &mut stdout,
        &LintReply {
            schema: SCHEMA,
            records,
        },
    )?;
    writeln!(stdout)?;
    Ok(())
}

fn read_records(output: &str, checkout: &str) -> Result<[LintRecord; TOOLS.len()], regex::Error> {
    let color = Regex::new(r"\x1b\[[0-9;]*m")?;
    let location = Regex::new(r"(?:-->|:::|Diff in)[\s\x1c-\x1f]+(.+?):\d+(?::\d+)?")?;
    let mut records = TOOLS.map(|tool| LintRecord {
        tool,
        passed: false,
        diagnostics: BTreeMap::new(),
    });
    let mut active = None;
    let output = color.replace_all(output, "");
    for line in output.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ]) {
        if let Some((name, state)) = line
            .strip_prefix("style-lint: ")
            .and_then(|marker| marker.split_once(' '))
            && matches!(state, "start" | "passed")
            && let Some(index) = TOOLS.iter().position(|tool| tool.name() == name)
        {
            active = if state == "passed" {
                records[index].passed = true;
                None
            } else {
                Some(index)
            };
            continue;
        }
        if let Some(index) = active
            && let Some(location) = location.captures(line)
            && let Some(path) = diagnostic_path(&location[1], checkout)
        {
            *records[index].diagnostics.entry(path).or_default() += 1;
        }
    }
    Ok(records)
}

fn diagnostic_path(path: &str, checkout: &str) -> Option<String> {
    let (root, mut components) = path_parts(path);
    if !root.is_empty() {
        let (checkout_root, mut checkout_components) = path_parts(checkout);
        if root != checkout_root || !checkout_components.all(|part| components.next() == Some(part))
        {
            return None;
        }
    }
    let relative = components.collect::<Vec<_>>().join("/");
    Some(if relative.is_empty() {
        ".".to_owned()
    } else {
        relative
    })
}

fn path_parts(path: &str) -> (&str, impl Iterator<Item = &str>) {
    let root = match path {
        path if path.starts_with("//") && !path.starts_with("///") => "//",
        path if path.starts_with('/') => "/",
        _ => "",
    };
    (
        root,
        path.split('/').filter(|part| !matches!(*part, "" | ".")),
    )
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use serde_json::json;

    use super::read_records;

    #[test]
    fn counts_the_active_tools_diagnostics_and_records_pass_markers() -> Result<(), Box<dyn Error>>
    {
        let output = "\
--> ignored.rs:1\n\
\x1b[32mstyle-lint: mend start\x1b[0m\n\
  --> ./src/lib.rs:1:1\n\
style-lint: rustfmt start\n\
Diff in /checkout/src/lib.rs:2:\n\
Diff in /checkout-other/src/lib.rs:9:\n\
style-lint: rustfmt passed\u{2028}\
--> ignored.rs:1\n\
style-lint: clippy start\n\
  --> src//./lib.rs:3:1\n\
  ::: /checkout/src/lib.rs:5:1\n";
        assert_eq!(
            serde_json::to_value(read_records(output, "/checkout")?)?,
            json!([
                {"tool":"clippy", "passed":false, "diagnostics":{"src/lib.rs":2}},
                {"tool":"mend", "passed":false, "diagnostics":{"src/lib.rs":1}},
                {"tool":"rustfmt", "passed":true, "diagnostics":{"src/lib.rs":1}},
            ])
        );
        Ok(())
    }

    #[test]
    fn keeps_unfinished_tools_and_normalizes_paths_without_reading_the_checkout()
    -> Result<(), Box<dyn Error>> {
        let [clippy, mend, rustfmt] = read_records(
            "style-lint: clippy start\n--> //checkout/./src/../lib.rs:١:٢\n\
             --> /checkout/lib.rs:1\n--> //checkout:2",
            "//checkout/",
        )?;
        assert!(!clippy.passed && !mend.passed && !rustfmt.passed);
        assert_eq!(
            clippy.diagnostics.into_iter().collect::<Vec<_>>(),
            [(".".to_owned(), 1), ("src/../lib.rs".to_owned(), 1),]
        );
        assert!(mend.diagnostics.is_empty() && rustfmt.diagnostics.is_empty());
        Ok(())
    }
}
