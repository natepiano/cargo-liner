use super::reply::NextOutcome;
use super::sync::MainChanges;
use crate::queue::reply::TicketKind;

const SOURCE: &str = "crates/alpha/src/lib.rs";
const OTHER: &str = "crates/alpha/src/other.rs";
const RULE: &str = "local:docs/style/names.md";

#[test]
fn listed_sync_wait_names_the_rule_and_needed_path() {
    let changes = MainChanges::Known {
        paths: [SOURCE.to_owned(), OTHER.to_owned()].into(),
    };
    let wait = listed_wait(&changes, "crates/alpha", &[SOURCE.to_owned()]);

    assert_eq!(
        wait.as_deref(),
        Some("listed crates/alpha local:docs/style/names.md: main touched crates/alpha/src/lib.rs"),
    );
}

#[test]
fn listed_sync_wait_names_the_first_three_of_five_needed_paths() {
    let paths = ["src/e.rs", "src/c.rs", "src/b.rs", "src/d.rs", "src/a.rs"].map(str::to_owned);
    let changes = MainChanges::Known {
        paths: paths.clone().into(),
    };
    let wait = listed_wait(&changes, ".", &paths);

    assert_eq!(
        wait.as_deref(),
        Some("listed . local:docs/style/names.md: main touched src/a.rs, src/b.rs, src/c.rs +2"),
    );
}

#[test]
fn ticket_sync_waits_for_each_explicitly_listed_build_input() {
    let inputs = [
        "Cargo.toml",
        "Cargo.lock",
        ".cargo/config.toml",
        "rust-toolchain.toml",
        "crates/alpha/Cargo.toml",
        "crates/alpha/build.rs",
    ];
    let changes = MainChanges::Known {
        paths: inputs.map(str::to_owned).into(),
    };

    for path in inputs {
        let wait = listed_wait(&changes, "crates/alpha", &[path.to_owned()]);
        assert_eq!(
            wait,
            Some(format!("listed crates/alpha {RULE}: main touched {path}")),
        );
    }
    assert_eq!(
        listed_wait(&changes, "crates/alpha", &[SOURCE.to_owned()]),
        None
    );
}

#[test]
fn ticket_sync_waits_for_a_listed_rust_path_without_crate_metadata() {
    let path = "tools/one_off.rs";
    let changes = MainChanges::Known {
        paths: [path.to_owned()].into(),
    };

    let wait = listed_wait(&changes, ".", &[path.to_owned()]);
    assert_eq!(wait, Some(format!("listed . {RULE}: main touched {path}")));
    assert_eq!(listed_wait(&changes, ".", &[SOURCE.to_owned()]), None);
}

fn listed_wait(changes: &MainChanges, member: &str, paths: &[String]) -> Option<String> {
    let wait = changes.ticket_wait(TicketKind::Listed, member, RULE, paths)?;
    let NextOutcome::SyncWait { reason, .. } = NextOutcome::from(wait) else {
        return None;
    };
    Some(reason)
}
