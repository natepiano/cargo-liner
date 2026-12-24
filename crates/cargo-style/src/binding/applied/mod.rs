//! Prove each ticket rename against the base and target at one path.

mod admission;
mod edits;
#[cfg(test)]
mod local_tests;
mod location;
#[cfg(test)]
mod proof_tests;
mod visibility;

use std::collections::BTreeMap;

use self::edits::EditProof;
use super::pairs::RenamePairs;
use super::presence::Presence;
use super::presence::PresenceRefusal;
use super::scan::BindingScan;
use crate::enclosing_items::UnreadableItems;
use crate::rename_admission::BindingRename;
use crate::rename_admission::MissingPolicyFlag;
use crate::rename_admission::OuterBinding;
use crate::rename_admission::OwnedRename;
use crate::rename_admission::PolicyInput;
use crate::rename_admission::RenameRefusal;

pub(crate) struct BindingProof {
    pub(crate) explained: bool,
    pub(crate) line_map:  BTreeMap<usize, usize>,
    checks:               BTreeMap<OwnedRename, BindingOutcome>,
}

pub(crate) enum AppliedCompanions<'a> {
    NoTicketProof,
    TicketProof(&'a BindingProof),
}

impl AppliedCompanions<'_> {
    pub(crate) fn names(&self) -> impl Iterator<Item = (&str, &str)> {
        let proof = match self {
            Self::NoTicketProof => None,
            Self::TicketProof(proof) => Some(*proof),
        };
        proof.into_iter().flat_map(|proof| {
            proof
                .checks
                .iter()
                .filter_map(|(rename, outcome)| match outcome {
                    BindingOutcome::Applied | BindingOutcome::InlineModule { .. } => {
                        Some(rename.names())
                    },
                    _ => None,
                })
        })
    }
}

#[derive(Clone)]
pub(crate) enum BindingOutcome {
    Applied,
    InlineModule { parent_modules: Vec<String> },
    NotApplied,
    Unchecked,
    Blocked(OuterBinding),
    Unproved(RenameRefusal),
}

pub(crate) enum ComparisonSource {
    Text(String),
    Absent,
}

enum ComparedSource {
    Present(Result<Box<BindingScan>, UnreadableItems>),
    Absent,
}

enum EditRefusal {
    Unproved,
    MissedUse,
}

impl BindingScan {
    /// Prove a local binding on the nearest finding line that the whole-file name checks admit.
    pub(crate) fn proves_local_binding(&self, rename: &BindingRename<'_>) -> bool {
        self.check_file_names(rename).is_ok() && self.locate(rename).is_ok()
    }
}

impl From<ComparisonSource> for ComparedSource {
    fn from(source: ComparisonSource) -> Self {
        match source {
            ComparisonSource::Text(text) => Self::Present(BindingScan::read(text).map(Box::new)),
            ComparisonSource::Absent => Self::Absent,
        }
    }
}

