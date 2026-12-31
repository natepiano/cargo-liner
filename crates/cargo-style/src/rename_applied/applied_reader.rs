//! Select and cache rename proofs for one finding reply.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use super::AppliedError;
use super::InlineModulePair;
use super::InlineModuleRename;
use super::RenameApplied;
use super::file;
use super::qualified;
use super::read_source;
use crate::applied_tickets::BuildComparison;
use crate::applied_tickets::TicketComparison;
use crate::binding;
use crate::binding::AppliedCompanions;
use crate::binding::BindingOutcome;
use crate::binding::BindingProof;
use crate::binding::ComparisonSource;
use crate::binding::Pair;
use crate::finding_source::FindingSource;
use crate::finding_source::TreeFile;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::HeldRename;
use crate::rename_admission::OwnedRename;
use crate::rename_admission::PolicyInput;
use crate::rename_classifiers;
use crate::rename_classifiers::RenameIntent;

/// One cache per reply. The target is fixed by the ledger snapshot.
#[derive(Default)]
pub(crate) struct AppliedReader {
    proofs: BTreeMap<(String, String), BindingProof>,
}

pub(crate) struct AppliedReading<'a> {
    pub(crate) outcome:    RenameApplied,
    pub(crate) companions: AppliedCompanions<'a>,
}

impl AppliedReader {
    pub(crate) fn check(
        &mut self,
        finding: &HeldRename,
        target: &str,
        source: &mut FindingSource<'_>,
        policy: &PolicyInput,
    ) -> Result<AppliedReading<'_>, AppliedError> {
        let anchor = &finding.anchor;
        match &finding.comparison {
            BuildComparison::Ticket { ticket, rename } => {
                return self.binding_check(ticket, &anchor.path, target, rename, source, policy);
            },
            BuildComparison::MissingTicket(id) => {
                return Err(AppliedError::MissingTicket(id.clone()));
            },
            BuildComparison::NotBinding | BuildComparison::NoBase => {},
        }
        Ok(AppliedReading {
            outcome:    applied_at(&finding.edit, &anchor.path, target, source)?,
            companions: AppliedCompanions::NoTicketProof,
        })
    }

    fn binding_check(
        &mut self,
        ticket: &TicketComparison,
        path: &str,
        target: &str,
        rename: &OwnedRename,
        source: &mut FindingSource<'_>,
        policy: &PolicyInput,
    ) -> Result<AppliedReading<'_>, AppliedError> {
        let key = (ticket.id.clone(), path.to_owned());
        let proof = match self.proofs.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let before = ComparisonSource::from(read_source(source, &ticket.base, path)?);
                let after = ComparisonSource::from(read_source(source, target, path)?);
                let renames = ticket
                    .members
                    .iter()
                    .filter_map(|member| {
                        match binding::read_pair(
                            &member.kind,
                            &member.before,
                            &member.after,
                            member.line,
                            &member.text,
                        ) {
                            Pair::Local(rename) => Some(rename),
                            Pair::NonLocal => None,
                        }
                    })
                    .collect::<Vec<_>>();
                let proof = BindingProof::read(before, after, &renames, policy)?;
                entry.insert(proof)
            },
        };
        let outcome = binding_result(proof, path, rename);
        Ok(AppliedReading {
            outcome,
            companions: AppliedCompanions::TicketProof(proof),
        })
    }
}

pub(crate) fn binding_result(
    proof: &BindingProof,
    path: &str,
    rename: &OwnedRename,
) -> RenameApplied {
    match proof.check(rename) {
        BindingOutcome::Applied => RenameApplied::AppliedInCode,
        BindingOutcome::InlineModule { parent_modules } => {
            let (qualifier, parent) = if let Some((parent, ancestors)) = parent_modules.split_last()
            {
                (ancestors.to_vec(), parent.clone())
            } else {
                let parent = match rename_classifiers::filename(path) {
                    "lib.rs" | "main.rs" => "crate",
                    _ => rename_classifiers::module_name(path),
                };
                (Vec::new(), parent.to_owned())
            };
            let (old, new) = rename.names();
            RenameApplied::AppliedInlineModule {
                inline_module: InlineModuleRename {
                    pair: InlineModulePair {
                        qualifier,
                        parent,
                        old: old.to_owned(),
                        new: new.to_owned(),
                    },
                    parent_modules,
                },
            }
        },
        BindingOutcome::NotApplied => RenameApplied::NotApplied {
            path: path.to_owned(),
        },
        BindingOutcome::Unchecked => RenameApplied::NoAppliedCheck {
            kind: "rename".to_owned(),
        },
        BindingOutcome::Blocked(binding) => RenameApplied::Blocked(binding),
        BindingOutcome::Unproved(refusal) => RenameApplied::Unproved(refusal),
    }
}

impl From<TreeFile<'_>> for ComparisonSource {
    fn from(file: TreeFile<'_>) -> Self {
        match file {
            TreeFile::Bytes(bytes) => Self::Text(String::from_utf8_lossy(bytes).into_owned()),
            TreeFile::Folder | TreeFile::Missing => Self::Absent,
        }
    }
}

