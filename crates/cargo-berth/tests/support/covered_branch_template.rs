//! An active cover immediately before the hook subject merges its contribution.
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::TemplateBuildTiming;

/// The lane claim and cover observation, followed by the future-dated contribution.
pub(crate) const COVERED_BRANCH_HOOK: LedgerTemplate = LedgerTemplate {
    repository:   RepositoryTemplate {
        executable: env!("CARGO_BIN_EXE_cargo-berth"),
        name:       "covered-branch-hook",
        build:      |root| {
            IntegrationRepository::build_covered_branch_hook(
                root,
                env!("CARGO_BIN_EXE_cargo-berth"),
            );
        },
    },
    ledger:       LedgerFixture::Recorded,
    build_timing: TemplateBuildTiming::BeforeRun,
};
