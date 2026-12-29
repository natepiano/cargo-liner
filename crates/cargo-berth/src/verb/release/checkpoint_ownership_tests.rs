//! Release refuses a range that shares unlanded work with an open reservation.

use std::error::Error;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Stdio;

use serde_json::Value;
use serde_json::json;

use super::CheckpointRecovery;
use super::ObservedIntegration;
use super::ReleaseError;
use super::ReleaseLifecycleAdmission;
use super::ReleaseObservation;
use super::ReleaseRejection;
use super::ReleaseSelection;
use super::ReleaseTransactionContext;
use super::release_error_output;
use super::release_operation_for_request;
use crate::fixtures;
use crate::git::CommandDeadlineExt as _;
use crate::git::RepositorySnapshot;
use crate::git::TestProcessGroup;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalEvent;
use crate::reconcile::TargetCovers;
use crate::reservation::RetainedReservationSet;
use crate::reservation::phase_boundary;
use crate::target_upstreams::TargetUpstreams;

const FOREIGN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1a";
const HOLDER: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b";
const SIBLING: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c";
const OTHER_UNIT: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f";
const CHECKPOINT_EVENT: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d";
const FOREIGN_SESSION: &str = "foreign.2026-12-14.12:00:00";

#[test]
fn release_message_names_the_later_claims_actual_start() -> Result<(), Box<dyn Error>> {
    let checkpoint: GitObjectId = "1111111111111111111111111111111111111111".parse()?;
    let observed_head: GitObjectId = "2222222222222222222222222222222222222222".parse()?;
    let root = Path::new("/repo");
    let later_claim = claim(root, SIBLING, None, "later.rs", &observed_head, 3)?;
    let reservations = RetainedReservationSet::replay(&[later_claim])?;
    let next = reservations.reservation(SIBLING.parse()?)?;
    let refusal =
        phase_boundary::prove_later_claim_bounds_suffix(root, next, &checkpoint, &observed_head)
            .err()
            .ok_or("expected a different claim boundary")?;
    let response = serde_json::to_value(release_error_output(ReleaseError::Checkpoint {
        recovery: CheckpointRecovery::Standard,
        reservation_id: HOLDER.parse()?,
        target: Box::new(IntegrationTarget::from_branch_argument("main")?),
        refusal,
    }))?;
    assert_eq!(
        response["message"],
        format!(
            "Cannot select a claim boundary from {checkpoint} for reservation {HOLDER}: later reservation {SIBLING} starts at {observed_head}. The reservation remains active."
        )
    );
    Ok(())
}

#[test]
fn release_names_the_other_units_tip_when_merge_evidence_is_unavailable()
-> Result<(), Box<dyn Error>> {
    check_release_refusal("holder", Some(FOREIGN_SESSION), "unit foreign, ", None)
}

#[test]
fn release_names_the_other_tip_without_a_recorded_unit() -> Result<(), Box<dyn Error>> {
    check_release_refusal("holder", None, "", None)
}

#[test]
fn release_reports_unowned_paths_and_shared_open_reservation_work() -> Result<(), Box<dyn Error>> {
    check_release_refusal(
        "holder-unowned",
        Some(FOREIGN_SESSION),
        "unit foreign, ",
        Some("unowned.rs"),
    )
}

