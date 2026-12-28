//! Record setup histories with their linked checkouts and typed witnesses.

use std::fs;
use std::path::Path;

use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::TemplateBuildTiming;
use crate::fixtures::save_recorded_history;

const EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
const STATE: &str = ".git/tested-operation-state.json";

/// Name a history that nextest prepares before the tested operation.
pub(crate) const fn template(name: &'static str, build: fn(&Path)) -> LedgerTemplate {
    LedgerTemplate {
        repository:   RepositoryTemplate {
            executable: EXECUTABLE,
            name,
            build,
        },
        ledger:       LedgerFixture::Recorded,
        build_timing: TemplateBuildTiming::BeforeRun,
    }
}

/// Save the repository, its linked checkouts, and the operation's witnesses.
pub(crate) fn save(root: &Path, source: &Path, state: &impl serde::Serialize) {
    save_recorded_history(
        EXECUTABLE,
        root,
        source,
        STATE,
        serde_json::to_value(state).expect("history state should encode"),
    );
}

/// Read the witnesses after template relocation renews their paths.
pub(crate) fn read<State: serde::de::DeserializeOwned>(root: &Path) -> State {
    serde_json::from_slice(&fs::read(root.join(STATE)).expect("history state should read"))
        .expect("history state should decode")
}