/// Whether the file move or qualified rename that the edit names is present at `path`.
pub(crate) fn applied_at(
    edit: &FindingEdit,
    path: &str,
    target: &str,
    source: &mut FindingSource<'_>,
) -> Result<RenameApplied, AppliedError> {
    match RenameIntent::read(path, edit) {
        RenameIntent::FileMoves(plan) if !plan.has_reused_paths() => {
            file::check(&plan, source, target)
        },
        RenameIntent::Qualified(rename) => {
            let file = read_source(source, target, path)?;
            Ok(qualified::check(&rename, path, &file))
        },
        RenameIntent::FileMoves(_) | RenameIntent::Unparsed => Ok(RenameApplied::NotApplied {
            path: path.to_owned(),
        }),
        RenameIntent::Binding { .. } | RenameIntent::OtherKind => {
            Ok(RenameApplied::NoAppliedCheck {
                kind: edit.kind.as_str().to_owned(),
            })
        },
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::Path;

    use serde_json::json;

    use super::AppliedReader;
    use super::applied_at;
    use crate::applied_tickets::TicketComparison;
    use crate::applied_tickets::TicketRename;
    use crate::finding_source::FindingSource;
    use crate::ledger_read::FindingEdit;
    use crate::ledger_read::FindingKind;
    use crate::rename_admission::BindingRename;
    use crate::rename_admission::OwnedRename;
    use crate::rename_admission::PolicyInput;
    use crate::rename_applied;
    use crate::rename_classifiers::QualifiedRename;
    use crate::test_process;

    const PATH: &str = "crates_io.rs";
    const MODULE: &str = "#[cfg(test)]\nmod crates_io_tests { pub fn run() {} }\n\
        fn check() { self::crates_io_tests::run(); }\n";
    const RENAME: BindingRename<'_> = BindingRename {
        line: 2,
        text: "mod crates_io_tests { pub fn run() {} }",
        old:  "crates_io_tests",
        new:  "tests",
    };

    #[test]
    fn unqualified_edits_have_no_qualified_check() -> Result<(), Box<dyn Error>> {
        let fixture = test_process::private_directory("cargo-style-unqualified-");
        let repo = fixture.path();
        let _ = git(repo, &["init", "-q"])?;
        fs::create_dir(repo.join("src"))?;
        for (kind, before, after, body) in [
            (FindingKind::Type, "u32", "u64", "fn work() -> u64 { 1 }\n"),
            (
                FindingKind::Rename,
                "old_name",
                "new_name",
                "fn new_name() {}\n",
            ),
        ] {
            fs::write(repo.join("src/lib.rs"), body)?;
            let _ = git(repo, &["add", "src/lib.rs"])?;
            let target = commit(repo, MODULE)?;
            let mut source = FindingSource::open(repo)?;
            let edit = FindingEdit {
                kind,
                before: before.to_owned(),
                after: after.to_owned(),
            };
            let outcome = applied_at(&edit, "src/lib.rs", &target, &mut source)?;
            assert_eq!(
                serde_json::to_value(outcome)?,
                json!({"status":"no_applied_check","kind":edit.kind.as_str()})
            );
        }
        Ok(())
    }

    #[test]
    fn a_renamed_file_keeps_the_old_module_as_the_owner() -> Result<(), Box<dyn Error>> {
        let fixture = test_process::private_directory("cargo-style-renamed-file-");
        let repo = fixture.path();
        let _ = git(repo, &["init", "-q"])?;
        let rename = QualifiedRename {
            owner: "lock",
            old:   "LockError",
            new:   "LockFailure",
        };
        for (body, expected) in [
            (
                "pub struct LockError;\n",
                json!({"status":"not_applied","path":"lock.rs"}),
            ),
            (
                "pub struct LockFailure;\n",
                json!({"status":"applied_in_code"}),
            ),
        ] {
            let target = commit(repo, body)?;
            let mut source = FindingSource::open(repo)?;
            let outcome = rename_applied::applied_in_renamed_file(
                &rename,
                "lock.rs",
                PATH,
                &target,
                &mut source,
            )?;
            assert_eq!(serde_json::to_value(outcome)?, expected);
        }
        Ok(())
    }

    #[test]
    fn applied_reader_returns_inline_module_rename_detail() -> Result<(), Box<dyn Error>> {
        let fixture = test_process::private_directory("cargo-style-inline-module-proof-");
        let repo = fixture.path();
        let _ = git(repo, &["init", "-q"])?;
        let base = commit(repo, MODULE)?;
        let target = commit(repo, &MODULE.replace(RENAME.old, RENAME.new))?;
        let ticket = TicketComparison {
            id: "1".to_owned(),
            base,
            members: vec![TicketRename {
                kind:   "rename".to_owned(),
                before: RENAME.old.to_owned(),
                after:  RENAME.new.to_owned(),
                line:   RENAME.line,
                text:   RENAME.text.to_owned(),
            }],
        };
        let mut source = FindingSource::open(repo)?;
        let mut reader = AppliedReader::default();
        let reading = reader.binding_check(
            &ticket,
            PATH,
            &target,
            &OwnedRename::from(&RENAME),
            &mut source,
            &PolicyInput::ErrorOnMissingFlag,
        )?;
        assert_eq!(
            serde_json::to_value(reading.outcome)?,
            json!({
                "status": "applied_in_code",
                "inline_module": {
                    "pair": {
                        "qualifier": [],
                        "parent": "crates_io",
                        "old": RENAME.old,
                        "new": RENAME.new
                    },
                    "parent_modules": []
                }
            }),
        );
        Ok(())
    }

    fn commit(repo: &Path, source: &str) -> Result<String, Box<dyn Error>> {
        fs::write(repo.join(PATH), source)?;
        let _ = git(repo, &["add", PATH])?;
        let _ = git(repo, &["commit", "-qm", "Record fixture module"])?;
        git(repo, &["rev-parse", "HEAD"])
    }

    fn git(repo: &Path, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = test_process::output(
            test_process::git_command()
                .current_dir(repo)
                .args([
                    "-c",
                    "user.name=Style Fixture",
                    "-c",
                    "user.email=style@example.invalid",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(arguments),
        )?;
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }
}