fn check_release_refusal(
    branch: &str,
    foreign_session: Option<&str>,
    expected_unit: &str,
    expected_path: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let checkout = tempfile::tempdir()?;
    let [base, target_tip, shared_commit, tip, _, _, unowned_commit] =
        import_history(checkout.path(), branch)?;
    let mut events = refusal_events(checkout.path(), foreign_session, [&base, &target_tip, &tip])?;
    if expected_path.is_some() {
        // The open claim of another unit can own the path, so the release refuses it.
        events.push(claim(
            checkout.path(),
            OTHER_UNIT,
            Some("other.2026-12-14.12:00:00"),
            "other.rs",
            &tip,
            5,
        )?);
    }
    let reservations = RetainedReservationSet::replay(&events)?;
    let holder_id: ReservationId = HOLDER.parse()?;
    let holder = reservations.reservation(holder_id)?;
    let repository = RepositorySnapshot::discover(checkout.path())?;

    let rejection = release_operation_for_request(
        &reservations,
        holder,
        ReleaseTransactionContext {
            repository:           &repository,
            repository_trunk:     &IntegrationTarget::from_branch_argument("main")?,
            coordination_events:  &events,
            reservation_id:       holder_id,
            invoking_worktree_id: holder.actor().worktree,
            lifecycle_admission:  ReleaseLifecycleAdmission::ActiveCheckpointOnly,
            selection:            &ReleaseSelection::IntegrationCheckpoint,
            target_upstreams:     &TargetUpstreams::default(),
            observation:          &ReleaseObservation {
                covers:      &TargetCovers::default(),
                integration: ObservedIntegration::NoHistoricalProof,
            },
        },
    )
    .err()
    .ok_or_else(|| io::Error::other("release accepted foreign work"))?;
    let ReleaseRejection::Checkpoint {
        target,
        refusal,
        recovery,
    } = rejection
    else {
        return Err(io::Error::other("expected a checkpoint rejection").into());
    };
    let response = serde_json::to_value(release_error_output(ReleaseError::Checkpoint {
        recovery,
        reservation_id: holder_id,
        target: Box::new(target),
        refusal,
    }))?;
    assert_eq!(response["status"], "invalid_input");
    assert_ownership_findings(&response, expected_path, &unowned_commit, &shared_commit);
    let recovery = expected_path.map_or_else(String::new, |path| {
        format!(" For {path:?}, review ownership before you run `cargo-berth check --reservation {HOLDER} --path {path}`.")
    });
    let path_message = expected_path.map_or_else(String::new, |path| {
        format!(
            " Cannot prove ownership of path {path:?} in commit {unowned_commit}. Reservation {OTHER_UNIT} of another unit is open in this worktree and can own this work."
        )
    });
    assert_eq!(
        response["message"],
        format!(
            "Cannot prove a separate checkpoint for reservation {HOLDER}. The reservation remains active.{path_message} \
             The checkpoint range shares unlanded commit {shared_commit} with open reservation {FOREIGN} \
             ({expected_unit}tip {tip}). Create a new branch from `release-train` with only your own commits. \
             Abandon the old claims. For this claim, run \
             `cargo-berth release {HOLDER} --abandon --why 'Rebuilt on a new branch'`.{recovery}"
        )
    );
    Ok(())
}

fn refusal_events(
    checkout: &Path,
    foreign_session: Option<&str>,
    [base, target_tip, tip]: [&GitObjectId; 3],
) -> Result<Vec<JournalEvent>, serde_json::Error> {
    Ok(vec![
        claim(checkout, FOREIGN, foreign_session, "foreign.rs", base, 1)?,
        event(
            CHECKPOINT_EVENT,
            2,
            json!({
                "op": "checkpoint",
                "reservation_id": FOREIGN,
                "protected_tip": tip,
                "trunk_snapshot": base,
            }),
        )?,
        claim(
            checkout,
            HOLDER,
            Some("holder.2026-12-14.12:00:00"),
            "holder.rs",
            target_tip,
            3,
        )?,
        claim(
            checkout,
            SIBLING,
            Some("holder.2026-12-14.12:00:01"),
            "foreign.rs",
            target_tip,
            4,
        )?,
    ])
}

fn assert_ownership_findings(
    response: &Value,
    expected_path: Option<&str>,
    unowned_commit: &GitObjectId,
    shared_commit: &GitObjectId,
) {
    let mut expected_findings = Vec::new();
    if let Some(path) = expected_path {
        expected_findings.push(json!({
            "path": path,
            "commit": unowned_commit,
            "check": "ordinary_commit",
            "command": format!("cargo-berth check --reservation {HOLDER} --path {path}"),
        }));
    }
    expected_findings.push(json!({
        "check": "foreign_work",
        "commit": shared_commit,
        "reservation_id": FOREIGN,
    }));
    assert_eq!(
        response["payload"]["checkpoint_ownership"],
        json!(expected_findings)
    );
}