impl BindingProof {
    pub(crate) fn read(
        before: ComparisonSource,
        after: ComparisonSource,
        renames: &[BindingRename<'_>],
        policy: &PolicyInput,
    ) -> Result<Self, MissingPolicyFlag> {
        let before = ComparedSource::from(before);
        let after = ComparedSource::from(after);
        let pairs = RenamePairs::from(renames);
        let edits = edits::compare(&before, &after, renames, &pairs);
        let empty_target;
        let admission_target = match &after {
            ComparedSource::Present(scan) => scan.as_deref(),
            ComparedSource::Absent => {
                empty_target = BindingScan::read(String::new());
                empty_target.as_ref()
            },
        }
        .map_err(|&error| error);
        let mut checks = BTreeMap::new();
        for rename in renames {
            let key = OwnedRename::from(rename);
            let outcome =
                match admission::compare(&before, admission_target, rename, policy, &pairs) {
                    Presence::Refused(PresenceRefusal::Blocked(binding)) => {
                        BindingOutcome::Blocked(binding)
                    },
                    Presence::Refused(PresenceRefusal::Unproved(refusal)) => {
                        BindingOutcome::Unproved(refusal)
                    },
                    Presence::Refused(PresenceRefusal::MissingPolicyFlag) => {
                        BindingOutcome::Unproved(policy.missing_flag()?)
                    },
                    Presence::Clear => match edits.checks.get(&key) {
                        Some(Ok(EditProof::Applied(_))) => BindingOutcome::Applied,
                        Some(Ok(EditProof::InlineModule { parent_modules })) => {
                            BindingOutcome::InlineModule {
                                parent_modules: parent_modules.clone(),
                            }
                        },
                        Some(Ok(EditProof::Unchanged) | Err(EditRefusal::MissedUse)) => {
                            BindingOutcome::NotApplied
                        },
                        _ => BindingOutcome::Unchecked,
                    },
                };
            checks.insert(key, outcome);
        }
        Ok(Self {
            explained: edits.explained
                && !checks.values().any(|outcome| {
                    matches!(
                        outcome,
                        BindingOutcome::Blocked(_) | BindingOutcome::Unproved(_)
                    )
                }),
            line_map: edits.line_map,
            checks,
        })
    }

    pub(crate) fn has_applied_binding(&self) -> bool {
        self.checks
            .values()
            .any(|outcome| matches!(outcome, BindingOutcome::Applied))
    }

    pub(crate) fn check(&self, rename: &OwnedRename) -> BindingOutcome {
        self.checks
            .get(rename)
            .cloned()
            .unwrap_or(BindingOutcome::Unchecked)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use cargo_berth_test_support::fixture_tempdir;

    use super::BindingOutcome;
    use super::BindingProof;
    use super::BindingScan;
    use super::ComparisonSource;
    use crate::rename_admission::BindingRename;
    use crate::rename_admission::MissingPolicyFlag;
    use crate::rename_admission::OwnedRename;
    use crate::rename_admission::PolicyInput;

    const MODULE: &str = "#[cfg(test)]\nmod crates_io_tests { pub fn run() {} }\n\
        fn check() { self::crates_io_tests::run(); }\n";
    const RENAME: BindingRename<'_> = BindingRename {
        line: 2,
        text: "mod crates_io_tests { pub fn run() {} }",
        old:  "crates_io_tests",
        new:  "tests",
    };

    fn inline_module_outcome(target: String) -> Result<BindingOutcome, MissingPolicyFlag> {
        let proof = BindingProof::read(
            ComparisonSource::Text(MODULE.to_owned()),
            ComparisonSource::Text(target),
            &[RENAME],
            &PolicyInput::ErrorOnMissingFlag,
        )?;
        Ok(proof.check(&OwnedRename::from(&RENAME)))
    }

    #[test]
    fn resolution_does_not_relax_the_file_name_check() -> Result<(), Box<dyn Error>> {
        let directory = fixture_tempdir("strict-rename-");
        let path = directory.path().join("policy.toml");
        std::fs::write(&path, "inert_attributes = []\nstd_macros = []\n")?;
        let policy = PolicyInput::from(path);
        for header in ["type old = usize;", "fn g() { let fresh = 2; }"] {
            let source = format!("{header}\nfn f() {{\n let old = 1;\n let _ = old + 1;\n}}\n");
            let rename = BindingRename {
                line: 3,
                text: " let old = 1;",
                old:  "old",
                new:  "fresh",
            };
            let key = OwnedRename::from(&rename);
            let scan = BindingScan::read(source.clone())?;
            assert!(scan.locate(&rename).is_ok());
            assert!(scan.check_file_names(&rename).is_err());
            assert!(!scan.proves_local_binding(&rename));
            let edited = source.replace("let old", "let fresh");
            let proof = BindingProof::read(
                ComparisonSource::Text(source),
                ComparisonSource::Text(edited),
                &[rename],
                &policy,
            )?;
            assert!(
                matches!(proof.check(&key), BindingOutcome::Unchecked),
                "{header}"
            );
        }
        Ok(())
    }

    #[test]
    fn proves_a_bare_inline_module_rename() -> Result<(), MissingPolicyFlag> {
        let outcome = inline_module_outcome(MODULE.replace("crates_io_tests", "tests"))?;
        assert!(matches!(
            outcome,
            BindingOutcome::InlineModule { parent_modules } if parent_modules.is_empty()
        ));
        Ok(())
    }

    #[test]
    fn refuses_an_inline_module_rename_with_an_old_path() -> Result<(), MissingPolicyFlag> {
        let outcome = inline_module_outcome(MODULE.replace("mod crates_io_tests", "mod tests"))?;
        assert!(matches!(outcome, BindingOutcome::Unchecked));
        Ok(())
    }
}
