//! Keep setup decisions and both catalog reads in one process across checkout creation.
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io;
use std::io::Read;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::RequestError;
use super::lint_cleanup::Cleanup;
use super::lint_records::Verification;
use super::lint_supervision::Supervision;
use super::paths::TicketPaths;
use super::renames::ApprovedEdits;
use super::renames::BindingEdits;
use crate::coverage::TicketCoverage;
use crate::git_objects;
use crate::rule_snapshot::RuleCatalog;
use crate::sites::Evaluation;
use crate::source_lines;
use crate::ticket;
use crate::ticket::ReaderRequirements;
use crate::tip_view;
use super::pipeline::Pipeline;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Setup {
    CheckReader {
        requirements: ReaderRequirements,
    },
    ApprovedEdits(ApprovedEdits),
    BindingEdits(BindingEdits),
    Pipeline(Pipeline),
    LintCleanup(Cleanup),
    LintSupervision(Supervision),
    LintRecords(Verification),
    TicketCoverage(Box<TicketCoverage>),
    TicketSnapshot {
        repo:    PathBuf,
        ledger:  PathBuf,
        request: Value,
    },
    TicketPaths(TicketPaths),
    LineCounts(LineCounts),
    RuleCatalog(RuleCatalog),
    RuleEvaluation(Box<Evaluation>),
    Validate {
        check: Validation,
    },
    Pilot {
        arguments: Vec<String>,
        families:  Vec<String>,
        manifests: BTreeMap<String, String>,
        quoted:    BTreeMap<String, String>,
    },
    PilotPlans {
        name:     String,
        families: Vec<String>,
        launched: Vec<String>,
        selected: Vec<String>,
    },
    Fields {
        text:         String,
        replacements: Vec<(String, String)>,
    },
    Plans {
        families: Vec<String>,
        rules:    Vec<(String, String, String)>,
    },
    Scope {
        text:     String,
        packages: Vec<String>,
    },
    Branch {
        name:        String,
        tip:         String,
        exists:      bool,
        integration: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind_of_check", rename_all = "snake_case")]
enum Validation {
    BranchPoint {
        expected: String,
        actual:   String,
        repo:     String,
        name:     String,
    },
    Legacy {
        branch:   String,
        suffix:   String,
        branches: Vec<String>,
    },
    Checkout {
        path:   String,
        branch: String,
        state:  Checkout,
    },
    Document {
        path:     String,
        name:     String,
        branch:   String,
        kind:     String,
        recorded: String,
    },
    Route {
        name:       String,
        registered: bool,
        prepared:   bool,
        checkout:   String,
        branch:     String,
        timer:      bool,
        document:   bool,
        pilot:      bool,
    },
    Output {
        word:     String,
        approved: Vec<String>,
    },
    LogPaths {
        log:         String,
        resolved:    String,
        checkout:    String,
        doc:         String,
        live:        String,
        destination: String,
    },
    Log {
        name:    String,
        matches: bool,
    },
    MergeUnit {
        parent:  String,
        serving: bool,
    },
    Bootstrap {
        path:       String,
        repository: String,
        state:      Destination,
    },
    LegacyLog {
        path:  String,
        state: LegacyLog,
    },
    Enrollment {
        name:       String,
        doc:        String,
        branch:     String,
        repository: String,
        state:      Enrollment,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Destination {
    Conflict,
    Foreign,
    Ready,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyLog {
    Missing,
    Conflict,
    Directory,
    Ready,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Enrollment {
    Registered,
    WrongBranch,
    WrongMain,
    WrongRepository,
    Ready,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Checkout {
    MissingPoint,
    Foreign,
    Occupied,
    On(String),
}

pub(super) fn serve(input: impl Read) -> Result<(), RequestError> {
    ticket::select_search_locale();
    let mut output = io::stdout().lock();
    let mut readers = HashMap::new();
    for request in serde_json::Deserializer::from_reader(input).into_iter::<Setup>() {
        let answer = match request.map_err(RequestError::Decode)? {
            Setup::RuleEvaluation(input) => input.with_readers(&mut readers),
            other => other
                .decide()
                .unwrap_or_else(|reason| json!({"refusal":reason})),
        };
        serde_json::to_writer(&mut output, &answer).map_err(RequestError::Encode)?;
        writeln!(output)?;
        output.flush()?;
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct LineCounts {
    repo:   PathBuf,
    blobs:  Vec<String>,
    cached: Vec<String>,
}

impl LineCounts {
    /// Confirm each object in one Git batch. Decode only the blobs without a stored count.
    pub(super) fn read(&self) -> Value {
        let Self {
            repo,
            blobs,
            cached,
        } = self;
        let output = match git_objects::blob_batch(repo, blobs) {
            Ok(output) => output,
            Err(error) => return json!({"status":-1,"stderr":error.to_string()}),
        };
        if !output.status.success() {
            return json!({"status":output.status.code().unwrap_or(-1),"stderr":String::from_utf8_lossy(&output.stderr)});
        }
        let mut remaining = output.stdout.as_slice();
        let mut counts = BTreeMap::new();
        for id in blobs {
            let Ok(Some(bytes)) = git_objects::next_blob(&mut remaining, id) else {
                return json!({"status":0,"stderr":format!("{id}: invalid Git blob response")});
            };
            if cached.binary_search(id).is_ok() {
                continue;
            }
            let Ok(text) = str::from_utf8(bytes) else {
                return json!({"invalid_utf8":bytes});
            };
            counts.insert(id, source_lines::split_lines(text).count());
        }
        json!({"counts":counts})
    }
}

impl Setup {
    fn decide(self) -> Result<Value, String> {
        match self {
            Self::CheckReader { requirements } => Ok(match requirements.check() {
                Ok(()) => json!({"ready": true}),
                Err(reason) => json!({"error": reason.to_string()}),
            }),
            Self::ApprovedEdits(edits) => Ok(edits.plan()),
            Self::BindingEdits(edits) => edits.check(),
            Self::Pipeline(input) => input
                .check()
                .map(|result| json!({"result": result}))
                .map_err(|error| format!("cargo-style: {}", crate::error_chain(&error))),
            Self::LintCleanup(input) => input.decide(),
            Self::LintSupervision(input) => input.decide(),
            Self::LintRecords(input) => Ok(input.result()),
            Self::TicketCoverage(input) => {
                serde_json::to_value(input.read()).map_err(|error| error.to_string())
            },
            Self::TicketSnapshot {
                repo,
                ledger,
                request,
            } => {
                if !repo.is_dir() {
                    return Ok(
                        json!({"error":"ticket requires --repo <worktree> --ledger <file>"}),
                    );
                }
                Ok(ticket::read_snapshot(&ledger, &repo, "checkpoint", request).unwrap_or_else(
                    |error| json!({"error":crate::error_chain(error.as_ref()).replace(['\r', '\n'], " ")}),
                ))
            },
            Self::TicketPaths(input) => Ok(input.read()),
            Self::LineCounts(input) => Ok(input.read()),
            Self::RuleCatalog(input) => Ok(input.read()),
            Self::RuleEvaluation(input) => Ok(input.evaluate()),
            Self::Validate { check } => check.validate(),
            Self::Pilot {
                arguments,
                families,
                manifests,
                quoted,
            } => pilot(&arguments, &families, &manifests, &quoted),
            Self::PilotPlans {
                name,
                families,
                launched,
                selected,
            } => {
                let units = families
                    .iter()
                    .filter(|f| launched.contains(f) || selected.contains(f))
                    .map(|f| format!("{name}-{f}"))
                    .collect::<Vec<_>>();
                let edit = families
                    .iter()
                    .filter(|f| !launched.contains(f))
                    .collect::<Vec<_>>();
                Ok(json!({"units":units.join(", "),"edit":edit}))
            },
            Self::Fields { text, replacements } => {
                let mut lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
                for (field, value) in replacements {
                    let prefix = format!("- **{field}:** ");
                    let line = format!("{prefix}{value}");
                    if let Some(existing) = lines.iter_mut().find(|l| l.starts_with(&prefix)) {
                        *existing = line;
                    } else {
                        let index = lines
                            .iter()
                            .position(|l| l == "## Production Context")
                            .ok_or("'## Production Context' is not in list")?;
                        lines.insert(index + 1, line);
                    }
                }
                Ok(json!({"text":lines.join("\n")+"\n"}))
            },
            Self::Plans { families, rules } => {
                let lines = rules
                    .iter()
                    .filter(|(family, _, _)| families.contains(family))
                    .map(|(_, id, tier)| format!("  - `{id}` — tier {tier}"))
                    .collect::<Vec<_>>();
                Ok(json!({"lines":lines}))
            },
            Self::Scope { text, packages } => scope(&text, &packages),
            Self::Branch {
                name,
                tip,
                exists,
                integration,
            } => Ok(
                json!({"integration":name.ends_with(&integration),"create_from":if exists {""}else{tip.as_str()}}),
            ),
        }
    }
}

impl Validation {
    fn validate(self) -> Result<Value, String> {
        match self {
            Self::BranchPoint {
                expected,
                actual,
                repo,
                name,
            } => {
                if expected != actual {
                    return Err(format!(
                        "{repo} already has style production {name} on branch point {actual}; one branch point per repository"
                    ));
                }
            },
            Self::Legacy {
                branch,
                suffix,
                branches,
            } => {
                let matches = branches
                    .into_iter()
                    .filter(|b| b.replace('/', "-") == suffix)
                    .collect::<Vec<_>>();
                if matches.len() > 1 {
                    return Err(format!(
                        "{branch}: more than one branch point matches: {}",
                        matches.join(", ")
                    ));
                }
                return Ok(json!({"point":matches.first().unwrap_or(&suffix)}));
            },
            Self::Checkout {
                path,
                branch,
                state,
            } => match state {
                Checkout::MissingPoint => {
                    return Err(format!("{path}: no recorded branch point for {branch}"));
                },
                Checkout::Foreign => return Err(format!("{path}: belongs to another repository")),
                Checkout::Occupied => {
                    return Err(format!(
                        "{path}: is not an empty directory or a style worktree"
                    ));
                },
                Checkout::On(actual) if actual != branch => {
                    return Err(format!("{path}: must be on {branch}"));
                },
                Checkout::On(_) => {},
            },
            Self::Document {
                path,
                name,
                branch,
                kind,
                recorded,
            } => {
                if kind != "style" || recorded != branch {
                    return Err(format!("{path}: does not describe {name} on {branch}"));
                }
            },
            Self::Route {
                name,
                registered,
                prepared,
                checkout,
                branch,
                timer,
                document,
                pilot,
            } => {
                if !registered && !prepared {
                    return Err(format!(
                        "the serving merge unit must prepare {checkout} on {branch}"
                    ));
                }
                let existing = timer && document;
                if existing && pilot {
                    return Err(format!("--pilot applies only while creating {name}"));
                }
                return Ok(json!({"attach":existing}));
            },
            other => return other.enrollment(),
        }
        Ok(json!({}))
    }
    fn enrollment(self) -> Result<Value, String> {
        match self {
            Self::Output { word, approved } => {
                if !approved.contains(&word) {
                    return Err(format!("repo name is not approved: {word}"));
                }
            },
            Self::LogPaths {
                log,
                resolved,
                checkout,
                doc,
                live,
                destination,
            } => {
                if log != resolved
                    || !Path::new(&resolved).starts_with(&checkout)
                    || resolved == checkout
                    || resolved == doc
                {
                    return Err(format!("{log}: expected a separate log below {checkout}"));
                }
                if live == destination {
                    return Err(format!(
                        "{live}: the live document and log need separate files"
                    ));
                }
            },
            Self::Log {
                name,
                matches: false,
            } => return Err(format!("{name}: --log differs from the staff record")),
            Self::MergeUnit {
                parent,
                serving: false,
            } => {
                return Err(format!(
                    "{parent}: add a serving merge unit before creating the style production"
                ));
            },
            Self::Bootstrap {
                path,
                repository,
                state,
            } => match state {
                Destination::Conflict => {
                    return Err(format!("{path}: conflicts with the legacy style bootstrap"));
                },
                Destination::Foreign => {
                    return Err(format!("{path}: expected a file in {repository}"));
                },
                Destination::Ready => {},
            },
            Self::LegacyLog { path, state } => match state {
                LegacyLog::Missing => {
                    return Err(format!(
                        "{path}: conflicts with the missing legacy style log"
                    ));
                },
                LegacyLog::Conflict => {
                    return Err(format!("{path}: conflicts with the legacy style log"));
                },
                LegacyLog::Directory => return Err(format!("{path}: expected a log file")),
                LegacyLog::Ready => {},
            },
            Self::Enrollment {
                name,
                doc,
                branch,
                repository,
                state,
            } => match state {
                Enrollment::Registered => {
                    return Err(format!(
                        "{name}: the legacy style bootstrap already has a staff row"
                    ));
                },
                Enrollment::WrongBranch => {
                    return Err(format!(
                        "{doc}: expected an unregistered style bootstrap on {branch}"
                    ));
                },
                Enrollment::WrongMain => {
                    return Err(format!("{repository}: expected the main checkout on main"));
                },
                Enrollment::WrongRepository => {
                    return Err(format!("{doc}: expected a worktree of {repository}"));
                },
                Enrollment::Ready => {},
            },
            Self::Log { .. } | Self::MergeUnit { .. } => {},
            _ => return Err("invalid enrollment check".to_owned()),
        }
        Ok(json!({}))
    }
}

fn pilot(
    arguments: &[String],
    families: &[String],
    manifests: &BTreeMap<String, String>,
    quoted: &BTreeMap<String, String>,
) -> Result<Value, String> {
    let members = tip_view::workspace_members(manifests).map_err(|e| e.to_string())?;
    let mut selected = Vec::new();
    let mut units = Vec::new();
    for argument in arguments {
        let mut parts = argument.splitn(2, '=');
        let unit = parts.next().unwrap_or_default();
        let Some(family) = families
            .iter()
            .find(|family| unit == family.as_str() || unit.ends_with(&format!("-{family}")))
        else {
            return Err(format!(
                "unknown pilot unit {}",
                quoted.get(unit).ok_or("missing unit spelling")?
            ));
        };
        if selected.contains(&family) {
            return Err(format!(
                "duplicate pilot unit {}",
                quoted.get(unit).ok_or("missing unit spelling")?
            ));
        }
        selected.push(family);
        let mut packages = Vec::new();
        for package in parts.flat_map(|part| part.split(',')).map(str::trim) {
            if !members.iter().any(|member| member.package == package) {
                return Err(format!(
                    "unknown pilot crate {}",
                    quoted.get(package).ok_or("missing package spelling")?
                ));
            }
            if !packages.contains(&package) {
                packages.push(package);
            }
        }
        units.push(json!({"family":family,"packages":packages}));
    }
    Ok(json!({"units":units}))
}

fn scope(text: &str, packages: &[String]) -> Result<Value, String> {
    let mut lines = text.split_inclusive('\n').collect::<Vec<_>>();
    let start = lines
        .iter()
        .position(|l| *l == "## Delegation Context\n")
        .ok_or("missing delegation context")?
        + 1;
    let stop = lines[start..]
        .iter()
        .position(|l| l.starts_with("## "))
        .map_or(lines.len(), |n| start + n);
    let mut index = 0;
    lines.retain(|line| {
        let keep = !(start..stop).contains(&index)
            || !line
                .trim_start_matches(['-', ' '])
                .starts_with("**Pilot scope:**");
        index += 1;
        keep
    });
    let scope = format!("- **Pilot scope:** {}\n", packages.join(", "));
    if !packages.is_empty() {
        let mut pos = lines[start..]
            .iter()
            .position(|l| l.starts_with("- **Family:**"))
            .ok_or("missing family")?
            + start
            + 1;
        while lines.get(pos).is_some_and(|l| l.starts_with("  - ")) {
            pos += 1;
        }
        lines.insert(pos, &scope);
    }
    Ok(json!({"text":lines.concat()}))
}