fn claim(
    checkout: &Path,
    id: &str,
    session_name: Option<&str>,
    path: &str,
    start: &GitObjectId,
    generation: u64,
) -> Result<JournalEvent, serde_json::Error> {
    let mut fields = json!({
        "op": "claim",
        "reservation_id": id,
        "scopes": [{"kind": "file", "path": path}],
        "source": {"kind": "explicit"},
        "purpose": {"kind": "not_provided_by_caller"},
        "trunk_at_claim": start,
        "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/holder", "head": start},
        "phase_start_head": start,
        "worktree_root": checkout,
        "worktree_administrative_locator": ".",
        "authorization": {"kind": "no_conflict"},
        "coordination_identity_provenance": "presented",
    });
    if id != FOREIGN {
        fields["target"] = json!({
            "target": "refs/heads/release-train",
            "source": "claim_argument",
        });
    }
    if let Some(session_name) = session_name {
        fields["resolved_session"] = json!({"status": "available", "session_id": session_name});
    }
    event(id, generation, fields)
}

fn event(id: &str, generation: u64, mut fields: Value) -> Result<JournalEvent, serde_json::Error> {
    fields["schema_version"] = json!(2);
    fields["event_id"] = json!(id);
    fields["actor"] = json!({
        "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e",
        "worktree": if generation <= 2 { FOREIGN } else { HOLDER },
        "run": if generation <= 2 { FOREIGN } else { HOLDER },
    });
    fields["at"] = json!("2026-12-14T12:13:08.000Z");
    fields["projection_generation"] = json!(generation);
    serde_json::from_value(fields)
}

fn import_history(checkout: &Path, branch: &str) -> Result<[GitObjectId; 7], Box<dyn Error>> {
    fixtures::assert_success(
        &fixtures::fixture_git_command()
            .args(["init", "--quiet", "--initial-branch", branch])
            .current_dir(checkout)
            .bounded_output()?,
    );
    let import = TestProcessGroup::spawn(
        fixtures::fixture_git_command()
            .args([
                "fast-import",
                "--quiet",
                "--export-marks=.git/fixture-marks",
            ])
            .current_dir(checkout)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    fixtures::assert_success(&import.output_with_input(HISTORY.as_bytes())?);
    let marks = fs::read_to_string(checkout.join(".git/fixture-marks"))?;
    let commits = marks
        .lines()
        .map(|line| {
            let (_, oid) = line
                .split_once(' ')
                .ok_or_else(|| io::Error::other("invalid fixture mark"))?;
            Ok(oid.parse()?)
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    commits
        .try_into()
        .map_err(|_| io::Error::other("expected seven fixture commits").into())
}

const HISTORY: &str = "\
commit refs/heads/main
mark :1
committer Test <test@example.com> 1700000000 +0000
data 4
Base

commit refs/heads/release-train
mark :2
committer Test <test@example.com> 1700000001 +0000
data 6
Target
from :1

commit refs/heads/foreign
mark :3
committer Test <test@example.com> 1700000002 +0000
data 6
Import
from :2
M 100644 inline foreign.rs
data 4
work

commit refs/heads/foreign
mark :4
committer Test <test@example.com> 1700000003 +0000
data 3
Tip
from :3

commit refs/heads/holder
mark :5
committer Test <test@example.com> 1700000004 +0000
data 6
Holder
from :2
M 100644 inline holder.rs
data 3
own

commit refs/heads/holder
mark :6
committer Test <test@example.com> 1700000005 +0000
data 5
Merge
from :5
merge :3
merge :2
M 100644 inline foreign.rs
data 4
work

commit refs/heads/holder-unowned
mark :7
committer Test <test@example.com> 1700000006 +0000
data 7
Unowned
from :3
M 100644 inline unowned.rs
data 4
work

done
";
