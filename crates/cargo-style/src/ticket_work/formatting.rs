//! Prepare read-only formatting commands. The production queue runs Cargo.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use regex::Regex;
use serde::Deserialize;
use serde::Serialize;
use toml::Table;
use toml::Value;

use super::RequestError;
use super::gate::ChangedPaths;
use crate::tip_view;

const CARGO: &[&str] = &[
    "cargo",
    "+nightly",
    "fmt",
    "--all",
    "--check",
    "--verbose",
    "--message-format",
    "short",
    "--",
    "--verbose",
];
const RUSTFMT: &[&str] = &[
    "rustfmt",
    "+nightly",
    "--check",
    "--files-with-diff",
    "--edition",
];

#[derive(Deserialize)]
pub(super) struct FormatCheck {
    repo:    PathBuf,
    cargo:   Option<Report>,
    #[serde(default)]
    rustfmt: BTreeMap<String, Report>,
}

#[derive(Deserialize)]
struct Report {
    status: i32,
    stdout: String,
    stderr: String,
}

#[derive(Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
pub(super) enum FormatAction {
    Run { command: Vec<String> },
    Review { messages: Vec<String> },
    Pass,
}

impl FormatCheck {
    pub(super) fn next(&self) -> Result<FormatAction, RequestError> {
        let root = self.repo.canonicalize()?;
        let mut changed = BTreeMap::new();
        for path in ChangedPaths::read(&root)?.changed {
            let file = root.join(&path);
            if !tip_view::is_rust_path(&path) || !file.is_file() {
                continue;
            }
            let target = file.canonicalize()?;
            if !target.starts_with(&root) {
                return Err(RequestError::Format(format!(
                    "{path} resolves to {}, outside the repo",
                    target.display()
                )));
            }
            let _ = changed.insert(path, target);
        }
        if changed.is_empty() {
            return Ok(FormatAction::Pass);
        }
        let Some(cargo) = &self.cargo else {
            return Ok(FormatAction::Run {
                command: CARGO.iter().copied().map(String::from).collect(),
            });
        };
        let listed = cargo.listed("cargo +nightly fmt --check")?;
        let mut visited: BTreeSet<_> = cargo
            .stdout
            .lines()
            .filter_map(|line| line.strip_prefix("Formatting "))
            .map(|path| resolved(root.join(path)))
            .collect();
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        for target in changed.values() {
            if visited.insert(target.clone()) {
                let edition = package_edition(&root, target)?;
                groups
                    .entry(edition)
                    .or_default()
                    .push(target.display().to_string());
            }
        }
        let mut named = BTreeSet::new();
        for (edition, paths) in groups {
            let Some(report) = self.rustfmt.get(&edition) else {
                let command = RUSTFMT
                    .iter()
                    .copied()
                    .map(String::from)
                    .chain([edition])
                    .chain(paths)
                    .collect();
                return Ok(FormatAction::Run { command });
            };
            named.extend(report.listed("rustfmt +nightly --check")?);
        }
        let mut messages = Vec::new();
        for (path, target) in changed {
            for (judge, files) in [
                ("cargo +nightly fmt", &listed),
                ("rustfmt +nightly", &named),
            ] {
                if files.contains(&target) {
                    messages.push(format!("review: not formatted ({judge}): {path}"));
                }
            }
        }
        if messages.is_empty() {
            Ok(FormatAction::Pass)
        } else {
            Ok(FormatAction::Review { messages })
        }
    }
}

fn resolved(path: PathBuf) -> PathBuf { path.canonicalize().unwrap_or(path) }

impl Report {
    fn listed(&self, label: &str) -> Result<BTreeSet<PathBuf>, RequestError> {
        if self.status == 0 {
            return Ok(BTreeSet::new());
        }
        let failure = |detail: &str| RequestError::Format(format!("{label} failed: {detail}"));
        if self.status != 1 {
            let detail = [self.stderr.trim(), self.stdout.trim()]
                .into_iter()
                .find(|text| !text.is_empty());
            return Err(detail.map_or_else(|| failure(&format!("exit {}", self.status)), failure));
        }
        let error = Regex::new(r"(?im)^error\b")
            .map_err(|error| RequestError::Format(error.to_string()))?;
        if let Some(found) = error.find(&self.stderr) {
            return Err(failure(self.stderr[found.start()..].trim()));
        }
        let lines: Vec<_> = self
            .stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let files: BTreeSet<_> = lines
            .iter()
            .filter(|line| tip_view::is_rust_path(line) && Path::new(line).is_absolute())
            .map(|line| resolved(PathBuf::from(line)))
            .collect();
        if files.is_empty() {
            return Err(if lines.is_empty() {
                failure("exit 1")
            } else {
                failure(&lines.join("\n"))
            });
        }
        Ok(files)
    }
}

fn package_edition(root: &Path, target: &Path) -> Result<String, RequestError> {
    let mut manifests = Vec::new();
    for folder in target
        .ancestors()
        .skip(1)
        .take_while(|path| path.starts_with(root))
    {
        let path = folder.join("Cargo.toml");
        if path.is_file() {
            let text = fs::read_to_string(&path)?;
            let manifest: Table =
                toml::from_str(&text).map_err(|source| RequestError::Manifest {
                    path:   path.display().to_string(),
                    source: Box::new(source),
                })?;
            manifests.push(manifest);
        }
    }
    let relative = target.strip_prefix(root).unwrap_or(target).display();
    for (index, manifest) in manifests.iter().enumerate() {
        let Some(package) = manifest.get("package").and_then(Value::as_table) else {
            continue;
        };
        let Some(edition) = package.get("edition") else {
            return Ok("2015".to_owned());
        };
        let value = if edition.get("workspace").and_then(Value::as_bool) == Some(true) {
            manifests[index..]
                .iter()
                .find_map(|item| item.get("workspace").and_then(Value::as_table))
                .and_then(|workspace| workspace.get("package"))
                .and_then(|shared| shared.get("edition"))
        } else {
            Some(edition)
        };
        return value
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                RequestError::Format(format!(
                    "{relative}: its package has no edition that rustfmt can take"
                ))
            });
    }
    Err(RequestError::Format(format!(
        "{relative} is in no package, so rustfmt has no edition for it"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_errors_override_diffs_and_exit_one_requires_a_file() {
        for (status, stdout, stderr, reason) in [
            (
                1,
                "/lib.rs\n",
                "warning: option\nError: expected item\n",
                "Error: expected item",
            ),
            (1, "Usage: rustfmt\n", "", "Usage: rustfmt"),
            (1, "", "", "exit 1"),
            (101, "", "panic", "panic"),
        ] {
            let report = Report {
                status,
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            };
            assert_eq!(
                report.listed("fmt").err().map(|error| error.to_string()),
                Some(format!("fmt failed: {reason}"))
            );
        }
    }
}
