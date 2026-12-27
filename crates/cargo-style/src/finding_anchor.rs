//! Prove the source coordinate stored for a held finding.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::PathBuf;
use std::rc::Rc;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use crate::finding_source::CommitResolution;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::SourceText;
use crate::finding_source::TreeBlobs;
use crate::ledger_read::AnchorEvidence;
use crate::ledger_read::HeldAnchor;
use crate::source_lines::LineContinuity;
use crate::source_lines::SiteLine;
use crate::source_lines::SourceLines;
use crate::source_sites;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum NeedsJudgmentReason {
    #[serde(rename = "last follow commit is missing")]
    LastFollowCommitMissing,
    #[serde(rename = "recorded anchor commit is missing")]
    RecordedAnchorCommitMissing,
    #[serde(rename = "no judging ticket for source anchor")]
    NoJudgingTicket,
    #[serde(rename = "no source anchor matches the stored coordinate")]
    NoMatch,
    #[serde(rename = "source anchor is ambiguous between base and checkpoint")]
    Ambiguous,
    #[serde(rename = "source or input proof unreadable")]
    UnreadableProof,
}

/// The result of checking a held finding's source history and coordinate.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum FindingAnchor {
    Anchored(ResolvedAnchor),
    NeedsJudgment { reason: NeedsJudgmentReason },
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ResolvedAnchor {
    pub(crate) commit: String,
    pub(crate) path:   String,
    pub(crate) line:   usize,
}

impl FindingAnchor {
    pub(crate) fn prove(
        finding: &HeldAnchor,
        source: &mut FindingSource<'_>,
    ) -> Result<Self, FindingSourceFailure> {
        match &finding.evidence {
            AnchorEvidence::Followed(revision) => Ok(recorded_anchor(
                finding,
                source.resolve_commit(revision)?,
                NeedsJudgmentReason::LastFollowCommitMissing,
            )),
            AnchorEvidence::Recorded(revision) => Ok(recorded_anchor(
                finding,
                source.resolve_commit(revision)?,
                NeedsJudgmentReason::RecordedAnchorCommitMissing,
            )),
            AnchorEvidence::Judging(revisions) => {
                let mut candidates = Vec::new();
                for revision in revisions.candidates() {
                    if let CommitResolution::Resolved(commit) = source.resolve_commit(revision)?
                        && candidates.last().is_none_or(|prior| prior != commit)
                    {
                        candidates.push(commit.to_owned());
                    }
                }
                let mut versions = Vec::new();
                for commit in &candidates {
                    if let Some(blob) = source.blob(commit, &finding.path)? {
                        versions.push((commit.as_str(), blob.to_owned()));
                    }
                }
                AnchorSources::read(source, versions)?.prove(
                    source,
                    &finding.path,
                    finding.line,
                    &finding.text,
                )
            },
            AnchorEvidence::NoJudgingTicket => Ok(Self::NeedsJudgment {
                reason: NeedsJudgmentReason::NoJudgingTicket,
            }),
        }
    }

    fn at(finding: &HeldAnchor, commit: &str) -> Self {
        Self::Anchored(ResolvedAnchor {
            commit: commit.to_owned(),
            path:   finding.path.clone(),
            line:   finding.line,
        })
    }
}

fn recorded_anchor(
    finding: &HeldAnchor,
    commit: &CommitResolution,
    reason: NeedsJudgmentReason,
) -> FindingAnchor {
    match commit {
        CommitResolution::Resolved(commit) => FindingAnchor::at(finding, commit),
        CommitResolution::Unresolved => FindingAnchor::NeedsJudgment { reason },
    }
}

#[derive(Deserialize)]
struct AnchorBatch {
    repo:  PathBuf,
    sites: Vec<JudgingSite>,
}

#[derive(Deserialize)]
struct JudgingSite {
    candidates: Vec<String>,
    path:       String,
    line:       usize,
    expected:   String,
}

