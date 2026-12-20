//! Read workspace lint records from verifier output.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

use regex::Regex;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use crate::constants::CHECKOUT_FLAG;
use crate::coverage;
use crate::coverage::CoverageError;
use crate::coverage::LintTool;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::TreeBlobs;
use crate::sites::Catalog;
use crate::sites::Tier;

pub(crate) const SUBCOMMAND: &str = "lint-records";
const SCHEMA: u32 = 1;
const TOOLS: [LintTool; 3] = [LintTool::Clippy, LintTool::Mend, LintTool::Rustfmt];

#[derive(Serialize)]
struct LintReply {
    schema:  u32,
    records: [LintRecord; TOOLS.len()],
    #[serde(skip_serializing_if = "Option::is_none")]
    target:  Option<LintTarget>,
}

#[derive(Serialize)]
struct LintTarget {
    tip:   String,
    tree:  String,
    scope: &'static str,
}

#[derive(Serialize)]
struct LintRecord {
    tool:        LintTool,
    passed:      bool,
    diagnostics: BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inputs:      Option<LintInputs>,
}

#[derive(Serialize)]
struct LintInputs {
    config_hash: String,
    rule_blobs:  BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub(crate) enum Verification {
    Output {
        output:   String,
        checkout: String,
    },
    Workspace {
        output:    String,
        checkout:  String,
        repo:      PathBuf,
        tip:       String,
        rewritten: bool,
        status:    i32,
    },
}

impl Verification {
    pub(crate) fn result(self) -> Value {
        self.prepare()
            .unwrap_or_else(|error| json!({"error":error.to_string()}))
    }

    fn prepare(self) -> Result<Value, LintRecordsFailure> {
        match self {
            Self::Output { output, checkout } => {
                Ok(json!({"records":read_records(&output,&checkout)?}))
            },
            Self::Workspace {
                output,
                checkout,
                repo,
                tip,
                rewritten,
                status,
            } => {
                let mut records = read_records(&output, &checkout)?;
                let target = TargetRequest {
                    repo,
                    revision: tip,
                    rewritten,
                }
                .prepare(&mut records)?;
                let failed = status != 0
                    || records
                        .iter()
                        .any(|record| !record.passed || !record.diagnostics.is_empty());
                let notice = if rewritten {
                    "style_sync: lint rewrote the checked tree; no successful coverage recorded"
                } else {
                    ""
                };
                Ok(
                    json!({"target":target,"records":records,"status":u8::from(failed),"notice":notice}),
                )
            },
        }
    }
}

struct TargetRequest {
    repo:      PathBuf,
    revision:  String,
    rewritten: bool,
}

#[derive(Debug, thiserror::Error)]
enum LintRecordsFailure {
    #[error(
        "usage: cargo style lint-records --checkout <path> [--repo <path> --tip <revision> [--rewritten]]"
    )]
    Usage,
    #[error("cannot read or write lint records")]
    Io(#[from] io::Error),
    #[error("cannot encode lint records")]
    Json(#[from] serde_json::Error),
    #[error("invalid lint log pattern")]
    Pattern(#[from] regex::Error),
    #[error(transparent)]
    Input(#[from] CoverageError),
    #[error("cannot resolve lint target {0}")]
    UnresolvedTip(String),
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
    let (Some(flag), Some(checkout)) = (arguments.next(), arguments.next()) else {
        return Err(LintRecordsFailure::Usage);
    };
    if flag != CHECKOUT_FLAG {
        return Err(LintRecordsFailure::Usage);
    }
    let target = TargetRequest::parse(arguments)?;
    let output = io::read_to_string(io::stdin().lock())?;
    let mut records = read_records(&output, checkout.to_str().unwrap_or_default())?;
    let target = target
        .map(|request| request.prepare(&mut records))
        .transpose()?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(
        &mut stdout,
        &LintReply {
            schema: SCHEMA,
            records,
            target,
        },
    )?;
    writeln!(stdout)?;
    Ok(())
}

impl TargetRequest {
    fn parse(
        mut arguments: impl Iterator<Item = OsString>,
    ) -> Result<Option<Self>, LintRecordsFailure> {
        let Some(repo_flag) = arguments.next() else {
            return Ok(None);
        };
        let (Some(repo), Some(tip_flag), Some(revision)) =
            (arguments.next(), arguments.next(), arguments.next())
        else {
            return Err(LintRecordsFailure::Usage);
        };
        if repo_flag != "--repo" || tip_flag != "--tip" {
            return Err(LintRecordsFailure::Usage);
        }
        let rewritten = match (arguments.next(), arguments.next()) {
            (None, None) => false,
            (Some(flag), None) if flag == "--rewritten" => true,
            _ => return Err(LintRecordsFailure::Usage),
        };
        Ok(Some(Self {
            repo: repo.into(),
            revision: revision
                .into_string()
                .map_err(|_| LintRecordsFailure::Usage)?,
            rewritten,
        }))
    }

    fn prepare(self, records: &mut [LintRecord]) -> Result<LintTarget, LintRecordsFailure> {
        let repo = &self.repo;
        let mut source = FindingSource::open(repo).map_err(CoverageError::from)?;
        let CommitResolution::Resolved(tip) = source
            .resolve_commit(&self.revision)
            .map_err(CoverageError::from)?
        else {
            return Err(LintRecordsFailure::UnresolvedTip(self.revision));
        };
        let tip = tip.clone();
        let tree = source
            .tree_id(&tip)
            .map_err(CoverageError::from)?
            .to_owned();
        let TreeBlobs::Listed(entries) = source.tree(&tip).map_err(CoverageError::from)? else {
            return Err(CoverageError::from(FindingSourceFailure::UnreadableTip(tip)).into());
        };
        let entries = Rc::clone(entries);
        let catalog = Catalog::read(repo).map_err(CoverageError::from)?;
        for record in records {
            let config_hash = coverage::config_digest(&mut source, &entries, record.tool)?;
            let rule_blobs = catalog
                .rules()
                .filter(|rule| rule.policy.tier == Tier::A && rule.mechanism == record.tool.name())
                .map(|rule| (rule.id.clone(), rule.pin.clone()))
                .collect();
            record.passed &= !self.rewritten;
            record.inputs = Some(LintInputs {
                config_hash,
                rule_blobs,
            });
        }
        Ok(LintTarget {
            tip,
            tree,
            scope: "workspace",
        })
    }
}

fn read_records(output: &str, checkout: &str) -> Result<[LintRecord; TOOLS.len()], regex::Error> {
    let color = Regex::new(r"\x1b\[[0-9;]*m")?;
    let location = Regex::new(r"(?:-->|:::|Diff in)[\s\x1c-\x1f]+(.+?):\d+(?::\d+)?")?;
    let mut records = TOOLS.map(|tool| LintRecord {
        tool,
        passed: false,
        diagnostics: BTreeMap::new(),
        inputs: None,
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
