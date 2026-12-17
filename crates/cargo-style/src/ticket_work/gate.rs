//! Prepare the gate after the ticket owner checks the pipeline and blocked needs.

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::RequestError;
use crate::finding_source;

/// Item 1691 supplies the current assignment, judgments and approved ticket paths.
#[derive(Deserialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub(super) enum GateInput {
    Coverage {
        repo:          PathBuf,
        recorded_base: String,
        style_branch:  String,
        source_base:   String,
        unjudged:      Vec<(String, String)>,
    },
    Proposal {
        repo:       PathBuf,
        allowed:    BTreeSet<String>,
        widened:    BTreeSet<String>,
        mechanical: BTreeSet<String>,
        references: BTreeSet<String>,
        moves:      Vec<(String, String)>,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
pub(super) enum GatePlan {
    Review { messages: Vec<String> },
    CheckFootprint { base: String },
    CheckRenames { changed: BTreeSet<String> },
}

impl GateInput {
    pub(super) fn plan(&self) -> Result<GatePlan, RequestError> {
        match self {
            Self::Coverage {
                repo,
                recorded_base,
                style_branch,
                source_base,
                unjudged,
            } => {
                if !unjudged.is_empty() {
                    let messages = unjudged
                        .iter()
                        .map(|(rule, path)| format!("unjudged: {rule} {path}"))
                        .collect();
                    return Ok(GatePlan::Review { messages });
                }
                let base = if source_base.is_empty() {
                    coverage_base(repo, recorded_base, style_branch)?
                } else {
                    source_base.clone()
                };
                Ok(GatePlan::CheckFootprint { base })
            },
            Self::Proposal {
                repo,
                allowed,
                widened,
                mechanical,
                references,
                moves,
            } => {
                let paths = ChangedPaths::read(repo)?;
                let refused: Vec<_> = paths
                    .changed
                    .iter()
                    .filter(|path| {
                        !allowed.contains(*path)
                            && !widened.contains(*path)
                            && !mechanical.contains(*path)
                    })
                    .filter(|path| paths.replaced.contains(*path) || !references.contains(*path))
                    .map(|path| outside_refusal(path, moves))
                    .collect();
                if refused.is_empty() {
                    return Ok(GatePlan::CheckRenames {
                        changed: paths.changed,
                    });
                }
                Ok(GatePlan::Review {
                    messages: vec![format!(
                        "files outside approved findings: {}",
                        refused.join(", ")
                    )],
                })
            },
        }
    }
}

pub(super) struct ChangedPaths {
    pub(super) changed: BTreeSet<String>,
    replaced:           BTreeSet<String>,
}

impl ChangedPaths {
    pub(super) fn read(repo: &Path) -> Result<Self, RequestError> {
        let output = finding_source::git(
            repo,
            "status",
            &["--porcelain=v1", "-z", "--untracked-files=all"],
        )?;
        let bytes = finding_source::successful("status", output)?;
        Self::parse(finding_source::git_text("status", &bytes)?)
    }

    /// Only an in-place edit can use an approved reference proof.
    fn parse(status: &str) -> Result<Self, RequestError> {
        let mut changed = BTreeSet::new();
        let mut replaced = BTreeSet::new();
        let mut entries = status.split_terminator('\0');
        while let Some(entry) = entries.next() {
            let (flags, rest) = entry.split_at_checked(2).ok_or(RequestError::Status)?;
            let path = rest
                .strip_prefix(' ')
                .filter(|path| !path.is_empty())
                .ok_or(RequestError::Status)?;
            let _ = changed.insert(path.to_owned());
            if !matches!(flags, " M" | "M " | "MM") {
                let _ = replaced.insert(path.to_owned());
            }
            if flags.contains(['R', 'C']) {
                let old = entries
                    .next()
                    .filter(|path| !path.is_empty())
                    .ok_or(RequestError::Status)?;
                let _ = changed.insert(old.to_owned());
                let _ = replaced.insert(old.to_owned());
            }
        }
        Ok(Self { changed, replaced })
    }
}

fn outside_refusal(path: &str, moves: &[(String, String)]) -> String {
    for (old, new) in moves {
        for file in [old, new] {
            let folder = file.strip_suffix(".rs").unwrap_or(file);
            if path
                .strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/'))
            {
                return format!(
                    "{path} (in {folder}/, the folder of a renamed module: a person moves it)"
                );
            }
        }
    }
    format!("{path} (change is not an approved rename reference)")
}

fn coverage_base(repo: &Path, recorded: &str, branch: &str) -> Result<String, RequestError> {
    if branch.is_empty() {
        return Ok(recorded.to_owned());
    }
    let resolved = finding_source::git(
        repo,
        "rev-parse",
        &[
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{branch}^{{commit}}"),
        ],
    )?;
    if resolved.status.code() == Some(1) {
        return Ok(recorded.to_owned());
    }
    let tip = finding_source::successful("rev-parse", resolved)?;
    let merged = finding_source::git(
        repo,
        "merge-base",
        &["HEAD", finding_source::git_text("rev-parse", &tip)?.trim()],
    )?;
    if merged.status.code() == Some(1) {
        return Ok(recorded.to_owned());
    }
    let bytes = finding_source::successful("merge-base", merged)?;
    let base = finding_source::git_text("merge-base", &bytes)?.trim();
    let ancestry =
        finding_source::git(repo, "merge-base", &["--is-ancestor", "--", recorded, base])?;
    if ancestry.status.code() == Some(1) {
        return Ok(recorded.to_owned());
    }
    let _ = finding_source::successful("merge-base", ancestry)?;
    Ok(base.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_and_renames_exclude_both_paths_from_reference_edits() -> Result<(), RequestError> {
        let paths =
            ChangedPaths::parse(" M old\0R  new\0old\0 C copy\0source\0MM other\0?? file\0")?;
        assert_eq!(
            paths.changed,
            ["old", "new", "copy", "source", "other", "file"]
                .map(String::from)
                .into()
        );
        assert_eq!(
            paths.replaced,
            ["old", "new", "copy", "source", "file"]
                .map(String::from)
                .into()
        );
        assert!(ChangedPaths::parse("R  new\0").is_err());
        Ok(())
    }
}