pub(crate) fn ticket_anchor(input: &str) -> Result<Value, Box<dyn Error>> {
    let batch: AnchorBatch = serde_json::from_str(input)?;
    if batch
        .sites
        .iter()
        .any(|site| !(1..=2).contains(&site.candidates.len()))
    {
        return Err("a judging site requires one or two commits".into());
    }
    let answers = FindingSource::open(&batch.repo).and_then(|mut source| {
        let mut groups = BTreeMap::new();
        for (index, site) in batch.sites.iter().enumerate() {
            groups
                .entry((&site.candidates, &site.path))
                .or_insert_with(Vec::new)
                .push(index);
        }
        let mut anchors = vec![Value::Null; batch.sites.len()];
        for ((candidates, path), indices) in groups {
            let mut versions = Vec::new();
            for commit in candidates {
                let TreeBlobs::Listed(entries) = source.tree(commit)? else {
                    return Err(FindingSourceFailure::UndecodableSyncedTree(commit.clone()));
                };
                if let Some(entry) = entries.get(path)
                    && entry.kind == EntryKind::Blob
                {
                    versions.push((commit.as_str(), entry.object.clone()));
                }
            }
            let sources = AnchorSources::read(&mut source, versions)?;
            for index in indices {
                let site = &batch.sites[index];
                let answer = sources.prove(&mut source, path, site.line, &site.expected)?;
                let objects = &sources.objects;
                anchors[index] = match answer {
                    FindingAnchor::Anchored(anchor) => {
                        json!({"commit":anchor.commit,"objects":objects,"commits":candidates})
                    },
                    FindingAnchor::NeedsJudgment { reason } => {
                        json!({"reason":reason,"objects":objects,"commits":candidates})
                    },
                };
            }
        }
        Ok(anchors)
    });
    Ok(match answers {
        Ok(anchors) => json!({"anchors":anchors}),
        Err(error) => json!({"git_error":crate::error_chain(&error)}),
    })
}

#[cfg(test)]
thread_local! {
    pub(crate) static ANCHOR_SOURCE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct AnchorSources<'a> {
    objects:  Vec<String>,
    evidence: AnchorLines<'a>,
}

enum AnchorLines<'a> {
    EqualBlobs(&'a str),
    Versions(Vec<(&'a str, Rc<SourceLines>)>),
}

impl<'a> AnchorSources<'a> {
    fn read(
        source: &mut FindingSource<'_>,
        versions: Vec<(&'a str, String)>,
    ) -> Result<Self, FindingSourceFailure> {
        if let [(_, after), (base, before)] = versions.as_slice()
            && after == before
        {
            return Ok(Self {
                objects:  Vec::new(),
                evidence: AnchorLines::EqualBlobs(base),
            });
        }
        let mut objects = Vec::new();
        let mut lines = Vec::new();
        for (commit, blob) in versions {
            #[cfg(test)]
            ANCHOR_SOURCE_READS.set(ANCHOR_SOURCE_READS.get() + 1);
            if let SourceText::Utf8(text) = source.source(&blob)? {
                lines.push((commit, Rc::clone(&text.lines)));
            }
            objects.push(blob);
        }
        objects.sort_unstable();
        Ok(Self {
            objects,
            evidence: AnchorLines::Versions(lines),
        })
    }

    fn prove(
        &self,
        source: &mut FindingSource<'_>,
        path: &str,
        line_number: usize,
        text: &str,
    ) -> Result<FindingAnchor, FindingSourceFailure> {
        let at = |commit: &str| {
            FindingAnchor::Anchored(ResolvedAnchor {
                commit: commit.to_owned(),
                path:   path.to_owned(),
                line:   line_number,
            })
        };
        let versions = match &self.evidence {
            AnchorLines::EqualBlobs(base) => return Ok(at(base)),
            AnchorLines::Versions(versions) => versions,
        };
        let mut matches = Vec::new();
        let expected = source_sites::trim(text);
        for (commit, lines) in versions {
            if let SiteLine::Text(line) = lines.line(line_number)
                && !expected.is_empty()
                && source_sites::trim(line) == expected
            {
                matches.push((*commit, line));
            }
        }
        Ok(match matches.as_slice() {
            [] => FindingAnchor::NeedsJudgment {
                reason: NeedsJudgmentReason::NoMatch,
            },
            [(commit, _)] => at(commit),
            [(checkpoint, after), (base, before), ..] => {
                if source.line_continuity(base, checkpoint, path, line_number)?
                    == LineContinuity::Unchanged
                    && before == after
                {
                    at(base)
                } else {
                    FindingAnchor::NeedsJudgment {
                        reason: NeedsJudgmentReason::Ambiguous,
                    }
                }
            },
        })
    }
}
