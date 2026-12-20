//! Prepare the gate after the ticket owner checks the pipeline and blocked needs.

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::RequestError;
use super::proofs::Extraction;
use super::proofs::MechanicalEvidence;
use super::proofs::RenameRequest;
use super::proofs::RenameResults;
use crate::finding_source;
use crate::finding_source::FindingSource;
use crate::source_lines;
use crate::source_lines::LineMapping;
use crate::source_lines::PatchLineMap;
use crate::source_lines::SiteLine;
use crate::tokenizer;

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
        #[serde(default)]
        documentation: Vec<ApprovedAnchor>,
    },
    Renames(RenameRequest),
    Proposal {
        repo:        PathBuf,
        allowed:     BTreeSet<String>,
        widened:     BTreeSet<String>,
        #[serde(default)]
        mechanical:  BTreeSet<String>,
        #[serde(default)]
        evidence:    MechanicalEvidence,
        #[serde(default)]
        extractions: Vec<Extraction>,
        references:  BTreeSet<String>,
        moves:       Vec<(String, String)>,
    },
}

#[derive(Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
pub(super) enum GatePlan {
    Review {
        messages: Vec<String>,
    },
    CheckFootprint {
        base:  String,
        sites: Vec<DocumentationSite>,
    },
    RenameProofs(RenameResults),
    CheckRenames {
        extracted:  BTreeSet<String>,
        mechanical: BTreeSet<String>,
        changed:    BTreeSet<String>,
    },
}

impl GateInput {
    pub(super) fn plan(&self) -> Result<GatePlan, RequestError> {
        match self {
            Self::Renames(request) => Ok(GatePlan::RenameProofs(request.prove()?)),
            Self::Coverage {
                repo,
                recorded_base,
                style_branch,
                source_base,
                unjudged,
                documentation,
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
                let sites = documentation_sites(repo, &base, documentation)?;
                Ok(GatePlan::CheckFootprint { base, sites })
            },
            Self::Proposal {
                repo,
                allowed,
                widened,
                mechanical,
                evidence,
                extractions,
                references,
                moves,
            } => {
                let paths = ChangedPaths::read(repo)?;
                let mut mechanical = mechanical.clone();
                mechanical.extend(evidence.explained().into_iter().map(str::to_owned));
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
                    let edits = paths
                        .changed
                        .iter()
                        .filter(|path| allowed.contains(*path) || widened.contains(*path))
                        .cloned()
                        .collect();
                    let extracted = extractions
                        .iter()
                        .filter_map(|candidate| candidate.proved(repo, moves, &edits))
                        .collect();
                    return Ok(GatePlan::CheckRenames {
                        extracted,
                        mechanical,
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

/// The ticket owner checks the filed decision, ticket cells and build ownership.
#[derive(Deserialize)]
pub(super) struct ApprovedAnchor {
    commit: String,
    path:   String,
    line:   usize,
}

#[derive(Debug, Serialize)]
pub(super) struct DocumentationSite {
    path: String,
    line: usize,
    text: String,
}

fn documentation_sites(
    repo: &Path,
    base: &str,
    anchors: &[ApprovedAnchor],
) -> Result<Vec<DocumentationSite>, RequestError> {
    if anchors.is_empty() {
        return Ok(Vec::new());
    }
    let mut source = FindingSource::open(repo)?;
    let mut sites = Vec::new();
    for ApprovedAnchor { commit, path, line } in anchors {
        let Some(old) = source.blob(commit, path)?.map(str::to_owned) else {
            continue;
        };
        let Some(current) = source.blob(base, path)?.map(str::to_owned) else {
            continue;
        };
        let diff = finding_source::git(
            repo,
            "diff",
            &[
                "--no-ext-diff",
                "--no-textconv",
                "--unified=0",
                commit,
                base,
                "--",
                path,
            ],
        )?;
        let patch = finding_source::successful("diff", diff)?;
        let LineMapping::Mapped(mapped) =
            PatchLineMap::from(finding_source::git_text("diff", &patch)?).at(*line)
        else {
            continue;
        };
        let SiteLine::Text(original) = source.line(&old, *line)? else {
            continue;
        };
        let original = original.to_owned();
        let SiteLine::Text(text) = source.line(&current, mapped)? else {
            continue;
        };
        if original != text {
            continue;
        }
        let text = text.trim_end_matches(['\r', '\n']).to_owned();
        if documentation_line(source.text(&current)?, mapped) {
            sites.push(DocumentationSite {
                path: path.clone(),
                line: mapped,
                text,
            });
        }
    }
    Ok(sites)
}

fn documentation_line(text: &str, line: usize) -> bool {
    let chars: Vec<_> = text.chars().collect();
    let mut start = 1;
    let mut offset = 0;
    for span in tokenizer::read_with_comments(&chars).comments {
        start += chars[offset..span.start]
            .iter()
            .filter(|&&c| c == '\n')
            .count();
        offset = span.start;
        if start > line {
            break;
        }
        let comment = &chars[span.start..span.end];
        if matches!(
            comment,
            ['/', '/', '/' | '!', ..] | ['/', '*', '*' | '!', ..]
        ) && line - start
            < source_lines::split_lines(&comment.iter().collect::<String>()).count()
        {
            return true;
        }
    }
    false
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
